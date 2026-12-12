using System.Buffers.Binary;
using System.Numerics;
using System.Text.Json;
using ShemBuild.Core;
using ShemBuild.Resources;

namespace ShemBuild.Rendering;

/// <summary>Builds block meshes from Java blockstate/model JSON and their textures.</summary>
public sealed class MinecraftSceneBuilder
{
    public const int FaceWarningThreshold = 750_000;
    private const int AbsoluteFaceSafetyLimit = 5_000_000;
    private const int MaxTextureBytes = 128 * 1024 * 1024;
    private static readonly Vector4 MissingTint = new(0.9f, 0.12f, 0.82f, 1f);

    private readonly Dictionary<string, ResolvedModel?> _modelCache = new(StringComparer.Ordinal);
    private readonly Dictionary<string, ResolvedBlock> _blockCache = new(StringComparer.Ordinal);
    private readonly Dictionary<MaterialKey, List<RenderVertex>> _vertices = [];
    private readonly Dictionary<string, byte[]> _textureCache = new(StringComparer.Ordinal);
    private readonly HashSet<string> _missingTextures = new(StringComparer.Ordinal);
    private readonly HashSet<string> _statesWithMissingTextures = new(StringComparer.Ordinal);
    private readonly Dictionary<string, int> _missingBlocks = new(StringComparer.Ordinal);
    private readonly Dictionary<string, int> _notRenderedBlocks = new(StringComparer.Ordinal);
    private readonly Dictionary<string, Vector4> _blockTintCache = new(StringComparer.Ordinal);
    private MinecraftResourcePack? _pack;
    private int _faceCount;
    private int _textureBytes;

    public RenderScene Build(Schematic schematic, MinecraftResourcePack? pack)
    {
        ArgumentNullException.ThrowIfNull(schematic);
        _pack = pack;
        _modelCache.Clear();
        _blockCache.Clear();
        _vertices.Clear();
        _textureCache.Clear();
        _missingTextures.Clear();
        _statesWithMissingTextures.Clear();
        _missingBlocks.Clear();
        _notRenderedBlocks.Clear();
        _blockTintCache.Clear();
        _faceCount = 0;
        _textureBytes = 0;

        var plane = checked(schematic.Width * schematic.Length);
        var blockModels = new ResolvedBlock?[schematic.Palette.Length];
        var blockStateHashes = schematic.Palette.Select(GetStableStateHash).ToArray();
        Span<Vector3> pointScratch = stackalloc Vector3[4];
        Span<Vector2> uvScratch = stackalloc Vector2[4];
        for (var y = 0; y < schematic.Height; y++)
        {
            for (var z = 0; z < schematic.Length; z++)
            {
                for (var x = 0; x < schematic.Width; x++)
                {
                    var cellIndex = y * plane + z * schematic.Width + x;
                    var paletteIndex = schematic.Blocks[cellIndex];
                    var state = schematic.Palette[paletteIndex];
                    if (Schematic.IsAir(state))
                    {
                        continue;
                    }

                    var block = blockModels[paletteIndex] ??= ResolveBlock(state);
                    if (block.Display == BlockDisplay.Missing)
                    {
                        _missingBlocks.TryGetValue(state, out var count);
                        _missingBlocks[state] = count + 1;
                    }
                    else if (block.Display == BlockDisplay.NotRendered)
                    {
                        _notRenderedBlocks.TryGetValue(state, out var count);
                        _notRenderedBlocks[state] = count + 1;
                    }

                    var blockOrigin = new Vector3(
                        x - (schematic.Width - 1) / 2f,
                        y - (schematic.Height - 1) / 2f,
                        z - (schematic.Length - 1) / 2f);

                    for (var groupIndex = 0; groupIndex < block.ChoiceGroups.Count; groupIndex++)
                    {
                        var part = ChooseModelPart(block.ChoiceGroups[groupIndex], x, y, z, blockStateHashes[paletteIndex], groupIndex);
                        foreach (var element in part.Model.Elements)
                        {
                            foreach (var face in element.Faces)
                            {
                                var cullFace = face.CullFace is null ? null : RotateDirection(face.CullFace, part.XRotation, part.YRotation);
                                if (cullFace is not null && NeighborOccludes(schematic, x, y, z, plane, cullFace, blockModels))
                                {
                                    continue;
                                }

                                var tint = face.TintIndex.HasValue ? GetBlockTintCached(state) : Vector4.One;
                                var material = ResolveMaterial(state, part.Model, face, tint);
                                AddFace(material, face, element.Rotation, part.XRotation, part.YRotation, blockOrigin, pointScratch, uvScratch);
                            }
                        }
                    }
                }
            }
        }

        foreach (var state in _statesWithMissingTextures)
        {
            if (schematic.BlockCounts.TryGetValue(state, out var count))
            {
                _missingBlocks[state] = count;
            }
        }

        var meshes = new List<RenderMesh>(_vertices.Count);
        foreach (var (material, vertices) in _vertices)
        {
            byte[]? textureBytes = null;
            var hasAlpha = false;
            if (material.TexturePath is not null && _textureCache.TryGetValue(material.TexturePath, out var loadedTexture))
            {
                textureBytes = loadedTexture;
                hasAlpha = HasTransparency(loadedTexture);
            }

            meshes.Add(new RenderMesh(material.TexturePath, textureBytes, material.Tint, hasAlpha, vertices.ToArray()));
        }

        return new RenderScene(
            meshes,
            _faceCount,
            new Dictionary<string, int>(_missingBlocks),
            new Dictionary<string, int>(_notRenderedBlocks),
            pack?.Name);
    }

