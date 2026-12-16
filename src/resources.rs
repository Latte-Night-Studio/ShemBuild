use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use sha1::{Digest, Sha1};

use crate::ui_text;

const VERSION_MANIFEST_URL: &str =
    "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json";
const MAX_ENTRIES: usize = 250_000;
const MAX_ASSET_BYTES: usize = 32 * 1024 * 1024;
const MAX_CLIENT_JAR_BYTES: u64 = 64 * 1024 * 1024;
const MAX_JSON_BYTES: usize = 16 * 1024 * 1024;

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
    pub path: PathBuf,
    pub display_name: String,
    archive: zip::ZipArchive<File>,
    entries: HashMap<String, usize>,
}

impl ResourcePack {
    pub fn open(path: &Path) -> Result<Self> {
        if !path.is_file() {
            bail!(
                "{}: {}",
                ui_text::get(
                    "Ресурсний пакет не знайдено",
                    "Resource archive not found"
                ),
                path.display()
            );
        }
        let file = File::open(path).with_context(|| {
            format!(
                "{} {}",
                ui_text::get(
                    "Не вдалося відкрити ресурсний пакет",
                    "Cannot open resource archive"
                ),
                path.display()
            )
        })?;
        let mut archive = zip::ZipArchive::new(file).with_context(|| {
            ui_text::get(
                "Вибраний файл не є коректним архівом ZIP або JAR.",
                "The selected file is not a valid ZIP or JAR archive.",
            )
        })?;
        if archive.len() > MAX_ENTRIES {
            bail!(
                "{}",
                ui_text::get(
                    "Ресурсний пакет містить забагато файлів (понад 250 000).",
                    "The resource archive contains more than 250,000 files."
                )
            );
        }

        let mut entries = HashMap::new();
        for index in 0..archive.len() {
            let entry = archive.by_index(index).with_context(|| {
                ui_text::get(
                    "Не вдалося перелічити файли ресурсного пакета.",
                    "Cannot enumerate resource archive entries.",
                )
            })?;
            let normalized = entry
                .name()
                .with_context(|| {
                    ui_text::get(
                        "Не вдалося прочитати назву елемента в архіві.",
                        "Cannot read a resource archive entry name.",
                    )
                })?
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
                "{}",
                ui_text::get(
                    "Архів не містить повного дерева ресурсів Minecraft (assets/minecraft). Виберіть повний клієнтський .jar або ресурсний пакет.",
                    "The archive does not contain the full Minecraft assets tree. Choose a full client JAR or a ZIP with the complete Minecraft assets."
                )
            );
        }

