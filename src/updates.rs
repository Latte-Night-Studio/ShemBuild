use std::cmp::Ordering;
use std::fmt;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use sha2::{Digest, Sha256};

pub const DEFAULT_REPOSITORY: &str = "Latte-Night-Studio/ShemBuild";
const GITHUB_API_ROOT: &str = "https://api.github.com";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemanticVersion {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
    pub prerelease: Vec<String>,
}

impl SemanticVersion {
    pub fn parse(value: &str) -> Option<Self> {
        let mut text = value.trim();
        if text.is_empty() {
            return None;
        }
        if let Some(stripped) = text.strip_prefix('v').or_else(|| text.strip_prefix('V')) {
            text = stripped;
        }
        if let Some((before_build, _)) = text.split_once('+') {
            text = before_build;
        }

        let mut prerelease = Vec::new();
        if let Some((core, pre)) = text.split_once('-') {
            if pre.is_empty() {
                return None;
            }
            for identifier in pre.split('.') {
                if !is_valid_identifier(identifier) {
                    return None;
                }
                prerelease.push(identifier.to_owned());
            }
            text = core;
        }

        let parts: Vec<&str> = text.split('.').collect();
        if parts.is_empty() || parts.len() > 3 {
            return None;
        }
        let mut numbers = [0u32; 3];
        for (index, part) in parts.iter().enumerate() {
            if part.is_empty() || !part.chars().all(|ch| ch.is_ascii_digit()) {
                return None;
            }
            numbers[index] = part.parse().ok()?;
        }

        Some(Self {
            major: numbers[0],
            minor: numbers[1],
            patch: numbers[2],
            prerelease,
        })
    }
}

impl Ord for SemanticVersion {
    fn cmp(&self, other: &Self) -> Ordering {
        let ord = self
            .major
            .cmp(&other.major)
            .then_with(|| self.minor.cmp(&other.minor))
            .then_with(|| self.patch.cmp(&other.patch));
        if ord != Ordering::Equal {
            return ord;
        }

        match (self.prerelease.is_empty(), other.prerelease.is_empty()) {
            (true, true) => Ordering::Equal,
            (true, false) => Ordering::Greater,
            (false, true) => Ordering::Less,
            (false, false) => {
                for (left, right) in self.prerelease.iter().zip(other.prerelease.iter()) {
                    let left_num = left.parse::<u64>().ok();
                    let right_num = right.parse::<u64>().ok();
                    let step = match (left_num, right_num) {
                        (Some(l), Some(r)) => l.cmp(&r),
                        (Some(_), None) => Ordering::Less,
                        (None, Some(_)) => Ordering::Greater,
                        (None, None) => left.cmp(right),
                    };
                    if step != Ordering::Equal {
                        return step;
                    }
                }
                self.prerelease.len().cmp(&other.prerelease.len())
            }
        }
    }
}

impl PartialOrd for SemanticVersion {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for SemanticVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if !self.prerelease.is_empty() {
            write!(f, "-{}", self.prerelease.join("."))?;
        }
        Ok(())
    }
}

fn is_valid_identifier(identifier: &str) -> bool {
    !identifier.is_empty()
        && identifier
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-')
}

#[derive(Debug, Clone)]
pub struct UpdateInfo {
    pub version: SemanticVersion,
    pub notes: String,
    pub download_url: String,
    pub size: u64,
    pub sha256: String,
    pub is_prerelease: bool,
}

#[derive(Debug, Clone)]
pub struct UpdateCheckResult {
    pub update: Option<UpdateInfo>,
    pub latest_version: Option<SemanticVersion>,
    pub error: Option<String>,
}

#[derive(Deserialize)]
struct GitHubRelease {
    tag_name: Option<String>,
    body: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    assets: Option<Vec<GitHubAsset>>,
}

#[derive(Deserialize)]
struct GitHubAsset {
    name: Option<String>,
    browser_download_url: Option<String>,
    #[serde(default)]
    size: u64,
    digest: Option<String>,
}

pub fn current_version() -> SemanticVersion {
    SemanticVersion::parse(env!("CARGO_PKG_VERSION")).unwrap_or(SemanticVersion {
        major: 0,
        minor: 0,
        patch: 0,
        prerelease: Vec::new(),
    })
}

pub fn check_for_updates(
    current: &SemanticVersion,
    include_prerelease: bool,
) -> UpdateCheckResult {
    let url = format!("{GITHUB_API_ROOT}/repos/{DEFAULT_REPOSITORY}/releases?per_page=30");
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(30)))
        .user_agent("ShemBuild-Updater/1.0")
        .build();
    let agent: ureq::Agent = config.into();
    let response = match agent
        .get(&url)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .call()
    {
        Ok(response) => response,
        Err(error) => {
            return UpdateCheckResult {
                update: None,
                latest_version: None,
                error: Some(error.to_string()),
            };
        }
    };

    let mut body = String::new();
    if let Err(error) = response
        .into_body()
        .into_reader()
        .take(8 * 1024 * 1024)
        .read_to_string(&mut body)
    {
        return UpdateCheckResult {
            update: None,
            latest_version: None,
            error: Some(error.to_string()),
        };
    }

    let releases: Vec<GitHubRelease> = match serde_json::from_str(&body) {
        Ok(releases) => releases,
        Err(error) => {
            return UpdateCheckResult {
                update: None,
                latest_version: None,
                error: Some(error.to_string()),
            };
        }
    };

    select_update(&releases, current, include_prerelease)
}

