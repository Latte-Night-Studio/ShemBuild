namespace ShemBuild.Core;

/// <summary>Prototype, read-only view of the block data in a Sponge schematic.</summary>
public sealed class Schematic
{
    public required int Width { get; init; }
    public required int Height { get; init; }
    public required int Length { get; init; }
    public required int FormatVersion { get; init; }
    public int? DataVersion { get; init; }
    public int OffsetX { get; init; }
    public int OffsetY { get; init; }
    public int OffsetZ { get; init; }
    public string? Name { get; init; }
    public required string[] Palette { get; init; }

    /// <summary>Palette index for each cell, with X changing fastest.</summary>
    public required int[] Blocks { get; init; }

    /// <summary>Counts non-air block states by full state (including properties).</summary>
    public required IReadOnlyDictionary<string, int> BlockCounts { get; init; }

    private IReadOnlyDictionary<string, int>? _materialCounts;

    /// <summary>
    /// Counts non-air blocks by block identifier, aggregating states that differ only
    /// by properties such as facing or waterlogged.
    /// </summary>
    public IReadOnlyDictionary<string, int> MaterialCounts
    {
        get
        {
            if (_materialCounts is not null)
            {
                return _materialCounts;
            }

            var counts = new Dictionary<string, int>(StringComparer.Ordinal);
            foreach (var (state, count) in BlockCounts)
            {
                var propertiesStart = state.IndexOf('[');
                var identifier = propertiesStart < 0 ? state : state[..propertiesStart];
                counts.TryGetValue(identifier, out var current);
                counts[identifier] = current + count;
            }

            _materialCounts = counts;
            return counts;
        }
    }

    public int NonAirBlockCount => BlockCounts.Values.Sum();

    // structure_void marks reserved empty space in structure files and is not
    // visible in game, so it should not become a pink "missing model" cube.
    public static bool IsAir(string blockState) =>
        blockState is "minecraft:air" or "minecraft:cave_air" or "minecraft:void_air" or "minecraft:structure_void";
}

public sealed class SchematicReadException(string message) : Exception(message)
{
}
