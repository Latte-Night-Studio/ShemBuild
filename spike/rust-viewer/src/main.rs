mod nbt;
mod render;
mod resources;
mod scene;
mod schematic;

use std::path::PathBuf;
use std::time::Instant;

use anyhow::{Context, Result, bail};

use crate::render::ViewerApp;
use crate::resources::ResourcePack;
use crate::scene::SceneBuilder;

struct Options {
    schematic: PathBuf,
    jar: Option<PathBuf>,
    headless: bool,
}

fn main() -> Result<()> {
    let options = parse_options()?;
    let label = options
        .schematic
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("schematic.schem")
        .to_owned();

    let read_started = Instant::now();
    let schematic = schematic::read(&options.schematic)
        .with_context(|| format!("Cannot read {}", options.schematic.display()))?;
    let read_ms = read_started.elapsed().as_secs_f64() * 1000.0;

    let jar = match options.jar {
        Some(path) => path,
        None => resources::default_jar_path().context(
            "No Minecraft 1.20.4 client JAR was found in %LOCALAPPDATA%\\ShemBuild\\assets. \
             Pass --jar <path>.",
        )?,
    };
    let pack = ResourcePack::open(&jar)?;

    let build_started = Instant::now();
    let built = SceneBuilder::build(&schematic, pack)?;
    let build_ms = build_started.elapsed().as_secs_f64() * 1000.0;

    let working_set_mb = memory_stats::memory_stats()
        .map(|stats| stats.physical_mem as f64 / (1024.0 * 1024.0))
        .unwrap_or(0.0);

    println!("file={}", options.schematic.display());
    println!("resource_pack={}", built.resource_pack_name);
    println!(
        "size={}x{}x{}",
        schematic.width, schematic.height, schematic.length
    );
    println!(
        "format=v{} data_version={}",
        schematic.format_version,
        schematic
            .data_version
            .map(|value| value.to_string())
            .unwrap_or_else(|| "none".to_owned())
    );
    println!("palette={}", schematic.palette.len());
    println!("non_air_blocks={}", schematic.non_air_count());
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
    println!("working_set_mb={working_set_mb:.1}");
    if built.faces > scene::FACE_WARNING_THRESHOLD {
        println!(
            "warning=scene has {} faces; rendering may be slow",
            built.faces
        );
    }
    for (state, count) in top_states(&built.missing_blocks, 5) {
        println!("missing[{state}]={count}");
    }
    for (state, count) in top_states(&built.not_rendered_blocks, 5) {
        println!("not_rendered[{state}]={count}");
    }

    if options.headless {
        return Ok(());
    }

    ViewerApp::new(
        built,
        [schematic.width, schematic.height, schematic.length],
        label,
        Instant::now(),
    )
    .run()
}

fn top_states(states: &std::collections::HashMap<String, u32>, limit: usize) -> Vec<(&str, u32)> {
    let mut values: Vec<(&str, u32)> = states
        .iter()
        .map(|(state, count)| (state.as_str(), *count))
        .collect();
    values.sort_by(|left, right| right.1.cmp(&left.1).then_with(|| left.0.cmp(right.0)));
    values.truncate(limit);
    values
}

fn parse_options() -> Result<Options> {
    let mut args = std::env::args().skip(1);
    let mut schematic = None;
    let mut jar = None;
    let mut headless = false;
    while let Some(argument) = args.next() {
        match argument.as_str() {
            "--headless" => headless = true,
            "--jar" => {
                let value = args.next().context("--jar needs a path")?;
                jar = Some(PathBuf::from(value));
            }
            "--help" | "-h" => {
                println!(
                    "Usage: shembuild-rust-viewer <file.schem> [--jar <client.jar>] [--headless]\n\
                     \n\
                     Controls: left drag orbit, right drag pan, wheel zoom, F fit, R reset, Esc close."
                );
                std::process::exit(0);
            }
            value if value.starts_with('-') => bail!("Unknown option {value}"),
            value => {
                if schematic.is_some() {
                    bail!("Only one schematic path is supported.");
                }
                schematic = Some(PathBuf::from(value));
            }
        }
    }
    let Some(schematic) = schematic else {
        bail!("Usage: shembuild-rust-viewer <file.schem> [--jar <client.jar>] [--headless]");
    };
    Ok(Options {
        schematic,
        jar,
        headless,
    })
}