    private ResolvedBlock ResolveBlock(string state)
    {
        if (_blockCache.TryGetValue(state, out var cached))
        {
            return cached;
        }

        ResolvedBlock result;
        try
        {
            result = _pack is null ? CreateMissingBlock() : ResolveBlockState(state);
        }
        catch (JsonException)
        {
            // A malformed third-party blockstate or model must not abort the whole
            // scene; show it as a missing model and report it in the summary.
            result = CreateMissingBlock();
        }
        catch (InvalidOperationException)
        {
            result = CreateMissingBlock();
        }

        _blockCache[state] = result;
        return result;
    }

    private ResolvedBlock ResolveBlockState(string state)
    {
        var (identifier, properties) = ParseBlockState(state);
        if (identifier is "minecraft:light" or "minecraft:barrier")
        {
            // These vanilla blocks have no visible geometry. Keep them in the
            // schematic's block counts, but do not render a placeholder or let
            // them occlude neighbors.
            return new ResolvedBlock([], false, BlockDisplay.Supported);
        }

        var (namespaceName, blockName) = SplitResourceLocation(identifier);
        if (!_pack!.TryReadAsset($"assets/{namespaceName}/blockstates/{blockName}.json", out var bytes))
        {
            return CreateMissingBlock();
        }

        using var document = JsonDocument.Parse(bytes);
        var root = document.RootElement;
        var choiceGroups = new List<ModelChoiceGroup>();
        var sawBlockEntityModel = false;
        if (root.TryGetProperty("variants", out var variants) && variants.ValueKind == JsonValueKind.Object)
        {
            var selected = ChooseVariant(variants, properties);
            if (selected is not null)
            {
                sawBlockEntityModel |= AddApply(choiceGroups, selected.Value, namespaceName);
            }
        }

        if (root.TryGetProperty("multipart", out var multipart) && multipart.ValueKind == JsonValueKind.Array)
        {
            foreach (var item in multipart.EnumerateArray())
            {
                if (item.TryGetProperty("when", out var condition) && !ConditionMatches(condition, properties))
                {
                    continue;
                }

                if (item.TryGetProperty("apply", out var apply))
                {
                    sawBlockEntityModel |= AddApply(choiceGroups, apply, namespaceName);
                }
            }
        }

        if (choiceGroups.Count == 0)
        {
            // Several vanilla blocks (signs, beds, banners, chests, shulker
            // boxes, skulls, conduits, fluids and other block entities) have a
            // blockstate model that only provides a particle texture; the game
            // draws them with a dedicated entity or fluid renderer. Treat them
            // as a known unsupported presentation instead of a missing model.
            return sawBlockEntityModel
                ? new ResolvedBlock([], false, BlockDisplay.NotRendered)
                : CreateMissingBlock();
        }

        // A block may hide a neighbor's face only when every selected part is a
        // full cube with fully opaque textures. Glass, leaves, water and cutout
        // models must keep the neighboring face visible.
        var occludesNeighbors = choiceGroups.All(group =>
            group.Choices.All(choice => IsOpaqueFullCube(choice.Part.Model)));
        return new ResolvedBlock(choiceGroups, occludesNeighbors, BlockDisplay.Supported);
    }

    private static JsonElement? ChooseVariant(JsonElement variants, IReadOnlyDictionary<string, string> properties)
    {
        JsonElement? best = null;
        var bestSpecificity = -1;
        JsonElement? emptyVariant = null;
        foreach (var variant in variants.EnumerateObject())
        {
            if (variant.Name.Length == 0)
            {
                emptyVariant = variant.Value;
                continue;
            }

            var terms = variant.Name.Split(',', StringSplitOptions.RemoveEmptyEntries | StringSplitOptions.TrimEntries);
            var matches = terms.All(term =>
            {
                var separator = term.IndexOf('=');
                return separator > 0 && properties.TryGetValue(term[..separator], out var actual) && actual == term[(separator + 1)..];
            });
            if (matches && terms.Length > bestSpecificity)
            {
                best = variant.Value;
                bestSpecificity = terms.Length;
            }
        }

        return best ?? emptyVariant;
    }

