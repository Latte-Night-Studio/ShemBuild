use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

const MAX_ENTRIES: usize = 250_000;
const MAX_ASSET_BYTES: usize = 32 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlphaMode {
    Opaque,
    Cutout,
    Translucent,
}

#[derive(Debug)]
pub struct Texture {
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<u8>,
    pub encoded_bytes: usize,
    pub alpha_mode: AlphaMode,
}

pub struct ResourcePack {
    pub display_name: String,
    archive: zip::ZipArchive<File>,
    entries: HashMap<String, usize>,
}

impl ResourcePack {
    pub fn open(path: &Path) -> Result<Self> {
        if !path.is_file() {
            bail!("Resource pack not found: {}", path.display());
        }
        let file = File::open(path)
            .with_context(|| format!("Cannot open resource pack {}", path.display()))?;
        let archive = zip::ZipArchive::new(file)
            .context("The resource pack is not a valid ZIP/JAR archive.")?;
        if archive.len() > MAX_ENTRIES {
            bail!("The resource pack contains more than {MAX_ENTRIES} files.");
        }

        let mut archive = archive;
        let mut entries = HashMap::new();
        for index in 0..archive.len() {
            let entry = archive
                .by_index(index)
                .context("Cannot enumerate resource pack entries.")?;
            let normalized = entry
                .name()
                .context("Cannot read a resource pack entry name.")?
                .replace('\\', "/");
            let normalized = normalized.trim_start_matches('/');
            if normalized.is_empty() || normalized.ends_with('/') {
                continue;
            }
            entries
                .entry(normalized.to_ascii_lowercase())
                .or_insert(index);
        }

        if !entries.contains_key("assets/minecraft/blockstates/stone.json")
            || !entries.contains_key("assets/minecraft/models/block/cube_all.json")
        {
            bail!(
                "The archive does not contain the full Minecraft assets tree. \
                 Select a complete client .jar or resource pack."
            );
        }

        Ok(Self {
            display_name: path
                .file_name()
                .and_then(|value| value.to_str())
                .unwrap_or("resource-pack.jar")
                .to_owned(),
            archive,
            entries,
        })
    }

    pub fn read_asset(&mut self, asset_path: &str) -> Result<Option<Vec<u8>>> {
        let Some(index) = self.entries.get(&normalize_key(asset_path)).copied() else {
            return Ok(None);
        };
        let mut entry = self
            .archive
            .by_index(index)
            .with_context(|| format!("Cannot read {asset_path}"))?;
        if entry.size() > MAX_ASSET_BYTES as u64 {
            bail!("Asset {asset_path} exceeds the 32 MB limit.");
        }
        let mut data = Vec::with_capacity(entry.size() as usize);
        entry
            .read_to_end(&mut data)
            .with_context(|| format!("Cannot decompress {asset_path}"))?;
        if data.len() > MAX_ASSET_BYTES {
            bail!("Asset {asset_path} exceeds the 32 MB limit.");
        }
        Ok(Some(data))
    }

    pub fn read_json(&mut self, asset_path: &str) -> Result<Option<serde_json::Value>> {
        let Some(bytes) = self.read_asset(asset_path)? else {
            return Ok(None);
        };
        let value = serde_json::from_slice(&bytes)
            .with_context(|| format!("Invalid JSON in {asset_path}"))?;
        Ok(Some(value))
    }

    pub fn read_texture(&mut self, asset_path: &str) -> Result<Option<Texture>> {
        let Some(bytes) = self.read_asset(asset_path)? else {
            return Ok(None);
        };
        let image = match image::load_from_memory_with_format(&bytes, image::ImageFormat::Png) {
            Ok(image) => image,
            Err(_) => return Ok(None),
        };
        let rgba = image.to_rgba8();
        let width = rgba.width() as usize;
        let height = rgba.height() as usize;
        if width == 0 || height == 0 {
            return Ok(None);
        }

        // Animated textures are vertical strips. The spike uses the first frame.
        let frame_height = if height > width && height.is_multiple_of(width) {
            width
        } else {
            height
        };

        let mut alpha_mode = if !png_has_transparency(&bytes) {
            AlphaMode::Opaque
        } else {
            AlphaMode::Cutout
        };
        if alpha_mode != AlphaMode::Opaque {
            for pixel in rgba.pixels() {
                let alpha = pixel[3];
                if alpha > 0 && alpha < 255 {
                    alpha_mode = AlphaMode::Translucent;
                    break;
                }
            }
        }

        let frame_bytes = rgba.as_raw();
        let needed = width * frame_height * 4;
        Ok(Some(Texture {
            width,
            height: frame_height,
            rgba: frame_bytes[..needed.min(frame_bytes.len())].to_vec(),
            encoded_bytes: bytes.len(),
            alpha_mode,
        }))
    }
}

fn png_has_transparency(data: &[u8]) -> bool {
    if data.len() <= 25 || &data[0..8] != b"\x89PNG\r\n\x1a\n" {
        return false;
    }
    let color_type = data[25];
    if color_type == 4 || color_type == 6 {
        return true;
    }
    if !matches!(color_type, 0 | 2 | 3) {
        return false;
    }

    let mut offset = 8usize;
    while offset + 12 <= data.len() {
        let chunk_length = u32::from_be_bytes([
            data[offset],
            data[offset + 1],
            data[offset + 2],
            data[offset + 3],
        ]) as usize;
        let remaining = data.len() - offset - 12;
        if chunk_length > remaining {
            return false;
        }
        let chunk_type = &data[offset + 4..offset + 8];
        if chunk_type == b"tRNS" {
            let transparency = &data[offset + 8..offset + 8 + chunk_length];
            return match color_type {
                0 => transparency.len() == 2,
                2 => transparency.len() == 6,
                3 => transparency.iter().any(|alpha| *alpha < 255),
                _ => false,
            };
        }
        if chunk_type == b"IDAT" || chunk_type == b"IEND" {
            break;
        }
        offset += chunk_length + 12;
    }
    false
}

fn normalize_key(path: &str) -> String {
    path.replace('\\', "/")
        .trim_start_matches('/')
        .to_ascii_lowercase()
}

pub fn default_jar_path() -> Option<PathBuf> {
    let local = std::env::var_os("LOCALAPPDATA")?;
    let assets = PathBuf::from(local).join("ShemBuild").join("assets");
    let mut candidates: Vec<(std::time::SystemTime, PathBuf)> = std::fs::read_dir(assets)
        .ok()?
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| {
            let path = entry.path();
            let name = path.file_name()?.to_str()?;
            if name.starts_with("minecraft-1.20.4-") && name.ends_with("-client.jar") {
                let modified = entry.metadata().ok()?.modified().ok()?;
                Some((modified, path))
            } else {
                None
            }
        })
        .collect();
    candidates.sort_by_key(|(modified, _)| *modified);
    candidates.pop().map(|(_, path)| path)
}
