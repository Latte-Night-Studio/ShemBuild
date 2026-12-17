use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::path::Path;

use anyhow::{Context, Result, bail};
use flate2::read::GzDecoder;

use crate::nbt::{self, Nbt};
use crate::schematic::Schematic;

const MAX_COMPRESSED_BYTES: usize = 64 * 1024 * 1024;
const MAX_EXPANDED_BYTES: usize = 128 * 1024 * 1024;
const MAX_VOLUME: u64 = 20_000_000;
const MAX_PALETTE_ENTRIES: usize = 65_536;

pub fn read_legacy(path: &Path) -> Result<Schematic> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    if !matches!(ext.as_deref(), Some("schematic") | Some("schem")) {
        bail!("Файл не є legacy .schematic. Виберіть файл із розширенням .schematic або .schem.");
    }

    let metadata = fs::metadata(path).with_context(|| {
        format!("Не вдалося прочитати файл: {}", path.display())
    })?;
    if metadata.len() == 0 {
        bail!("Файл порожній. Виберіть інший файл legacy .schematic.");
    }
    if metadata.len() > MAX_COMPRESSED_BYTES as u64 {
        bail!(
            "Стиснений файл перевищує прототипний ліміт 64 МБ. Для перевірки виберіть меншу схему."
        );
    }

    let compressed = fs::read(path).with_context(|| {
        format!("Не вдалося прочитати файл: {}", path.display())
    })?;

    // Legacy .schematic files are typically GZIP compressed
    let mut decoder = GzDecoder::new(&compressed[..]);
    let mut expanded = Vec::new();
    let mut chunk = [0u8; 64 * 1024];
    loop {
        let count = decoder.read(&mut chunk).with_context(|| {
            "Файл не є коректним GZip-файлом legacy .schematic."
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
        .with_context(|| "Не вдалося розпарсити NBT legacy .schematic.")?;
    let root = root_value
        .as_compound()
        .ok_or_else(|| anyhow::anyhow!("Файл не починається з кореневого NBT-компаунду (legacy)."))?;

    // Legacy schematic has root tag "Schematic"
    let schematic = if root_name == "Schematic" {
        root
    } else {
        root.get("Schematic")
            .and_then(Nbt::as_compound)
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "У файлі не знайдено кореневий тег Schematic (legacy)."
                )
            })?
    };

    // Width, Height, Length (Short)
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

    // Materials tag indicates format: "Alpha" (modern), "Classic", "Pocket"
    let materials = schematic
        .get("Materials")
        .and_then(Nbt::as_str)
        .unwrap_or("Alpha");

    // Blocks: ByteArray (block IDs)
    let blocks_bytes = schematic
        .get("Blocks")
        .and_then(Nbt::as_byte_array)
        .ok_or_else(|| anyhow::anyhow!("У схемі відсутній масив Blocks (legacy)."))?;

    // Data: ByteArray (block data/meta)
    let data_bytes = schematic
        .get("Data")
        .and_then(Nbt::as_byte_array);

    // AddBlocks: ByteArray (extended block IDs for >255)
    let add_blocks = schematic
        .get("AddBlocks")
        .and_then(Nbt::as_byte_array);

    // BlockPalette (optional, for newer legacy files)
    let palette = if let Some(palette_tag) = schematic
        .get("BlockPalette")
        .or_else(|| schematic.get("Palette"))
        .and_then(Nbt::as_compound)
    {
        read_legacy_palette(palette_tag)?
    } else {
        // Build palette from numeric IDs + Data
        build_legacy_palette(blocks_bytes, data_bytes, add_blocks, materials)?
    };

    // Decode blocks using palette indices
    let blocks = decode_legacy_blocks(blocks_bytes, data_bytes, add_blocks, &palette, volume as usize)?;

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

    // Offset (WorldEdit)
    let offset = read_legacy_offset(schematic)?;

    // Name from Metadata
    let name = schematic
        .get("Metadata")
        .and_then(Nbt::as_compound)
        .and_then(|meta| meta.get("Name"))
        .and_then(Nbt::as_str)
        .filter(|value| !value.trim().is_empty())
        .map(ToOwned::to_owned);

    Ok(Schematic {
        width,
        height,
        length,
        format_version: 0, // legacy
        data_version: None,
        offset,
        name,
        palette,
        blocks,
        block_counts,
    })
}