    private static bool ConditionMatches(JsonElement condition, IReadOnlyDictionary<string, string> properties)
    {
        if (condition.ValueKind != JsonValueKind.Object)
        {
            return true;
        }

        if (condition.TryGetProperty("OR", out var alternatives) && alternatives.ValueKind == JsonValueKind.Array)
        {
            return alternatives.EnumerateArray().Any(alternative => ConditionMatches(alternative, properties));
        }

        foreach (var conditionPart in condition.EnumerateObject())
        {
            if (conditionPart.NameEquals("AND"))
            {
                if (conditionPart.Value.ValueKind == JsonValueKind.Array &&
                    !conditionPart.Value.EnumerateArray().All(alternative => ConditionMatches(alternative, properties)))
                {
                    return false;
                }

                continue;
            }

            if (!properties.TryGetValue(conditionPart.Name, out var actual))
            {
                return false;
            }

            var matches = conditionPart.Value.ValueKind == JsonValueKind.Array
                ? conditionPart.Value.EnumerateArray().Any(value =>
                    value.ValueKind == JsonValueKind.String && value.GetString() == actual)
                : conditionPart.Value.ValueKind == JsonValueKind.String &&
                  conditionPart.Value.GetString()?.Split('|').Contains(actual, StringComparer.Ordinal) == true;
            if (!matches)
            {
                return false;
            }
        }

        return true;
    }

    private bool AddApply(List<ModelChoiceGroup> choiceGroups, JsonElement apply, string defaultNamespace)
    {
        var choices = new List<WeightedModelPart>();
        var sawBlockEntityModel = false;
        if (apply.ValueKind == JsonValueKind.Array)
        {
            foreach (var alternative in apply.EnumerateArray())
            {
                sawBlockEntityModel |= AddApplyCandidate(choices, alternative, defaultNamespace);
            }
        }
        else
        {
            sawBlockEntityModel = AddApplyCandidate(choices, apply, defaultNamespace);
        }

        if (choices.Count > 0)
        {
            choiceGroups.Add(new ModelChoiceGroup(choices));
        }

        return sawBlockEntityModel;
    }

    private bool AddApplyCandidate(List<WeightedModelPart> choices, JsonElement candidate, string defaultNamespace)
    {
        if (candidate.ValueKind != JsonValueKind.Object || !candidate.TryGetProperty("model", out var modelElement))
        {
            return false;
        }

        var modelName = modelElement.ValueKind == JsonValueKind.String ? modelElement.GetString() : null;
        if (string.IsNullOrWhiteSpace(modelName))
        {
            return false;
        }

        var weight = 1;
        if (candidate.TryGetProperty("weight", out var weightElement) &&
            (!weightElement.TryGetInt32(out weight) || weight <= 0))
        {
            return false;
        }

        var model = ResolveModel(NormalizeResourceLocation(modelName, defaultNamespace), new HashSet<string>(StringComparer.Ordinal));
        if (model is null)
        {
            return false;
        }

        if (model.Elements.Count == 0)
        {
            // Vanilla block-entity models provide only a particle texture. A
            // geometryless model without one is more likely a broken custom
            // model, so let it fall through to the missing-model placeholder.
            return model.Textures.ContainsKey("particle");
        }

        var x = TryGetInt32Property(candidate, "x") ?? 0;
        var y = TryGetInt32Property(candidate, "y") ?? 0;
        choices.Add(new WeightedModelPart(new ModelPart(model, x, y), weight));
        return false;
    }

    private static ModelPart ChooseModelPart(ModelChoiceGroup group, int x, int y, int z, uint stateHash, int groupIndex)
    {
        if (group.Choices.Count == 1)
        {
            return group.Choices[0].Part;
        }

        var remainingWeight = GetModelChoiceHash(x, y, z, stateHash, groupIndex) % (ulong)group.TotalWeight;
        foreach (var choice in group.Choices)
        {
            if (remainingWeight < (ulong)choice.Weight)
            {
                return choice.Part;
            }

            remainingWeight -= (ulong)choice.Weight;
        }

        return group.Choices[group.Choices.Count - 1].Part;
    }

    private static uint GetStableStateHash(string state)
    {
        unchecked
        {
            var hash = 2166136261u;
            foreach (var character in state)
            {
                hash = (hash ^ character) * 16777619u;
            }

            return hash;
        }
    }

