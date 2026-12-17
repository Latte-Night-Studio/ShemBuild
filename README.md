# ShemBuild

ShemBuild is a Windows application for inspecting Minecraft schematics. **Stages 0 and 1 are complete. Stage 1, the Java `.schem` viewer MVP, now ships as a Rust application after user-confirmed parity with the C# alpha.8 reference.** The parser and renderer remain experimental; see the [compatibility matrix](COMPATIBILITY.md) before relying on a format or Minecraft version.

## Build and run

The current build is a native Rust application (edition 2024) built with `winit`, `wgpu`, and `egui`. Install the Rust toolchain with the MSVC build tools, then:

```powershell
cargo build --release
```

Run `target\release\shembuild-app.exe`, optionally with a schematic path, a cached or manual client JAR, and `--headless`:

```powershell
.\target\release\shembuild-app.exe .\schematic\THSCHUTT_PantheonTemple(1-1)_SCHEM1v1.20.4.schem --jar "C:\path\to\client.jar"
.\target\release\shembuild-app.exe .\schematic\THSCHUTT_PantheonTemple(1-1)_SCHEM1v1.20.4.schem --jar "C:\path\to\client.jar" --headless
```

`--headless` prints read and build timings, face counts, missing and not-rendered states, and allocation figures without opening a window. The C# alpha.8 sources under `src\ShemBuild.App` remain in the repository as a historical reference; parity was confirmed on 17 December 2026, and they are not part of the current release.

## Install and updates