        Ok(Self {
            path: path.to_owned(),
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

        // Animated textures are vertical strips; use the first frame.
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

#[derive(Debug, Clone)]
pub struct MinecraftReleaseCatalog {
    pub latest_release_id: String,
    pub release_ids: Vec<String>,
    pub is_cached: bool,
}

pub struct AutoLoadedResourcePack {
    pub resource_pack: ResourcePack,
    pub version_id: String,
    pub was_cached: bool,
    pub selection_note: String,
}

pub fn is_safe_version_id(version_id: &str) -> bool {
    !version_id.is_empty()
        && version_id.len() <= 64
        && version_id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_'))
}

pub fn get_cached_release_catalog() -> Option<MinecraftReleaseCatalog> {
    try_read_cached_release_catalog()
}

pub fn get_stable_release_catalog(
    mut progress: Option<&mut dyn FnMut(String)>,
) -> Result<MinecraftReleaseCatalog> {
    if let Some(report) = progress.as_mut() {
        report(
            ui_text::get(
                "Перевіряю офіційний список стабільних версій Minecraft…",
                "Checking Mojang's stable Minecraft release list…",
            )
            .to_owned(),
        );
    }

    match fetch_stable_release_catalog() {
        Ok(catalog) => {
            try_save_cached_release_catalog(&catalog);
            Ok(catalog)
        }
        Err(error) => {
            if let Some(cached) = try_read_cached_release_catalog() {
                Ok(cached)
            } else {
                Err(error)
            }
        }
    }
}

pub fn open_for_version(
    version_id: &str,
    selection_note: &str,
    mut progress: Option<&mut dyn FnMut(String)>,
) -> Result<AutoLoadedResourcePack> {
    if !is_safe_version_id(version_id) {
        bail!(
            "{}",
            ui_text::get(
                "Вкажіть коректний ідентифікатор стабільної версії Minecraft, наприклад 1.20.4.",
                "Enter a valid stable Minecraft release ID, for example 1.20.4."
            )
        );
    }

    match download_or_open_cached(version_id, selection_note, &mut progress) {
        Ok(loaded) => Ok(loaded),
        Err(error) => {
            if let Some(cached) = try_open_cached_pack(version_id, selection_note, &mut progress) {
                Ok(cached)
            } else {
                Err(error)
            }
        }
    }
}

fn download_or_open_cached(
    version_id: &str,
    selection_note: &str,
    progress: &mut Option<&mut dyn FnMut(String)>,
) -> Result<AutoLoadedResourcePack> {
    report_progress(
        progress,
        ui_text::get(
            "Перевіряю офіційний список версій Minecraft…",
            "Checking Mojang's Minecraft version list…",
        ),
    );
    let manifest = get_json(VERSION_MANIFEST_URL, Duration::from_secs(15))?;
    let latest_release = read_required_str(&manifest["latest"], "release")?;
    if !is_safe_version_id(latest_release) {
        bail!("Маніфест Mojang містить некоректний ідентифікатор останнього релізу.");
    }

    let metadata_url = find_version_metadata_url(&manifest["versions"], version_id)?
        .ok_or_else(|| {
            anyhow::anyhow!(
                "{} {version_id} {}",
                ui_text::get("Стабільну версію", "Stable release"),
                ui_text::get(
                    "не знайдено в офіційному маніфесті Mojang.",
                    "was not found in Mojang's official manifest."
                )
            )
        })?;

    report_progress(
        progress,
        &format!(
            "{} {version_id}…",
            ui_text::get(
                "Отримую метадані клієнта Minecraft",
                "Getting client metadata for Minecraft"
            )
        ),
    );
    let metadata = get_json(&metadata_url, Duration::from_secs(20))?;
    let client = read_client_download(&metadata)?;
    if client.size == 0 || client.size > MAX_CLIENT_JAR_BYTES || client.sha1.len() != 40 {
        bail!("Офіційні метадані містять некоректний розмір або контрольну суму клієнта.");
    }

    let cache_dir = assets_cache_dir()?;
    fs::create_dir_all(&cache_dir)?;
    let _lock = acquire_cache_lock(&cache_dir, progress)?;
    try_save_latest_release(&cache_dir, latest_release);

    let mut cache_path = cache_dir.join(format!(
        "minecraft-{version_id}-{}-client.jar",
        client.sha1
    ));
    if matches_expected_file(&cache_path, client.size, &client.sha1)? {
        report_progress(
            progress,
            &format!(
                "{} {version_id} {}",
                ui_text::get("Ресурси Minecraft", "Minecraft"),
                ui_text::get("вже є в кеші.", "resources are already cached.")
            ),
        );
        return Ok(AutoLoadedResourcePack {
            resource_pack: ResourcePack::open(&cache_path)?,
            version_id: version_id.to_owned(),
            was_cached: true,
            selection_note: selection_note.to_owned(),
        });
    }

    let legacy_path = cache_dir.join(format!("minecraft-{version_id}-client.jar"));
    if matches_expected_file(&legacy_path, client.size, &client.sha1)? {
        report_progress(
            progress,
            &format!(
                "{} {version_id} {}",
                ui_text::get("Ресурси Minecraft", "Minecraft"),
                ui_text::get("вже є в кеші.", "resources are already cached.")
            ),
        );
        return Ok(AutoLoadedResourcePack {
            resource_pack: ResourcePack::open(&legacy_path)?,
            version_id: version_id.to_owned(),
            was_cached: true,
            selection_note: selection_note.to_owned(),
        });
    }

    if cache_path.exists() {
        let prefix = format!("minecraft-{version_id}-{}-", client.sha1);
        for alternative in list_matching_files(&cache_dir, &prefix, "-client.jar") {
            if matches_expected_file(&alternative, client.size, &client.sha1).unwrap_or(false) {
                return Ok(AutoLoadedResourcePack {
                    resource_pack: ResourcePack::open(&alternative)?,
                    version_id: version_id.to_owned(),
                    was_cached: true,
                    selection_note: selection_note.to_owned(),
                });
            }
        }
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        cache_path = cache_dir.join(format!(
            "minecraft-{version_id}-{}-{stamp:x}-client.jar",
            client.sha1
        ));
    }

    report_progress(
        progress,
        &format!(
            "{} {version_id}…",
            ui_text::get(
                "Завантажую клієнтські ресурси Minecraft",
                "Downloading client resources for Minecraft"
            )
        ),
    );
    download_client(&client, &cache_path, version_id, progress)?;
    Ok(AutoLoadedResourcePack {
        resource_pack: ResourcePack::open(&cache_path)?,
        version_id: version_id.to_owned(),
        was_cached: false,
        selection_note: selection_note.to_owned(),
    })
}

fn fetch_stable_release_catalog() -> Result<MinecraftReleaseCatalog> {
    let manifest = get_json(VERSION_MANIFEST_URL, Duration::from_secs(12))?;
    let latest_release = read_required_str(&manifest["latest"], "release")?.to_owned();
    if !is_safe_version_id(&latest_release) {
        bail!("Маніфест Mojang містить некоректний ідентифікатор останнього релізу.");
    }

    let versions = manifest["versions"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("У маніфесті Mojang відсутній список versions."))?;
    let mut releases = Vec::new();
    for version in versions {
        if version["type"].as_str() == Some("release")
            && let Some(id) = version["id"].as_str()
            && is_safe_version_id(id)
            && !releases.iter().any(|existing| existing == id)
        {
            releases.push(id.to_owned());
        }
    }
    if !releases.iter().any(|existing| existing == &latest_release) {
        releases.insert(0, latest_release.clone());
    }
    Ok(MinecraftReleaseCatalog {
        latest_release_id: latest_release,
        release_ids: releases,
        is_cached: false,
    })
}

struct ClientDownload {
    url: String,
    sha1: String,
    size: u64,
}

fn find_version_metadata_url(
    versions: &serde_json::Value,
    version_id: &str,
) -> Result<Option<String>> {
    let Some(array) = versions.as_array() else {
        bail!("У маніфесті Mojang відсутній список versions.");
    };
    for version in array {
        if version["id"].as_str() == Some(version_id)
            && version["type"].as_str() == Some("release")
        {
            let url = read_required_str(version, "url")?;
            if !is_official_mojang_url(url) {
                bail!("Маніфест містить адресу версії поза офіційними серверами Mojang.");
            }
            return Ok(Some(url.to_owned()));
        }
    }
    Ok(None)
}

fn read_client_download(metadata: &serde_json::Value) -> Result<ClientDownload> {
    let client = &metadata["downloads"]["client"];
    let url = read_required_str(client, "url")?.to_owned();
    let sha1 = read_required_str(client, "sha1")?.to_ascii_lowercase();
    let size = client["size"]
        .as_u64()
        .ok_or_else(|| anyhow::anyhow!("У метаданих Mojang відсутній розмір клієнта."))?;
    if !is_official_mojang_url(&url)
        || sha1.len() != 40
        || !sha1.chars().all(|ch| ch.is_ascii_hexdigit())
    {
        bail!("Метадані клієнта містять недовірене посилання або некоректну контрольну суму.");
    }
    Ok(ClientDownload { url, sha1, size })
}

fn get_json(url: &str, timeout: Duration) -> Result<serde_json::Value> {
    if !is_official_mojang_url(url) {
        bail!("Метадані містять недовірене посилання замість офіційного сервера Mojang.");
    }
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .user_agent("ShemBuild/0.1")
        .build();
    let agent: ureq::Agent = config.into();
    let response = agent
        .get(url)
        .call()
        .with_context(|| "Не вдалося зв'язатися із серверами Mojang.")?;
    let mut reader = response.into_body().into_reader();
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 32 * 1024];
    loop {
        let count = reader.read(&mut chunk)?;
        if count == 0 {
            break;
        }
        if bytes.len() + count > MAX_JSON_BYTES {
            bail!("Відповідь сервера Mojang перевищила дозволений розмір.");
        }
        bytes.extend_from_slice(&chunk[..count]);
    }
    serde_json::from_slice(&bytes).context("Сервер Mojang повернув некоректні метадані JSON.")
}

fn download_client(
    client: &ClientDownload,
    destination: &Path,
    version: &str,
    progress: &mut Option<&mut dyn FnMut(String)>,
) -> Result<()> {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let temp_path = destination.with_extension(format!("jar.{stamp:x}.download"));

    let result = (|| -> Result<()> {
        let config = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(240)))
            .user_agent("ShemBuild/0.1")
            .build();
        let agent: ureq::Agent = config.into();
        let response = agent
            .get(&client.url)
            .call()
            .with_context(|| "Не вдалося завантажити клієнтський JAR із серверів Mojang.")?;
        let mut reader = response.into_body().into_reader();
        let mut output = File::create(&temp_path)?;
        let mut hasher = Sha1::new();
        let mut buffer = [0u8; 64 * 1024];
        let mut total = 0u64;
        let mut last_percent = -1i64;

        loop {
            let count = reader.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            total += count as u64;
            if total > client.size || total > MAX_CLIENT_JAR_BYTES {
                bail!("Завантажений файл перевищив розмір із метаданих Mojang.");
            }
            hasher.update(&buffer[..count]);
            output.write_all(&buffer[..count])?;
            let percent = ((total * 100) / client.size) as i64;
            if percent != last_percent {
                last_percent = percent;
                report_progress(
                    progress,
                    &format!(
                        "{} {version}… {percent}%",
                        ui_text::get(
                            "Завантажую ресурси Minecraft",
                            "Downloading resources for Minecraft"
                        )
                    ),
                );
            }
        }
        output.flush()?;
        drop(output);

        let actual_sha1 = hex_encode(&hasher.finalize());
        if total != client.size || !actual_sha1.eq_ignore_ascii_case(&client.sha1) {
            bail!("Перевірка завантаження не пройшла: розмір або SHA-1 не збігається з Mojang.");
        }

        if let Err(error) = fs::rename(&temp_path, destination) {
            if destination.exists()
                && matches_expected_file(destination, client.size, &client.sha1).unwrap_or(false)
            {
                return Ok(());
            }
            bail!(
                "Не вдалося записати JAR у кеш {}: {error}",
                destination.display()
            );
        }
        Ok(())
    })();