    private static ulong GetModelChoiceHash(int x, int y, int z, uint stateHash, int groupIndex)
    {
        unchecked
        {
            var hash = 14695981039346656037ul;
            hash = (hash ^ (uint)x) * 1099511628211ul;
            hash = (hash ^ (uint)y) * 1099511628211ul;
            hash = (hash ^ (uint)z) * 1099511628211ul;
            hash = (hash ^ stateHash) * 1099511628211ul;
            hash = (hash ^ (uint)groupIndex) * 1099511628211ul;
            hash ^= hash >> 30;
            hash *= 0xBF58476D1CE4E5B9ul;
            hash ^= hash >> 27;
            hash *= 0x94D049BB133111EBul;
            hash ^= hash >> 31;
            return hash;
        }
    }

    private ResolvedModel? ResolveModel(string location, HashSet<string> visiting)
    {
        if (_modelCache.TryGetValue(location, out var cached))
        {
            return cached;
        }

        if (!visiting.Add(location))
        {
            return null;
        }

        var (namespaceName, modelName) = SplitResourceLocation(location);
        if (!_pack!.TryReadAsset($"assets/{namespaceName}/models/{modelName}.json", out var bytes))
        {
            _modelCache[location] = null;
            visiting.Remove(location);
            return null;
        }

        using var document = JsonDocument.Parse(bytes);
        var root = document.RootElement;
        ResolvedModel? parent = null;
        if (root.TryGetProperty("parent", out var parentElement))
        {
            var parentName = parentElement.ValueKind == JsonValueKind.String ? parentElement.GetString() : null;
            if (!string.IsNullOrWhiteSpace(parentName))
            {
                parent = ResolveModel(NormalizeResourceLocation(parentName, namespaceName), visiting);
            }
        }

        var textures = parent is null
            ? new Dictionary<string, string>(StringComparer.Ordinal)
            : new Dictionary<string, string>(parent.Textures, StringComparer.Ordinal);
        if (root.TryGetProperty("textures", out var textureObject) && textureObject.ValueKind == JsonValueKind.Object)
        {
            foreach (var texture in textureObject.EnumerateObject())
            {
                if (texture.Value.ValueKind == JsonValueKind.String)
                {
                    textures[texture.Name] = texture.Value.GetString()!;
                }
            }
        }

        var elements = root.TryGetProperty("elements", out var ownElements)
            ? ParseElements(ownElements)
            : parent?.Elements ?? [];
        var model = new ResolvedModel(textures, elements, elements.Any(IsFullCubeElement));
        _modelCache[location] = model;
        visiting.Remove(location);
        return model;
    }

    private static IReadOnlyList<ModelElement> ParseElements(JsonElement elements)
    {
        if (elements.ValueKind != JsonValueKind.Array)
        {
            return [];
        }

        var parsed = new List<ModelElement>();
        foreach (var element in elements.EnumerateArray())
        {
            if (!element.TryGetProperty("from", out var fromElement) || !TryReadVector3(fromElement, out var from) ||
                !element.TryGetProperty("to", out var toElement) || !TryReadVector3(toElement, out var to) ||
                !element.TryGetProperty("faces", out var faceObject) || faceObject.ValueKind != JsonValueKind.Object)
            {
                continue;
            }

            ElementRotation? rotation = null;
            if (element.TryGetProperty("rotation", out var rotationElement) && rotationElement.ValueKind == JsonValueKind.Object)
            {
                var origin = rotationElement.TryGetProperty("origin", out var originElement) && TryReadVector3(originElement, out var parsedOrigin)
                    ? parsedOrigin
                    : new Vector3(8, 8, 8);
                var axis = TryGetStringProperty(rotationElement, "axis") ?? "y";
                var angle = TryGetSingleProperty(rotationElement, "angle") ?? 0f;
                var rescale = TryGetBooleanProperty(rotationElement, "rescale");
                rotation = new ElementRotation(origin, axis, angle, rescale);
            }

            var faces = new List<ModelFace>();
            foreach (var property in faceObject.EnumerateObject())
            {
                if (!TryGetFaceCorners(property.Name, from, to, out var corners) || property.Value.ValueKind != JsonValueKind.Object ||
                    !property.Value.TryGetProperty("texture", out var textureElement) ||
                    textureElement.ValueKind != JsonValueKind.String)
                {
                    continue;
                }

                var uv = property.Value.TryGetProperty("uv", out var uvElement) && TryReadVector4(uvElement, out var parsedUv)
                    ? parsedUv
                    : DefaultUv(property.Name, from, to);
                var uvRotation = TryGetInt32Property(property.Value, "rotation") ?? 0;
                var cullFace = TryGetStringProperty(property.Value, "cullface");
                var tintIndex = TryGetInt32Property(property.Value, "tintindex");
                faces.Add(new ModelFace(property.Name, corners, uv, uvRotation, cullFace, tintIndex, textureElement.GetString() ?? string.Empty));
            }

            parsed.Add(new ModelElement(from, to, rotation, faces));
        }

        return parsed;
    }

