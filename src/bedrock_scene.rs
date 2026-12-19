use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::time::Instant;

use anyhow::{Context, Result, bail};
use glam::Vec3;
use serde_json::Value;

use crate::resources::AlphaMode;
use crate::scene::{
    self, BuiltScene, DrawBatch, FACE_SAFETY_LIMIT, MaterialKey, TextureArray, Vertex,
};
use crate::schematic::Schematic;

const MAX_ENTRIES: usize = 250_000;
const MAX_ASSET_BYTES: usize = 32 * 1024 * 1024;
const MAX_TEXTURE_BYTES: usize = 128 * 1024 * 1024;
const TEXTURE_ARRAY_SIZE: u32 = 64;

const DIRECTIONS: [&str; 6] = ["down", "up", "north", "south", "east", "west"];
const COLORS: [&str; 16] = [
    "white", "orange", "magenta", "light_blue", "yellow", "lime", "pink", "gray", "silver",
    "cyan", "purple", "blue", "brown", "green", "red", "black",
];

pub struct BedrockResourcePack {
    pub display_name: String,
    archive: zip::ZipArchive<File>,
    entries: HashMap<String, usize>,
    prefix: String,
}

struct DecodedTexture {
    width: usize,
    height: usize,
    rgba: Vec<u8>,
    encoded_bytes: usize,
}

impl BedrockResourcePack {
    pub fn open(path: &Path) -> Result<Self> {
        if !path.is_file() {
            bail!("Ресурсний пакет Bedrock не знайдено: {}", path.display());
        }
        let file = File::open(path)
            .with_context(|| format!("Не вдалося відкрити ресурсний пакет {}", path.display()))?;
        let mut archive = zip::ZipArchive::new(file)
            .with_context(|| "Вибраний файл не є коректним ZIP-архівом ресурсного пакета Bedrock.")?;
        if archive.len() > MAX_ENTRIES {
            bail!(
                "Ресурсний пакет Bedrock містить забагато файлів (понад {MAX_ENTRIES})."
            );
        }

        let mut entries = HashMap::new();
        for index in 0..archive.len() {
            let entry = archive
                .by_index(index)
                .with_context(|| "Не вдалося перелічити файли ресурсного пакета Bedrock.")?;
            let name = entry
                .name()
                .with_context(|| "Не вдалося прочитати назву елемента архіву Bedrock.")?
                .replace('\\', "/");
            let normalized = name.trim_start_matches('/').to_ascii_lowercase();
            if normalized.is_empty() || normalized.ends_with('/') {
                continue;
            }
            entries.entry(normalized).or_insert(index);
        }

        let mut prefix: Option<String> = None;
        for key in entries.keys() {
            let Some(candidate) = key.strip_suffix("blocks.json") else {
                continue;
            };
            if candidate.matches('/').count() <= 2
                && entries.contains_key(&format!("{candidate}textures/terrain_texture.json"))
            {
                let better = match &prefix {
                    None => true,
                    Some(existing) => candidate.len() < existing.len(),
                };
                if better {
                    prefix = Some(candidate.to_owned());
                }
            }
        }
        let Some(prefix) = prefix else {
            bail!(
                "Архів не містить ресурсного пакета Bedrock: потрібні blocks.json і textures/terrain_texture.json."
            );
        };
        if !entries
            .keys()
            .any(|key| key.starts_with(&format!("{prefix}textures/blocks/")))
        {
            bail!("Архів не містить текстур блоків Bedrock (textures/blocks).");
        }

        let display_name = path
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or("bedrock-resource-pack.zip")
            .to_owned();
        Ok(Self {
            display_name,
            archive,
            entries,
            prefix,
        })
    }

    fn read_asset_rel(&mut self, relative: &str) -> Result<Option<Vec<u8>>> {
        let key = format!(
            "{}{}",
            self.prefix,
            relative.trim_start_matches('/').replace('\\', "/").to_ascii_lowercase()
        );
        let Some(index) = self.entries.get(&key).copied() else {
            return Ok(None);
        };
        let mut entry = self
            .archive
            .by_index(index)
            .with_context(|| format!("Не вдалося прочитати {key}"))?;
        if entry.size() > MAX_ASSET_BYTES as u64 {
            bail!("Файл {key} перевищує ліміт 32 МБ.");
        }
        let mut data = Vec::with_capacity(entry.size() as usize);
        entry
            .read_to_end(&mut data)
            .with_context(|| format!("Не вдалося розпакувати {key}"))?;
        if data.len() > MAX_ASSET_BYTES {
            bail!("Файл {key} перевищує ліміт 32 МБ.");
        }
        Ok(Some(data))
    }

    fn read_json_relaxed(&mut self, relative: &str) -> Result<Option<Value>> {
        let Some(bytes) = self.read_asset_rel(relative)? else {
            return Ok(None);
        };
        let text = String::from_utf8_lossy(&bytes);
        let cleaned = strip_json_comments(&text);
        let value = serde_json::from_str(&cleaned)
            .with_context(|| format!("Некоректний JSON у {relative}"))?;
        Ok(Some(value))
    }

    fn read_texture(&mut self, texture_path: &str) -> Result<Option<DecodedTexture>> {
        let trimmed = texture_path.trim_start_matches('/');
        let mut candidates = Vec::new();
        if trimmed.to_ascii_lowercase().ends_with(".png")
            || trimmed.to_ascii_lowercase().ends_with(".tga")
        {
            candidates.push(trimmed.to_owned());
        } else {
            candidates.push(format!("{trimmed}.png"));
            candidates.push(format!("{trimmed}.tga"));
        }
        for candidate in candidates {
            let Some(bytes) = self.read_asset_rel(&candidate)? else {
                continue;
            };
            let format = if candidate.to_ascii_lowercase().ends_with(".tga") {
                image::ImageFormat::Tga
            } else {
                image::ImageFormat::Png
            };
            let image = image::load_from_memory_with_format(&bytes, format)
                .with_context(|| format!("Не вдалося декодувати текстуру {candidate}"))?;
            let rgba = image.to_rgba8();
            let width = rgba.width() as usize;
            let height = rgba.height() as usize;
            if width == 0 || height == 0 {
                bail!("Текстура {candidate} має нульовий розмір.");
            }
            let frame_height = if height > width && height.is_multiple_of(width) {
                width
            } else {
                height
            };
            let frame_bytes = rgba.as_raw();
            let needed = width * frame_height * 4;
            let decoded = frame_bytes[..needed.min(frame_bytes.len())].to_vec();
            return Ok(Some(DecodedTexture {
                width,
                height: frame_height,
                rgba: decoded,
                encoded_bytes: bytes.len(),
            }));
        }
        Ok(None)
    }
}