    if temp_path.exists() {
        let _ = fs::remove_file(&temp_path);
    }
    result
}

fn matches_expected_file(path: &Path, expected_size: u64, expected_sha1: &str) -> Result<bool> {
    let Ok(meta) = fs::metadata(path) else {
        return Ok(false);
    };
    if !meta.is_file() || meta.len() != expected_size {
        return Ok(false);
    }
    let mut file = File::open(path)?;
    let mut hasher = Sha1::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
    }
    let digest = hex_encode(&hasher.finalize());
    Ok(digest.eq_ignore_ascii_case(expected_sha1))
}

struct CacheLock {
    path: PathBuf,
    _file: File,
}

impl Drop for CacheLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn acquire_cache_lock(
    cache_dir: &Path,
    progress: &mut Option<&mut dyn FnMut(String)>,
) -> Result<CacheLock> {
    let lock_path = cache_dir.join("resource-download.lock");
    let deadline = Instant::now() + Duration::from_secs(300);
    let mut reported = false;
    loop {
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock_path)
        {
            Ok(file) => {
                return Ok(CacheLock {
                    path: lock_path,
                    _file: file,
                });
            }
            Err(_) if Instant::now() < deadline => {
                // Remove stale lock files older than 10 minutes.
                if let Ok(meta) = fs::metadata(&lock_path)
                    && let Ok(modified) = meta.modified()
                    && modified.elapsed().unwrap_or_default() > Duration::from_secs(600)
                {
                    let _ = fs::remove_file(&lock_path);
                    continue;
                }
                if !reported {
                    report_progress(
                        progress,
                        ui_text::get(
                            "Інша копія ShemBuild оновлює кеш ресурсів; очікую на завершення…",
                            "Another ShemBuild process is updating the resource cache; waiting…",
                        ),
                    );
                    reported = true;
                }
                std::thread::sleep(Duration::from_millis(250));
            }
            Err(error) => {
                bail!(
                    "Не вдалося отримати доступ до кешу ресурсів. Закрийте інші копії ShemBuild і спробуйте ще раз: {error}"
                );
            }
        }
    }
}