    private MaterialKey ResolveMaterial(string state, ResolvedModel model, ModelFace face, Vector4 tint)
    {
        if (_pack is null)
        {
            return new MaterialKey(null, MissingTint);
        }

        if (!model.ResolvedTexturePaths.TryGetValue(face.TextureReference, out var texturePath))
        {
            texturePath = ResolveTexturePath(model, face.TextureReference);
            model.ResolvedTexturePaths[face.TextureReference] = texturePath;
        }

        if (texturePath is null)
        {
            _statesWithMissingTextures.Add(state);
            return new MaterialKey(null, MissingTint);
        }

        return new MaterialKey(texturePath, tint);
    }

    private string? ResolveTexturePath(ResolvedModel model, string textureReference)
    {
        var aliasDepth = 0;
        while (textureReference.StartsWith('#'))
        {
            if (aliasDepth++ >= model.Textures.Count ||
                !model.Textures.TryGetValue(textureReference[1..], out var nextReference))
            {
                return null;
            }

            textureReference = nextReference;
        }

        var (namespaceName, textureName) = SplitResourceLocation(textureReference);
        textureName = textureName.StartsWith("textures/", StringComparison.Ordinal) ? textureName[9..] : textureName;
        var texturePath = $"assets/{namespaceName}/textures/{textureName}.png";
        return LoadTexture(texturePath) is null ? null : texturePath;
    }

    private byte[]? LoadTexture(string path)
    {
        if (_textureCache.TryGetValue(path, out var cached))
        {
            return cached;
        }

        if (_missingTextures.Contains(path) || !_pack!.TryReadAsset(path, out var bytes) || !IsPng(bytes))
        {
            _missingTextures.Add(path);
            return null;
        }

        if (_textureBytes + bytes.Length > MaxTextureBytes)
        {
            throw new ResourcePackException("Використані текстури перевищили ліміт 128 МБ. Виберіть компактнішу схему або ресурсний пакет.");
        }

        _textureBytes += bytes.Length;
        _textureCache[path] = bytes;
        return bytes;
    }

    private void AddFace(
        MaterialKey material,
        ModelFace face,
        ElementRotation? elementRotation,
        int xRotation,
        int yRotation,
        Vector3 blockOrigin,
        Span<Vector3> points,
        Span<Vector2> uvs)
    {
        if (_faceCount >= AbsoluteFaceSafetyLimit)
        {
            throw new SchematicReadException(
                $"Сцена перевищила аварійний ліміт {AbsoluteFaceSafetyLimit:N0} відкритих граней. Щоб уникнути нестачі пам’яті, цю схему не відображено.");
        }

        if (!_vertices.TryGetValue(material, out var vertices))
        {
            vertices = [];
            _vertices.Add(material, vertices);
        }

        for (var i = 0; i < points.Length; i++)
        {
            var local = TransformVertex(face.Corners[i], elementRotation, xRotation, yRotation) / 16f - new Vector3(0.5f);
            points[i] = blockOrigin + local;
        }

        WriteFaceUvs(face.Uv, face.UvRotation, uvs);
        vertices.Add(new RenderVertex(points[0], uvs[0]));
        vertices.Add(new RenderVertex(points[1], uvs[1]));
        vertices.Add(new RenderVertex(points[2], uvs[2]));
        vertices.Add(new RenderVertex(points[0], uvs[0]));
        vertices.Add(new RenderVertex(points[2], uvs[2]));
        vertices.Add(new RenderVertex(points[3], uvs[3]));
        _faceCount++;
    }

    private bool IsOpaqueFullCube(ResolvedModel model)
    {
        if (model.OccludesNeighbors is bool cached)
        {
            return cached;
        }

        if (!model.IsFullCube)
        {
            model.OccludesNeighbors = false;
            return false;
        }

        var hasFace = false;
        foreach (var element in model.Elements)
        {
            foreach (var face in element.Faces)
            {
                hasFace = true;
                var texturePath = ResolveTexturePath(model, face.TextureReference);
                if (texturePath is null ||
                    (_textureCache.TryGetValue(texturePath, out var texture) && HasTransparency(texture)))
                {
                    model.OccludesNeighbors = false;
                    return false;
                }
            }
        }

        model.OccludesNeighbors = hasFace;
        return hasFace;
    }

