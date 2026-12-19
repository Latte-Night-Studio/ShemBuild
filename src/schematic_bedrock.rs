use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::path::Path;

use anyhow::{Context, Result, bail};
use flate2::read::ZlibDecoder;

use crate::nbt::{self, Nbt};
use crate::schematic::{Edition, Schematic};

const MAX_FILE_BYTES: usize = 64 * 1024 * 1024;
const MAX_EXPANDED_BYTES: usize = 128 * 1024 * 1024;
const MAX_VOLUME: u64 = 20_000_000;
const MAX_PALETTE_ENTRIES: usize = 65_536;
const MAX_BLOCK_LAYERS: usize = 8;

pub fn read(path: &Path) -> Result<Schematic> {
    let metadata = match fs::metadata(path) {
        Ok(meta) => meta,
        Err(_) => bail!("Не вдалося прочитати файл. Перевірте доступ до нього та спробуйте ще раз."),
    };
    if metadata.len() == 0 {
        bail!("Файл порожній. Виберіть інший .mcstructure.");
    }
    if metadata.len() > MAX_FILE_BYTES as u64 {
        bail!(
            "Файл .mcstructure перевищує прототипний ліміт 64 МБ. Для перевірки виберіть меншу структуру."
        );
    }
    let raw = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(_) => {
            bail!("Не вдалося прочитати файл. Перевірте доступ до нього та спробуйте ще раз.")
        }
    };
    if raw.is_empty() {
        bail!("Файл порожній. Виберіть інший .mcstructure.");
    }

    let uncompressed;
    let bytes: &[u8] = if looks_like_zlib(&raw) {
        uncompressed = zlib_decompress(&raw, MAX_EXPANDED_BYTES, "Файл .mcstructure")?;
        &uncompressed
    } else if raw[0] == 10 {
        &raw
    } else {
        bail!(
            "Файл не є NBT-структурою Bedrock .mcstructure або zlib-стисненим NBT. Перевірте формат файлу."
        );
    };

    let (_, root_value) = nbt::read_root_le(bytes).with_context(|| {
        "Файл не є коректною NBT-структурою Bedrock .mcstructure. Перевірте файл або виберіть інший."
    })?;
    let root = root_value
        .as_compound()
        .ok_or_else(|| anyhow::anyhow!("Кореневий NBT-тег .mcstructure не є компаундом."))?;

    let format_version = root
        .get("format_version")
        .and_then(Nbt::as_i32)
        .ok_or_else(|| anyhow::anyhow!("У файлі .mcstructure відсутня версія format_version."))?;
    if !(1..=2).contains(&format_version) {
        bail!(
            "Формат .mcstructure версії {format_version} не підтримується цим прототипом (очікуються версії 1–2)."
        );
    }

    let structure = read_structure_compound(root)?;
    let size = read_int3(root.get("size"), "size")?;
    if size[0] <= 0 || size[1] <= 0 || size[2] <= 0 {
        bail!("Розміри структури .mcstructure мають бути більшими за нуль.");
    }
    let width = size[0] as usize;
    let height = size[1] as usize;
    let length = size[2] as usize;
    let volume_u64 = (width as u64)
        .saturating_mul(height as u64)
        .saturating_mul(length as u64);
    if volume_u64 > MAX_VOLUME {
        bail!(
            "Структура містить {volume_u64} позицій; прототипний ліміт — {MAX_VOLUME}. Для перевірки виберіть меншу структуру."
        );
    }
    let volume = volume_u64 as usize;

    let mut palette_version = None;
    let mut palette = read_palette(&structure, &mut palette_version)?;
    let air_index = match palette
        .iter()
        .position(|state| state.split('[').next() == Some("minecraft:air"))
    {
        Some(index) => index,
        None => {
            palette.push("minecraft:air".to_owned());
            palette.len() - 1
        }
    };

    let layers = structure
        .get("block_indices")
        .and_then(Nbt::as_list)
        .ok_or_else(|| anyhow::anyhow!("У структурі .mcstructure відсутній список block_indices."))?;
    if layers.is_empty() {
        bail!("Список block_indices порожній. Файл пошкоджено або не містить блоків.");
    }
    if layers.len() > MAX_BLOCK_LAYERS {
        bail!(
            "Структура містить {} шарів block_indices; прототипний ліміт — {MAX_BLOCK_LAYERS}.",
            layers.len()
        );
    }

    let mut blocks = vec![air_index as u32; volume];
    let mut extra_layers = Vec::new();
    let mut counts_by_index = vec![0u32; palette.len()];
    for (layer_index, layer) in layers.iter().enumerate() {
        let values = read_index_layer(layer, volume, layer_index)?;
        let mut mapped = vec![air_index as u32; volume];
        let mut has_non_air = false;
        for x in 0..width {
            for y in 0..height {
                for z in 0..length {
                    let source_index = (x * height + y) * length + z;
                    let raw_index = values[source_index];
                    let palette_index = if raw_index < 0 {
                        air_index
                    } else if (raw_index as usize) < palette.len() {
                        raw_index as usize
                    } else {
                        bail!(
                            "Шар block_indices[{layer_index}] посилається на неіснуючий запис палітри {raw_index}. Файл пошкоджено."
                        );
                    };
                    let destination_index = y * width * length + z * width + x;
                    mapped[destination_index] = palette_index as u32;
                    counts_by_index[palette_index] += 1;
                    if !Schematic::is_air(&palette[palette_index]) {
                        has_non_air = true;
                    }
                }
            }
        }
        if layer_index == 0 {
            blocks = mapped;
        } else if has_non_air {
            extra_layers.push(mapped);
        }
    }

    let mut block_counts = HashMap::new();
    for (index, count) in counts_by_index.iter().enumerate() {
        if *count > 0 && !Schematic::is_air(&palette[index]) {
            *block_counts.entry(palette[index].clone()).or_insert(0) += *count;
        }
    }

    let world_origin = match root.get("structure_world_origin") {
        Some(value) => Some(read_int3(Some(value), "structure_world_origin")?),
        None => None,
    };

    Ok(Schematic {
        edition: Edition::Bedrock,
        width,
        height,
        length,
        format_version,
        data_version: None,
        palette_version,
        offset: [0, 0, 0],
        world_origin,
        name: None,
        palette,
        blocks,
        block_layer_count: layers.len(),
        extra_layers,
        block_counts,
    })
}