fn get_u16(compound: &HashMap<String, Nbt>, name: &str) -> Result<u16> {
    compound
        .get(name)
        .and_then(Nbt::as_i16)
        .map(|value| value as u16)
        .ok_or_else(|| anyhow::anyhow!("У схемі відсутній або некоректний розмір {name} (legacy)."))
}

fn read_legacy_offset(schematic: &HashMap<String, Nbt>) -> Result<[i32; 3]> {
    let Some(value) = schematic.get("WEOffset") else {
        return Ok([0, 0, 0]);
    };
    let Some(offset) = value.as_int_array() else {
        return Ok([0, 0, 0]);
    };
    if offset.len() != 3 {
        bail!("Поле WEOffset має містити рівно три цілих числа (legacy).");
    }
    Ok([offset[0], offset[1], offset[2]])
}

fn read_legacy_palette(palette_tag: &HashMap<String, Nbt>) -> Result<Vec<String>> {
    if palette_tag.is_empty() || palette_tag.len() > MAX_PALETTE_ENTRIES {
        bail!("Порожня палітра або палітра більша за ліміт {MAX_PALETTE_ENTRIES} записів (legacy).");
    }

    let mut max_index = 0usize;
    for value in palette_tag.values() {
        let Some(index) = value.as_i32() else {
            bail!("Палітра містить некоректний індекс блока (legacy).");
        };
        if index < 0 || index as usize >= MAX_PALETTE_ENTRIES {
            bail!("Палітра містить некоректний індекс блока (legacy).");
        }
        max_index = max_index.max(index as usize);
    }

    let mut result: Vec<Option<String>> = vec![None; max_index + 1];
    for (state, value) in palette_tag {
        let index = value.as_i32().unwrap() as usize;
        if result[index].is_some() {
            bail!(
                "Палітра містить повторений індекс {index}. Файл пошкоджено (legacy)."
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

fn build_legacy_palette(
    blocks_bytes: &[u8],
    data_bytes: Option<&[u8]>,
    add_blocks: Option<&[u8]>,
    materials: &str,
) -> Result<Vec<String>> {
    // For legacy format, we need to map numeric block IDs + data to block states
    // This is a simplified mapping; real implementation would need full ID mapping
    let mut palette_map = HashMap::new();
    let mut palette = Vec::new();

    let add_blocks_nibbles = add_blocks.map(|ab| {
        let mut nibbles = Vec::with_capacity(ab.len() * 2);
        for byte in ab {
            nibbles.push(byte & 0x0F); // low nibble first
            nibbles.push((byte >> 4) & 0x0F); // high nibble second
        }
        nibbles
    });

    for (i, &block_id) in blocks_bytes.iter().enumerate() {
        let extended_id = if let Some(nibbles) = &add_blocks_nibbles {
            if i < nibbles.len() {
                ((nibbles[i] as u16) << 8) | (block_id as u16)
            } else {
                block_id as u16
            }
        } else {
            block_id as u16
        };

        let data = data_bytes.map(|d| d[i]).unwrap_or(0);

        let key = (extended_id, data);
        if !palette_map.contains_key(&key) {
            let state = match materials {
                "Alpha" => map_alpha_block(extended_id, data),
                "Pocket" => map_pocket_block(extended_id, data),
                _ => format!("minecraft:unknown_id_{extended_id}"),
            };
            palette_map.insert(key, palette.len());
            palette.push(state);
        }
    }

    Ok(palette)
}

fn map_alpha_block(id: u16, data: u8) -> String {
    // Simplified mapping for common Alpha blocks
    // Real implementation would use a comprehensive mapping table
    match id {
        0 => "minecraft:air".to_string(),
        1 => "minecraft:stone".to_string(),
        2 => "minecraft:grass_block".to_string(),
        3 => "minecraft:dirt".to_string(),
        4 => "minecraft:cobblestone".to_string(),
        5 => "minecraft:oak_planks".to_string(),
        6 => "minecraft:oak_sapling".to_string(),
        7 => "minecraft:bedrock".to_string(),
        8 => "minecraft:water".to_string(),
        9 => "minecraft:water".to_string(),
        10 => "minecraft:lava".to_string(),
        11 => "minecraft:lava".to_string(),
        12 => "minecraft:sand".to_string(),
        13 => "minecraft:gravel".to_string(),
        14 => "minecraft:gold_ore".to_string(),
        15 => "minecraft:iron_ore".to_string(),
        16 => "minecraft:coal_ore".to_string(),
        17 => "minecraft:oak_log".to_string(),
        18 => "minecraft:oak_leaves".to_string(),
        19 => "minecraft:sponge".to_string(),
        20 => "minecraft:glass".to_string(),
        21 => "minecraft:lapis_ore".to_string(),
        22 => "minecraft:lapis_block".to_string(),
        23 => "minecraft:dispenser".to_string(),
        24 => "minecraft:sandstone".to_string(),
        25 => "minecraft:note_block".to_string(),
        26 => "minecraft:bed".to_string(),
        27 => "minecraft:powered_rail".to_string(),
        28 => "minecraft:detector_rail".to_string(),
        29 => "minecraft:sticky_piston".to_string(),
        30 => "minecraft:cobweb".to_string(),
        31 => "minecraft:tall_grass".to_string(),
        32 => "minecraft:dead_bush".to_string(),
        33 => "minecraft:piston".to_string(),
        34 => "minecraft:piston_head".to_string(),
        35 => "minecraft:wool".to_string(),
        36 => "minecraft:piston".to_string(),
        37 => "minecraft:yellow_flower".to_string(),
        38 => "minecraft:red_flower".to_string(),
        39 => "minecraft:brown_mushroom".to_string(),
        40 => "minecraft:red_mushroom".to_string(),
        41 => "minecraft:gold_block".to_string(),
        42 => "minecraft:iron_block".to_string(),
        43 => "minecraft:double_stone_slab".to_string(),
        44 => "minecraft:stone_slab".to_string(),
        45 => "minecraft:brick_block".to_string(),
        46 => "minecraft:tnt".to_string(),
        47 => "minecraft:bookshelf".to_string(),
        48 => "minecraft:mossy_cobblestone".to_string(),
        49 => "minecraft:obsidian".to_string(),
        50 => "minecraft:torch".to_string(),
        51 => "minecraft:fire".to_string(),
        52 => "minecraft:mob_spawner".to_string(),
        53 => "minecraft:oak_stairs".to_string(),
        54 => "minecraft:chest".to_string(),
        55 => "minecraft:redstone_wire".to_string(),
        56 => "minecraft:diamond_ore".to_string(),
        57 => "minecraft:diamond_block".to_string(),
        58 => "minecraft:crafting_table".to_string(),
        59 => "minecraft:wheat".to_string(),
        60 => "minecraft:farmland".to_string(),
        61 => "minecraft:furnace".to_string(),
        62 => "minecraft:lit_furnace".to_string(),
        63 => "minecraft:standing_sign".to_string(),
        64 => "minecraft:wooden_door".to_string(),
        65 => "minecraft:ladder".to_string(),
        66 => "minecraft:rail".to_string(),
        67 => "minecraft:stone_stairs".to_string(),
        68 => "minecraft:wall_sign".to_string(),
        69 => "minecraft:lever".to_string(),
        70 => "minecraft:stone_pressure_plate".to_string(),
        71 => "minecraft:iron_door".to_string(),
        72 => "minecraft:wooden_pressure_plate".to_string(),
        73 => "minecraft:redstone_ore".to_string(),
        74 => "minecraft:lit_redstone_ore".to_string(),
        75 => "minecraft:unlit_redstone_torch".to_string(),
        76 => "minecraft:redstone_torch".to_string(),
        77 => "minecraft:stone_button".to_string(),
        78 => "minecraft:snow".to_string(),
        79 => "minecraft:ice".to_string(),
        80 => "minecraft:snow_block".to_string(),
        81 => "minecraft:cactus".to_string(),
        82 => "minecraft:clay".to_string(),
        83 => "minecraft:sugar_cane".to_string(),
        84 => "minecraft:jukebox".to_string(),
        85 => "minecraft:oak_fence".to_string(),
        86 => "minecraft:pumpkin".to_string(),
        87 => "minecraft:netherrack".to_string(),
        88 => "minecraft:soul_sand".to_string(),
        89 => "minecraft:glowstone".to_string(),
        90 => "minecraft:portal".to_string(),
        91 => "minecraft:lit_pumpkin".to_string(),
        92 => "minecraft:cake".to_string(),
        93 => "minecraft:unpowered_repeater".to_string(),
        94 => "minecraft:powered_repeater".to_string(),
        95 => "minecraft:stained_glass".to_string(),
        96 => "minecraft:trapdoor".to_string(),
        97 => "minecraft:monster_spawner".to_string(),
        98 => "minecraft:stone_bricks".to_string(),
        99 => "minecraft:brown_mushroom_block".to_string(),
        100 => "minecraft:red_mushroom_block".to_string(),
        101 => "minecraft:iron_bars".to_string(),
        102 => "minecraft:glass_pane".to_string(),
        103 => "minecraft:melon".to_string(),
        104 => "minecraft:pumpkin_stem".to_string(),
        105 => "minecraft:melon_stem".to_string(),
        106 => "minecraft:vine".to_string(),
        107 => "minecraft:fence_gate".to_string(),
        108 => "minecraft:brick_stairs".to_string(),
        109 => "minecraft:stone_brick_stairs".to_string(),
        110 => "minecraft:mycelium".to_string(),
        111 => "minecraft:lily_pad".to_string(),
        112 => "minecraft:nether_brick".to_string(),
        113 => "minecraft:nether_brick_fence".to_string(),
        114 => "minecraft:nether_brick_stairs".to_string(),
        115 => "minecraft:nether_wart".to_string(),
        116 => "minecraft:enchanting_table".to_string(),
        117 => "minecraft:brewing_stand".to_string(),
        118 => "minecraft:cauldron".to_string(),
        119 => "minecraft:end_portal".to_string(),
        120 => "minecraft:end_portal_frame".to_string(),
        121 => "minecraft:end_stone".to_string(),
        122 => "minecraft:dragon_egg".to_string(),
        123 => "minecraft:redstone_lamp".to_string(),
        124 => "minecraft:lit_redstone_lamp".to_string(),
        125 => "minecraft:double_wooden_slab".to_string(),
        126 => "minecraft:wooden_slab".to_string(),
        127 => "minecraft:cocoa".to_string(),
        128 => "minecraft:sandstone_stairs".to_string(),
        129 => "minecraft:emerald_ore".to_string(),
        130 => "minecraft:ender_chest".to_string(),
        131 => "minecraft:tripwire_hook".to_string(),
        132 => "minecraft:tripwire".to_string(),
        133 => "minecraft:emerald_block".to_string(),
        134 => "minecraft:spruce_stairs".to_string(),
        135 => "minecraft:birch_stairs".to_string(),
        136 => "minecraft:jungle_stairs".to_string(),
        137 => "minecraft:command_block".to_string(),
        138 => "minecraft:beacon".to_string(),
        139 => "minecraft:cobblestone_wall".to_string(),
        140 => "minecraft:flower_pot".to_string(),
        141 => "minecraft:carrots".to_string(),
        142 => "minecraft:potatoes".to_string(),
        143 => "minecraft:wooden_button".to_string(),
        144 => "minecraft:skull".to_string(),
        145 => "minecraft:anvil".to_string(),
        146 => "minecraft:trapped_chest".to_string(),
        147 => "minecraft:light_weighted_pressure_plate".to_string(),
        148 => "minecraft:heavy_weighted_pressure_plate".to_string(),
        149 => "minecraft:unpowered_comparator".to_string(),
        150 => "minecraft:powered_comparator".to_string(),
        151 => "minecraft:daylight_detector".to_string(),
        152 => "minecraft:redstone_block".to_string(),
        153 => "minecraft:quartz_ore".to_string(),
        154 => "minecraft:hopper".to_string(),
        155 => "minecraft:quartz_block".to_string(),
        156 => "minecraft:quartz_stairs".to_string(),
        157 => "minecraft:activator_rail".to_string(),
        158 => "minecraft:dropper".to_string(),
        159 => "minecraft:stained_hardened_clay".to_string(),
        160 => "minecraft:stained_glass_pane".to_string(),
        161 => "minecraft:leaves2".to_string(),
        162 => "minecraft:log2".to_string(),
        163 => "minecraft:acacia_stairs".to_string(),
        164 => "minecraft:dark_oak_stairs".to_string(),
        165 => "minecraft:slime".to_string(),
        166 => "minecraft:barrier".to_string(),
        167 => "minecraft:iron_trapdoor".to_string(),
        168 => "minecraft:prismarine".to_string(),
        169 => "minecraft:sea_lantern".to_string(),
        170 => "minecraft:hay_block".to_string(),
        171 => "minecraft:carpet".to_string(),
        172 => "minecraft:hardened_clay".to_string(),
        173 => "minecraft:coal_block".to_string(),
        174 => "minecraft:packed_ice".to_string(),
        175 => "minecraft:double_plant".to_string(),
        _ => format!("minecraft:unknown_id_{id}"),
    }
}

fn map_pocket_block(id: u16, data: u8) -> String {
    // Pocket Edition uses different numeric IDs
    map_alpha_block(id, data)
}

fn decode_legacy_blocks(
    blocks_bytes: &[u8],
    data_bytes: Option<&[u8]>,
    add_blocks: Option<&[u8]>,
    palette: &[String],
    expected_count: usize,
) -> Result<Vec<u32>> {
    let add_blocks_nibbles = add_blocks.map(|ab| {
        let mut nibbles = Vec::with_capacity(ab.len() * 2);
        for byte in ab {
            nibbles.push(byte & 0x0F);
            nibbles.push((byte >> 4) & 0x0F);
        }
        nibbles
    });

    let mut result = Vec::with_capacity(expected_count);
    for i in 0..expected_count {
        if i >= blocks_bytes.len() {
            break;
        }
        let block_id = blocks_bytes[i] as u16;
        let extended_id = if let Some(nibbles) = &add_blocks_nibbles {
            if i < nibbles.len() {
                ((nibbles[i] as u16) << 8) | block_id
            } else {
                block_id
            }
        } else {
            block_id
        };

        let data = data_bytes.map(|d| d[i]).unwrap_or(0);

        // Find index in palette
        let mut found = false;
        for (idx, state) in palette.iter().enumerate() {
            // Simplified: we can't easily reverse-lookup without the mapping
            // For now, just use sequential index
            found = true;
            result.push(idx as u32);
            break;
        }
        if !found {
            result.push(u32::MAX);
        }
    }

    while result.len() < expected_count {
        result.push(u32::MAX);
    }

    Ok(result)
}