fn strip_json_comments(input: &str) -> String {
    let chars: Vec<char> = input.trim_start_matches('\u{feff}').chars().collect();
    let mut output = String::with_capacity(input.len());
    let mut in_string = false;
    let mut escaped = false;
    let mut index = 0;
    while index < chars.len() {
        let ch = chars[index];
        if in_string {
            output.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            index += 1;
        } else if ch == '"' {
            in_string = true;
            output.push(ch);
            index += 1;
        } else if ch == '/' && index + 1 < chars.len() && chars[index + 1] == '/' {
            index += 2;
            while index < chars.len() && chars[index] != '\n' {
                index += 1;
            }
        } else if ch == '/' && index + 1 < chars.len() && chars[index + 1] == '*' {
            index += 2;
            while index + 1 < chars.len() && !(chars[index] == '*' && chars[index + 1] == '/') {
                index += 1;
            }
            if index + 1 < chars.len() {
                index += 2;
            } else {
                index = chars.len();
            }
        } else {
            output.push(ch);
            index += 1;
        }
    }
    output
}

#[derive(Clone)]
enum BlockTextures {
    All(String),
    Faces(HashMap<String, String>),
}

impl BlockTextures {
    fn shortname_for_face(&self, face: &str) -> Option<&str> {
        match self {
            BlockTextures::All(name) => Some(name.as_str()),
            BlockTextures::Faces(faces) => {
                if let Some(name) = faces.get(face) {
                    return Some(name.as_str());
                }
                if matches!(face, "north" | "south" | "east" | "west") {
                    return faces.get("side").map(String::as_str);
                }
                faces.get("all").map(String::as_str)
            }
        }
    }
}

fn parse_blocks_json(root: &Value) -> Result<HashMap<String, BlockTextures>> {
    let object = root
        .as_object()
        .ok_or_else(|| anyhow::anyhow!("blocks.json не є JSON-об'єктом."))?;
    let mut result = HashMap::new();
    for (key, value) in object {
        let Some(entry) = value.as_object() else {
            continue;
        };
        let Some(textures) = entry.get("textures") else {
            continue;
        };
        let parsed = match textures {
            Value::String(name) if !name.trim().is_empty() => Some(BlockTextures::All(name.clone())),
            Value::Object(faces) => {
                let mut map = HashMap::new();
                for (face, texture) in faces {
                    if let Some(name) = texture.as_str()
                        && !name.trim().is_empty()
                    {
                        map.insert(face.clone(), name.to_owned());
                    }
                }
                if map.is_empty() {
                    None
                } else {
                    Some(BlockTextures::Faces(map))
                }
            }
            _ => None,
        };
        if let Some(parsed) = parsed {
            result.insert(key.to_ascii_lowercase(), parsed);
        }
    }
    Ok(result)
}

