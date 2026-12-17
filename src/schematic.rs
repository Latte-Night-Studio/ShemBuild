use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::path::Path;

use anyhow::{Context, Result, bail};
use flate2::read::GzDecoder;

use crate::nbt::{self, Nbt};
use crate::schematic_bedrock;
use crate::schematic_legacy;

const MAX_COMPRESSED_BYTES: usize = 64 * 1024 * 1024;
const MAX_EXPANDED_BYTES: usize = 128 * 1024 * 1024;
const MAX_VOLUME: u64 = 20_000_000;
const MAX_PALETTE_ENTRIES: usize = 65_536;

#[derive(Debug)]
pub struct Schematic {
    pub width: usize,
    pub height: usize,
    pub length: usize,
    pub format_version: i32,
    pub data_version: Option<i32>,
    pub offset: [i32; 3],
    pub name: Option<String>,
    pub palette: Vec<String>,
    pub blocks: Vec<u32>,
    pub block_counts: HashMap<String, u32>,
}

impl Schematic {
    pub fn is_air(state: &str) -> bool {
        matches!(
            state,
            "minecraft:air"
                | "minecraft:cave_air"
                | "minecraft:void_air"
                | "minecraft:structure_void"
        )
    }

    pub fn non_air_count(&self) -> u64 {
        self.block_counts.values().map(|value| *value as u64).sum()
    }

    pub fn material_counts(&self) -> HashMap<String, u32> {
        let mut result = HashMap::new();
        for (state, count) in &self.block_counts {
            let identifier = state.split('[').next().unwrap_or(state);
            *result.entry(identifier.to_owned()).or_insert(0) += count;
        }
        result
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchematicFormat {
    SpongeSchem,
    LegacySchematic,
    BedrockMcstructure,
    JavaNbt,
}

pub fn detect_format(path: &Path) -> SchematicFormat {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());

    match ext.as_deref() {
        Some("mcstructure") => SchematicFormat::BedrockMcstructure,
        Some("schematic") => SchematicFormat::LegacySchematic,
        Some("nbt") => SchematicFormat::JavaNbt,
        Some("schem") => SchematicFormat::SpongeSchem,
        _ => SchematicFormat::SpongeSchem, // default assumption
    }
}

pub fn read(path: &Path) -> Result<Schematic> {
    let format = detect_format(path);

    match format {
        SchematicFormat::BedrockMcstructure => schematic_bedrock::read_bedrock(path),
        SchematicFormat::LegacySchematic => schematic_legacy::read_legacy(path),
        SchematicFormat::JavaNbt => read_java_nbt(path),
        SchematicFormat::SpongeSchem => read_sponge_schem(path),
    }
}

fn read_sponge_schem(path: &Path) -> Result<Schematic> {
    let metadata = match fs::metadata(path) {
        Ok(meta) => meta,
        Err(_) => {
            bail!("Не вдалося прочитати файл. Перевірте доступ до нього та спробуйте ще раз.")
        }
    };
    if metadata.len() == 0 {
        bail!("Файл порожній. Виберіть інший файл Sponge .schem.");
    }
    if metadata.len() > MAX_COMPRESSED_BYTES as u64 {
        bail!(
            "Стиснений файл перевищує прототипний ліміт 64 МБ. Для перевірки виберіть меншу схему."
        );
    }

    let compressed = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(_) => {
            bail!("Не вдалося прочитати файл. Перевірте доступ до нього та спробуйте ще раз.")
        }
    };
    if compressed.len() < 2 || compressed[0] != 0x1F || compressed[1] != 0x8B {
        bail!(
            "Файл не є GZip Sponge Java Edition .schem. Перевірте файл або виберіть інший."
        );
    }

    let mut decoder = GzDecoder::new(&compressed[..]);
    let mut expanded = Vec::new();
    let mut chunk = [0u8; 64 * 1024];
    loop {
        let count = match decoder.read(&mut chunk) {
            Ok(count) => count,
            Err(_) => {
                bail!(
                    "Файл не є коректним GZip-файлом Sponge .schem. Перевірте файл або виберіть інший."
                )
            }
        };
        if count == 0 {
            break;
        }
        if expanded.len() + count > MAX_EXPANDED_BYTES {
            bail!(
                "Розпакований файл перевищує прототипний ліміт 128 МБ. Для перевірки виберіть меншу схему."
            );
        }
        expanded.extend_from_slice(&chunk[..count]);
    }

