use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::path::Path;

use anyhow::{Result, bail};
use flate2::read::GzDecoder;

use crate::nbt::{self, Nbt};

const MAX_COMPRESSED_BYTES: usize = 64 * 1024 * 1024;
const MAX_EXPANDED_BYTES: usize = 128 * 1024 * 1024;
const MAX_VOLUME: u64 = 20_000_000;
const MAX_PALETTE_ENTRIES: usize = 65_536;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edition {
    Java,
    Bedrock,
}

#[derive(Debug)]
pub struct Schematic {
    pub edition: Edition,
    pub width: usize,
    pub height: usize,
    pub length: usize,
    pub format_version: i32,
    pub data_version: Option<i32>,
    pub palette_version: Option<i32>,
    pub offset: [i32; 3],
    pub world_origin: Option<[i32; 3]>,
    pub name: Option<String>,
    pub palette: Vec<String>,
    pub blocks: Vec<u32>,
    /// Number of block layers declared by the file (1 for Java and most Bedrock files).
    pub block_layer_count: usize,
    /// Additional Bedrock block layers (for example waterlogged water). Empty for Java.
    pub extra_layers: Vec<Vec<u32>>,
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

    pub fn extra_non_air_count(&self) -> u64 {
        let mut count = 0u64;
        for layer in &self.extra_layers {
            for palette_index in layer {
                let state = &self.palette[*palette_index as usize];
                if !Self::is_air(state) {
                    count += 1;
                }
            }
        }
        count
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

pub fn read(path: &Path) -> Result<Schematic> {
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase);
    match extension.as_deref() {
        Some("schem") => read_java(path),
        Some("mcstructure") => crate::schematic_bedrock::read(path),
        _ => bail!(
            "Підтримуються Sponge Java Edition .schem і Bedrock Edition .mcstructure. Legacy .schematic, Java .nbt та інші формати ще не підтримуються."
        ),
    }
}

fn read_java(path: &Path) -> Result<Schematic> {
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
            "Файл не є GZip Sponge Java Edition .schem. Legacy .schematic, Java .nbt та інші формати не підтримуються."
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
        edition: Edition::Java,
        width,
        height,
        length,
        format_version: version,
        data_version: schematic.get("DataVersion").and_then(Nbt::as_i32),
        palette_version: None,
        offset,
        world_origin: None,
        name,
        palette,
        blocks,
        block_layer_count: 1,
        extra_layers: Vec::new(),
        block_counts,
    })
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
