# ShemBuild Rust viewer spike

Experimental, read-only Java `.schem` viewer built with Rust, `winit`, and `wgpu`.
It is not part of the shipping application and does not declare Minecraft-version
compatibility. The purpose is to compare a native Rust renderer with the WinUI 3
implementation on the same repository samples.

## Build

```powershell
cargo build --release
```

## Run

```powershell
cargo run --release -- "..\..\schematic\THSCHUTT_PantheonTemple(1-1)_SCHEM1v1.20.4.schem"
```

The viewer looks for the official Minecraft 1.20.4 client JAR in
`%LOCALAPPDATA%\ShemBuild\assets`. Pass `--jar <path>` to use another archive
that contains the full `assets/minecraft` tree.

Controls:

- left mouse drag: orbit
- right or middle mouse drag: pan
- mouse wheel: zoom
- `F`: fit the whole structure
- `R`: reset camera
- `Esc`: close

Headless measurement without creating a window:

```powershell
cargo run --release -- --headless "..\..\schematic\THSCHUTT_PantheonTemple(1-1)_SCHEM1v1.20.4.schem"
```

The headless output reports read/build time, exposed faces, geometry and texture
counts, missing/not-rendered states, and process working set.

When the window starts, the viewer prints `first_frame_ms` once: the time from
window creation through GPU setup and the first present. See
[`RESULTS.md`](RESULTS.md) for the measured comparison against the C# viewer and
the current recommendation.