fn try_open_cached_pack(
    version: &str,
    selection_note: &str,
    progress: &mut Option<&mut dyn FnMut(String)>,
) -> Option<AutoLoadedResourcePack> {
    if !is_safe_version_id(version) {
        return None;
    }
    let cache_dir = assets_cache_dir().ok()?;
    let legacy_path = cache_dir.join(format!("minecraft-{version}-client.jar"));
    let mut candidates = Vec::new();
    if legacy_path.is_file() {
        candidates.push(legacy_path.clone());
    }
    let prefix = format!("minecraft-{version}-");
    for path in list_matching_files(&cache_dir, &prefix, "-client.jar") {
        if path != legacy_path {
            candidates.push(path);
        }
    }

    for path in candidates {
        if let Ok(pack) = ResourcePack::open(&path) {
            report_progress(
                progress,
                &format!(
                    "{} {version} {}",
                    ui_text::get(
                        "Мережа недоступна; відкрив ресурси Minecraft",
                        "Network unavailable; opened Minecraft"
                    ),
                    ui_text::get("з локального кешу.", "resources from the local cache.")
                ),
            );
            let note = format!(
                "{selection_note} {}",
                if ui_text::is_english() {
                    format!("Internet unavailable; using cached Minecraft {version} resources.")
                } else {
                    format!(
                        "Інтернет недоступний; використовую кеш ресурсів Minecraft {version}."
                    )
                }
            );
            return Some(AutoLoadedResourcePack {
                resource_pack: pack,
                version_id: version.to_owned(),
                was_cached: true,
                selection_note: note,
            });
        }
    }
    None
}

