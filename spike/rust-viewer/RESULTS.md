# Rust viewer spike results

Status: **experimental, read-only prototype**. It is not part of the shipping
application and does not declare Minecraft-version compatibility. The shipping
stack remains C# / .NET 10 / WinUI 3 / HelixToolkit until a separate decision is
made.

## What was built

`spike/rust-viewer` is a standalone viewer built with Rust 1.100.1, `winit`
0.30.13, and `wgpu` 31.0.1. It contains:

- a bounded GZip/NBT reader and a Sponge `.schem` v2/v3 reader;
- a resource-pack reader for the official Minecraft 1.20.4 client JAR;
- PNG decoding into an RGBA texture array;
- a port of the C# blockstate/model pipeline: variant specificity, multipart
  `when`/`OR`/`AND`, weighted models, parent models, texture aliases,
  element/state rotation, UV rotation, `cullface`, fixed water/foliage tint,
  opaque/cutout/translucent classification, and known block-entity models
  reported as `NotRendered`;
- indexed meshes (4 vertices + 6 indices per face), a camera fitted with the
  same formulas as `MainWindow.xaml.cs`, orbit/pan/zoom controls, `F`/`R` fit,
  and a live title-bar FPS counter;
- `--headless` for measurements without a window.

## Verification

Faces, missing states, and not-rendered states match the C# scene builder on
all three checkpoint samples. The Rust and C# face counts are identical.

| Sample | Size | Faces (Rust = C#) | Missing | Not rendered |
| --- | --- | ---: | ---: | ---: |
| PantheonTemple | 63x47x136 | 205 177 | 0 | 24 |
| PantheonINSCRIPTION | 2688x4x256 | 2 269 856 | 0 | 0 |
| Acropolis | 471x86x398 | 1 501 852 | 0 | 226 |

Visual checks on the same three samples confirmed textures, alpha cutout,
full-structure framing, orbit drag, and `F` re-fit. All three rendered at the
display's 144 Hz vsync limit.

## Measurements

Rust release build, 1280x800 window, process working set sampled after the
scene was built. `read` covers file/GZip/NBT/palette decoding. `build` covers
blockstate/model resolution, mesh generation, PNG decoding, and CPU texture
array assembly, but not GPU upload. `first frame` covers window/GPU/pipeline
creation and the first present, excluding `read` and `build`.

| Sample | Rust read | Rust build | Rust first frame | Rust total | Rust working set | C# read+build+UI geometry | C# memory |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| PantheonTemple | 4.5 ms | 144 ms | 926 ms | ~1.07 s | 49.7 MB | 30+662+237 ms = 929 ms | 135.8 MB |
| PantheonINSCRIPTION | 10.5 ms | 1 620 ms | 1 265 ms | ~2.90 s | 418.8 MB | 113+2 944+865 ms = 3.92 s | 1 132.5 MB |
| Acropolis | 72.4 ms | 1 741 ms | 1 144 ms | ~2.96 s | 338.4 MB | 293+3 451+868 ms = 4.61 s | 1 060.1 MB |

C# values are the alpha.8 verification runs on the same machine and samples.
They exclude WinUI application startup, so the C# totals are, if anything,
understated. The C# harness separately reports faster mesh-only builds
(555 ms for Acropolis) because it does not decode texture pixels; that extra
time appears in the C# UI-geometry stage. Rust is not uniformly faster at every
stage, but it is faster end-to-end on the two large scenes and uses roughly a
third of the memory.

## Trade-offs

Rust advantages observed in this spike:

- 2.7-3.1x lower working set on the tested scenes;
- same scene semantics and face counts with a much smaller rendering stack;
- 144 Hz vsync on scenes up to 2.27 M faces, including the 363 MB vertex
  buffer for PantheonINSCRIPTION;
- predictable CPU-only headless mode for regression measurements.

Rust costs and gaps:

- roughly 1 s of fixed window/GPU/pipeline startup on this machine, so the
  small PantheonTemple scene is not faster end-to-end than C#;
- ~3 000 lines of custom NBT/resource/model/mesh/render code to own and test;
- no product UI: no file picker, error dialogs, localization, accessibility,
  settings, installer, signing, or updater;
- translucency is rendered in a separate pass but is not depth-sorted
  back-to-front; occasional artifacts are possible;
- animated textures use their first frame; biome tint is a fixed approximation,
  matching the existing C# spike behavior;
- no test suite; verification is sample-based and covers Minecraft 1.20.4
  assets only.

## Recommendation

Do **not** replace the C#/WinUI 3 stack for the current MVP or the next planned
stages. The existing application already has the product plumbing, UI,
localization, accessibility, installer, and release history that this spike
does not attempt. The Rust performance advantage is real but concentrated in
large scenes and memory use, while the fixed startup cost and missing product
surface would add significant work.

Revisit the decision if one of these becomes true:

1. multi-million-face schematics become a core, everyday use case;
2. C# process memory above roughly 2 GB or load times above roughly 5 s are
   observed on target hardware;
3. WinUI 3 becomes a blocking constraint (stability, deployment, or a
   cross-platform requirement).

If the scene builder remains the bottleneck, first try optimizing the C# path
(chunked or streamed scene preparation, lighter texture/GPU handoff) before
committing to a rewrite. A later hybrid option -- Rust scene/mesh library behind
a small C ABI with the existing C# UI -- is possible but adds interop,
toolchain, and crash-boundary complexity.

Any stack change requires a separate decision and updates to `DESIGN.md`,
`ROADMAP.md`, and `CHANGELOG.md`; this spike does not change them.
