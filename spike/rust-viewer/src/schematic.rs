use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::path::Path;

use anyhow::{Context, Result, bail};
use flate2::read::GzDecoder;

use crate::nbt::{self, Nbt};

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
}

pub fn read(path: &Path) -> Result<Schematic> {
    if !path
        .extension()
        .and_then(|value| value.to_str())
        .is_some_and(|value| value.eq_ignore_ascii_case("schem"))
    {
        bail!("Only Sponge Java Edition .schem files are supported.");
    }

    let compressed = fs::read(path).with_context(|| format!("Cannot read {}", path.display()))?;
    if compressed.is_empty() {
        bail!("The file is empty.");
    }
    if compressed.len() > MAX_COMPRESSED_BYTES {
        bail!("The compressed file exceeds the 64 MB prototype limit.");
    }
    if compressed.len() < 2 || compressed[0] != 0x1f || compressed[1] != 0x8b {
        bail!("The file is not a GZip-compressed Sponge .schem.");
    }

    let mut decoder = GzDecoder::new(compressed.as_slice());
    let mut expanded = Vec::new();
    decoder
        .by_ref()
        .take((MAX_EXPANDED_BYTES + 1) as u64)
        .read_to_end(&mut expanded)
        .context("The file is not a valid GZip stream.")?;
    if expanded.len() > MAX_EXPANDED_BYTES {
        bail!("The expanded NBT exceeds the 128 MB prototype limit.");
    }

    let (root_name, root) = nbt::read_root(&expanded).context("Cannot parse the NBT payload.")?;
    to_schematic(&root_name, root)
}

fn to_schematic(root_name: &str, root: Nbt) -> Result<Schematic> {
    let root = root.as_compound().context("Root NBT is not a compound.")?;
    let schematic = if root_name == "Schematic" {
        root
    } else {
        root.get("Schematic")
            .and_then(Nbt::as_compound)
            .context("The file has no Sponge Schematic root.")?
    };

    let version = schematic
        .get("Version")
        .and_then(Nbt::as_i32)
        .context("The schematic has no format version.")?;
    if version != 2 && version != 3 {
        bail!("Sponge .schem versions 2 and 3 are supported; version {version} is not.");
    }

    let width = get_unsigned_short(schematic, "Width")?;
    let height = get_unsigned_short(schematic, "Height")?;
    let length = get_unsigned_short(schematic, "Length")?;
    if width == 0 || height == 0 || length == 0 {
        bail!("Schematic dimensions must be greater than zero.");
    }
    let volume = width as u64 * height as u64 * length as u64;
    if volume > MAX_VOLUME {
        bail!("The schematic has {volume} positions; the prototype limit is {MAX_VOLUME}.");
    }

    let block_container = if version == 3 {
        schematic
            .get("Blocks")
            .and_then(Nbt::as_compound)
            .context("A version 3 schematic has no Blocks container.")?
    } else {
        schematic
    };

    let palette_tag = get_first_compound(block_container, &["Palette", "BlockPalette"])
        .context("The schematic has no block palette.")?;
    let palette = read_palette(palette_tag)?;
    let data_names: &[&str] = if version == 2 {
        &["BlockData", "Data"]
    } else {
        &["Data", "BlockData"]
    };
    let encoded = get_first_byte_array(block_container, data_names)
        .context("The schematic has no BlockData array.")?;
    let blocks = decode_varints(encoded, volume as usize, palette.len())?;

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
        .and_then(|metadata| metadata.get("Name"))
        .and_then(Nbt::as_str)
        .map(ToOwned::to_owned);

    let offset = match schematic.get("Offset") {
        None => [0, 0, 0],
        Some(value) => {
            let values = value
                .as_int_array()
                .context("Offset must contain exactly three integers.")?;
            if values.len() != 3 {
                bail!("Offset must contain exactly three integers.");
            }
            [values[0], values[1], values[2]]
        }
    };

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

fn get_unsigned_short(compound: &HashMap<String, Nbt>, name: &str) -> Result<usize> {
    let value = compound
        .get(name)
        .and_then(Nbt::as_i16)
        .with_context(|| format!("Missing or invalid {name} dimension."))?;
    Ok(value as u16 as usize)
}

fn get_first_compound<'a>(
    compound: &'a HashMap<String, Nbt>,
    names: &[&str],
) -> Option<&'a HashMap<String, Nbt>> {
    names
        .iter()
        .find_map(|name| compound.get(*name).and_then(Nbt::as_compound))
}

fn get_first_byte_array<'a>(
    compound: &'a HashMap<String, Nbt>,
    names: &[&str],
) -> Option<&'a [u8]> {
    names
        .iter()
        .find_map(|name| compound.get(*name).and_then(Nbt::as_byte_array))
}

fn read_palette(palette_tag: &HashMap<String, Nbt>) -> Result<Vec<String>> {
    if palette_tag.is_empty() || palette_tag.len() > MAX_PALETTE_ENTRIES {
        bail!("The palette is empty or exceeds {MAX_PALETTE_ENTRIES} entries.");
    }

    let mut max_index: i32 = -1;
    for value in palette_tag.values() {
        let index = value
            .as_i32()
            .context("The palette contains a non-integer index.")?;
        if index < 0 || index as usize >= MAX_PALETTE_ENTRIES {
            bail!("The palette contains an invalid block index.");
        }
        max_index = max_index.max(index);
    }

    let mut result: Vec<Option<String>> = vec![None; (max_index + 1) as usize];
    for (state, value) in palette_tag {
        let index = value.as_i32().unwrap() as usize;
        if result[index].replace(state.clone()).is_some() {
            bail!("The palette contains duplicate index {index}.");
        }
    }
    for (index, state) in result.iter_mut().enumerate() {
        if state.is_none() {
            *state = Some(format!("shembuild:missing_palette_entry_{index}"));
        }
    }
    Ok(result.into_iter().map(Option::unwrap).collect())
}

fn decode_varints(bytes: &[u8], expected_count: usize, palette_count: usize) -> Result<Vec<u32>> {
    let mut result = Vec::with_capacity(expected_count);
    let mut offset = 0usize;
    for _ in 0..expected_count {
        let mut value: u32 = 0;
        let mut shift = 0u32;
        let mut complete = false;
        for _ in 0..5 {
            if offset >= bytes.len() {
                bail!("The block data array is shorter than the declared dimensions.");
            }
            let next = bytes[offset];
            offset += 1;
            value |= ((next & 0x7f) as u32) << shift;
            if next & 0x80 == 0 {
                complete = true;
                break;
            }
            shift += 7;
        }
        if !complete || value as usize >= palette_count {
            bail!("The block data array contains an invalid palette index.");
        }
        result.push(value);
    }
    if offset != bytes.len() {
        bail!("The block data array is longer than the declared dimensions.");
    }
    Ok(result)
}