Download `ShemBuild-Setup-<version>-win-x64.exe` from [GitHub Releases](https://github.com/Latte-Night-Studio/ShemBuild/releases) and run it. The installer is per-user, does not request administrator rights, installs under `%LOCALAPPDATA%\Programs\ShemBuild`, and creates Start Menu and optional desktop shortcuts. The installer is unsigned, so Windows SmartScreen may warn; compare the downloaded file with the SHA-256 digest published with the release.

The app checks GitHub Releases for a newer version at startup and also has an **Updates** button. When an update is available, it shows the release notes, downloads the matching `ShemBuild-Setup-<version>-win-x64.exe` asset, verifies its SHA-256 against the GitHub release digest, and runs the per-user installer silently. The installer closes the running app, replaces the installed files, and restarts the app. Prereleases are included because all current alpha builds are prereleases.

For a portable copy, download `ShemBuild-v<version>-win-x64.zip`, extract it, and run `ShemBuild.App.exe`; it is a single self-contained executable with no .NET or Windows App SDK runtime dependency. The portable copy does not install itself, but its update action installs the per-user app.

To build the installer and portable ZIP locally, install Inno Setup 7 and run:

```powershell
.\scripts\build-release.ps1 -Version 0.1.0-alpha.9
```

The script builds the release binary with `cargo build --release`, copies it as `ShemBuild.App.exe`, compiles `installer/ShemBuild.iss`, and writes both artifacts plus `SHA256SUMS.txt` to `artifacts/installer/`. The `-Version` value must match the version in `Cargo.toml`, because the app reports that version to the updater. Attach both files to the GitHub release; the updater only offers releases that contain the setup asset.

Before rendering, the app asks the user to confirm or choose a stable Minecraft release. `DataVersion` 3700 suggests 1.20.4 because that is the version associated with the current sample files; other values do not have a verified mapping, so the latest stable release is only a suggestion. If no archive is selected, the app downloads the official client JAR for the confirmed release, verifies its SHA-1 and size against Mojang metadata, and caches it under `%LOCALAPPDATA%\ShemBuild\assets`. Offline use can reuse a cached JAR for the chosen release. A manual **Choose resource archive…** override remains available for a client `.jar` or full resource-pack `.zip`; the app cannot confirm that a manually selected archive matches the chosen release.

## Prototype scope and limits

- The picker reads GZip-compressed Sponge Java Edition `.schem` input and reports legacy `.schematic`, `.nbt`, Bedrock `.mcstructure`, malformed data, and size-limit cases as unsupported or invalid. The experimental reader handles structures labelled v2 or v3; this is not a compatibility claim.
- The app shows dimensions, local origin, Sponge paste offset, block-state counts, format version, and the raw `DataVersion`. A version confirmation dialog is shown before using version-dependent resources.
- The side panel lists non-air block states and counts. Use Ctrl+O to open a file and F to fit the full structure in view.
- The renderer reads blockstate variants/multipart rules, model parents/elements, face UVs, rotations, and PNG textures from the selected archive. Missing models or textures appear magenta and are counted in the status line. Blocks whose vanilla models contain only a particle texture (signs, beds, banners, shulker boxes, skulls, water, and similar special entity/fluid models) are reported separately as not displayed; their counts remain in the material list.
- Rendering is still experimental: weighted model alternatives are selected deterministically by block state and position, but the result is not guaranteed to match Minecraft's random choice; `uvlock`, animation frames, biome tinting, block entities, and some special models are not implemented. PNG transparency is detected from alpha channels and `tRNS`; exact Minecraft cutout/blend layers are not yet matched.
- Automatically downloaded assets come from Mojang's official version manifest and stay in the local app cache; the app does not bundle them with the project. The renderer does not validate overall compatibility between a resource version and a schematic's `DataVersion`, or claim compatibility with a Minecraft release.
- Input is read-only. The prototype never saves to or modifies the selected file.
- Prototype limits: compressed file 64 MB, expanded NBT 128 MB, 20,000,000 block positions, 65,536 palette entries, and an emergency ceiling of 5,000,000 exposed faces. Above 750,000 faces the app warns that rendering may be slow or unstable, then continues. The ceiling is a safety guard, not a tested capacity limit.
- The viewport displays the live frame rate. The status line records elapsed import/mesh-build time and the approximate bytes allocated during those operations.

## Stage 0 evaluation and result

The measurements in this section describe the C# reference build (alpha.2–alpha.8) and the Stage 0 probe. The Rust build reproduces the same scene geometry on the repository samples; its own verification is recorded in the changelog.

The workspace includes 11 example `.schem` files under `schematic/`; their filenames reference Java 1.20.4. All 11 passed a one-off C# reader run. The files contain GZip NBT Sponge v3, `DataVersion` 3700, and volumes from 312,832 to 16,121,388 positions. This Stage 0 reader probe predates the Stage 1 viewer builds and is sample evidence only; see [COMPATIBILITY.md](COMPATIBILITY.md).

In a single C# reader probe, those files took 20–401 ms to parse and allocated approximately 3.5–111.7 MB. `Acropolis` (16,121,388 positions; 3,118,751 non-air blocks) took 401 ms and allocated 111.7 MB. `PantheonTemple` (402,696 positions; 96,514 non-air blocks) opened in the app: reader plus background scene construction took 116 ms, UI mesh preparation took 109 ms, and the background phase allocated about 32.1 MB for 80,366 exposed faces. The viewport rendered the model and reported about 144 FPS during camera movement. These are single-run measurements on this machine.

The Stage 0 voxel preflight found 59,926–1,423,600 exposed faces. At that stage the app warned above 750,000 faces and continued rendering, up to an emergency ceiling of 2,000,000 faces. The user confirmed that textures display and, after the camera and far-plane correction, the large `PantheonINSCRIPTION` model is fully visible with the warning. Its status line then reported 1,423,600 exposed faces, 5,858 ms scene construction, 889 ms UI geometry preparation, and about 1,704.5 MB allocated. Stage 0 is complete. The current build raises the emergency ceiling to 5,000,000 faces; the ceiling itself has not been exercised by any repository sample. Do not add format/version combinations to a compatibility matrix until representative files have been checked.

Stage 1 has since been built with .NET SDK 10.0.404 and launched. The self-contained alpha package opens a repository sample. User review of the viewer is still ongoing, so stage 1 is not marked complete.

The `0.1.0-alpha.2` Release scene builder was compared with alpha.1 using the same two sample files and cached Minecraft 1.20.4 resources. Allocations fell from 236.7 to 129.7 MB for `PantheonTemple` (187,303 exposed faces) and from 1,595.1 to 828.0 MB for `PantheonINSCRIPTION` (1,423,600 exposed faces). The builder took 638 ms and 2,388 ms respectively; these are one-off builder-only measurements that exclude UI geometry and do not establish Minecraft-version compatibility.

The `0.1.0-alpha.3` builder handles vanilla `minecraft:light` as invisible geometry while preserving its material count. On `PantheonTemple`, 2,397 light blocks remained counted and were no longer reported as missing; 24 other special-model blocks remain unresolved. The render builder produced 184,602 faces. This direct sample check does not establish Minecraft-version compatibility.

The `0.1.0-alpha.4` builder checks PNG `tRNS` metadata so opaque indexed textures remain on the opaque render path. On `PantheonTemple` with the official 1.20.4 client archive, 87 indexed textures were classified as opaque, 8 indexed textures with non-opaque `tRNS` and 9 RGBA textures were classified as transparent, and no indexed texture without `tRNS` was treated as transparent. The packaged app opened the sample; 24 special-model blocks remain unresolved. This is sample evidence only and does not establish Minecraft-version compatibility.

The `0.1.0-alpha.5` builder selects weighted alternatives using a stable hash of block coordinates and state. A temporary synthetic resource pack with 3:1 model weights selected both alternatives, produced the same geometry on a repeated build, and reported no missing resources. This check validates selection logic only; it does not claim parity with Minecraft's random seed or add version compatibility.

The `0.1.0-alpha.6` builder keeps faces next to transparent full cubes and treats missing or multipart models as non-occluding. In a synthetic two-block pack, an opaque block beside a transparent one produced 11 exposed faces, while two opaque blocks produced 10; a malformed blockstate was reported as missing without aborting the scene. All 11 repository samples still parsed, and the self-contained package started. These are logic and sample checks, not a Minecraft-version compatibility claim.

The `0.1.0-alpha.8` verification opened all 11 repository samples in the app with the official 1.20.4 client archive. Every sample rendered; no model or texture was reported missing; 1,347 blocks in 81 block states were reported as not displayed because they use special entity or fluid models (signs, beds, banners, water, and similar), and their counts remain in the material list. SHA-256 matched before and after reading each file. The scenes contained 205,177–2,269,856 exposed faces. `PantheonINSCRIPTION` reported 113 ms read + 2,944 ms build, 865 ms UI geometry preparation, and about 1,132.5 MB allocated; `Acropolis` reported 293 + 3,451 ms, 868 ms, and about 1,060.1 MB. These are single-run UI measurements on this machine. The emergency ceiling is 5,000,000 faces, so the largest checked sample does not exercise it. This is sample evidence only and does not declare Minecraft 1.20.4 compatibility.