    let (root_name, root_value) = nbt::read_root(&expanded)?;
    let root = root_value
        .as_compound()
        .ok_or_else(|| anyhow::anyhow!("Файл не починається з кореневого NBT-компаунду."))?;
    let schematic = if root_name == "Schematic" {
        root
    } else {
        root.get("Schematic")
            .and_then(Nbt::as_compound)
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "У файлі не знайдено кореневий тег Sponge Schematic. Формат або видання не підтримується."
                )
            })?
    };

    let version = schematic
        .get("Version")
        .and_then(Nbt::as_i32)
        .ok_or_else(|| anyhow::anyhow!("У файлі відсутня версія формату схеми."))?;
    if version != 2 && version != 3 {
        bail!(
            "Прототип читає структури Sponge .schem версій 2 і 3; версія {version} не підтримується цим прототипом."
        );
    }

    let width = get_u16(schematic, "Width")? as usize;
    let height = get_u16(schematic, "Height")? as usize;
    let length = get_u16(schematic, "Length")? as usize;
    if width == 0 || height == 0 || length == 0 {
        bail!("Розміри схеми мають бути більшими за нуль.");
    }
    let volume = (width as u64)
        .saturating_mul(height as u64)
        .saturating_mul(length as u64);
    if volume > MAX_VOLUME {
        bail!(
            "Схема містить {volume} позицій; прототипний ліміт — {MAX_VOLUME}. Для перевірки виберіть меншу схему."
        );
    }

    let block_container = if version == 3 {
        schematic
            .get("Blocks")
            .and_then(Nbt::as_compound)
            .ok_or_else(|| anyhow::anyhow!("У схемі версії 3 відсутній контейнер Blocks."))?
    } else {
        schematic
    };

    let palette_tag = block_container
        .get("Palette")
        .or_else(|| block_container.get("BlockPalette"))
        .and_then(Nbt::as_compound)
        .ok_or_else(|| anyhow::anyhow!("У схемі не знайдено палітру блоків."))?;
    let palette = read_palette(palette_tag)?;

    let encoded_blocks = if version == 2 {
        block_container
            .get("BlockData")
            .or_else(|| block_container.get("Data"))
    } else {
        block_container
            .get("Data")
            .or_else(|| block_container.get("BlockData"))
    }
    .and_then(Nbt::as_byte_array)
    .ok_or_else(|| anyhow::anyhow!("У схемі не знайдено масив BlockData."))?;

    let blocks = decode_varints(encoded_blocks, volume as usize, palette.len())?;
    let mut counts_by_index = vec![0u32; palette.len()];
    for palette_index in &blocks {
        counts_by_index[*palette_index as usize] += 1;
    }
    let mut block_counts = HashMap::new();
    for (index, count) in counts_by_index.iter().enumerate() {
        if *count > 0 && !Schematic::is_air(&palette[index]) {
            block_counts.insert(palette[index].clone(), *count);
        }
    }

    let name = schematic
        .get("Metadata")
        .and_then(Nbt::as_compound)
        .and_then(|meta| meta.get("Name"))
        .and_then(Nbt::as_str)
        .filter(|value| !value.trim().is_empty())
        .map(ToOwned::to_owned);
    let offset = read_offset(schematic)?;

    Ok(Schematic {
        width,
        height,
        length,
        format_version: version,
        data_version: schematic.get("DataVersion").and_then(Nbt::as_i32),
        offset,
        name,
        palette,
        blocks,
        block_counts,
    })
}