    private bool NeighborOccludes(Schematic schematic, int x, int y, int z, int plane, string cullFace, ResolvedBlock?[] paletteCache)
    {
        var (dx, dy, dz) = cullFace switch
        {
            "west" => (-1, 0, 0), "east" => (1, 0, 0),
            "down" => (0, -1, 0), "up" => (0, 1, 0),
            "north" => (0, 0, -1), "south" => (0, 0, 1),
            _ => (0, 0, 0)
        };
        var nx = x + dx;
        var ny = y + dy;
        var nz = z + dz;
        if (nx < 0 || nx >= schematic.Width || ny < 0 || ny >= schematic.Height || nz < 0 || nz >= schematic.Length)
        {
            return false;
        }

        var paletteIndex = schematic.Blocks[ny * plane + nz * schematic.Width + nx];
        if (Schematic.IsAir(schematic.Palette[paletteIndex]))
        {
            return false;
        }

        var neighbor = paletteCache[paletteIndex] ??= ResolveBlock(schematic.Palette[paletteIndex]);
        return neighbor.OccludesNeighbors;
    }

    private static ResolvedBlock CreateMissingBlock()
    {
        var faces = new List<ModelFace>();
        foreach (var direction in new[] { "down", "up", "north", "south", "west", "east" })
        {
            if (TryGetFaceCorners(direction, Vector3.Zero, new Vector3(16), out var corners))
            {
                faces.Add(new ModelFace(direction, corners, new Vector4(0, 0, 16, 16), 0, direction, null, string.Empty));
            }
        }

        var element = new ModelElement(Vector3.Zero, new Vector3(16), null, faces);
        var model = new ResolvedModel(new Dictionary<string, string>(), [element], true);
        return new ResolvedBlock(
            [new ModelChoiceGroup([new WeightedModelPart(new ModelPart(model, 0, 0), 1)])],
            false,
            BlockDisplay.Missing);
    }

    private static bool IsFullCubeElement(ModelElement element) =>
        element.Rotation is null && element.From.X <= 0 && element.From.Y <= 0 && element.From.Z <= 0 &&
        element.To.X >= 16 && element.To.Y >= 16 && element.To.Z >= 16;

    private Vector4 GetBlockTintCached(string state)
    {
        if (_blockTintCache.TryGetValue(state, out var tint))
        {
            return tint;
        }

        tint = GetBlockTint(state);
        _blockTintCache[state] = tint;
        return tint;
    }

    private static Vector4 GetBlockTint(string state)
    {
        var separator = state.IndexOf('[');
        var name = state[..(separator < 0 ? state.Length : separator)];
        if (name.Contains("water", StringComparison.Ordinal)) return new Vector4(0.25f, 0.46f, 0.89f, 1f);
        if (name.Contains("leaves", StringComparison.Ordinal) || name.Contains("grass", StringComparison.Ordinal) ||
            name.Contains("fern", StringComparison.Ordinal) || name.Contains("vine", StringComparison.Ordinal))
        {
            return new Vector4(0.58f, 0.76f, 0.35f, 1f);
        }

        return Vector4.One;
    }

    private static Vector3 TransformVertex(Vector3 point, ElementRotation? elementRotation, int stateX, int stateY)
    {
        if (elementRotation is { } rotation)
        {
            var relative = point - rotation.Origin;
            var radians = rotation.Angle * MathF.PI / 180f;
            relative = Rotate(relative, rotation.Axis, radians);
            if (rotation.Rescale && MathF.Abs(rotation.Angle) > 0.01f)
            {
                var scale = 1f / MathF.Cos(radians);
                relative = rotation.Axis switch
                {
                    "x" => new Vector3(relative.X, relative.Y * scale, relative.Z * scale),
                    "y" => new Vector3(relative.X * scale, relative.Y, relative.Z * scale),
                    _ => new Vector3(relative.X * scale, relative.Y * scale, relative.Z)
                };
            }

            point = relative + rotation.Origin;
        }

        point -= new Vector3(8);
        point = Rotate(point, "x", stateX * MathF.PI / 180f);
        point = Rotate(point, "y", stateY * MathF.PI / 180f);
        return point + new Vector3(8);
    }

    private static Vector3 Rotate(Vector3 vector, string axis, float radians) => axis switch
    {
        "x" => Vector3.Transform(vector, Matrix4x4.CreateRotationX(radians)),
        "y" => Vector3.Transform(vector, Matrix4x4.CreateRotationY(radians)),
        _ => Vector3.Transform(vector, Matrix4x4.CreateRotationZ(radians))
    };

    private static string RotateDirection(string direction, int xRotation, int yRotation)
    {
        var normal = direction switch
        {
            "west" => -Vector3.UnitX, "east" => Vector3.UnitX,
            "down" => -Vector3.UnitY, "up" => Vector3.UnitY,
            "north" => -Vector3.UnitZ, "south" => Vector3.UnitZ,
            _ => Vector3.Zero
        };
        normal = Rotate(normal, "x", xRotation * MathF.PI / 180f);
        normal = Rotate(normal, "y", yRotation * MathF.PI / 180f);
        if (normal.X < -0.5f) return "west";
        if (normal.X > 0.5f) return "east";
        if (normal.Y < -0.5f) return "down";
        if (normal.Y > 0.5f) return "up";
        if (normal.Z < -0.5f) return "north";
        if (normal.Z > 0.5f) return "south";
        return direction;
    }