fn parse_terrain_json(root: &Value) -> Result<HashMap<String, Vec<String>>> {
    let texture_data = root
        .get("texture_data")
        .and_then(Value::as_object)
        .ok_or_else(|| anyhow::anyhow!("terrain_texture.json не містить texture_data."))?;
    let mut result = HashMap::new();
    for (key, value) in texture_data {
        let Some(entry) = value.as_object() else {
            continue;
        };
        let Some(textures) = entry.get("textures") else {
            continue;
        };
        let mut paths = Vec::new();
        match textures {
            Value::String(path) => paths.push(path.clone()),
            Value::Object(object) => {
                if let Some(path) = object.get("path").and_then(Value::as_str) {
                    paths.push(path.to_owned());
                }
            }
            Value::Array(items) => {
                for item in items {
                    if let Some(path) = item.as_str() {
                        paths.push(path.to_owned());
                    } else if let Some(path) = item.get("path").and_then(Value::as_str) {
                        paths.push(path.to_owned());
                    }
                }
            }
            _ => {}
        }
        if !paths.is_empty() {
            result.insert(key.to_ascii_lowercase(), paths);
        }
    }
    Ok(result)
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum TintKind {
    None,
    Grass,
    GrassSideMask,
    Leaves,
    Water,
}

#[derive(Clone, Copy)]
struct TextureUse {
    layer: u32,
    alpha_mode: AlphaMode,
}

struct LayerTexture {
    width: usize,
    height: usize,
    rgba: Vec<u8>,
}

struct TextureStore {
    layers: Vec<LayerTexture>,
    by_key: HashMap<(String, TintKind), Option<TextureUse>>,
    missing: HashSet<(String, TintKind)>,
    source_bytes: usize,
    rgba_bytes: usize,
}

impl TextureStore {
    fn new() -> Self {
        Self {
            layers: Vec::new(),
            by_key: HashMap::new(),
            missing: HashSet::new(),
            source_bytes: 0,
            rgba_bytes: 0,
        }
    }

    fn get(
        &mut self,
        pack: &mut BedrockResourcePack,
        path: &str,
        tint: TintKind,
    ) -> Option<TextureUse> {
        let key = (path.to_owned(), tint);
        if let Some(cached) = self.by_key.get(&key) {
            return *cached;
        }
        if self.missing.contains(&key) {
            return None;
        }
        let decoded = match pack.read_texture(path) {
            Ok(Some(texture)) => texture,
            _ => {
                self.missing.insert(key.clone());
                self.by_key.insert(key, None);
                return None;
            }
        };
        let mut rgba = decoded.rgba;
        apply_tint(&mut rgba, tint);
        let alpha_mode = finalize_alpha(&rgba);
        let rgba_len = rgba.len();
        if self.rgba_bytes + rgba_len > MAX_TEXTURE_BYTES {
            self.missing.insert(key.clone());
            self.by_key.insert(key, None);
            return None;
        }
        let layer_index = self.layers.len() as u32;
        self.source_bytes += decoded.encoded_bytes;
        self.rgba_bytes += rgba_len;
        self.layers.push(LayerTexture {
            width: decoded.width,
            height: decoded.height,
            rgba,
        });
        let result = TextureUse {
            layer: layer_index + 1,
            alpha_mode,
        };
        self.by_key.insert(key, Some(result));
        Some(result)
    }

    fn build_array(&self) -> Result<TextureArray> {
        let layers = self.layers.len() as u32 + 1;
        if layers > 2048 {
            bail!("Сцені потрібно {layers} текстурних шарів; ліміт — 2048.");
        }
        let size = TEXTURE_ARRAY_SIZE;
        let mut data = vec![0u8; size as usize * size as usize * 4 * layers as usize];
        let missing = scene::missing_texture_pixels();
        scene::fill_layer(&mut data, size, 0, &missing, 16, 16);
        for (index, layer) in self.layers.iter().enumerate() {
            scene::fill_layer(
                &mut data,
                size,
                index as u32 + 1,
                &layer.rgba,
                layer.width,
                layer.height,
            );
        }
        Ok(TextureArray { size, layers, data })
    }
}

fn apply_tint(rgba: &mut [u8], tint: TintKind) {
    let green = [0.47f32, 0.75, 0.35];
    match tint {
        TintKind::None => {}
        TintKind::Grass | TintKind::Leaves => {
            for pixel in rgba.chunks_exact_mut(4) {
                pixel[0] = (pixel[0] as f32 * green[0]).round().clamp(0.0, 255.0) as u8;
                pixel[1] = (pixel[1] as f32 * green[1]).round().clamp(0.0, 255.0) as u8;
                pixel[2] = (pixel[2] as f32 * green[2]).round().clamp(0.0, 255.0) as u8;
            }
        }
        TintKind::GrassSideMask => {
            for pixel in rgba.chunks_exact_mut(4) {
                if pixel[3] > 0 {
                    pixel[0] = (pixel[0] as f32 * green[0]).round().clamp(0.0, 255.0) as u8;
                    pixel[1] = (pixel[1] as f32 * green[1]).round().clamp(0.0, 255.0) as u8;
                    pixel[2] = (pixel[2] as f32 * green[2]).round().clamp(0.0, 255.0) as u8;
                }
                pixel[3] = 255;
            }
        }
        TintKind::Water => {
            for pixel in rgba.chunks_exact_mut(4) {
                pixel[0] = (pixel[0] as f32 * 0.32).round().clamp(0.0, 255.0) as u8;
                pixel[1] = (pixel[1] as f32 * 0.48).round().clamp(0.0, 255.0) as u8;
                pixel[2] = (pixel[2] as f32 * 0.95).round().clamp(0.0, 255.0) as u8;
                pixel[3] = (pixel[3] as f32 * 0.58).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
}

fn finalize_alpha(rgba: &[u8]) -> AlphaMode {
    let mut has_zero = false;
    let mut has_partial = false;
    for pixel in rgba.chunks_exact(4) {
        match pixel[3] {
            0 => has_zero = true,
            255 => {}
            _ => has_partial = true,
        }
    }
    if has_partial {
        AlphaMode::Translucent
    } else if has_zero {
        AlphaMode::Cutout
    } else {
        AlphaMode::Opaque
    }
}

#[derive(Clone, Copy)]
struct FaceUse {
    layer: u32,
    alpha_mode: AlphaMode,
}

impl FaceUse {
    fn missing() -> Self {
        Self {
            layer: 0,
            alpha_mode: AlphaMode::Opaque,
        }
    }
}

#[derive(Clone, Copy)]
struct FaceSet {
    faces: [FaceUse; 6],
}

impl FaceSet {
    fn uniform(use_: FaceUse) -> Self {
        Self { faces: [use_; 6] }
    }
    fn missing() -> Self {
        Self::uniform(FaceUse::missing())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Facing {
    East,
    West,
    South,
    North,
}

impl Facing {
    fn rotated_open(self) -> Self {
        match self {
            Facing::East => Facing::North,
            Facing::North => Facing::West,
            Facing::West => Facing::South,
            Facing::South => Facing::East,
        }
    }
}

#[derive(Clone)]
enum Shape {
    Empty,
    FullCube,
    Slab { top: bool },
    Stairs { facing: Facing, upside_down: bool },
    Door { facing: Facing, open: bool },
    Trapdoor { facing: Facing, upside_down: bool, open: bool },
    Fence,
    Wall { connections: [bool; 4], post: bool },
    FenceGate { direction: Facing, open: bool, in_wall: bool },
    Pane,
    Carpet,
    Bell,
    SmallBox { from: [f32; 3], to: [f32; 3] },
}

struct ResolvedBlock {
    shape: Shape,
    faces: FaceSet,
    occludes: bool,
    display: Display,
    unknown_props: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Display {
    Supported,
    Missing,
}

struct GeoBox {
    from: [f32; 3],
    to: [f32; 3],
    faces: FaceSet,
}

struct MaterialBatch {
    vertices: Vec<Vertex>,
    indices: Vec<u32>,
    alpha_mode: AlphaMode,
}

struct BuildContext {
    pack: BedrockResourcePack,
    blocks: HashMap<String, BlockTextures>,
    terrain: HashMap<String, Vec<String>>,
    store: TextureStore,
    materials: HashMap<MaterialKey, MaterialBatch>,
    missing_blocks: HashMap<String, u32>,
    unknown_properties: HashMap<String, u32>,
    face_count: usize,
}

pub fn build(schematic: &Schematic, mut pack: BedrockResourcePack) -> Result<BuiltScene> {
    let started = Instant::now();
    let blocks_root = pack
        .read_json_relaxed("blocks.json")?
        .ok_or_else(|| anyhow::anyhow!("Ресурсний пакет Bedrock не містить blocks.json."))?;
    let terrain_root = pack
        .read_json_relaxed("textures/terrain_texture.json")?
        .ok_or_else(|| {
            anyhow::anyhow!("Ресурсний пакет Bedrock не містить textures/terrain_texture.json.")
        })?;
    let blocks = parse_blocks_json(&blocks_root)?;
    let terrain = parse_terrain_json(&terrain_root)?;
    let pack_name = pack.display_name.clone();

    let mut context = BuildContext {
        pack,
        blocks,
        terrain,
        store: TextureStore::new(),
        materials: HashMap::new(),
        missing_blocks: HashMap::new(),
        unknown_properties: HashMap::new(),
        face_count: 0,
    };

    let mut palette_resolved = Vec::with_capacity(schematic.palette.len());
    for state in &schematic.palette {
        palette_resolved.push(context.resolve_block(state)?);
    }

    let width = schematic.width;
    let height = schematic.height;
    let length = schematic.length;
    let plane = width * length;

    let layers = std::iter::once(schematic.blocks.as_slice())
        .chain(schematic.extra_layers.iter().map(Vec::as_slice));
    for layer in layers {
        for y in 0..height {
            for z in 0..length {
                for x in 0..width {
                    let cell = y * plane + z * width + x;
                    let palette_index = layer[cell] as usize;
                    let state = &schematic.palette[palette_index];
                    if Schematic::is_air(state) {
                        continue;
                    }
                    let resolved = &palette_resolved[palette_index];
                    match resolved.display {
                        Display::Missing => {
                            *context.missing_blocks.entry(state.clone()).or_insert(0) += 1;
                        }
                        Display::Supported => {}
                    }
                    if resolved.unknown_props {
                        *context.unknown_properties.entry(state.clone()).or_insert(0) += 1;
                    }
                    if matches!(resolved.shape, Shape::Empty) {
                        continue;
                    }

                    let mut neighbor_occludes = [false; 6];
                    for (dir_index, (dx, dy, dz)) in [
                        (0i32, -1i32, 0i32),
                        (0, 1, 0),
                        (0, 0, -1),
                        (0, 0, 1),
                        (1, 0, 0),
                        (-1, 0, 0),
                    ]
                    .into_iter()
                    .enumerate()
                    {
                        neighbor_occludes[dir_index] = neighbor_occludes_at(
                            schematic,
                            layer,
                            &palette_resolved,
                            state,
                            x,
                            y,
                            z,
                            dx,
                            dy,
                            dz,
                        );
                    }
                    let mut neighbor_connect = [false; 4];
                    for (dir_index, (dx, dz)) in [(0i32, -1i32), (1, 0), (0, 1), (-1, 0)]
                        .into_iter()
                        .enumerate()
                    {
                        neighbor_connect[dir_index] = neighbor_connectable_at(
                            schematic,
                            layer,
                            &palette_resolved,
                            x,
                            y,
                            z,
                            dx,
                            dz,
                        );
                    }

                    let boxes = boxes_for_shape(
                        &resolved.shape,
                        resolved.faces,
                        neighbor_occludes,
                        neighbor_connect,
                    );
                    let block_origin = Vec3::new(
                        x as f32 - (width as f32 - 1.0) / 2.0,
                        y as f32 - (height as f32 - 1.0) / 2.0,
                        z as f32 - (length as f32 - 1.0) / 2.0,
                    );
                    for geo_box in &boxes {
                        for (dir_index, direction) in DIRECTIONS.iter().enumerate() {
                            if face_on_boundary(direction, geo_box.from, geo_box.to)
                                && neighbor_occludes[dir_index]
                            {
                                continue;
                            }
                            let face_use = geo_box.faces.faces[dir_index];
                            context.add_face(
                                face_use,
                                direction,
                                geo_box.from,
                                geo_box.to,
                                block_origin,
                            )?;
                        }
                    }
                }
            }
        }
    }

    let texture_array = context.store.build_array()?;
    let texture_source_bytes = context.store.source_bytes;
    let texture_rgba_bytes = context.store.rgba_bytes;

    let mut material_batches: Vec<(MaterialKey, MaterialBatch)> =
        context.materials.into_iter().collect();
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
        faces: context.face_count,
        missing_blocks: context.missing_blocks,
        not_rendered_blocks: HashMap::new(),
        unknown_properties: context.unknown_properties,
        texture_array,
        texture_source_bytes,
        texture_rgba_bytes,
        resource_pack_name: pack_name,
        build_ms: started.elapsed().as_secs_f64() * 1000.0,
    })
}

fn neighbor_occludes_at(
    schematic: &Schematic,
    layer: &[u32],
    palette: &[ResolvedBlock],
    current_state: &str,
    x: usize,
    y: usize,
    z: usize,
    dx: i32,
    dy: i32,
    dz: i32,
) -> bool {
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
        return false;
    }
    let cell = ny as usize * schematic.width * schematic.length
        + nz as usize * schematic.width
        + nx as usize;
    let palette_index = layer[cell] as usize;
    let state = &schematic.palette[palette_index];
    if Schematic::is_air(state) {
        return false;
    }
    if is_water_state(current_state)
        && is_water_state(state)
        && matches!(palette[palette_index].shape, Shape::FullCube)
    {
        return true;
    }
    palette[palette_index].occludes
}

fn is_water_state(state: &str) -> bool {
    state.split('[').next() == Some("minecraft:water")
}

fn neighbor_connectable_at(
    schematic: &Schematic,
    layer: &[u32],
    palette: &[ResolvedBlock],
    x: usize,
    y: usize,
    z: usize,
    dx: i32,
    dz: i32,
) -> bool {
    let nx = x as i32 + dx;
    let nz = z as i32 + dz;
    if nx < 0
        || nx >= schematic.width as i32
        || nz < 0
        || nz >= schematic.length as i32
    {
        return false;
    }
    let cell = y * schematic.width * schematic.length
        + nz as usize * schematic.width
        + nx as usize;
    let palette_index = layer[cell] as usize;
    let state = &schematic.palette[palette_index];
    if Schematic::is_air(state) {
        return false;
    }
    let resolved = &palette[palette_index];
    if resolved.occludes {
        return true;
    }
    let name = state.split('[').next().unwrap_or(state);
    name.contains("fence")
        || name.contains("wall")
        || name.contains("pane")
        || name.contains("door")
        || name.contains("gate")
}

fn face_on_boundary(direction: &str, from: [f32; 3], to: [f32; 3]) -> bool {
    match direction {
        "down" => from[1] <= 0.001,
        "up" => to[1] >= 15.999,
        "north" => from[2] <= 0.001,
        "south" => to[2] >= 15.999,
        "west" => from[0] <= 0.001,
        "east" => to[0] >= 15.999,
        _ => false,
    }
}

fn boxes_for_shape(
    shape: &Shape,
    faces: FaceSet,
    _neighbor_occludes: [bool; 6],
    neighbor_connect: [bool; 4],
) -> Vec<GeoBox> {
    let boxed = |from: [f32; 3], to: [f32; 3]| GeoBox { from, to, faces };
    match shape {
        Shape::Empty => Vec::new(),
        Shape::FullCube => vec![boxed([0.0, 0.0, 0.0], [16.0, 16.0, 16.0])],
        Shape::Slab { top } => {
            if *top {
                vec![boxed([0.0, 8.0, 0.0], [16.0, 16.0, 16.0])]
            } else {
                vec![boxed([0.0, 0.0, 0.0], [16.0, 8.0, 16.0])]
            }
        }
        Shape::Stairs {
            facing,
            upside_down,
        } => {
            let mut boxes = Vec::new();
            let (base_from_y, base_to_y, step_from_y, step_to_y) = if *upside_down {
                (8.0, 16.0, 0.0, 8.0)
            } else {
                (0.0, 8.0, 8.0, 16.0)
            };
            boxes.push(boxed(
                [0.0, base_from_y, 0.0],
                [16.0, base_to_y, 16.0],
            ));
            let (step_from, step_to) = match facing {
                Facing::East => ([8.0, step_from_y, 0.0], [16.0, step_to_y, 16.0]),
                Facing::West => ([0.0, step_from_y, 0.0], [8.0, step_to_y, 16.0]),
                Facing::South => ([0.0, step_from_y, 8.0], [16.0, step_to_y, 16.0]),
                Facing::North => ([0.0, step_from_y, 0.0], [16.0, step_to_y, 8.0]),
            };
            boxes.push(boxed(step_from, step_to));
            boxes
        }
        Shape::Door { facing, open } => {
            let facing = if *open { facing.rotated_open() } else { *facing };
            let (from, to) = match facing {
                Facing::East => ([13.0, 0.0, 0.0], [16.0, 16.0, 16.0]),
                Facing::West => ([0.0, 0.0, 0.0], [3.0, 16.0, 16.0]),
                Facing::South => ([0.0, 0.0, 13.0], [16.0, 16.0, 16.0]),
                Facing::North => ([0.0, 0.0, 0.0], [16.0, 16.0, 3.0]),
            };
            vec![boxed(from, to)]
        }
        Shape::Trapdoor {
            facing,
            upside_down,
            open,
        } => {
            if !*open {
                if *upside_down {
                    vec![boxed([0.0, 13.0, 0.0], [16.0, 16.0, 16.0])]
                } else {
                    vec![boxed([0.0, 0.0, 0.0], [16.0, 3.0, 16.0])]
                }
            } else {
                let (from, to) = match facing {
                    Facing::East => ([13.0, 0.0, 0.0], [16.0, 16.0, 16.0]),
                    Facing::West => ([0.0, 0.0, 0.0], [3.0, 16.0, 16.0]),
                    Facing::South => ([0.0, 0.0, 13.0], [16.0, 16.0, 16.0]),
                    Facing::North => ([0.0, 0.0, 0.0], [16.0, 16.0, 3.0]),
                };
                vec![boxed(from, to)]
            }
        }
        Shape::Fence => {
            let mut boxes = vec![boxed([6.0, 0.0, 6.0], [10.0, 16.0, 10.0])];
            // order: north, east, south, west
            if neighbor_connect[0] {
                boxes.push(boxed([7.0, 6.0, 0.0], [9.0, 9.0, 6.0]));
                boxes.push(boxed([7.0, 12.0, 0.0], [9.0, 15.0, 6.0]));
            }
            if neighbor_connect[1] {
                boxes.push(boxed([10.0, 6.0, 7.0], [16.0, 9.0, 9.0]));
                boxes.push(boxed([10.0, 12.0, 7.0], [16.0, 15.0, 9.0]));
            }
            if neighbor_connect[2] {
                boxes.push(boxed([7.0, 6.0, 10.0], [9.0, 9.0, 16.0]));
                boxes.push(boxed([7.0, 12.0, 10.0], [9.0, 15.0, 16.0]));
            }
            if neighbor_connect[3] {
                boxes.push(boxed([0.0, 6.0, 7.0], [6.0, 9.0, 9.0]));
                boxes.push(boxed([0.0, 12.0, 7.0], [6.0, 15.0, 9.0]));
            }
            boxes
        }
        Shape::Wall {
            connections,
            post,
        } => {
            let mut boxes = Vec::new();
            let any_connection = connections.iter().any(|value| *value);
            if *post || !any_connection {
                boxes.push(boxed([4.0, 0.0, 4.0], [12.0, 16.0, 12.0]));
            }
            if connections[0] {
                boxes.push(boxed([5.0, 0.0, 0.0], [11.0, 14.0, 6.0]));
            }
            if connections[1] {
                boxes.push(boxed([10.0, 0.0, 5.0], [16.0, 14.0, 11.0]));
            }
            if connections[2] {
                boxes.push(boxed([5.0, 0.0, 10.0], [11.0, 14.0, 16.0]));
            }
            if connections[3] {
                boxes.push(boxed([0.0, 0.0, 5.0], [6.0, 14.0, 11.0]));
            }
            if boxes.is_empty() {
                boxes.push(boxed([4.0, 0.0, 4.0], [12.0, 16.0, 12.0]));
            }
            boxes
        }
        Shape::FenceGate {
            direction,
            open,
            in_wall,
        } => {
            let along_x = matches!(direction, Facing::North | Facing::South) ^ *open;
            let bottom = if *in_wall { 2.0 } else { 0.0 };
            let rail_y1 = if *in_wall { 6.0 } else { 6.0 };
            let mut boxes = Vec::new();
            if along_x {
                boxes.push(boxed([0.0, bottom, 6.0], [3.0, 16.0, 10.0]));
                boxes.push(boxed([13.0, bottom, 6.0], [16.0, 16.0, 10.0]));
                boxes.push(boxed([3.0, rail_y1, 7.0], [13.0, rail_y1 + 3.0, 9.0]));
                boxes.push(boxed([3.0, rail_y1 + 6.0, 7.0], [13.0, rail_y1 + 9.0, 9.0]));
            } else {
                boxes.push(boxed([6.0, bottom, 0.0], [10.0, 16.0, 3.0]));
                boxes.push(boxed([6.0, bottom, 13.0], [10.0, 16.0, 16.0]));
                boxes.push(boxed([7.0, rail_y1, 3.0], [9.0, rail_y1 + 3.0, 13.0]));
                boxes.push(boxed([7.0, rail_y1 + 6.0, 3.0], [9.0, rail_y1 + 9.0, 13.0]));
            }
            boxes
        }
        Shape::Pane => {
            let mut boxes = vec![boxed([7.0, 0.0, 7.0], [9.0, 16.0, 9.0])];
            if neighbor_connect[0] {
                boxes.push(boxed([7.0, 0.0, 0.0], [9.0, 16.0, 7.0]));
            }
            if neighbor_connect[1] {
                boxes.push(boxed([9.0, 0.0, 7.0], [16.0, 16.0, 9.0]));
            }
            if neighbor_connect[2] {
                boxes.push(boxed([7.0, 0.0, 9.0], [9.0, 16.0, 16.0]));
            }
            if neighbor_connect[3] {
                boxes.push(boxed([0.0, 0.0, 7.0], [7.0, 16.0, 9.0]));
            }
            boxes
        }
        Shape::Carpet => vec![boxed([0.0, 0.0, 0.0], [16.0, 1.0, 16.0])],
        Shape::Bell => vec![boxed([5.0, 3.0, 5.0], [11.0, 13.0, 11.0])],
        Shape::SmallBox { from, to } => vec![boxed(*from, *to)],
    }
}

impl BuildContext {
    fn resolve_block(&mut self, state: &str) -> Result<ResolvedBlock> {
        let (name, props) = parse_state(state);
        let raw_key = name.strip_prefix("minecraft:").unwrap_or(name).to_ascii_lowercase();
        let block_key = canonical_block_key(&raw_key);
        if block_key == "air" {
            return Ok(ResolvedBlock {
                shape: Shape::Empty,
                faces: FaceSet::missing(),
                occludes: false,
                display: Display::Supported,
                unknown_props: false,
            });
        }

        let unknown_props = !validate_state_props(&block_key, &props);
        let Some(textures) = self.blocks.get(block_key).cloned() else {
            return Ok(ResolvedBlock {
                shape: Shape::FullCube,
                faces: FaceSet::missing(),
                occludes: false,
                display: Display::Missing,
                unknown_props,
            });
        };

        let shape = shape_for(&block_key, &props);
        let mut missing = false;
        let faces = if matches!(shape, Shape::Door { .. }) {
            let upper = prop_bool(&props, "upper_block_bit");
            let shortname = if upper {
                textures
                    .shortname_for_face("side")
                    .or_else(|| textures.shortname_for_face("down"))
            } else {
                textures
                    .shortname_for_face("down")
                    .or_else(|| textures.shortname_for_face("side"))
            };
            match shortname {
                Some(shortname) => match self.resolve_face(
                    &block_key,
                    &props,
                    "side",
                    shortname,
                ) {
                    Some(use_) => FaceSet::uniform(use_),
                    None => {
                        missing = true;
                        FaceSet::missing()
                    }
                },
                None => {
                    missing = true;
                    FaceSet::missing()
                }
            }
        } else {
            let mut faces = [FaceUse::missing(); 6];
            for (index, direction) in DIRECTIONS.iter().enumerate() {
                if let Some(shortname) = textures.shortname_for_face(direction) {
                    if let Some(use_) = self.resolve_face(&block_key, &props, direction, shortname) {
                        faces[index] = use_;
                    } else {
                        missing = true;
                    }
                } else {
                    missing = true;
                }
            }
            FaceSet { faces }
        };

        let display = if missing {
            Display::Missing
        } else {
            Display::Supported
        };
        let shape_is_cube = matches!(shape, Shape::FullCube);
        let occludes = shape_is_cube
            && display == Display::Supported
            && faces
                .faces
                .iter()
                .all(|face| face.layer != 0 && face.alpha_mode == AlphaMode::Opaque);

        Ok(ResolvedBlock {
            shape,
            faces,
            occludes,
            display,
            unknown_props,
        })
    }

    fn resolve_face(
        &mut self,
        block_key: &str,
        props: &HashMap<String, String>,
        face: &str,
        shortname: &str,
    ) -> Option<FaceUse> {
        let lower_short = shortname.to_ascii_lowercase();
        let path = if let Some(paths) = self.terrain.get(&lower_short) {
            if paths.is_empty() {
                return None;
            }
            let index = variant_index(block_key, &lower_short, props, paths.len());
            paths.get(index).or_else(|| paths.first())?.clone()
        } else if lower_short.starts_with("textures/") {
            shortname.to_owned()
        } else {
            return None;
        };
        let tint = tint_for(block_key, face, &path);
        let Self { pack, store, .. } = self;
        store.get(pack, &path, tint).map(|texture| FaceUse {
            layer: texture.layer,
            alpha_mode: texture.alpha_mode,
        })
    }

    fn add_face(
        &mut self,
        face_use: FaceUse,
        direction: &str,
        from: [f32; 3],
        to: [f32; 3],
        block_origin: Vec3,
    ) -> Result<()> {
        if self.face_count >= FACE_SAFETY_LIMIT {
            bail!("Сцена перевищила аварійний ліміт {FACE_SAFETY_LIMIT} граней.");
        }
        let Some(corners) = scene::face_corners(direction, from, to) else {
            return Ok(());
        };
        let uv = scene::default_uv(direction, from, to);
        let uvs = scene::write_face_uvs(uv, 0);
        let mut points = [Vec3::ZERO; 4];
        for (index, corner) in corners.iter().enumerate() {
            points[index] = block_origin + Vec3::from_array(*corner) / 16.0 - Vec3::splat(0.5);
        }
        let normal = (points[1] - points[0]).cross(points[2] - points[0]).normalize_or_zero();
        let shade = scene::face_shade(normal);
        let tint = [1.0f32, 1.0, 1.0];
        let key = MaterialKey {
            layer: face_use.layer,
            tint: [255, 255, 255, 255],
        };
        let batch = self.materials.entry(key).or_insert_with(|| MaterialBatch {
            vertices: Vec::new(),
            indices: Vec::new(),
            alpha_mode: face_use.alpha_mode,
        });
        let base = batch.vertices.len() as u32;
        for index in 0..4 {
            batch.vertices.push(Vertex {
                position: points[index].to_array(),
                uv: uvs[index],
                layer: face_use.layer,
                tint,
                shade,
            });
        }
        batch
            .indices
            .extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
        if self.face_count + 1 > FACE_SAFETY_LIMIT {
            bail!("Сцена перевищила аварійний ліміт {FACE_SAFETY_LIMIT} граней.");
        }
        self.face_count += 1;
        Ok(())
    }
}

fn canonical_block_key(block_key: &str) -> &str {
    match block_key {
        "grass_block" => "grass",
        "stone_block_slab" => "stone_slab",
        "stone_block_slab2" => "stone_slab2",
        "stone_block_slab3" => "stone_slab3",
        "stone_block_slab4" => "stone_slab4",
        "double_stone_block_slab" => "double_stone_slab",
        "double_stone_block_slab2" => "double_stone_slab2",
        "double_stone_block_slab3" => "double_stone_slab3",
        "double_stone_block_slab4" => "double_stone_slab4",
        "piston_arm_collision" => "pistonarmcollision",
        "sticky_piston_arm_collision" => "stickypistonarmcollision",
        "concrete_powder" => "concretepowder",
        "terracotta" => "hardened_clay",
        _ => block_key,
    }
}

fn parse_state(state: &str) -> (&str, HashMap<String, String>) {
    let Some(open) = state.find('[') else {
        return (state, HashMap::new());
    };
    if !state.ends_with(']') {
        return (state, HashMap::new());
    }
    let mut props = HashMap::new();
    for pair in state[open + 1..state.len() - 1].split(',') {
        if let Some(separator) = pair.find('=')
            && separator > 0
        {
            props.insert(
                pair[..separator].to_owned(),
                pair[separator + 1..].to_owned(),
            );
        }
    }
    (&state[..open], props)
}

fn prop_i32(props: &HashMap<String, String>, key: &str, default: i32) -> i32 {
    props
        .get(key)
        .and_then(|value| value.parse::<i32>().ok())
        .unwrap_or(default)
}

fn prop_bool(props: &HashMap<String, String>, key: &str) -> bool {
    props
        .get(key)
        .is_some_and(|value| value == "1" || value.eq_ignore_ascii_case("true"))
}

fn shape_for(block_key: &str, props: &HashMap<String, String>) -> Shape {
    if block_key.ends_with("trapdoor") || block_key == "trapdoor" {
        let direction = prop_i32(props, "direction", 0);
        return Shape::Trapdoor {
            facing: facing_from_direction(direction),
            upside_down: prop_bool(props, "upside_down_bit"),
            open: prop_bool(props, "open_bit"),
        };
    }
    if block_key.ends_with("_door") || block_key == "door" {
        return Shape::Door {
            facing: facing_from_direction(prop_i32(props, "direction", 0)),
            open: prop_bool(props, "open_bit"),
        };
    }
    if block_key.contains("slab") {
        if block_key.starts_with("double_") {
            return Shape::FullCube;
        }
        return Shape::Slab {
            top: prop_bool(props, "top_slot_bit"),
        };
    }
    if block_key.ends_with("stairs") {
        return Shape::Stairs {
            facing: facing_from_weirdo(prop_i32(props, "weirdo_direction", 0)),
            upside_down: prop_bool(props, "upside_down_bit"),
        };
    }
    if block_key.ends_with("fence_gate") {
        return Shape::FenceGate {
            direction: facing_from_direction(prop_i32(props, "direction", 0)),
            open: prop_bool(props, "open_bit"),
            in_wall: prop_bool(props, "in_wall_bit"),
        };
    }
    if block_key == "fence" || block_key.ends_with("_fence") {
        return Shape::Fence;
    }
    if block_key == "wall" || block_key.ends_with("_wall") {
        let connections = [
            wall_connection(props, "north"),
            wall_connection(props, "east"),
            wall_connection(props, "south"),
            wall_connection(props, "west"),
        ];
        return Shape::Wall {
            connections,
            post: !props.contains_key("wall_post_bit") || prop_bool(props, "wall_post_bit"),
        };
    }
    if block_key.contains("pane") {
        return Shape::Pane;
    }
    if block_key == "carpet" || block_key.ends_with("_carpet") {
        return Shape::Carpet;
    }
    if block_key == "bell" {
        return Shape::Bell;
    }
    if matches!(
        block_key,
        "torch" | "redstone_torch" | "soul_torch" | "lantern" | "soul_lantern"
    ) {
        return Shape::SmallBox {
            from: [7.0, 0.0, 7.0],
            to: [9.0, 10.0, 9.0],
        };
    }
    if is_cross_plant(block_key) {
        return Shape::SmallBox {
            from: [6.0, 0.0, 6.0],
            to: [10.0, 12.0, 10.0],
        };
    }
    Shape::FullCube
}

fn wall_connection(props: &HashMap<String, String>, side: &str) -> bool {
    let key = format!("wall_connection_type_{side}");
    match props.get(&key) {
        Some(value) => value != "none",
        None => false,
    }
}

fn is_cross_plant(block_key: &str) -> bool {
    matches!(
        block_key,
        "sapling"
            | "tallgrass"
            | "fern"
            | "deadbush"
            | "double_plant"
            | "red_flower"
            | "yellow_flower"
            | "dandelion"
            | "poppy"
            | "blue_orchid"
            | "allium"
            | "azure_bluet"
            | "oxeye_daisy"
            | "cornflower"
            | "lily_of_the_valley"
    ) || block_key.ends_with("_sapling")
}

fn facing_from_weirdo(value: i32) -> Facing {
    match value {
        0 => Facing::East,
        1 => Facing::West,
        2 => Facing::South,
        _ => Facing::North,
    }
}

fn facing_from_direction(value: i32) -> Facing {
    match value {
        0 => Facing::South,
        1 => Facing::West,
        2 => Facing::North,
        _ => Facing::East,
    }
}

fn tint_for(_block_key: &str, _face: &str, path: &str) -> TintKind {
    if path.contains("water_still") || path.contains("water_flow") {
        return TintKind::Water;
    }
    if path.contains("grass_side") {
        return TintKind::GrassSideMask;
    }
    if path.contains("leaves") && !path.contains("_opaque") && !path.contains("carried") {
        return TintKind::Leaves;
    }
    if path.ends_with("grass_top") {
        return TintKind::Grass;
    }
    TintKind::None
}

fn wood_index(value: Option<&str>) -> usize {
    match value {
        Some("oak") => 0,
        Some("spruce") => 1,
        Some("birch") => 2,
        Some("jungle") => 3,
        Some("acacia") => 4,
        Some("dark_oak") => 5,
        _ => 0,
    }
}

fn log_index(value: Option<&str>, length: usize) -> usize {
    let mapped = match value {
        Some("oak") => 0,
        Some("spruce") => 1,
        Some("birch") => 2,
        Some("jungle") => 3,
        Some("acacia") => if length <= 2 { 0 } else { 4 },
        Some("dark_oak") => if length <= 2 { 1 } else { 5 },
        _ => 0,
    };
    mapped.min(length.saturating_sub(1))
}

fn leaf_index(value: Option<&str>, length: usize) -> usize {
    let mapped = match value {
        Some("oak") => 0,
        Some("spruce") => 1,
        Some("birch") => 2,
        Some("jungle") => 3,
        Some("acacia") => 0,
        Some("dark_oak") => 1,
        _ => 0,
    };
    mapped.min(length.saturating_sub(1))
}

fn color_index(value: Option<&str>) -> usize {
    match value {
        Some(value) => COLORS.iter().position(|color| *color == value).unwrap_or(0),
        None => 0,
    }
}

fn variant_index(
    block_key: &str,
    shortname: &str,
    props: &HashMap<String, String>,
    length: usize,
) -> usize {
    if length <= 1 {
        return 0;
    }
    let index = match shortname {
        "planks" => wood_index(
            props
                .get("wood_type")
                .or_else(|| props.get("old_wood_type"))
                .map(String::as_str),
        ),
        "log_side" | "log_top" => log_index(
            props
                .get("old_log_type")
                .or_else(|| props.get("new_log_type"))
                .or_else(|| props.get("wood_type"))
                .map(String::as_str),
            length,
        ),
        "log_side2" | "log_top2" => log_index(
            props
                .get("old_log_type")
                .or_else(|| props.get("new_log_type"))
                .or_else(|| props.get("wood_type"))
                .map(String::as_str),
            length,
        ),
        "leaves" => leaf_index(
            props
                .get("old_leaf_type")
                .or_else(|| props.get("new_leaf_type"))
                .map(String::as_str),
            length.min(4),
        ),
        "leaves2" => leaf_index(
            props
                .get("old_leaf_type")
                .or_else(|| props.get("new_leaf_type"))
                .map(String::as_str),
            2,
        ),
        "wool" | "stained_glass" | "stained_glass_pane_top" => {
            color_index(props.get("color").map(String::as_str))
        }
        "concrete" | "concretepowder" | "stained_clay" => {
            color_index(props.get("color").map(String::as_str))
        }
        "dirt" => match props.get("dirt_type").map(String::as_str) {
            Some("coarse") => 1,
            _ => 0,
        },
        "door_lower" | "door_upper" => match block_key {
            "spruce_door" => 1,
            "birch_door" => 2,
            "jungle_door" => 3,
            "acacia_door" => 4,
            "dark_oak_door" => 5,
            "iron_door" => 6,
            _ => 0,
        },
        "stone" => match props.get("stone_type").map(String::as_str) {
            Some("granite") => 1,
            Some("granite_smooth") => 2,
            Some("diorite") => 3,
            Some("diorite_smooth") => 4,
            Some("andesite") => 5,
            Some("andesite_smooth") => 6,
            _ => 0,
        },
        "stonebrick" => match props.get("stone_brick_type").map(String::as_str) {
            Some("mossy") => 1,
            Some("cracked") => 2,
            Some("chiseled") => 3,
            _ => 0,
        },
        _ => 0,
    };
    index.min(length - 1)
}

fn validate_state_props(_block_key: &str, props: &HashMap<String, String>) -> bool {
    fn is_bool(value: &str) -> bool {
        matches!(value, "0" | "1" | "true" | "false")
    }
    fn int_between(value: &str, min: i32, max: i32) -> bool {
        value
            .parse::<i32>()
            .is_ok_and(|number| (min..=max).contains(&number))
    }
    fn is_token(value: &str) -> bool {
        !value.is_empty()
            && value
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
    }

    props.iter().all(|(key, value)| match key.as_str() {
        "weirdo_direction" => int_between(value, 0, 3),
        "direction" | "facing_direction" | "ground_sign_direction" => int_between(value, 0, 15),
        "rail_direction" => int_between(value, 0, 9),
        "redstone_signal" | "liquid_depth" => int_between(value, 0, 15),
        "repeater_delay" => int_between(value, 0, 3),
        "multi_face_direction_bits" => int_between(value, 0, 63),
        "age" => int_between(value, 0, 31),
        "weeping_vines_age" => int_between(value, 0, 25),
        "candles" | "respawn_anchor_charge" => int_between(value, 0, 4),
        "stability" => int_between(value, 0, 7),
        "open_bit"
        | "upper_block_bit"
        | "door_hinge_bit"
        | "upside_down_bit"
        | "powered_bit"
        | "head_piece_bit"
        | "occupied_bit"
        | "button_pressed_bit"
        | "triggered_bit"
        | "rail_data_bit"
        | "in_wall_bit"
        | "lit"
        | "infiniburn_bit"
        | "conditional_bit"
        | "allow_underwater_bit"
        | "explode_bit"
        | "update_bit"
        | "dead_bit"
        | "end_portal_eye_bit"
        | "no_drop_bit"
        | "disarmed_bit"
        | "attached_bit"
        | "suspended_bit"
        | "item_frame_map_bit"
        | "persistent_bit"
        | "drag_down"
        | "hanging"
        | "stability_check"
        | "toggle_bit"
        | "extinguished"
        | "output_lit_bit"
        | "output_subtract_bit"
        | "top_slot_bit"
        | "wall_post_bit" => is_bool(value),
        "color" => COLORS.contains(&value.as_str()),
        "lever_direction" => matches!(
            value.as_str(),
            "up_north_south"
                | "up_east_west"
                | "down_north_south"
                | "down_east_west"
                | "north"
                | "south"
                | "east"
                | "west"
        ),
        "torch_facing_direction" => {
            matches!(
                value.as_str(),
                "north" | "south" | "east" | "west" | "top" | "unknown"
            ) || int_between(value, 0, 5)
        }
        "pillar_axis" => matches!(value.as_str(), "x" | "y" | "z"),
        "dirt_type" => matches!(value.as_str(), "normal" | "coarse"),
        "sand_type" => matches!(value.as_str(), "normal" | "red"),
        "wall_connection_type_east"
        | "wall_connection_type_north"
        | "wall_connection_type_south"
        | "wall_connection_type_west" => {
            matches!(value.as_str(), "none" | "short" | "tall" | "low")
        }
        "minecraft:cardinal_direction" | "cardinal_direction" => {
            matches!(value.as_str(), "north" | "south" | "east" | "west")
        }
        "wood_type"
        | "old_wood_type"
        | "new_wood_type"
        | "old_log_type"
        | "new_log_type"
        | "old_leaf_type"
        | "new_leaf_type"
        | "stone_type"
        | "stone_brick_type"
        | "sand_stone_type"
        | "stone_slab_type"
        | "stone_slab_type_2"
        | "stone_slab_type_3"
        | "stone_slab_type_4"
        | "wall_block_type"
        | "structure_block_type"
        | "attachment"
        | "coral_color"
        | "cracked_state"
        | "turtle_egg_count"
        | "tall_grass_type"
        | "double_plant_type"
        | "sapling_type"
        | "flower_type" => is_token(value),
        _ => false,
    })
}