fn read_java_nbt(path: &Path) -> Result<Schematic> {
    let metadata = fs::metadata(path).with_context(|| {
        format!("Не вдалося прочитати файл: {}", path.display())
    })?;
    if metadata.len() == 0 {
        bail!("Файл порожній. Виберіть інший файл Java .nbt.");
    }
    if metadata.len() > MAX_COMPRESSED_BYTES as u64 {
        bail!(
            "Стиснений файл перевищує прототипний ліміт 64 МБ. Для перевірки виберіть меншу схему."
        );
    }

    let compressed = fs::read(path).with_context(|| {
        format!("Не вдалося прочитати файл: {}", path.display())
    })?;

    // Java .nbt is GZIP compressed
    let mut decoder = GzDecoder::new(&compressed[..]);
    let mut expanded = Vec::new();
    let mut chunk = [0u8; 64 * 1024];
    loop {
        let count = decoder.read(&mut chunk).with_context(|| {
            "Файл не є коректним GZip-файлом Java .nbt."
        })?;
        if count == 0 {
            break;
        }
        if expanded.len() + count > MAX_EXPANDED_BYTES {
            bail!(
                "Розпакований файл перевищує прототипний ліміт 128 МБ. Для перевірки виберіть меншу схему."
            );
        }
        expanded.extend_from_slice(&chunk[..count]);
    }

    let (root_name, root_value) = nbt::read_root(&expanded)
        .with_context(|| "Не вдалося розпарсити NBT Java .nbt.")?;
    let root = root_value
        .as_compound()
        .ok_or_else(|| anyhow::anyhow!("Файл не починається з кореневого NBT-компаунду (Java .nbt)."))?;

    // Java structure block format
    let size = root
        .get("size")
        .and_then(Nbt::as_list)
        .ok_or_else(|| anyhow::anyhow!("У файлі відсутній розмір схеми (size)."))?;

    let (width, height, length) = if size.len() >= 3 {
        let x = size[0].as_i32().ok_or_else(|| anyhow::anyhow!("Некоректний розмір X."))? as usize;
        let y = size[1].as_i32().ok_or_else(|| anyhow::anyhow!("Некоректний розмір Y."))? as usize;
        let z = size[2].as_i32().ok_or_else(|| anyhow::anyhow!("Некоректний розмір Z."))? as usize;
        (x, y, z)
    } else {
        bail!("Поле size має бути списком з трьох цілих чисел (Java .nbt).")
    };

    if width == 0 || height == 0 || length == 0 {
        bail!("Розміри схеми мають бути більшими за нуль.");
    }
    let volume = (width as u64)
        .saturating_mul(height as u64)
        .saturating_mul(length as u64);
    if volume > MAX_VOLUME {
        bail!(
            "Схема містить {volume} позицій; прототипний ліміт — {MAX_VOLUME}. Для перевірки виберіть меншу схему."
        );
    }

    // palette
    let palette_tag = root
        .get("palette")
        .and_then(Nbt::as_list)
        .ok_or_else(|| anyhow::anyhow!("У схемі не знайдено палітру блоків (palette)."))?;

    let palette = read_java_nbt_palette(&palette_tag)?;

    // blocks
    let blocks_tag = root
        .get("blocks")
        .and_then(Nbt::as_list)
        .ok_or_else(|| anyhow::anyhow!("У схемі не знайдено блоки (blocks)."))?;

    let blocks = decode_java_nbt_blocks(&blocks_tag, volume as usize, &palette)?;

    let mut counts_by_index = vec![0u32; palette.len()];
    for palette_index in &blocks {
        if *palette_index < palette.len() as u32 {
            counts_by_index[*palette_index as usize] += 1;
        }
    }
    let mut block_counts = HashMap::new();
    for (index, count) in counts_by_index.iter().enumerate() {
        if *count > 0 && !Schematic::is_air(&palette[index]) {
            block_counts.insert(palette[index].clone(), *count);
        }
    }

    // Offset (not typically present in Java structure files)
    let offset = [0, 0, 0];

    // DataVersion
    let data_version = root.get("DataVersion").and_then(Nbt::as_i32);

    // Name
    let name = root
        .get("author")
        .and_then(Nbt::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(ToOwned::to_owned);

    Ok(Schematic {
        width,
        height,
        length,
        format_version: 0,
        data_version,
        offset,
        name,
        palette,
        blocks,
        block_counts,
    })
}

fn read_java_nbt_palette(palette_tag: &Vec<Nbt>) -> Result<Vec<String>> {
    if palette_tag.is_empty() || palette_tag.len() > MAX_PALETTE_ENTRIES {
        bail!("Порожня палітра або палітра більша за ліміт {MAX_PALETTE_ENTRIES} записів (Java .nbt).");
    }

    let mut result = Vec::with_capacity(palette_tag.len());
    for entry in palette_tag {
        let entry_compound = entry
            .as_compound()
            .ok_or_else(|| anyhow::anyhow!("Елемент палітри має бути компаундом (Java .nbt)."))?;
        let name = entry_compound
            .get("Name")
            .and_then(Nbt::as_str)
            .ok_or_else(|| anyhow::anyhow!("Відсутнє ім'я блока в палітрі (Java .nbt)."))?;
        let properties = entry_compound
            .get("Properties")
            .and_then(Nbt::as_compound);
        let state_str = if let Some(props) = properties {
            let mut state_parts = Vec::new();
            for (key, value) in props {
                let val_str = match value {
                    Nbt::String(s) => format!("\"{s}\""),
                    Nbt::Int(i) => i.to_string(),
                    Nbt::Short(s) => s.to_string(),
                    Nbt::Byte(b) => b.to_string(),
                    _ => continue,
                };
                state_parts.push(format!("{key}:{val_str}"));
            }
            if state_parts.is_empty() {
                name.to_string()
            } else {
                format!("{name}[{}]", state_parts.join(","))
            }
        } else {
            name.to_string()
        };
        result.push(state_str);
    }
    Ok(result)
}

fn decode_java_nbt_blocks(
    blocks_tag: &Vec<Nbt>,
    expected_count: usize,
    palette: &[String],
) -> Result<Vec<u32>> {
    let mut result = Vec::with_capacity(expected_count);
    for (idx, block) in blocks_tag.iter().enumerate() {
        if idx >= expected_count {
            break;
        }
        let block_compound = block
            .as_compound()
            .ok_or_else(|| anyhow::anyhow!("Блок має бути компаундом на позиції {idx} (Java .nbt)."))?;
        let state_idx = block_compound
            .get("state")
            .and_then(Nbt::as_i32)
            .ok_or_else(|| anyhow::anyhow!("Відсутнє поле state у блоку на позиції {idx} (Java .nbt)."))?;
        if state_idx < 0 || (state_idx as usize) >= palette.len() {
            bail!(
                "Індекс стану {state_idx} поза межами палітри на позиції {idx} (Java .nbt)."
            );
        }
        result.push(state_idx as u32);
    }

    while result.len() < expected_count {
        result.push(u32::MAX);
    }

    Ok(result)
}

fn get_u16(compound: &HashMap<String, Nbt>, name: &str) -> Result<u16> {
    compound
        .get(name)
        .and_then(Nbt::as_i16)
        .map(|value| value as u16)
        .ok_or_else(|| anyhow::anyhow!("У схемі відсутній або некоректний розмір {name}."))
}

fn read_offset(schematic: &HashMap<String, Nbt>) -> Result<[i32; 3]> {
    let Some(value) = schematic.get("Offset") else {
        return Ok([0, 0, 0]);
    };
    let Some(offset) = value.as_int_array() else {
        bail!("Поле Offset має містити рівно три цілих числа.");
    };
    if offset.len() != 3 {
        bail!("Поле Offset має містити рівно три цілих числа.");
    }
    Ok([offset[0], offset[1], offset[2]])
}

fn read_palette(palette_tag: &HashMap<String, Nbt>) -> Result<Vec<String>> {
    if palette_tag.is_empty() || palette_tag.len() > MAX_PALETTE_ENTRIES {
        bail!("Порожня палітра або палітра більша за ліміт {MAX_PALETTE_ENTRIES} записів.");
    }

    let mut max_index = 0usize;
    for value in palette_tag.values() {
        let Some(index) = value.as_i32() else {
            bail!("Палітра містить некоректний індекс блока.");
        };
        if index < 0 || index as usize >= MAX_PALETTE_ENTRIES {
            bail!("Палітра містить некоректний індекс блока.");
        }
        max_index = max_index.max(index as usize);
    }

    let mut result: Vec<Option<String>> = vec![None; max_index + 1];
    for (state, value) in palette_tag {
        let index = value.as_i32().unwrap() as usize;
        if result[index].is_some() {
            bail!(
                "Палітра містить повторений індекс {index}. Файл пошкоджено; виберіть інший .schem."
            );
        }
        result[index] = Some(state.clone());
    }

    Ok(result
        .into_iter()
        .enumerate()
        .map(|(index, state)| {
            state.unwrap_or_else(|| format!("shembuild:missing_palette_entry_{index}"))
        })
        .collect())
}

fn decode_varints(bytes: &[u8], expected_count: usize, palette_count: usize) -> Result<Vec<u32>> {
    let mut result = Vec::with_capacity(expected_count);
    let mut offset = 0usize;
    for _ in 0..expected_count {
        let mut value = 0u32;
        let mut shift = 0u32;
        let mut complete = false;
        for _ in 0..5 {
            if offset >= bytes.len() {
                bail!("Масив даних блоків коротший за заявлені розміри схеми.");
            }
            let next = bytes[offset];
            offset += 1;
            value |= ((next & 0x7F) as u32) << shift;
            if (next & 0x80) == 0 {
                complete = true;
                break;
            }
            shift += 7;
        }
        if !complete || (value as usize) >= palette_count {
            bail!("Масив даних блоків містить некоректний індекс палітри.");
        }
        result.push(value);
    }
    if offset != bytes.len() {
        bail!("Масив даних блоків довший за заявлені розміри схеми.");
    }
    Ok(result)
}
