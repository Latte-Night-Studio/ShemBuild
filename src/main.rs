#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod alloc;
mod app;
mod bedrock_scene;
mod nbt;
mod render;
mod resources;
mod scene;
mod schematic;
mod schematic_bedrock;
mod ui_text;
mod updates;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result, bail};

#[global_allocator]
static GLOBAL_ALLOCATOR: alloc::CountingAllocator = alloc::CountingAllocator;

fn main() -> Result<()> {
    let mut initial_file = None;
    let mut initial_jar = None;
    let mut headless = false;

    let mut args = std::env::args_os().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--jar" {
            let path = args
                .next()
                .context("Missing value for --jar <path-to-client.jar>.")?;
            initial_jar = Some(PathBuf::from(path));
        } else if arg == "--headless" {
            headless = true;
        } else if initial_file.is_none() {
            initial_file = Some(PathBuf::from(arg));
        }
    }

    if headless {
        let Some(file) = initial_file else {
            bail!("--headless requires a path to a .schem or .mcstructure file.");
        };
        return run_headless(&file, initial_jar);
    }

    app::ShemBuildApp::new(initial_file, initial_jar).run()
}

fn run_headless(schematic_path: &Path, jar_override: Option<PathBuf>) -> Result<()> {
    let allocated_before = alloc::allocated_bytes();
    let read_started = Instant::now();
    let schematic = schematic::read(schematic_path)
        .with_context(|| format!("Cannot read {}", schematic_path.display()))?;
    let read_ms = read_started.elapsed().as_secs_f64() * 1000.0;

    let build_started = Instant::now();
    let built = match schematic.edition {
        schematic::Edition::Java => {
            let jar = match jar_override {
                Some(path) => path,
                None => resources::default_jar_path().context(
                    "No Minecraft 1.20.4 client JAR was found in %LOCALAPPDATA%\\ShemBuild\\assets. \
                     Pass --jar <path>.",
                )?,
            };
            let pack = resources::ResourcePack::open(&jar)?;
            scene::SceneBuilder::build(&schematic, pack)?
        }
        schematic::Edition::Bedrock => {
            let Some(path) = jar_override else {
                bail!(
                    "Bedrock .mcstructure requires a Bedrock resource pack. Pass --jar <bedrock-resource-pack.zip>."
                );
            };
            let pack = bedrock_scene::BedrockResourcePack::open(&path)?;
            bedrock_scene::build(&schematic, pack)?
        }
    };
    let build_ms = build_started.elapsed().as_secs_f64() * 1000.0;
    let allocated_mb = (alloc::allocated_bytes() - allocated_before) as f64 / (1024.0 * 1024.0);

    let working_set_mb = memory_stats::memory_stats()
        .map(|stats| stats.physical_mem as f64 / (1024.0 * 1024.0))
        .unwrap_or(0.0);

    println!("file={}", schematic_path.display());
    println!("resource_pack={}", built.resource_pack_name);
    println!(
        "size={}x{}x{}",
        schematic.width, schematic.height, schematic.length
    );
    println!(
        "edition={}",
        match schematic.edition {
            schematic::Edition::Java => "java",
            schematic::Edition::Bedrock => "bedrock",
        }
    );
    println!(
        "format=v{} data_version={} palette_version={}",
        schematic.format_version,
        schematic
            .data_version
            .map(|value| value.to_string())
            .unwrap_or_else(|| "none".to_owned()),
        schematic
            .palette_version
            .map(|value| value.to_string())
            .unwrap_or_else(|| "none".to_owned())
    );
    println!(
        "world_origin={}",
        schematic
            .world_origin
            .map(|value| format!("({},{},{})", value[0], value[1], value[2]))
            .unwrap_or_else(|| "none".to_owned())
    );
    println!("palette={}", schematic.palette.len());
    println!("non_air_blocks={}", schematic.non_air_count());
    println!("block_layers={}", schematic.block_layer_count);
    println!("overlay_non_air_blocks={}", schematic.extra_non_air_count());
    println!(
        "offset=({},{},{})",
        schematic.offset[0], schematic.offset[1], schematic.offset[2]
    );
    println!("name={}", schematic.name.as_deref().unwrap_or("none"));
    println!("read_ms={read_ms:.1}");
    println!("scene_build_ms={build_ms:.1}");
    println!("exposed_faces={}", built.faces);
    println!("vertices={}", built.vertices.len());
    println!("indices={}", built.indices.len());
    println!("draw_batches={}", built.draws.len());
    println!("texture_layers={}", built.texture_array.layers);
    println!("texture_source_bytes={}", built.texture_source_bytes);
    println!("texture_rgba_bytes={}", built.texture_rgba_bytes);
    println!("missing_states={}", built.missing_blocks.len());
    println!(
        "missing_blocks={}",
        built
            .missing_blocks
            .values()
            .map(|value| *value as u64)
            .sum::<u64>()
    );
    println!("not_rendered_states={}", built.not_rendered_blocks.len());
    println!(
        "not_rendered_blocks={}",
        built
            .not_rendered_blocks
            .values()
            .map(|value| *value as u64)
            .sum::<u64>()
    );
    println!("unknown_property_states={}", built.unknown_properties.len());
    println!(
        "unknown_property_blocks={}",
        built
            .unknown_properties
            .values()
            .map(|value| *value as u64)
            .sum::<u64>()
    );
    println!("allocated_mb={allocated_mb:.1}");
    println!("working_set_mb={working_set_mb:.1}");
    for (state, count) in top_states(&built.missing_blocks, 5) {
        println!("missing[{state}]={count}");
    }
    for (state, count) in top_states(&built.not_rendered_blocks, 5) {
        println!("not_rendered[{state}]={count}");
    }
    for (state, count) in top_states(&built.unknown_properties, 5) {
        println!("unknown_properties[{state}]={count}");
    }

    Ok(())
}

fn top_states(states: &HashMap<String, u32>, limit: usize) -> Vec<(&str, u32)> {
    let mut list: Vec<(&str, u32)> = states
        .iter()
        .map(|(state, count)| (state.as_str(), *count))
        .collect();
    list.sort_by(|left, right| {
        right
            .1
            .cmp(&left.1)
            .then_with(|| left.0.cmp(right.0))
    });
    list.truncate(limit);
    list
}