fn looks_like_zlib(bytes: &[u8]) -> bool {
    if bytes.len() < 2 {
        return false;
    }
    if (bytes[0] & 0x0F) != 8 {
        return false;
    }
    let header = ((bytes[0] as u16) << 8) | bytes[1] as u16;
    header % 31 == 0 && bytes[0] != 0x0A
}

fn read_structure_compound(
    root: &HashMap<String, Nbt>,
) -> Result<HashMap<String, Nbt>> {
    let Some(value) = root.get("structure") else {
        bail!("У файлі .mcstructure відсутній тег structure.");
    };
    match value {
        Nbt::Compound(compound) => Ok(compound.clone()),
        Nbt::ByteArray(bytes) => {
            let expanded = zlib_decompress(bytes, MAX_EXPANDED_BYTES, "Стиснений тег structure")?;
            let parsed = match nbt::read_root_le(&expanded) {
                Ok((_, value)) => value,
                Err(_) => nbt::read_payload_le(&expanded, 10).map_err(|_| {
                    anyhow::anyhow!("Стиснений тег structure не є коректним little-endian NBT.")
                })?,
            };
            parsed
                .as_compound()
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("Стиснений тег structure не є компаундом."))
        }
        _ => bail!("Тег structure має непідтримуваний тип NBT."),
    }
}

fn zlib_decompress(bytes: &[u8], limit: usize, what: &str) -> Result<Vec<u8>> {
    let mut decoder = ZlibDecoder::new(bytes);
    let mut output = Vec::new();
    let mut chunk = [0u8; 64 * 1024];
    loop {
        let count = decoder
            .read(&mut chunk)
            .with_context(|| format!("{what} не є коректним zlib-потоком."))?;
        if count == 0 {
            break;
        }
        if output.len() + count > limit {
            bail!(
                "{what} перевищує прототипний ліміт розпакованого розміру {} МБ.",
                limit / (1024 * 1024)
            );
        }
        output.extend_from_slice(&chunk[..count]);
    }
    if output.is_empty() {
        bail!("{what} після розпакування порожній.");
    }
    Ok(output)
}

fn read_int3(value: Option<&Nbt>, field: &str) -> Result<[i32; 3]> {
    let result = match value {
        Some(Nbt::List(items)) => {
            if items.len() != 3 {
                bail!("Поле {field} має містити рівно три цілих числа.");
            }
            let mut result = [0i32; 3];
            for (index, item) in items.iter().enumerate() {
                result[index] = item
                    .as_i32()
                    .ok_or_else(|| anyhow::anyhow!("Поле {field} має містити цілі числа."))?;
            }
            result
        }
        Some(Nbt::IntArray(items)) => {
            if items.len() != 3 {
                bail!("Поле {field} має містити рівно три цілих числа.");
            }
            [items[0], items[1], items[2]]
        }
        _ => bail!("У файлі .mcstructure відсутнє або некоректне поле {field}."),
    };
    Ok(result)
}