fn select_update(
    releases: &[GitHubRelease],
    current: &SemanticVersion,
    include_prerelease: bool,
) -> UpdateCheckResult {
    let mut best: Option<UpdateInfo> = None;
    let mut latest: Option<SemanticVersion> = None;

    for release in releases {
        if release.draft {
            continue;
        }
        let Some(tag_name) = release.tag_name.as_deref() else {
            continue;
        };
        let Some(version) = SemanticVersion::parse(tag_name) else {
            continue;
        };
        if !include_prerelease && release.prerelease {
            continue;
        }
        if latest.as_ref().is_none_or(|existing| &version > existing) {
            latest = Some(version.clone());
        }
        if &version <= current {
            continue;
        }

        let expected_asset_name = format!("ShemBuild-Setup-{version}-win-x64.exe");
        let Some(assets) = release.assets.as_ref() else {
            continue;
        };
        let Some(asset) = assets.iter().find(|asset| {
            asset
                .name
                .as_deref()
                .is_some_and(|name| name.eq_ignore_ascii_case(&expected_asset_name))
        }) else {
            continue;
        };
        let Some(download_url) = asset.browser_download_url.as_deref() else {
            continue;
        };
        if asset.size == 0 || !is_github_https_url(download_url) {
            continue;
        }
        let Some(sha256) = parse_sha256_digest(asset.digest.as_deref()) else {
            continue;
        };

        let info = UpdateInfo {
            version: version.clone(),
            notes: release.body.clone().unwrap_or_default(),
            download_url: download_url.to_owned(),
            size: asset.size,
            sha256,
            is_prerelease: release.prerelease,
        };
        if best
            .as_ref()
            .is_none_or(|existing| info.version > existing.version)
        {
            best = Some(info);
        }
    }

    UpdateCheckResult {
        update: best,
        latest_version: latest,
        error: None,
    }
}

pub fn download_update(
    update: &UpdateInfo,
    mut progress: Option<&mut dyn FnMut(f64)>,
) -> Result<PathBuf> {
    let dir = update_directory()?;
    fs::create_dir_all(&dir)?;
    let file_name = format!("ShemBuild-Setup-{}-win-x64.exe", update.version);
    let destination = dir.join(file_name);

    if destination.is_file() && matches_file(&destination, update.size, &update.sha256) {
        if let Some(report) = progress.as_mut() {
            report(1.0);
        }
        return Ok(destination);
    }

    let temporary = destination.with_extension("exe.tmp");
    let result = (|| -> Result<PathBuf> {
        if let Some(report) = progress.as_mut() {
            report(0.0);
        }
        let config = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(300)))
            .user_agent("ShemBuild-Updater/1.0")
            .build();
        let agent: ureq::Agent = config.into();
        let response = agent
            .get(&update.download_url)
            .call()
            .context("Could not download the installer from GitHub Releases.")?;
        let mut reader = response.into_body().into_reader();
        let mut output = File::create(&temporary)?;
        let mut hasher = Sha256::new();
        let mut buffer = [0u8; 81920];
        let mut total_read = 0u64;

        loop {
            let count = reader.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            output.write_all(&buffer[..count])?;
            hasher.update(&buffer[..count]);
            total_read += count as u64;
            if update.size > 0
                && let Some(report) = progress.as_mut()
            {
                report((total_read as f64 / update.size as f64).clamp(0.0, 1.0));
            }
        }
        output.flush()?;
        drop(output);

        if total_read != update.size {
            bail!(
                "Downloaded installer size {total_read} does not match the expected {} bytes.",
                update.size
            );
        }
        let actual_hash = hex_encode(&hasher.finalize());
        if !actual_hash.eq_ignore_ascii_case(&update.sha256) {
            bail!("Downloaded installer failed SHA-256 verification.");
        }

        if destination.exists() {
            let _ = fs::remove_file(&destination);
        }
        fs::rename(&temporary, &destination)?;
        if let Some(report) = progress.as_mut() {
            report(1.0);
        }
        Ok(destination)
    })();

    if temporary.exists() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

pub fn update_directory() -> Result<PathBuf> {
    let local = std::env::var_os("LOCALAPPDATA")
        .ok_or_else(|| anyhow::anyhow!("LOCALAPPDATA is not set."))?;
    Ok(PathBuf::from(local).join("ShemBuild").join("updates"))
}

fn matches_file(path: &Path, expected_size: u64, expected_sha256: &str) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() || meta.len() != expected_size {
        return false;
    }
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 81920];
    loop {
        let Ok(count) = file.read(&mut buffer) else {
            return false;
        };
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
    }
    hex_encode(&hasher.finalize()).eq_ignore_ascii_case(expected_sha256)
}

fn parse_sha256_digest(digest: Option<&str>) -> Option<String> {
    let digest = digest?.trim();
    let rest = digest
        .strip_prefix("sha256:")
        .or_else(|| digest.strip_prefix("SHA256:"))?
        .trim();
    if rest.len() == 64 && rest.chars().all(|ch| ch.is_ascii_hexdigit()) {
        Some(rest.to_ascii_lowercase())
    } else {
        None
    }
}

fn is_github_https_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let host = rest.split('/').next().unwrap_or("");
    let host = host.split(':').next().unwrap_or("");
    host.eq_ignore_ascii_case("github.com")
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}
