use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use anyhow::{Result, bail};
use glam::{Mat3, Vec3};
use serde_json::Value;

use crate::resources::{AlphaMode, ResourcePack, Texture};
use crate::schematic::Schematic;

pub const FACE_WARNING_THRESHOLD: usize = 750_000;
pub const FACE_SAFETY_LIMIT: usize = 5_000_000;
const MAX_TEXTURE_BYTES: usize = 128 * 1024 * 1024;
const TEXTURE_ARRAY_SIZE: u32 = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct MaterialKey {
    pub layer: u32,
    pub tint: [u8; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Vertex {
    pub position: [f32; 3],
    pub uv: [f32; 2],
    pub layer: u32,
    pub tint: [f32; 3],
    pub shade: f32,
}

#[derive(Clone, Copy, Debug)]
pub struct DrawBatch {
    pub index_start: u32,
    pub index_count: u32,
    pub alpha_mode: AlphaMode,
}

pub struct TextureArray {
    pub size: u32,
    pub layers: u32,
    pub data: Vec<u8>,
}

pub struct BuiltScene {
    pub vertices: Vec<Vertex>,
    pub indices: Vec<u32>,
    pub draws: Vec<DrawBatch>,
    pub faces: usize,
    pub missing_blocks: HashMap<String, u32>,
    pub not_rendered_blocks: HashMap<String, u32>,
    pub unknown_properties: HashMap<String, u32>,
    pub texture_array: TextureArray,
    pub texture_source_bytes: usize,
    pub texture_rgba_bytes: usize,
    pub resource_pack_name: String,
    pub build_ms: f64,
}

pub struct SceneBuilder {
    textures: TextureStore,
    model_cache: HashMap<String, Option<Rc<ResolvedModel>>>,
    block_cache: HashMap<String, Rc<ResolvedBlock>>,
    materials: HashMap<MaterialKey, MaterialBatch>,
    missing_blocks: HashMap<String, u32>,
    not_rendered_blocks: HashMap<String, u32>,
    states_with_missing_textures: HashSet<String>,
    face_count: usize,
}

struct MaterialBatch {
    vertices: Vec<Vertex>,
    indices: Vec<u32>,
    alpha_mode: AlphaMode,
}

impl SceneBuilder {
    pub fn build(schematic: &Schematic, pack: ResourcePack) -> Result<BuiltScene> {
        let start = std::time::Instant::now();
        let mut builder = Self {
            textures: TextureStore::new(pack),
            model_cache: HashMap::new(),
            block_cache: HashMap::new(),
            materials: HashMap::new(),
            missing_blocks: HashMap::new(),
            not_rendered_blocks: HashMap::new(),
            states_with_missing_textures: HashSet::new(),
            face_count: 0,
        };

        let plane = schematic.width * schematic.length;
        let mut palette_cache: Vec<Option<Rc<ResolvedBlock>>> = vec![None; schematic.palette.len()];
        let state_hashes: Vec<u32> = schematic
            .palette
            .iter()
            .map(|state| stable_state_hash(state))
            .collect();

        for y in 0..schematic.height {
            for z in 0..schematic.length {
                for x in 0..schematic.width {
                    let cell = y * plane + z * schematic.width + x;
                    let palette_index = schematic.blocks[cell] as usize;
                    let state = &schematic.palette[palette_index];
                    if Schematic::is_air(state) {
                        continue;
                    }

                    let block = if let Some(block) = &palette_cache[palette_index] {
                        block.clone()
                    } else {
                        let block = builder.resolve_block(state)?;
                        palette_cache[palette_index] = Some(block.clone());
                        block
                    };

                    match block.display {
                        BlockDisplay::Missing => {
                            *builder.missing_blocks.entry(state.clone()).or_insert(0) += 1;
                        }
                        BlockDisplay::NotRendered => {
                            *builder
                                .not_rendered_blocks
                                .entry(state.clone())
                                .or_insert(0) += 1;
                        }
                        BlockDisplay::Supported => {}
                    }

                    let block_origin = Vec3::new(
                        x as f32 - (schematic.width as f32 - 1.0) / 2.0,
                        y as f32 - (schematic.height as f32 - 1.0) / 2.0,
                        z as f32 - (schematic.length as f32 - 1.0) / 2.0,
                    );

                    for (group_index, group) in block.choice_groups.iter().enumerate() {
                        let part = choose_model_part(
                            group,
                            x as i32,
                            y as i32,
                            z as i32,
                            state_hashes[palette_index],
                            group_index,
                        );
                        for element in &part.model.elements {
                            for face in &element.faces {
                                let cull_face = face.cull_face.as_ref().map(|direction| {
                                    rotate_direction(direction, part.x_rotation, part.y_rotation)
                                });
                                if let Some(direction) = &cull_face
                                    && builder.neighbor_occludes(
                                        schematic,
                                        x,
                                        y,
                                        z,
                                        plane,
                                        direction,
                                        &mut palette_cache,
                                    )?
                                {
                                    continue;
                                }

                                let tint = if face.tint_index.is_some() {
                                    block_tint(state)
                                } else {
                                    [1.0, 1.0, 1.0, 1.0]
                                };
                                let (layer, alpha_mode) =
                                    builder.resolve_material(&part.model, face, state)?;
                                builder.add_face(
                                    layer,
                                    tint,
                                    alpha_mode,
                                    face,
                                    element.rotation.as_ref(),
                                    part.x_rotation,
                                    part.y_rotation,
                                    block_origin,
                                )?;
                            }
                        }
                    }
                }
            }
        }

        for (state, count) in &schematic.block_counts {
            if builder.states_with_missing_textures.contains(state) {
                builder.missing_blocks.insert(state.clone(), *count);
            }
        }

        let texture_array = builder.textures.build_array()?;
        let texture_source_bytes = builder.textures.source_bytes;
        let texture_rgba_bytes = builder.textures.rgba_bytes;
        let pack_name = builder.textures.pack.display_name.clone();

        let mut material_batches: Vec<(MaterialKey, MaterialBatch)> =
            builder.materials.into_iter().collect();
        material_batches.sort_by_key(|(left, _)| *left);

        let mut vertices = Vec::new();
        let mut indices = Vec::new();
        let mut draws = Vec::new();
        for (_, batch) in material_batches {
            let base = vertices.len() as u32;
            let index_start = indices.len() as u32;
            vertices.extend_from_slice(&batch.vertices);
            indices.extend(batch.indices.iter().map(|index| index + base));
            draws.push(DrawBatch {
                index_start,
                index_count: batch.indices.len() as u32,
                alpha_mode: batch.alpha_mode,
            });
        }

        Ok(BuiltScene {
            vertices,
            indices,
            draws,
            faces: builder.face_count,
            missing_blocks: builder.missing_blocks,
            not_rendered_blocks: builder.not_rendered_blocks,
            unknown_properties: HashMap::new(),
            texture_array,
            texture_source_bytes,
            texture_rgba_bytes,
            resource_pack_name: pack_name,
            build_ms: start.elapsed().as_secs_f64() * 1000.0,
        })
    }

    fn resolve_block(&mut self, state: &str) -> Result<Rc<ResolvedBlock>> {
        if let Some(block) = self.block_cache.get(state) {
            return Ok(block.clone());
        }

        let block = match self.try_resolve_block(state) {
            Ok(block) => block,
            Err(_) => self.missing_block(),
        };
        self.block_cache.insert(state.to_owned(), block.clone());
        Ok(block)
    }

    fn try_resolve_block(&mut self, state: &str) -> Result<Rc<ResolvedBlock>> {
        let (identifier, properties) = parse_block_state(state);
        if identifier == "minecraft:light" || identifier == "minecraft:barrier" {
            return Ok(Rc::new(ResolvedBlock {
                choice_groups: Vec::new(),
                occludes_neighbors: false,
                display: BlockDisplay::Supported,
            }));
        }

        let (namespace, block_name) = split_resource_location(&identifier);
        let blockstate_path = format!("assets/{namespace}/blockstates/{block_name}.json");
        let Some(root) = self.textures.pack.read_json(&blockstate_path)? else {
            return Ok(self.missing_block());
        };

        let mut groups = Vec::new();
        let mut saw_block_entity_model = false;
        if let Some(variants) = root.get("variants").and_then(Value::as_object)
            && let Some(selected) = choose_variant(variants, &properties)
        {
            saw_block_entity_model |= self.add_apply(&mut groups, selected, &namespace)?;
        }

        if let Some(multipart) = root.get("multipart").and_then(Value::as_array) {
            for item in multipart {
                if let Some(condition) = item.get("when")
                    && !condition_matches(condition, &properties)
                {
                    continue;
                }
                if let Some(apply) = item.get("apply") {
                    saw_block_entity_model |= self.add_apply(&mut groups, apply, &namespace)?;
                }
            }
        }

        if groups.is_empty() {
            return Ok(Rc::new(ResolvedBlock {
                choice_groups: Vec::new(),
                occludes_neighbors: false,
                display: if saw_block_entity_model {
                    BlockDisplay::NotRendered
                } else {
                    BlockDisplay::Missing
                },
            }));
        }

        let mut occludes = true;
        for group in &groups {
            for choice in &group.choices {
                if !self.is_opaque_full_cube(&choice.part.model)? {
                    occludes = false;
                    break;
                }
            }
            if !occludes {
                break;
            }
        }

        Ok(Rc::new(ResolvedBlock {
            choice_groups: groups,
            occludes_neighbors: occludes,
            display: BlockDisplay::Supported,
        }))
    }

    fn add_apply(
        &mut self,
        groups: &mut Vec<ModelChoiceGroup>,
        apply: &Value,
        default_namespace: &str,
    ) -> Result<bool> {
        let mut choices = Vec::new();
        let mut saw_block_entity_model = false;
        if let Some(alternatives) = apply.as_array() {
            for alternative in alternatives {
                saw_block_entity_model |=
                    self.add_apply_candidate(&mut choices, alternative, default_namespace)?;
            }
        } else {
            saw_block_entity_model =
                self.add_apply_candidate(&mut choices, apply, default_namespace)?;
        }
        if !choices.is_empty() {
            let total_weight = choices.iter().map(|choice| choice.weight).sum();
            groups.push(ModelChoiceGroup {
                choices,
                total_weight,
            });
        }
        Ok(saw_block_entity_model)
    }

    fn add_apply_candidate(
        &mut self,
        choices: &mut Vec<WeightedModelPart>,
        candidate: &Value,
        default_namespace: &str,
    ) -> Result<bool> {
        if !candidate.is_object() {
            return Ok(false);
        }
        let Some(model_name) = candidate.get("model").and_then(Value::as_str) else {
            return Ok(false);
        };
        if model_name.trim().is_empty() {
            return Ok(false);
        }
        let weight = match candidate.get("weight") {
            None => 1u64,
            Some(value) => match value.as_i64() {
                Some(value) if value > 0 => value as u64,
                _ => return Ok(false),
            },
        };
        let location = normalize_resource_location(model_name, default_namespace);
        let Some(model) = self.resolve_model(&location) else {
            return Ok(false);
        };
        if model.elements.is_empty() {
            return Ok(model.textures.contains_key("particle"));
        }
        let x = candidate.get("x").and_then(Value::as_i64).unwrap_or(0) as i32;
        let y = candidate.get("y").and_then(Value::as_i64).unwrap_or(0) as i32;
        choices.push(WeightedModelPart {
            part: ModelPart {
                model,
                x_rotation: x,
                y_rotation: y,
            },
            weight,
        });
        Ok(false)
    }

    fn resolve_model(&mut self, location: &str) -> Option<Rc<ResolvedModel>> {
        if let Some(cached) = self.model_cache.get(location) {
            return cached.clone();
        }
        let result = self.resolve_model_inner(location, &mut HashSet::new());
        self.model_cache.insert(location.to_owned(), result.clone());
        result
    }

    fn resolve_model_inner(
        &mut self,
        location: &str,
        visiting: &mut HashSet<String>,
    ) -> Option<Rc<ResolvedModel>> {
        if let Some(cached) = self.model_cache.get(location) {
            return cached.clone();
        }
        if !visiting.insert(location.to_owned()) {
            return None;
        }

        let (namespace, model_name) = split_resource_location(location);
        let path = format!("assets/{namespace}/models/{model_name}.json");
        let root = match self.textures.pack.read_json(&path) {
            Ok(Some(root)) => root,
            _ => {
                self.model_cache.insert(location.to_owned(), None);
                return None;
            }
        };

        let parent = root
            .get("parent")
            .and_then(Value::as_str)
            .filter(|parent| !parent.trim().is_empty())
            .and_then(|parent| {
                let normalized = normalize_resource_location(parent, &namespace);
                self.resolve_model_inner(&normalized, visiting)
            });

        let mut textures = parent
            .as_ref()
            .map(|model| model.textures.clone())
            .unwrap_or_default();
        if let Some(texture_object) = root.get("textures").and_then(Value::as_object) {
            for (name, value) in texture_object {
                if let Some(value) = value.as_str() {
                    textures.insert(name.clone(), value.to_owned());
                }
            }
        }

        let elements = if let Some(values) = root.get("elements") {
            parse_elements(values)
        } else {
            parent
                .as_ref()
                .map(|model| model.elements.clone())
                .unwrap_or_default()
        };
        let is_full_cube = elements.iter().any(is_full_cube_element);
        let model = Rc::new(ResolvedModel {
            textures,
            elements,
            is_full_cube,
            resolved_texture_paths: RefCell::new(HashMap::new()),
            occludes_neighbors: Cell::new(None),
        });
        self.model_cache
            .insert(location.to_owned(), Some(model.clone()));
        visiting.remove(location);
        Some(model)
    }

    fn resolve_material(
        &mut self,
        model: &Rc<ResolvedModel>,
        face: &ModelFace,
        state: &str,
    ) -> Result<(u32, AlphaMode)> {
        let Some(texture_path) = self.resolve_texture_path(model, &face.texture_reference)? else {
            self.states_with_missing_textures.insert(state.to_owned());
            return Ok((0, AlphaMode::Opaque));
        };
        let Some(texture) = self.textures.get(&texture_path) else {
            self.states_with_missing_textures.insert(state.to_owned());
            return Ok((0, AlphaMode::Opaque));
        };
        Ok((texture.layer, texture.alpha_mode))
    }

    fn resolve_texture_path(
        &mut self,
        model: &Rc<ResolvedModel>,
        texture_reference: &str,
    ) -> Result<Option<String>> {
        if let Some(cached) = model
            .resolved_texture_paths
            .borrow()
            .get(texture_reference)
            .cloned()
        {
            return Ok(cached);
        }

        let mut reference = texture_reference.to_owned();
        let mut depth = 0usize;
        while let Some(alias) = reference.strip_prefix('#') {
            if depth >= model.textures.len() {
                model
                    .resolved_texture_paths
                    .borrow_mut()
                    .insert(texture_reference.to_owned(), None);
                return Ok(None);
            }
            let Some(next) = model.textures.get(alias) else {
                model
                    .resolved_texture_paths
                    .borrow_mut()
                    .insert(texture_reference.to_owned(), None);
                return Ok(None);
            };
            reference = next.clone();
            depth += 1;
        }

        let (namespace, mut texture_name) = split_resource_location(&reference);
        if let Some(stripped) = texture_name.strip_prefix("textures/") {
            texture_name = stripped.to_owned();
        }
        let path = format!("assets/{namespace}/textures/{texture_name}.png");
        let exists = self.textures.get(&path).is_some();
        let result = exists.then_some(path);
        model
            .resolved_texture_paths
            .borrow_mut()
            .insert(texture_reference.to_owned(), result.clone());
        Ok(result)
    }

    fn is_opaque_full_cube(&mut self, model: &Rc<ResolvedModel>) -> Result<bool> {
        if let Some(cached) = model.occludes_neighbors.get() {
            return Ok(cached);
        }
        if !model.is_full_cube {
            model.occludes_neighbors.set(Some(false));
            return Ok(false);
        }

        let mut has_face = false;
        for element in &model.elements {
            for face in &element.faces {
                has_face = true;
                let Some(path) = self.resolve_texture_path(model, &face.texture_reference)? else {
                    model.occludes_neighbors.set(Some(false));
                    return Ok(false);
                };
                let Some(texture) = self.textures.get(&path) else {
                    model.occludes_neighbors.set(Some(false));
                    return Ok(false);
                };
                if texture.alpha_mode != AlphaMode::Opaque {
                    model.occludes_neighbors.set(Some(false));
                    return Ok(false);
                }
            }
        }
        model.occludes_neighbors.set(Some(has_face));
        Ok(has_face)
    }

    #[allow(clippy::too_many_arguments)]
    fn neighbor_occludes(
        &mut self,
        schematic: &Schematic,
        x: usize,
        y: usize,
        z: usize,
        plane: usize,
        direction: &str,
        palette_cache: &mut [Option<Rc<ResolvedBlock>>],
    ) -> Result<bool> {
        let (dx, dy, dz) = match direction {
            "west" => (-1i32, 0i32, 0i32),
            "east" => (1, 0, 0),
            "down" => (0, -1, 0),
            "up" => (0, 1, 0),
            "north" => (0, 0, -1),
            "south" => (0, 0, 1),
            _ => return Ok(false),
        };
        let nx = x as i32 + dx;
        let ny = y as i32 + dy;
        let nz = z as i32 + dz;
        if nx < 0
            || nx >= schematic.width as i32
            || ny < 0
            || ny >= schematic.height as i32
            || nz < 0
            || nz >= schematic.length as i32
        {
            return Ok(false);
        }
        let nx = nx as usize;
        let ny = ny as usize;
        let nz = nz as usize;
        let palette_index = schematic.blocks[ny * plane + nz * schematic.width + nx] as usize;
        let state = &schematic.palette[palette_index];
        if Schematic::is_air(state) {
            return Ok(false);
        }
        let neighbor = if let Some(neighbor) = &palette_cache[palette_index] {
            neighbor.clone()
        } else {
            let neighbor = self.resolve_block(state)?;
            palette_cache[palette_index] = Some(neighbor.clone());
            neighbor
        };
        Ok(neighbor.occludes_neighbors)
    }

    fn missing_block(&self) -> Rc<ResolvedBlock> {
        let mut faces = Vec::new();
        for direction in ["down", "up", "north", "south", "west", "east"] {
            if let Some(corners) = face_corners(direction, [0.0, 0.0, 0.0], [16.0, 16.0, 16.0]) {
                faces.push(ModelFace {
                    corners,
                    uv: [0.0, 0.0, 16.0, 16.0],
                    uv_rotation: 0,
                    cull_face: Some(direction.to_owned()),
                    tint_index: None,
                    texture_reference: String::new(),
                });
            }
        }
        let model = Rc::new(ResolvedModel {
            textures: HashMap::new(),
            elements: vec![ModelElement {
                from: [0.0, 0.0, 0.0],
                to: [16.0, 16.0, 16.0],
                rotation: None,
                faces,
            }],
            is_full_cube: true,
            resolved_texture_paths: RefCell::new(HashMap::new()),
            occludes_neighbors: Cell::new(Some(false)),
        });
        let total_weight = 1;
        Rc::new(ResolvedBlock {
            choice_groups: vec![ModelChoiceGroup {
                choices: vec![WeightedModelPart {
                    part: ModelPart {
                        model,
                        x_rotation: 0,
                        y_rotation: 0,
                    },
                    weight: total_weight,
                }],
                total_weight,
            }],
            occludes_neighbors: false,
            display: BlockDisplay::Missing,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn add_face(
        &mut self,
        layer: u32,
        tint: [f32; 4],
        alpha_mode: AlphaMode,
        face: &ModelFace,
        element_rotation: Option<&ElementRotation>,
        x_rotation: i32,
        y_rotation: i32,
        block_origin: Vec3,
    ) -> Result<()> {
        if self.face_count >= FACE_SAFETY_LIMIT {
            bail!("The scene exceeded the {FACE_SAFETY_LIMIT} exposed-face emergency limit.");
        }

        let mut points = [Vec3::ZERO; 4];
        for (index, corner) in face.corners.iter().enumerate() {
            let point = transform_vertex(
                Vec3::from_array(*corner),
                element_rotation,
                x_rotation,
                y_rotation,
            ) / 16.0
                - Vec3::splat(0.5);
            points[index] = block_origin + point;
        }

        let uvs = write_face_uvs(face.uv, face.uv_rotation);
        let normal = (points[1] - points[0])
            .cross(points[2] - points[0])
            .normalize_or_zero();
        let shade = face_shade(normal);
        let tint = [tint[0], tint[1], tint[2]];
        let key = MaterialKey {
            layer,
            tint: [
                (tint[0] * 255.0).round() as u8,
                (tint[1] * 255.0).round() as u8,
                (tint[2] * 255.0).round() as u8,
                255,
            ],
        };

        let batch = self.materials.entry(key).or_insert_with(|| MaterialBatch {
            vertices: Vec::new(),
            indices: Vec::new(),
            alpha_mode,
        });
        let base = batch.vertices.len() as u32;
        for index in 0..4 {
            batch.vertices.push(Vertex {
                position: points[index].to_array(),
                uv: uvs[index],
                layer,
                tint,
                shade,
            });
        }
        batch
            .indices
            .extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
        if self.face_count + 1 > FACE_SAFETY_LIMIT {
            bail!(
                "Схема має понад {FACE_SAFETY_LIMIT} відкритих граней, що перевищує аварійний ліміт прототипу."
            );
        }
        self.face_count += 1;
        Ok(())
    }
}

struct TextureStore {
    pack: ResourcePack,
    layers: Vec<TextureLayer>,
    by_path: HashMap<String, Option<u32>>,
    missing: HashSet<String>,
    source_bytes: usize,
    rgba_bytes: usize,
}

struct TextureLayer {
    texture: Texture,
}

#[derive(Clone, Copy)]
struct TextureUse {
    layer: u32,
    alpha_mode: AlphaMode,
}

impl TextureStore {
    fn new(pack: ResourcePack) -> Self {
        Self {
            pack,
            layers: Vec::new(),
            by_path: HashMap::new(),
            missing: HashSet::new(),
            source_bytes: 0,
            rgba_bytes: 0,
        }
    }

    fn get(&mut self, path: &str) -> Option<TextureUse> {
        if let Some(cached) = self.by_path.get(path) {
            return cached.map(|layer| TextureUse {
                layer: layer + 1,
                alpha_mode: self.layers[layer as usize].texture.alpha_mode,
            });
        }
        if self.missing.contains(path) {
            return None;
        }
        match self.pack.read_texture(path) {
            Ok(Some(texture)) => {
                let source_bytes = texture.encoded_bytes;
                let bytes = texture.rgba.len();
                if self.rgba_bytes + bytes > MAX_TEXTURE_BYTES {
                    self.missing.insert(path.to_owned());
                    self.by_path.insert(path.to_owned(), None);
                    return None;
                }
                let layer = self.layers.len() as u32;
                let alpha_mode = texture.alpha_mode;
                self.source_bytes += source_bytes;
                self.rgba_bytes += bytes;
                self.layers.push(TextureLayer { texture });
                self.by_path.insert(path.to_owned(), Some(layer));
                Some(TextureUse {
                    layer: layer + 1,
                    alpha_mode,
                })
            }
            _ => {
                self.missing.insert(path.to_owned());
                self.by_path.insert(path.to_owned(), None);
                None
            }
        }
    }

    fn build_array(&self) -> Result<TextureArray> {
        let layers = self.layers.len() as u32 + 1;
        let max_layers = 2048u32;
        if layers > max_layers {
            bail!("The scene needs {layers} texture layers; the limit is {max_layers}.");
        }
        let size = TEXTURE_ARRAY_SIZE;
        let mut data = vec![0u8; size as usize * size as usize * 4 * layers as usize];

        let missing = missing_texture_pixels();
        fill_layer(&mut data, size, 0, &missing, 16, 16);

        for (index, layer) in self.layers.iter().enumerate() {
            fill_layer(
                &mut data,
                size,
                index as u32 + 1,
                &layer.texture.rgba,
                layer.texture.width,
                layer.texture.height,
            );
        }

        Ok(TextureArray { size, layers, data })
    }
}

pub(crate) fn fill_layer(
    destination: &mut [u8],
    size: u32,
    layer: u32,
    source: &[u8],
    source_width: usize,
    source_height: usize,
) {
    let size = size as usize;
    let layer_offset = layer as usize * size * size * 4;
    for y in 0..size {
        let source_y = y * source_height / size;
        for x in 0..size {
            let source_x = x * source_width / size;
            let source_offset = (source_y * source_width + source_x) * 4;
            let destination_offset = layer_offset + (y * size + x) * 4;
            destination[destination_offset..destination_offset + 4]
                .copy_from_slice(&source[source_offset..source_offset + 4]);
        }
    }
}

pub(crate) fn missing_texture_pixels() -> Vec<u8> {
    let mut pixels = vec![0u8; 16 * 16 * 4];
    for y in 0..16 {
        for x in 0..16 {
            let bright = (x / 4 + y / 4) % 2 == 0;
            let offset = (y * 16 + x) * 4;
            if bright {
                pixels[offset..offset + 4].copy_from_slice(&[255, 0, 255, 255]);
            } else {
                pixels[offset..offset + 4].copy_from_slice(&[40, 0, 40, 255]);
            }
        }
    }
    pixels
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BlockDisplay {
    Supported,
    Missing,
    NotRendered,
}

struct ResolvedBlock {
    choice_groups: Vec<ModelChoiceGroup>,
    occludes_neighbors: bool,
    display: BlockDisplay,
}

struct ModelChoiceGroup {
    choices: Vec<WeightedModelPart>,
    total_weight: u64,
}

struct WeightedModelPart {
    part: ModelPart,
    weight: u64,
}

struct ModelPart {
    model: Rc<ResolvedModel>,
    x_rotation: i32,
    y_rotation: i32,
}

struct ResolvedModel {
    textures: HashMap<String, String>,
    elements: Vec<ModelElement>,
    is_full_cube: bool,
    resolved_texture_paths: RefCell<HashMap<String, Option<String>>>,
    occludes_neighbors: Cell<Option<bool>>,
}

#[derive(Clone)]
struct ModelElement {
    from: [f32; 3],
    to: [f32; 3],
    rotation: Option<ElementRotation>,
    faces: Vec<ModelFace>,
}

#[derive(Clone)]
struct ElementRotation {
    origin: [f32; 3],
    axis: String,
    angle: f32,
    rescale: bool,
}

#[derive(Clone)]
struct ModelFace {
    corners: [[f32; 3]; 4],
    uv: [f32; 4],
    uv_rotation: i32,
    cull_face: Option<String>,
    tint_index: Option<i32>,
    texture_reference: String,
}

fn parse_elements(value: &Value) -> Vec<ModelElement> {
    let Some(elements) = value.as_array() else {
        return Vec::new();
    };
    let mut parsed = Vec::new();
    for element in elements {
        let Some(from) = element.get("from").and_then(read_vector3) else {
            continue;
        };
        let Some(to) = element.get("to").and_then(read_vector3) else {
            continue;
        };
        let Some(face_object) = element.get("faces").and_then(Value::as_object) else {
            continue;
        };

        let rotation = element
            .get("rotation")
            .and_then(Value::as_object)
            .map(|rotation| {
                let origin = rotation
                    .get("origin")
                    .and_then(read_vector3)
                    .unwrap_or([8.0, 8.0, 8.0]);
                let axis = rotation
                    .get("axis")
                    .and_then(Value::as_str)
                    .unwrap_or("y")
                    .to_owned();
                let angle = rotation.get("angle").and_then(Value::as_f64).unwrap_or(0.0) as f32;
                let rescale = rotation
                    .get("rescale")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                ElementRotation {
                    origin,
                    axis,
                    angle,
                    rescale,
                }
            });

        let mut faces = Vec::new();
        for (direction, face) in face_object {
            let Some(corners) = face_corners(direction, from, to) else {
                continue;
            };
            let Some(texture_reference) = face.get("texture").and_then(Value::as_str) else {
                continue;
            };
            let uv = face
                .get("uv")
                .and_then(read_vector4)
                .unwrap_or_else(|| default_uv(direction, from, to));
            let uv_rotation = face.get("rotation").and_then(Value::as_i64).unwrap_or(0) as i32;
            let cull_face = face
                .get("cullface")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let tint_index = face
                .get("tintindex")
                .and_then(Value::as_i64)
                .map(|value| value as i32);
            faces.push(ModelFace {
                corners,
                uv,
                uv_rotation,
                cull_face,
                tint_index,
                texture_reference: texture_reference.to_owned(),
            });
        }
        parsed.push(ModelElement {
            from,
            to,
            rotation,
            faces,
        });
    }
    parsed
}

fn choose_variant<'a>(
    variants: &'a serde_json::Map<String, Value>,
    properties: &HashMap<String, String>,
) -> Option<&'a Value> {
    let mut best: Option<&Value> = None;
    let mut best_specificity = -1i32;
    let mut empty_variant = None;
    for (name, value) in variants {
        if name.is_empty() {
            empty_variant = Some(value);
            continue;
        }
        let terms: Vec<&str> = name
            .split(',')
            .map(str::trim)
            .filter(|term| !term.is_empty())
            .collect();
        let matches = terms.iter().all(|term| {
            let Some(separator) = term.find('=') else {
                return false;
            };
            let key = &term[..separator];
            let expected = &term[separator + 1..];
            properties.get(key).is_some_and(|actual| actual == expected)
        });
        if matches && terms.len() as i32 > best_specificity {
            best = Some(value);
            best_specificity = terms.len() as i32;
        }
    }
    best.or(empty_variant)
}

fn condition_matches(condition: &Value, properties: &HashMap<String, String>) -> bool {
    let Some(object) = condition.as_object() else {
        return true;
    };

    if let Some(alternatives) = object.get("OR").and_then(Value::as_array) {
        return alternatives
            .iter()
            .any(|alternative| condition_matches(alternative, properties));
    }

    for (name, value) in object {
        if name == "AND" {
            if let Some(alternatives) = value.as_array()
                && !alternatives
                    .iter()
                    .all(|alternative| condition_matches(alternative, properties))
            {
                return false;
            }
            continue;
        }

        let Some(actual) = properties.get(name) else {
            return false;
        };
        let matches = if let Some(values) = value.as_array() {
            values
                .iter()
                .any(|value| value.as_str().is_some_and(|value| value == actual))
        } else if let Some(expected) = value.as_str() {
            expected.split('|').any(|expected| expected == actual)
        } else if let Some(expected) = value.as_bool() {
            (expected.to_string()) == *actual
        } else if let Some(expected) = value.as_i64() {
            (expected.to_string()) == *actual
        } else {
            false
        };
        if !matches {
            return false;
        }
    }
    true
}

fn choose_model_part(
    group: &ModelChoiceGroup,
    x: i32,
    y: i32,
    z: i32,
    state_hash: u32,
    group_index: usize,
) -> &ModelPart {
    if group.choices.len() == 1 {
        return &group.choices[0].part;
    }
    let mut remaining =
        model_choice_hash(x, y, z, state_hash, group_index) % group.total_weight.max(1);
    for choice in &group.choices {
        if remaining < choice.weight {
            return &choice.part;
        }
        remaining -= choice.weight;
    }
    &group.choices[group.choices.len() - 1].part
}

fn stable_state_hash(state: &str) -> u32 {
    let mut hash = 2_166_136_261u32;
    for byte in state.as_bytes() {
        hash = (hash ^ *byte as u32).wrapping_mul(16_777_619);
    }
    hash
}

fn model_choice_hash(x: i32, y: i32, z: i32, state_hash: u32, group_index: usize) -> u64 {
    let mut hash = 14_695_981_039_346_656_037u64;
    for value in [
        x as u32 as u64,
        y as u32 as u64,
        z as u32 as u64,
        state_hash as u64,
        group_index as u32 as u64,
    ] {
        hash = (hash ^ value).wrapping_mul(1_099_511_628_211);
    }
    hash ^= hash >> 30;
    hash = hash.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    hash ^= hash >> 27;
    hash = hash.wrapping_mul(0x94D0_49BB_1331_11EB);
    hash ^= hash >> 31;
    hash
}

fn block_tint(state: &str) -> [f32; 4] {
    let name = state.split('[').next().unwrap_or(state);
    if name.contains("water") {
        [0.25, 0.46, 0.89, 1.0]
    } else if name.contains("leaves")
        || name.contains("grass")
        || name.contains("fern")
        || name.contains("vine")
    {
        [0.58, 0.76, 0.35, 1.0]
    } else {
        [1.0, 1.0, 1.0, 1.0]
    }
}

fn transform_vertex(
    point: Vec3,
    element_rotation: Option<&ElementRotation>,
    state_x: i32,
    state_y: i32,
) -> Vec3 {
    let mut point = point;
    if let Some(rotation) = element_rotation {
        let origin = Vec3::from_array(rotation.origin);
        let mut relative = point - origin;
        let radians = rotation.angle.to_radians();
        relative = rotate(relative, &rotation.axis, radians);
        if rotation.rescale && rotation.angle.abs() > 0.01 {
            let scale = 1.0 / radians.cos();
            relative = match rotation.axis.as_str() {
                "x" => Vec3::new(relative.x, relative.y * scale, relative.z * scale),
                "y" => Vec3::new(relative.x * scale, relative.y, relative.z * scale),
                _ => Vec3::new(relative.x * scale, relative.y * scale, relative.z),
            };
        }
        point = relative + origin;
    }

    point -= Vec3::splat(8.0);
    point = rotate(point, "x", (state_x as f32).to_radians());
    point = rotate(point, "y", (state_y as f32).to_radians());
    point + Vec3::splat(8.0)
}

fn rotate(vector: Vec3, axis: &str, radians: f32) -> Vec3 {
    let matrix = match axis {
        "x" => Mat3::from_rotation_x(radians),
        "y" => Mat3::from_rotation_y(radians),
        _ => Mat3::from_rotation_z(radians),
    };
    matrix * vector
}

fn rotate_direction(direction: &str, x_rotation: i32, y_rotation: i32) -> String {
    let normal = match direction {
        "west" => -Vec3::X,
        "east" => Vec3::X,
        "down" => -Vec3::Y,
        "up" => Vec3::Y,
        "north" => -Vec3::Z,
        "south" => Vec3::Z,
        _ => Vec3::ZERO,
    };
    let normal = rotate(
        rotate(normal, "x", (x_rotation as f32).to_radians()),
        "y",
        (y_rotation as f32).to_radians(),
    );
    if normal.x < -0.5 {
        "west".to_owned()
    } else if normal.x > 0.5 {
        "east".to_owned()
    } else if normal.y < -0.5 {
        "down".to_owned()
    } else if normal.y > 0.5 {
        "up".to_owned()
    } else if normal.z < -0.5 {
        "north".to_owned()
    } else if normal.z > 0.5 {
        "south".to_owned()
    } else {
        direction.to_owned()
    }
}

pub(crate) fn face_corners(direction: &str, from: [f32; 3], to: [f32; 3]) -> Option<[[f32; 3]; 4]> {
    let [x0, y0, z0] = from;
    let [x1, y1, z1] = to;
    let corners = match direction {
        "down" => [[x0, y0, z1], [x0, y0, z0], [x1, y0, z0], [x1, y0, z1]],
        "up" => [[x0, y1, z0], [x0, y1, z1], [x1, y1, z1], [x1, y1, z0]],
        "north" => [[x0, y0, z0], [x0, y1, z0], [x1, y1, z0], [x1, y0, z0]],
        "south" => [[x1, y0, z1], [x1, y1, z1], [x0, y1, z1], [x0, y0, z1]],
        "west" => [[x0, y0, z0], [x0, y0, z1], [x0, y1, z1], [x0, y1, z0]],
        "east" => [[x1, y0, z1], [x1, y0, z0], [x1, y1, z0], [x1, y1, z1]],
        _ => return None,
    };
    Some(corners)
}

pub(crate) fn default_uv(direction: &str, from: [f32; 3], to: [f32; 3]) -> [f32; 4] {
    let [x0, y0, z0] = from;
    let [x1, y1, z1] = to;
    match direction {
        "down" => [x0, 16.0 - z1, x1, 16.0 - z0],
        "up" => [x0, z0, x1, z1],
        "north" => [16.0 - x1, 16.0 - y1, 16.0 - x0, 16.0 - y0],
        "south" => [x0, 16.0 - y1, x1, 16.0 - y0],
        "west" => [z0, 16.0 - y1, z1, 16.0 - y0],
        "east" => [16.0 - z1, 16.0 - y1, 16.0 - z0, 16.0 - y0],
        _ => [0.0, 0.0, 16.0, 16.0],
    }
}

pub(crate) fn write_face_uvs(uv: [f32; 4], rotation: i32) -> [[f32; 2]; 4] {
    let mut values = [
        [uv[0] / 16.0, uv[1] / 16.0],
        [uv[0] / 16.0, uv[3] / 16.0],
        [uv[2] / 16.0, uv[3] / 16.0],
        [uv[2] / 16.0, uv[1] / 16.0],
    ];
    let steps = rotation.rem_euclid(360) / 90;
    match steps {
        1 => values = [values[1], values[2], values[3], values[0]],
        2 => values = [values[2], values[3], values[0], values[1]],
        3 => values = [values[3], values[0], values[1], values[2]],
        _ => {}
    }
    values
}

pub(crate) fn face_shade(normal: Vec3) -> f32 {
    if normal.length_squared() < 0.5 {
        return 1.0;
    }
    let factor = if normal.y > 0.5 {
        1.0
    } else if normal.y < -0.5 {
        0.5
    } else if normal.z.abs() > 0.5 {
        0.8
    } else {
        0.6
    };
    0.15 + 0.85 * factor
}

fn read_vector3(value: &Value) -> Option<[f32; 3]> {
    let values = value.as_array()?;
    if values.len() != 3 {
        return None;
    }
    Some([
        values[0].as_f64()? as f32,
        values[1].as_f64()? as f32,
        values[2].as_f64()? as f32,
    ])
}

fn read_vector4(value: &Value) -> Option<[f32; 4]> {
    let values = value.as_array()?;
    if values.len() != 4 {
        return None;
    }
    Some([
        values[0].as_f64()? as f32,
        values[1].as_f64()? as f32,
        values[2].as_f64()? as f32,
        values[3].as_f64()? as f32,
    ])
}

fn parse_block_state(value: &str) -> (String, HashMap<String, String>) {
    let Some(open) = value.find('[') else {
        return (value.to_owned(), HashMap::new());
    };
    if !value.ends_with(']') {
        return (value.to_owned(), HashMap::new());
    }
    let mut properties = HashMap::new();
    for pair in value[open + 1..value.len() - 1].split(',') {
        if let Some(separator) = pair.find('=')
            && separator > 0
        {
            properties.insert(
                pair[..separator].to_owned(),
                pair[separator + 1..].to_owned(),
            );
        }
    }
    (value[..open].to_owned(), properties)
}

fn normalize_resource_location(location: &str, default_namespace: &str) -> String {
    let (namespace, path) = split_resource_location(location);
    let namespace = if location.contains(':') {
        namespace
    } else {
        default_namespace.to_owned()
    };
    format!("{namespace}:{}", path.trim_start_matches('/'))
}

fn split_resource_location(location: &str) -> (String, String) {
    match location.find(':') {
        Some(separator) => (
            location[..separator].to_owned(),
            location[separator + 1..].to_owned(),
        ),
        None => ("minecraft".to_owned(), location.to_owned()),
    }
}

fn is_full_cube_element(element: &ModelElement) -> bool {
    element.rotation.is_none()
        && element.from[0] <= 0.0
        && element.from[1] <= 0.0
        && element.from[2] <= 0.0
        && element.to[0] >= 16.0
        && element.to[1] >= 16.0
        && element.to[2] >= 16.0
}