fn read_palette(
    structure: &HashMap<String, Nbt>,
    palette_version: &mut Option<i32>,
) -> Result<Vec<String>> {
    let palette_tag = structure
        .get("palette")
        .and_then(Nbt::as_compound)
        .and_then(|palette| palette.get("default"))
        .and_then(Nbt::as_compound)
        .ok_or_else(|| anyhow::anyhow!("У структурі .mcstructure відсутня палітра блоків default."))?;
    let entries = palette_tag
        .get("block_palette")
        .and_then(Nbt::as_list)
        .ok_or_else(|| anyhow::anyhow!("У палітрі .mcstructure відсутній список block_palette."))?;
    if entries.is_empty() || entries.len() > MAX_PALETTE_ENTRIES {
        bail!(
            "Порожня палітра або палітра більша за ліміт {MAX_PALETTE_ENTRIES} записів."
        );
    }

    let mut result = Vec::with_capacity(entries.len());
    for entry in entries {
        let compound = entry
            .as_compound()
            .ok_or_else(|| anyhow::anyhow!("Запис block_palette не є NBT-компаундом."))?;
        let raw_name = compound
            .get("name")
            .and_then(Nbt::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .ok_or_else(|| anyhow::anyhow!("Запис block_palette не містить назви блока."))?;
        let name = if raw_name.contains(':') {
            raw_name.to_owned()
        } else {
            format!("minecraft:{raw_name}")
        };

        if palette_version.is_none() {
            *palette_version = compound.get("version").and_then(Nbt::as_i32);
        }

        let mut properties: Vec<(String, String)> = Vec::new();
        if let Some(states) = compound.get("states").and_then(Nbt::as_compound) {
            for (key, value) in states {
                properties.push((
                    key.clone(),
                    format_state_value(value).with_context(|| {
                        format!("Некоректна властивість {key} блока {name}.")
                    })?,
                ));
            }
        }
        properties.sort_by(|left, right| left.0.cmp(&right.0));
        let state = if properties.is_empty() {
            name
        } else {
            let body = properties
                .iter()
                .map(|(key, value)| format!("{key}={value}"))
                .collect::<Vec<_>>()
                .join(",");
            format!("{name}[{body}]")
        };
        result.push(state);
    }
    Ok(result)
}

fn format_state_value(value: &Nbt) -> Result<String> {
    Ok(match value {
        Nbt::Byte(value) => value.to_string(),
        Nbt::Short(value) => value.to_string(),
        Nbt::Int(value) => value.to_string(),
        Nbt::Long(value) => value.to_string(),
        Nbt::Float(value) => format!("{value}"),
        Nbt::Double(value) => format!("{value}"),
        Nbt::String(value) => value.clone(),
        _ => bail!("очікувалося числове або рядкове значення NBT"),
    })
}

fn read_index_layer(layer: &Nbt, expected_len: usize, layer_index: usize) -> Result<Vec<i32>> {
    let values: Vec<i32> = match layer {
        Nbt::List(items) => {
            if items.len() != expected_len {
                bail!(
                    "Шар block_indices[{layer_index}] має {} значень, а очікувалося {expected_len} за розмірами структури.",
                    items.len()
                );
            }
            let mut values = Vec::with_capacity(items.len());
            for item in items {
                values.push(item.as_i32().ok_or_else(|| {
                    anyhow::anyhow!("Шар block_indices[{layer_index}] містить неціле значення.")
                })?);
            }
            values
        }
        Nbt::IntArray(items) => {
            if items.len() != expected_len {
                bail!(
                    "Шар block_indices[{layer_index}] має {} значень, а очікувалося {expected_len} за розмірами структури.",
                    items.len()
                );
            }
            items.clone()
        }
        Nbt::ByteArray(bytes) => {
            if bytes.len() != expected_len {
                bail!(
                    "Шар block_indices[{layer_index}] має {} значень, а очікувалося {expected_len} за розмірами структури.",
                    bytes.len()
                );
            }
            bytes.iter().map(|value| *value as i8 as i32).collect()
        }
        _ => bail!("Шар block_indices[{layer_index}] має непідтримуваний тип NBT."),
    };
    Ok(values)
}