fn list_matching_files(dir: &Path, prefix: &str, suffix: &str) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut matches: Vec<(std::time::SystemTime, PathBuf)> = entries
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| {
            let path = entry.path();
            let name = path.file_name()?.to_str()?;
            if name.starts_with(prefix) && name.ends_with(suffix) {
                let modified = entry
                    .metadata()
                    .ok()?
                    .modified()
                    .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
                Some((modified, path))
            } else {
                None
            }
        })
        .collect();
    matches.sort_by(|left, right| right.0.cmp(&left.0));
    matches.into_iter().map(|(_, path)| path).collect()
}

fn try_save_latest_release(cache_dir: &Path, latest_release: &str) {
    let destination = cache_dir.join("latest-release.txt");
    let temp = cache_dir.join("latest-release.txt.tmp");
    if fs::write(&temp, latest_release).is_ok() {
        let _ = fs::rename(&temp, &destination);
        let _ = fs::remove_file(&temp);
    }
}

fn try_save_cached_release_catalog(catalog: &MinecraftReleaseCatalog) {
    let Ok(cache_dir) = assets_cache_dir() else {
        return;
    };
    if fs::create_dir_all(&cache_dir).is_err() {
        return;
    }
    let destination = cache_dir.join("releases.txt");
    let temp = cache_dir.join("releases.txt.tmp");
    let mut lines = vec![catalog.latest_release_id.as_str()];
    for id in &catalog.release_ids {
        if id != &catalog.latest_release_id {
            lines.push(id.as_str());
        }
    }
    if fs::write(&temp, lines.join("\n")).is_ok() {
        let _ = fs::rename(&temp, &destination);
        let _ = fs::remove_file(&temp);
    }
}

fn try_read_cached_release_catalog() -> Option<MinecraftReleaseCatalog> {
    let cache_dir = assets_cache_dir().ok()?;
    let catalog_path = cache_dir.join("releases.txt");
    if let Ok(text) = fs::read_to_string(&catalog_path) {
        let mut releases = Vec::new();
        for line in text.lines() {
            let id = line.trim();
            if is_safe_version_id(id) && !releases.iter().any(|existing| existing == id) {
                releases.push(id.to_owned());
            }
        }
        if let Some(latest) = releases.first().cloned() {
            return Some(MinecraftReleaseCatalog {
                latest_release_id: latest,
                release_ids: releases,
                is_cached: true,
            });
        }
    }

    let latest_path = cache_dir.join("latest-release.txt");
    let latest = fs::read_to_string(latest_path).ok()?;
    let latest = latest.trim().to_owned();
    if !is_safe_version_id(&latest) {
        return None;
    }
    let mut releases = vec![latest.clone()];
    if latest != "1.20.4" {
        releases.push("1.20.4".to_owned());
    }
    Some(MinecraftReleaseCatalog {
        latest_release_id: latest,
        release_ids: releases,
        is_cached: true,
    })
}

pub fn assets_cache_dir() -> Result<PathBuf> {
    let local = std::env::var_os("LOCALAPPDATA")
        .ok_or_else(|| anyhow::anyhow!("LOCALAPPDATA is not set."))?;
    Ok(PathBuf::from(local).join("ShemBuild").join("assets"))
}

fn read_required_str<'a>(value: &'a serde_json::Value, name: &str) -> Result<&'a str> {
    value[name]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| anyhow::anyhow!("У метаданих Mojang відсутнє поле {name}."))
}

fn is_official_mojang_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let host = rest.split('/').next().unwrap_or("");
    let host = host.split(':').next().unwrap_or("").to_ascii_lowercase();
    host == "mojang.com" || host.ends_with(".mojang.com")
}

fn report_progress(progress: &mut Option<&mut dyn FnMut(String)>, message: &str) {
    if let Some(callback) = progress.as_mut() {
        callback(message.to_owned());
    }
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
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
    let assets = assets_cache_dir().ok()?;
    list_matching_files(&assets, "minecraft-1.20.4-", "-client.jar")
        .into_iter()
        .next()
}