    private static bool TryGetFaceCorners(string direction, Vector3 from, Vector3 to, out Vector3[] corners)
    {
        var x0 = from.X; var y0 = from.Y; var z0 = from.Z;
        var x1 = to.X; var y1 = to.Y; var z1 = to.Z;
        corners = direction switch
        {
            "down" => [new(x0, y0, z1), new(x0, y0, z0), new(x1, y0, z0), new(x1, y0, z1)],
            "up" => [new(x0, y1, z0), new(x0, y1, z1), new(x1, y1, z1), new(x1, y1, z0)],
            "north" => [new(x0, y0, z0), new(x0, y1, z0), new(x1, y1, z0), new(x1, y0, z0)],
            "south" => [new(x1, y0, z1), new(x1, y1, z1), new(x0, y1, z1), new(x0, y0, z1)],
            "west" => [new(x0, y0, z0), new(x0, y0, z1), new(x0, y1, z1), new(x0, y1, z0)],
            "east" => [new(x1, y0, z1), new(x1, y0, z0), new(x1, y1, z0), new(x1, y1, z1)],
            _ => []
        };

        return corners.Length == 4;
    }

    private static Vector4 DefaultUv(string direction, Vector3 from, Vector3 to) => direction switch
    {
        "down" => new Vector4(from.X, 16 - to.Z, to.X, 16 - from.Z),
        "up" => new Vector4(from.X, from.Z, to.X, to.Z),
        "north" => new Vector4(16 - to.X, 16 - to.Y, 16 - from.X, 16 - from.Y),
        "south" => new Vector4(from.X, 16 - to.Y, to.X, 16 - from.Y),
        "west" => new Vector4(from.Z, 16 - to.Y, to.Z, 16 - from.Y),
        "east" => new Vector4(16 - to.Z, 16 - to.Y, 16 - from.Z, 16 - from.Y),
        _ => new Vector4(0, 0, 16, 16)
    };

    private static void WriteFaceUvs(Vector4 uv, int rotation, Span<Vector2> values)
    {
        values[0] = new Vector2(uv.X / 16f, uv.Y / 16f);
        values[1] = new Vector2(uv.X / 16f, uv.W / 16f);
        values[2] = new Vector2(uv.Z / 16f, uv.W / 16f);
        values[3] = new Vector2(uv.Z / 16f, uv.Y / 16f);
        var steps = ((rotation % 360) + 360) % 360 / 90;
        if (steps == 0)
        {
            return;
        }

        var first = values[0];
        var second = values[1];
        var third = values[2];
        var fourth = values[3];
        switch (steps)
        {
            case 1:
                values[0] = second;
                values[1] = third;
                values[2] = fourth;
                values[3] = first;
                break;
            case 2:
                values[0] = third;
                values[1] = fourth;
                values[2] = first;
                values[3] = second;
                break;
            case 3:
                values[0] = fourth;
                values[1] = first;
                values[2] = second;
                values[3] = third;
                break;
        }
    }

    private static string? TryGetStringProperty(JsonElement element, string propertyName) =>
        element.ValueKind == JsonValueKind.Object &&
        element.TryGetProperty(propertyName, out var value) &&
        value.ValueKind == JsonValueKind.String
            ? value.GetString()
            : null;

    private static int? TryGetInt32Property(JsonElement element, string propertyName) =>
        element.ValueKind == JsonValueKind.Object &&
        element.TryGetProperty(propertyName, out var value) &&
        value.TryGetInt32(out var result)
            ? result
            : null;

    private static float? TryGetSingleProperty(JsonElement element, string propertyName) =>
        element.ValueKind == JsonValueKind.Object &&
        element.TryGetProperty(propertyName, out var value) &&
        value.TryGetSingle(out var result)
            ? result
            : null;

    private static bool TryGetBooleanProperty(JsonElement element, string propertyName) =>
        element.ValueKind == JsonValueKind.Object &&
        element.TryGetProperty(propertyName, out var value) &&
        (value.ValueKind is JsonValueKind.True or JsonValueKind.False) &&
        value.GetBoolean();

    private static bool TryReadVector3(JsonElement element, out Vector3 vector)
    {
        vector = default;
        if (element.ValueKind != JsonValueKind.Array || element.GetArrayLength() != 3 ||
            !element[0].TryGetSingle(out var x) ||
            !element[1].TryGetSingle(out var y) ||
            !element[2].TryGetSingle(out var z))
        {
            return false;
        }

        vector = new Vector3(x, y, z);
        return true;
    }

