use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::path::Path;

use anyhow::{Context, Result, bail};
use flate2::read::ZlibDecoder;

use crate::nbt::{LeReader, Nbt};
use crate::schematic::Schematic;

const MAX_COMPRESSED_BYTES: usize = 64 * 1024 * 1024;
const MAX_EXPANDED_BYTES: usize = 128 * 1024 * 1024;
const MAX_VOLUME: u64 = 20_000_000;
const MAX_PALETTE_ENTRIES: usize = 65_536;

pub fn read_bedrock(path: &Path) -> Result<Schematic> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    if ext.as_deref() != Some("mcstructure") {
        bail!("Файл не є Bedrock .mcstructure. Виберіть файл із розширенням .mcstructure.");
    }

    let metadata = fs::metadata(path).with_context(|| {
        format!("Не вдалося прочитати файл: {}", path.display())
    })?;
    if metadata.len() == 0 {
        bail!("Файл порожній. Виберіть інший файл Bedrock .mcstructure.");
    }
    if metadata.len() > MAX_COMPRESSED_BYTES as u64 {
        bail!(
            "Стиснений файл перевищує прототипний ліміт 64 МБ. Для перевірки виберіть меншу схему."
        );
    }

    let compressed = fs::read(path).with_context(|| {
        format!("Не вдалося прочитати файл: {}", path.display())
    })?;

    // Check for zlib compression (Bedrock 1.26.60+)
    let expanded = if compressed.len() >= 2 && compressed[0] == 0x78 && (compressed[1] == 0x9C || compressed[1] == 0xDA || compressed[1] == 0x01) {
        // zlib compressed
        let mut decoder = ZlibDecoder::new(&compressed[..]);
        let mut expanded = Vec::new();
        let mut chunk = [0u8; 64 * 1024];
        loop {
            let count = decoder.read(&mut chunk).with_context(|| {
                "Файл не є коректним zlib-файлом Bedrock .mcstructure."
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
        expanded
    } else {
        // uncompressed
        if compressed.len() > MAX_EXPANDED_BYTES {
            bail!(
                "Нестиснений файл перевищує прототипний ліміт 128 МБ. Для перевірки виберіть меншу схему."
            );
        }
        compressed
    };

    let (root_name, root_value) = LeReader::read_root(&expanded)
        .with_context(|| "Не вдалося розпарсити NBT Bedrock .mcstructure.")?;
    let root = root_value
        .as_compound()
        .ok_or_else(|| anyhow::anyhow!("Файл не починається з кореневого NBT-компаунду (Bedrock)."))?;

    // format_version: 1 or 2
    let format_version = root
        .get("format_version")
        .and_then(Nbt::as_i32)
        .unwrap_or(1);

    // size: [x, y, z] - can be either a compound with "list" field or a direct list
    let size_list = root
        .get("size")
        .and_then(|v| {
            v.as_compound()
                .and_then(|c| c.get("list"))
                .and_then(Nbt::as_list)
        })
        .or_else(|| root.get("size").and_then(Nbt::as_list))
        .ok_or_else(|| anyhow::anyhow!("У файлі відсутній розмір схеми (size)."))?;

    let (width, height, length) = if size_list.len() >= 3 {
        let x = size_list[0].as_i32().ok_or_else(|| anyhow::anyhow!("Некоректний розмір X."))? as usize;
        let y = size_list[1].as_i32().ok_or_else(|| anyhow::anyhow!("Некоректний розмір Y."))? as usize;
        let z = size_list[2].as_i32().ok_or_else(|| anyhow::anyhow!("Некоректний розмір Z."))? as usize;
        (x, y, z)
    } else {
        bail!("Поле size має бути списком з трьох цілих чисел.")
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

    // structure block
    let structure = root
        .get("structure")
        .and_then(Nbt::as_compound)
        .ok_or_else(|| anyhow::anyhow!("У файлі відсутній тег structure."))?;

    // palette
    let palette_tag = structure
        .get("palette")
        .and_then(Nbt::as_compound)
        .and_then(|p| p.get("default"))
        .and_then(Nbt::as_compound)
        .and_then(|d| d.get("block_palette"))
        .and_then(Nbt::as_list)
        .ok_or_else(|| anyhow::anyhow!("У схемі не знайдено палітру блоків (palette.default.block_palette)."))?;

    // block_indices - primary layer (and optional secondary layer)
    let block_indices = structure
        .get("block_indices")
        .and_then(Nbt::as_list)
        .ok_or_else(|| anyhow::anyhow!("У схемі не знайдено block_indices."))?;

    let palette = read_bedrock_palette(&palette_tag)?;
    let blocks = decode_bedrock_blocks(&block_indices, volume as usize, &palette, format_version)?;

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

    // structure_world_origin
    let offset = read_bedrock_offset(root)?;

    // DataVersion if present
    let data_version = root.get("DataVersion").and_then(Nbt::as_i32);

    // name from structure block if available
    let name = root
        .get("author")
        .and_then(Nbt::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(ToOwned::to_owned);

    Ok(Schematic {
        width,
        height,
        length,
        format_version,
        data_version,
        offset,
        name,
        palette,
        blocks,
        block_counts,
    })
}

fn read_bedrock_palette(palette_tag: &Vec<Nbt>) -> Result<Vec<String>> {
    if palette_tag.is_empty() || palette_tag.len() > MAX_PALETTE_ENTRIES {
        bail!("Порожня палітра або палітра більша за ліміт {MAX_PALETTE_ENTRIES} записів (Bedrock).");
    }

    let mut result = Vec::with_capacity(palette_tag.len());
    for entry in palette_tag {
        let entry_compound = entry
            .as_compound()
            .ok_or_else(|| anyhow::anyhow!("Елемент палітри має бути компаундом (Bedrock)."))?;
        let name = entry_compound
            .get("name")
            .and_then(Nbt::as_str)
            .ok_or_else(|| anyhow::anyhow!("Відсутнє ім'я блока в палітрі (Bedrock)."))?;
        let states = entry_compound
            .get("states")
            .and_then(Nbt::as_compound);
        let state_str = if let Some(states) = states {
            let mut state_parts = Vec::new();
            for (key, value) in states {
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

fn read_bedrock_offset(root: &HashMap<String, Nbt>) -> Result<[i32; 3]> {
    let Some(value) = root.get("structure_world_origin") else {
        return Ok([0, 0, 0]);
    };
    let Some(list) = value.as_list() else {
        bail!("Поле structure_world_origin має бути списком (Bedrock).");
    };
    if list.len() != 3 {
        bail!("Поле structure_world_origin має містити рівно три цілих числа (Bedrock).");
    }
    let x = list[0].as_i32().ok_or_else(|| anyhow::anyhow!("Некоректне X в structure_world_origin."))?;
    let y = list[1].as_i32().ok_or_else(|| anyhow::anyhow!("Некоректне Y в structure_world_origin."))?;
    let z = list[2].as_i32().ok_or_else(|| anyhow::anyhow!("Некоректне Z в structure_world_origin."))?;
    Ok([x, y, z])
}

fn decode_bedrock_blocks(
    block_indices: &Vec<Nbt>,
    expected_count: usize,
    palette: &[String],
    format_version: i32,
) -> Result<Vec<u32>> {
    if block_indices.is_empty() {
        bail!("block_indices порожній (Bedrock).");
    }

    let primary_layer = &block_indices[0];
    let primary_indices = match primary_layer {
        Nbt::List(list) => list, // format_version 1: list of Int
        Nbt::IntArray(arr) => return decode_int_array(arr, expected_count, palette.len()), // format_version 2
        _ => bail!("Основний шар block_indices має неправильний тип (Bedrock)."),
    };

    let mut result = Vec::with_capacity(expected_count);
    for (idx, value) in primary_indices.iter().enumerate() {
        if idx >= expected_count {
            break;
        }
        let index = value.as_i32().ok_or_else(|| {
            anyhow::anyhow!("Індекс блока не є цілим числом на позиції {idx} (Bedrock).")
        })?;
        if index < -1 || (index as usize) >= palette.len() {
            bail!(
                "Індекс блока {index} поза межами палітри на позиції {idx} (Bedrock)."
            );
        }
        // -1 means void/air, map to air palette index if exists, else skip
        if index == -1 {
            result.push(u32::MAX); // mark as air/void
        } else {
            result.push(index as u32);
        }
    }

    // Pad with air if needed
    while result.len() < expected_count {
        result.push(u32::MAX);
    }

    Ok(result)
}

fn decode_int_array(arr: &[i32], expected_count: usize, palette_len: usize) -> Result<Vec<u32>> {
    if arr.len() != expected_count {
        bail!(
            "Кількість блоків у масиві ({}) не збігається з очікуваною ({}) (Bedrock v2).",
            arr.len(),
            expected_count
        );
    }
    let mut result = Vec::with_capacity(expected_count);
    for (idx, &index) in arr.iter().enumerate() {
        if index < -1 || (index as usize) >= palette_len {
            bail!(
                "Індекс блока {index} поза межами палітри на позиції {idx} (Bedrock v2)."
            );
        }
        if index == -1 {
            result.push(u32::MAX);
        } else {
            result.push(index as u32);
        }
    }
    Ok(result)
}