    private static bool TryReadVector4(JsonElement element, out Vector4 vector)
    {
        vector = default;
        if (element.ValueKind != JsonValueKind.Array || element.GetArrayLength() != 4 ||
            !element[0].TryGetSingle(out var x) ||
            !element[1].TryGetSingle(out var y) ||
            !element[2].TryGetSingle(out var z) ||
            !element[3].TryGetSingle(out var w))
        {
            return false;
        }

        vector = new Vector4(x, y, z, w);
        return true;
    }

    private static (string Identifier, Dictionary<string, string> Properties) ParseBlockState(string value)
    {
        var open = value.IndexOf('[');
        if (open < 0 || !value.EndsWith(']')) return (value, new Dictionary<string, string>(StringComparer.Ordinal));
        var properties = new Dictionary<string, string>(StringComparer.Ordinal);
        foreach (var pair in value[(open + 1)..^1].Split(',', StringSplitOptions.RemoveEmptyEntries))
        {
            var separator = pair.IndexOf('=');
            if (separator > 0) properties[pair[..separator]] = pair[(separator + 1)..];
        }

        return (value[..open], properties);
    }

    private static string NormalizeResourceLocation(string location, string defaultNamespace)
    {
        var (namespaceName, path) = SplitResourceLocation(location, defaultNamespace);
        return $"{namespaceName}:{path.TrimStart('/')}";
    }

    private static (string Namespace, string Path) SplitResourceLocation(string location, string defaultNamespace = "minecraft")
    {
        var separator = location.IndexOf(':');
        return separator >= 0 ? (location[..separator], location[(separator + 1)..]) : (defaultNamespace, location);
    }

    private static bool HasTransparency(byte[] png)
    {
        if (!IsPng(png))
        {
            return false;
        }

        var colorType = png[25];
        if (colorType is 4 or 6)
        {
            return true;
        }

        if (colorType is not (0 or 2 or 3))
        {
            return false;
        }

        var offset = 8;
        while (offset <= png.Length - 12)
        {
            var chunkLength = BinaryPrimitives.ReadUInt32BigEndian(png.AsSpan(offset, 4));
            var remainingLength = png.Length - offset - 12;
            if (chunkLength > (uint)remainingLength)
            {
                return false;
            }

            var chunkType = png.AsSpan(offset + 4, 4);
            if (chunkType.SequenceEqual("tRNS"u8))
            {
                var transparency = png.AsSpan(offset + 8, (int)chunkLength);
                return colorType switch
                {
                    0 => transparency.Length == 2,
                    2 => transparency.Length == 6,
                    3 => ContainsNonOpaquePaletteEntry(transparency),
                    _ => false
                };
            }

            if (chunkType.SequenceEqual("IDAT"u8) || chunkType.SequenceEqual("IEND"u8))
            {
                break;
            }

            offset += (int)chunkLength + 12;
        }

        return false;
    }

    private static bool ContainsNonOpaquePaletteEntry(ReadOnlySpan<byte> transparency)
    {
        foreach (var alpha in transparency)
        {
            if (alpha < byte.MaxValue)
            {
                return true;
            }
        }

        return false;
    }

    private static bool IsPng(byte[] data) =>
        data.Length > 25 && data.AsSpan(0, 8).SequenceEqual(new byte[] { 137, 80, 78, 71, 13, 10, 26, 10 });

    private readonly record struct MaterialKey(string? TexturePath, Vector4 Tint);
    private enum BlockDisplay { Supported, Missing, NotRendered }
    private sealed record ResolvedBlock(IReadOnlyList<ModelChoiceGroup> ChoiceGroups, bool OccludesNeighbors, BlockDisplay Display);
    private sealed record ModelChoiceGroup(IReadOnlyList<WeightedModelPart> Choices)
    {
        public long TotalWeight { get; } = Choices.Sum(choice => (long)choice.Weight);
    }
    private sealed record WeightedModelPart(ModelPart Part, int Weight);
    private sealed record ModelPart(ResolvedModel Model, int XRotation, int YRotation);
    private sealed record ResolvedModel(Dictionary<string, string> Textures, IReadOnlyList<ModelElement> Elements, bool IsFullCube)
    {
        public Dictionary<string, string?> ResolvedTexturePaths { get; } = new(StringComparer.Ordinal);
        public bool? OccludesNeighbors { get; set; }
    }
    private sealed record ModelElement(Vector3 From, Vector3 To, ElementRotation? Rotation, IReadOnlyList<ModelFace> Faces);
    private sealed record ElementRotation(Vector3 Origin, string Axis, float Angle, bool Rescale);
    private sealed record ModelFace(string Direction, Vector3[] Corners, Vector4 Uv, int UvRotation, string? CullFace, int? TintIndex, string TextureReference);
}
