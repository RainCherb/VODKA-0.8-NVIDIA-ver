use std::{
    cmp::Ordering,
    collections::BTreeSet,
    fs::{self, File},
    io::{Read, Seek, SeekFrom, Write},
    path::{Component, Path, PathBuf},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Emitter};
use tempfile::NamedTempFile;
use zip::ZipArchive;

use crate::config::Config;

mod history;
mod install;
pub use history::previous_releases;
pub(crate) use install::publish_runtimes;

// Only the public slug changed after v0.8.0. Keep the paired PE markers
// stable, but never trust the former name (it could be reused on GitHub).
const REPOSITORY_ID: u64 = 1_497_128_153;
const OWNER_ID: u64 = 175_259_375;
pub const REPO: &str = "RainCherb/VODKA-0.8-NVIDIA-ver";

/// Read the release stamp without executing the configured runtime.
pub(crate) fn installed_build_id(path: &Path) -> Option<String> {
    let file = File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > MAX_RELEASE_MEMBER {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_RELEASE_MEMBER + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 != meta.len() {
        return None;
    }
    let stamp = history::build_stamp(&bytes).ok()?;
    Some(std::str::from_utf8(stamp).ok()?.trim_end_matches(';').to_owned())
}

/// The NVIDIA distribution has one application channel. Runtime libraries
/// and shader recovery use their separate, pinned trust policies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    GitHub,
}

impl Source {
    fn name(self) -> &'static str {
        "GitHub"
    }

    fn repository_api(self) -> String {
        format!("https://api.github.com/repositories/{REPOSITORY_ID}")
    }

    fn api(self) -> String {
        format!("{}/releases", self.repository_api())
    }

    fn page(self) -> String {
        format!("https://github.com/{REPO}/releases")
    }
}

pub const ASSET_NAME: &str = "vodka-win64.zip";
pub const CHECKSUMS_NAME: &str = "SHA256SUMS.txt";
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

const MAX_RELEASE_ZIP: u64 = 256 * 1024 * 1024;
const MAX_RELEASE_MEMBER: u64 = 128 * 1024 * 1024;

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateInfo {
    pub current_version: String,
    pub latest_version: String,
    pub update_available: bool,
    pub release_name: String,
    pub release_url: String,
    pub notes: String,
    pub asset_url: Option<String>,
    pub asset_size: Option<u64>,
    pub checksums_url: Option<String>,
    pub source: String,
    // These are fresh API claims, not fields accepted from the WebView.
    #[serde(skip_serializing)]
    zip_sha256: String,
    #[serde(skip_serializing)]
    sums_sha256: String,
    #[serde(skip_serializing)]
    sums_size: u64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateProgress {
    pub stage: String,
    pub message: String,
    pub bytes: u64,
    pub total: Option<u64>,
}

#[derive(Deserialize)]
struct GitHubRelease {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    name: Option<String>,
    body: Option<String>,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    assets: Vec<GitHubAsset>,
}

#[derive(Deserialize)]
struct GitHubAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    state: String,
    digest: Option<String>,
    #[serde(default)]
    size: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct SemVer {
    major: u64,
    minor: u64,
    patch: u64,
    pre: String,
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (self.pre.is_empty(), other.pre.is_empty()) {
                (true, true) => Ordering::Equal,
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                (false, false) => compare_prerelease(&self.pre, &other.pre),
            })
    }
}

/// Orders two non-empty pre-release strings by SemVer 2.0.0 rule 11.4:
/// dot-separated identifiers are compared left to right, numeric identifiers
/// compare by value (so `beta.2 < beta.10`), numeric identifiers sort below
/// alphanumeric ones, alphanumeric identifiers compare in ASCII order, and
/// when one list is a prefix of the other the shorter list sorts first
/// (`alpha < alpha.1`).
fn compare_prerelease(a: &str, b: &str) -> Ordering {
    let mut left = a.split('.');
    let mut right = b.split('.');
    loop {
        match (left.next(), right.next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) => {
                let ord = compare_identifier(x, y);
                if ord != Ordering::Equal {
                    return ord;
                }
            }
        }
    }
}

fn compare_identifier(a: &str, b: &str) -> Ordering {
    let numeric = |s: &str| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit());
    match (numeric(a), numeric(b)) {
        (true, true) => {
            // Compare by value without parsing, so arbitrarily long numbers
            // cannot overflow. Leading zeros are not valid SemVer, but if a
            // tag has them they are ignored for the value and only break ties,
            // which keeps `Ord` consistent with the derived `Eq`.
            let x = a.trim_start_matches('0');
            let y = b.trim_start_matches('0');
            x.len()
                .cmp(&y.len())
                .then_with(|| x.cmp(y))
                .then_with(|| a.cmp(b))
        }
        (true, false) => Ordering::Less,
        (false, true) => Ordering::Greater,
        (false, false) => a.cmp(b),
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

fn parse_semver(raw: &str) -> Option<SemVer> {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    // Build metadata (`+...`) carries no precedence in SemVer, so drop it.
    let stripped = stripped.split_once('+').map_or(stripped, |(v, _)| v);
    let (core, pre) = match stripped.split_once('-') {
        Some((c, p)) => (c, p.to_owned()),
        None => (stripped, String::new()),
    };
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next().unwrap_or("0").parse().ok()?;
    let patch = parts.next().unwrap_or("0").parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some(SemVer {
        major,
        minor,
        patch,
        pre,
    })
}

pub fn is_newer(current: &str, latest: &str) -> bool {
    match (parse_semver(current), parse_semver(latest)) {
        (Some(cur), Some(lat)) => lat > cur,
        _ => false,
    }
}

fn parse_checksum(contents: &str, filename: &str) -> Option<String> {
    // The channel publishes exactly one external checksum for the selected ZIP.
    // Reject paths, aliases, duplicates or an additional contradictory digest.
    let mut records = contents.lines().map(str::trim).filter(|s| !s.is_empty() && !s.starts_with('#'));
    let mut fields = records.next()?.split_ascii_whitespace();
    let hash = fields.next()?;
    let name = fields.next()?;
    let name = name.strip_prefix('*').unwrap_or(name);
    (records.next().is_none() && fields.next().is_none() && name == filename
        && hash.len() == 64 && hash.bytes().all(|c| c.is_ascii_hexdigit()))
        .then(|| hash.to_ascii_lowercase())
}

fn github_digest(asset: &GitHubAsset) -> Result<String> {
    ensure!(asset.state == "uploaded", "Release asset is not ready: {}", asset.name);
    let digest = asset.digest.as_deref().and_then(|d| d.strip_prefix("sha256:"))
        .filter(|s| s.len() == 64 && s.bytes().all(|c| c.is_ascii_hexdigit()))
        .with_context(|| format!("Missing or invalid GitHub SHA-256 for {}", asset.name))?;
    Ok(digest.to_ascii_lowercase())
}

fn http_client(timeout: Duration) -> Result<Client> {
    Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .timeout(timeout)
        .user_agent(format!("VODKA-NVIDIA-Launcher/{CURRENT_VERSION}"))
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .context("Creating HTTP client for updater")
}

fn canonical_asset(version: &str, name: &str, url: &str) -> bool {
    matches!(name, ASSET_NAME | CHECKSUMS_NAME)
        && history::paired_version(&format!("v{version}")).is_ok()
        && url == format!("https://github.com/{REPO}/releases/download/v{version}/{name}")
}

/// GitHub normally returns one signed CDN location. Only this public
/// repository's release object namespace is accepted. Never log the query.
fn cdn_location(raw: &str, name: &str) -> Option<reqwest::Url> {
    let prefix = format!("/github-production-release-asset/{REPOSITORY_ID}/");
    let url = reqwest::Url::parse(raw).ok()?;
    let host = url.host_str()?;
    if !matches!(host, "release-assets.githubusercontent.com" | "objects.githubusercontent.com")
        || !matches!(name, ASSET_NAME | CHECKSUMS_NAME)
        || url.scheme() != "https" || url.port().is_some() || !url.username().is_empty()
        || url.password().is_some() || url.fragment().is_some() || url.query()?.is_empty()
        || raw.split_once('?')?.0 != format!("https://{host}{}", url.path())
    {
        return None;
    }
    let id = url.path().strip_prefix(&prefix)?;
    if !(16..=128).contains(&id.len()) || !id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-') {
        return None;
    }
    // GitHub signs the filename in one or both content-disposition parameters.
    // Metadata digests, length, sidecar and ZIP are checked independently.
    for (key, value) in url.query_pairs() {
        if matches!(key.as_ref(), "rscd" | "response-content-disposition")
            && value != format!("attachment; filename={name}")
            && value != format!("attachment; filename=\"{name}\"")
        {
            return None;
        }
    }
    Some(url)
}

fn get_release_asset(
    client: &Client,
    info: &UpdateInfo,
    name: &str,
    url: &str,
) -> Result<reqwest::blocking::Response> {
    ensure!(info.source == Source::GitHub.name() && canonical_asset(&info.latest_version, name, url),
        "Unexpected release asset URL for {name}");
    let first = client.get(url).send()?;
    let response = if first.status() == reqwest::StatusCode::FOUND {
        let target = first.headers().get(reqwest::header::LOCATION)
            .and_then(|header| header.to_str().ok())
            .and_then(|raw| cdn_location(raw, name))
            .context("Unexpected GitHub release redirect")?;
        client.get(target).send().map_err(reqwest::Error::without_url)?
    } else {
        first
    };
    ensure!(response.status() == reqwest::StatusCode::OK,
        "GitHub download of {name} returned HTTP {}", response.status());
    Ok(response)
}

/// The old launcher can still be running when the new one starts. Retry
/// cleanup on the next launch, without treating arbitrary .old files as ours.
pub fn cleanup_old_launcher() {
    if let Ok(exe) = std::env::current_exe() {
        cleanup_backup(&append_suffix(&exe, ".old"));
    }
}

fn cleanup_backup(path: &Path) {
    if let Ok(meta) = fs::symlink_metadata(path)
        && meta.is_file()
        && meta.len() <= MAX_RELEASE_MEMBER
        && let Ok(bytes) = fs::read(path)
        && history::launcher_backup(&bytes)
    {
        let _ = fs::remove_file(path);
    }
}

fn append_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

/// No fallback to a different project when GitHub is unavailable.
pub fn check() -> Result<UpdateInfo> {
    history::release(Source::GitHub, None)
}

fn emit_progress(app: &AppHandle, stage: &str, message: impl Into<String>, bytes: u64, total: Option<u64>) {
    let _ = app.emit(
        "update-progress",
        UpdateProgress {
            stage: stage.to_owned(),
            message: message.into(),
            bytes,
            total,
        },
    );
}

fn validate_checksum_sidecar(info: &UpdateInfo, text: &str) -> Result<()> {
    ensure!(text.len() as u64 == info.sums_size
        && format!("{:x}", Sha256::digest(text.as_bytes())) == info.sums_sha256,
        "Published checksum file does not match GitHub metadata");
    ensure!(parse_checksum(text, ASSET_NAME).as_deref() == Some(info.zip_sha256.as_str()),
        "Release ZIP differs from SHA256SUMS.txt or the checksum is ambiguous");
    Ok(())
}

fn download_verified_zip(
    app: &AppHandle,
    client: &Client,
    info: &UpdateInfo,
    dir: &Path,
) -> Result<NamedTempFile> {
    let asset_url = info
        .asset_url
        .as_deref()
        .context("Release is missing vodka-win64.zip")?;
    let checksums_url = info
        .checksums_url
        .as_deref()
        .context("Release is missing SHA256SUMS.txt — cannot verify update integrity")?;
    emit_progress(
        app,
        "checking",
        format!("Fetching checksums for v{}…", info.latest_version),
        0,
        info.asset_size,
    );
    let sums_resp = get_release_asset(client, info, CHECKSUMS_NAME, checksums_url)
        .context("Downloading SHA256SUMS.txt")?;
    let sums_text = history::response_text_body(sums_resp, 64 * 1024).context("Reading SHA256SUMS.txt")?;
    validate_checksum_sidecar(info, &sums_text)?;

    emit_progress(
        app,
        "downloading",
        format!("Downloading VODKA v{}…", info.latest_version),
        0,
        info.asset_size,
    );
    let mut response = get_release_asset(client, info, ASSET_NAME, asset_url)
        .context("Downloading vodka-win64.zip")?;
    let expected = info.asset_size.context("Missing release size")?;
    ensure!((1..=MAX_RELEASE_ZIP).contains(&expected), "Invalid release archive size");
    ensure!(response.content_length().is_none_or(|n| n == expected),
        "Release size differs from the published metadata");
    let total = Some(expected);

    let mut temp = NamedTempFile::new_in(dir)
        .or_else(|_| NamedTempFile::new())
        .context("Creating temporary download file")?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    let mut downloaded = 0u64;
    let mut last_emit = Instant::now();
    loop {
        let n = response
            .read(&mut buffer)
            .context("Reading update archive")?;
        if n == 0 {
            break;
        }
        downloaded += n as u64;
        ensure!(
            downloaded <= expected,
            "Update archive exceeded size limit"
        );
        hasher.update(&buffer[..n]);
        temp.write_all(&buffer[..n])
            .context("Writing update archive")?;
        if last_emit.elapsed() >= Duration::from_millis(100) {
            emit_progress(
                app,
                "downloading",
                format!("Downloading VODKA v{}…", info.latest_version),
                downloaded,
                total,
            );
            last_emit = Instant::now();
        }
    }
    ensure!(downloaded == expected, "Release size differs from the published metadata");
    temp.flush().context("Flushing update archive")?;
    temp.as_file_mut().seek(SeekFrom::Start(0))?;

    emit_progress(
        app,
        "verifying",
        "Verifying SHA-256 checksum…",
        downloaded,
        total,
    );
    let actual_hash = format!("{:x}", hasher.finalize());
    ensure!(
        actual_hash == info.zip_sha256,
        "SHA-256 mismatch for {ASSET_NAME}"
    );

    Ok(temp)
}

// Restrict shader-pack extraction to an explicit safe allowlist of current and
// planned plain-text declaration extensions (never a denylist that could miss
// shell-handled formats like .msc/.sct/.msix). shader_inventory also requires
// a nonempty, matching DXIL in the same ZIP.
fn update_shader_name(name: &str) -> bool {
    let Some(ext) = crate::pcsetup::shaders::shader_extension(name) else {
        return false;
    };
    !name.bytes().any(|b| b.is_ascii_uppercase())
        && matches!(
            ext,
            "dxil"
                | "views"
                | "interface"
                | "cbvs"
                | "srvs"
                | "tsrvs"
                | "tuavs"
                | "uavs"
                | "samplers"
                | "roots"
                | "bindings"
                | "meta"
                | "manifest"
                | "json"
                | "toml"
                | "txt"
                | "cfg"
        )
}

/// Relative path allowed to be extracted from a VODKA release archive.
/// Never touches `data/`, `cache/`, runtime DLL folders, `launcher-config.json`, or game files.
fn allowed_release_entry(raw: &str) -> Option<PathBuf> {
    let normalized = raw.replace('\\', "/");
    let trimmed = normalized.trim_start_matches("./");
    if trimmed.split('/').any(|p| p.is_empty() || p == "." || p == "..") {
        return None;
    }
    let path = Path::new(trimmed);
    let mut clean = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Normal(part) => clean.push(part),
            _ => return None,
        }
    }
    let mut iter = clean.components();
    let first = iter.next()?.as_os_str().to_str()?;
    let second = iter.next();
    match (first, second) {
        (
            "vodka.exe" | "larp.exe" | "vodka-launcher.exe" | "LICENSE" | "README.md"
            | "CHANGELOG.md" | "Check-Running.ps1" | "Verify-Portable.ps1" | "SHA256SUMS.txt"
            | "START-RU.txt",
            None,
        ) => Some(clean),
        ("linux", Some(file))
            if iter.next().is_none()
                && matches!(file.as_os_str().to_str()?, "setup.sh" | "run.sh" | "common.sh" | "README.md") =>
        {
            Some(clean)
        }
        ("scripts", Some(file)) if file.as_os_str() == "get-runtimes.ps1" && iter.next().is_none() => Some(clean),
        ("docs", Some(file)) if iter.next().is_none() && matches!(
            file.as_os_str().to_str()?, "BUILD-GNU.txt" | "release-rtx-ru.md"
        ) => Some(clean),
        ("tools", Some(dir)) if dir.as_os_str() == "benchmark" && matches!(
            iter.next()?.as_os_str().to_str()?, "README-RU.txt" | "Compare-Frames.html" | "compare.py"
        ) && iter.next().is_none() => Some(clean),
        ("licenses", Some(file)) if iter.next().is_none() && matches!(
            file.as_os_str().to_str()?, "D3D12MA-LICENSE.txt" | "D3D12MA-NOTICES.txt"
                | "VI-Ultrawide-CREDITS.txt" | "Archivo-OFL.txt" | "DEPENDENCIES.txt"
                | "GCC-runtime.txt" | "MinGW-w64.txt" | "Opus-COPYING.txt"
                | "WebView2-LICENSE.txt" | "libdeflate-COPYING.txt"
        ) => Some(clean),
        ("shader-replace", Some(file)) => {
            let name = file.as_os_str().to_str()?;
            if name == "nvidia-od" {
                let nested = iter.next()?.as_os_str().to_str()?;
                if Path::new(crate::pcsetup::SHADOW_OD).file_name()? != nested {
                    return None;
                }
            } else if !update_shader_name(name) {
                return None;
            }
            iter.next().is_none().then_some(clean)
        }
        _ => None,
    }
}

// Inspect the incoming release, never the running launcher's list: rollback
// and forward updates legitimately have different shader sets. Do not let
// the extraction allowlist silently discard a new kind of declaration.
fn shader_inventory(file: File) -> Result<BTreeSet<PathBuf>> {
    let mut archive = ZipArchive::new(file)?;
    let mut names = BTreeSet::new();
    for i in 0..archive.len() {
        let member = archive.by_index_raw(i)?;
        let name = member.name().replace('\\', "/");
        let name = name.trim_start_matches("./");
        if member.is_dir() || !name.starts_with("shader-replace/") {
            continue;
        }
        let path = allowed_release_entry(name)
            .with_context(|| format!("Unsupported shader file {name}. Extract the complete release manually."))?;
        let rel = path.strip_prefix("shader-replace")?;
        ensure!(member.size() != 0 && name == name.to_ascii_lowercase(), "Invalid shader file {name}");
        names.insert(rel.to_owned());
    }
    ensure!(!names.is_empty(), "Release is missing shader-replace");
    for name in &names {
        let dxil = Path::new(name.file_name().context("Missing shader name")?).with_extension("dxil");
        ensure!(names.contains(&dxil), "Orphaned shader file {}", name.display());
    }
    Ok(names)
}

// As in install::Journal, restoring must not clobber a file that arrived
// during restart. Use a rename on Windows, including on non-NTFS volumes.
fn restore_shader(saved: &Path, dest: &Path) -> Result<()> {
    #[cfg(windows)]
    {
        use windows::{Win32::Storage::FileSystem::MoveFileW, core::HSTRING};
        // SAFETY: both nul-terminated path strings live until the call returns.
        unsafe { MoveFileW(&HSTRING::from(saved.as_os_str()), &HSTRING::from(dest.as_os_str())) }?;
    }
    #[cfg(not(windows))]
    fs::hard_link(saved, dest)?;
    Ok(())
}

// The installation journal has already retired known release files. Move
// remaining pack-shaped files from other versions/forks out of the search
// path, including a no-longer-shipped -Od variant. Keep unknown user files
// recoverable. Failure here or in restart also rolls back the outer journal.
fn restart_with_clean_pack(
    root: &Path,
    incoming: &BTreeSet<PathBuf>,
    restart: impl FnOnce() -> Result<()>,
) -> Result<()> {
    let dir = root.join("shader-replace");
    let mut stale = Vec::new();
    for entry in fs::read_dir(&dir)? {
        let entry = entry?;
        let rel = PathBuf::from(entry.file_name());
        let lower = rel.to_string_lossy().to_ascii_lowercase();
        if !incoming.contains(Path::new(&lower))
            && (crate::pcsetup::release_shader_name(&lower)
                || rel.to_str().is_some_and(update_shader_name)
                || lower == ".shader-pack-version")
            && entry.file_type()?.is_file()
        {
            stale.push(rel);
        }
    }
    let od = Path::new(crate::pcsetup::SHADOW_OD);
    if !incoming.contains(od) {
        let parent = dir.join("nvidia-od");
        if parent.try_exists()? {
            let meta = fs::symlink_metadata(&parent)?;
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                ensure!(meta.file_attributes() & 0x400 == 0, "Linked nvidia-od directory");
            }
            ensure!(meta.is_dir(), "Invalid nvidia-od directory");
            if dir.join(od).try_exists()? && fs::symlink_metadata(dir.join(od))?.is_file() {
                stale.push(od.to_owned());
            }
        }
    }
    if stale.is_empty() {
        return restart();
    }
    let backup = tempfile::Builder::new().prefix("vodka-previous-shaders-").tempdir_in(root)?;
    if stale.iter().any(|p| p == od) {
        fs::create_dir(backup.path().join("nvidia-od"))?;
    }
    let mut moved = Vec::new();
    let result = (|| {
        for rel in &stale {
            fs::rename(dir.join(rel), backup.path().join(rel))
                .with_context(|| format!("Moving stale shader {}", rel.display()))?;
            moved.push(rel);
        }
        restart()
    })();
    if let Err(error) = result {
        let mut failed = false;
        for rel in moved.into_iter().rev() {
            let saved = backup.path().join(rel);
            // Never overwrite an intervening file during recovery.
            if restore_shader(&saved, &dir.join(rel)).is_err() {
                failed = true;
            }
        }
        if failed {
            bail!("{error:#}. Previous shaders retained in {}", backup.keep().display());
        }
        return Err(error);
    }
    let _ = backup.keep();
    Ok(())
}

#[cfg(test)]
fn apply_archive(archive_file: File, install_dir: &Path) -> Result<(Option<Vec<u8>>, bool)> {
    let package = install::unpack(archive_file, None)?;
    install::apply(package, install_dir, None, |_| Ok(()))
}

// Claim either shutdown or the file transaction under one lock. A separate
// "busy" flag checked only by CloseRequested would race a finishing download.
// The UI thread never waits while the installer is modifying/restoring files.
#[derive(Default)]
struct CloseGate(std::sync::Mutex<bool>);

impl CloseGate {
    fn begin_close(&self) -> bool {
        match self.0.try_lock() {
            Ok(mut closing) => {
                *closing = true;
                true
            }
            Err(std::sync::TryLockError::WouldBlock) => false,
            Err(std::sync::TryLockError::Poisoned(_)) => true,
        }
    }

    fn begin_install(&self) -> Result<std::sync::MutexGuard<'_, bool>> {
        let closing = self.0.try_lock().map_err(|_| anyhow!("Another update is in progress"))?;
        ensure!(!*closing, "VODKA is closing");
        Ok(closing)
    }
}

static CLOSE_GATE: CloseGate = CloseGate(std::sync::Mutex::new(false));

pub(crate) fn begin_file_transaction() -> Result<std::sync::MutexGuard<'static, bool>> {
    CLOSE_GATE.begin_install()
}

pub fn begin_close() -> bool {
    CLOSE_GATE.begin_close()
}

// Forward validation and portable relaunch adapted from pLexiiCoGrapher's #1394.
struct UpdateTarget<'a> {
    base: &'a Path,
    current: &'a Path,
    selected: &'a Path,
    rollback: Option<&'a str>,
}

impl UpdateTarget<'_> {
    fn root(&self) -> Result<PathBuf> {
        let dir = if self.rollback.is_some() {
            install::rollback_root(self.base, self.current, self.selected)?
        } else {
            let exe = if self.selected.as_os_str().is_empty() {
                self.current
            } else {
                ensure!(
                    self.selected.file_name().is_some_and(|name| {
                        name.eq_ignore_ascii_case("vodka.exe") || name.eq_ignore_ascii_case("larp.exe")
                    }),
                    "Select the VODKA executable (vodka.exe)"
                );
                crate::config::validate_path("larpExe", self.selected)?;
                self.selected
            };
            exe.parent()
                .filter(|dir| dir.is_absolute() && dir.is_dir())
                .context("Could not determine VODKA install directory")?
                .to_owned()
        };
        Ok(dir.canonicalize()?)
    }

    // A configured core in another launcher (e.g. Americas Launcher) may
    // be used to play but must not authorize installing this distribution there.
    fn standalone_root(&self) -> Result<PathBuf> {
        let root = self.root()?;
        let launcher = root.join("vodka-launcher.exe");
        let core = root.join("vodka.exe");
        const SELECT: &str = "Select the bundled vodka.exe next to this launcher before updating.";
        ensure!(self.current.parent().is_some_and(|p| p.canonicalize().ok().as_ref() == Some(&root)), SELECT);
        ensure!(self.current.file_name().is_some_and(|n| n.eq_ignore_ascii_case("vodka-launcher.exe"))
            && self.current.canonicalize()? == launcher.canonicalize()?, SELECT);
        if !self.selected.as_os_str().is_empty() {
            ensure!(self.selected.file_name().is_some_and(|n| n.eq_ignore_ascii_case("vodka.exe"))
                && !install::linked(&fs::symlink_metadata(self.selected)?)
                && self.selected.canonicalize()? == core.canonicalize()?, SELECT);
        }
        // The pre-split launchers use the original edition's app-config ID
        // and can inherit its paths (or a legacy F: directory) when started
        // without portable mode. Never take that path silently on rollback.
        #[cfg(any(windows, test))]
        if self.rollback.is_some_and(crate::instance::legacy_version) {
            ensure!(
                crate::portable_directory(&root)
                    && same_file::is_same_file(self.base, &root).unwrap_or(false),
                "The older launcher would open a different profile. Extract the complete older release ZIP into a separate folder instead."
            );
        }
        let read = |file: &Path| -> Result<Vec<u8>> {
            let metadata = fs::symlink_metadata(file)?;
            ensure!(!install::linked(&metadata) && metadata.is_file()
                && metadata.len() <= MAX_RELEASE_MEMBER, "Expected a regular VODKA executable");
            let mut bytes = Vec::new();
            File::open(file)?.take(MAX_RELEASE_MEMBER + 1).read_to_end(&mut bytes)?;
            ensure!(bytes.len() as u64 == metadata.len(), "VODKA executable changed");
            Ok(bytes)
        };
        history::verify_pair(&format!("v{CURRENT_VERSION}"), &read(&core)?, &read(&launcher)?)
            .context("The installed files are not a matching VODKA NVIDIA pair")?;
        Ok(root)
    }

    fn apply(
        &self,
        original_root: &Path,
        package: install::Package,
        before_install: impl FnOnce() -> Result<()>,
        launch: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<()> {
        // A different user's portable launcher can share either directory.
        // Do not make or prune backups before winning the installation lease.
        let _installation = crate::instance::lock_install_pair(original_root, self.current)?;
        // Recheck the runner and any saved rollback selection after download.
        // A junction may now resolve to a different, equally valid install.
        ensure!(
            self.root()? == original_root,
            "Could not determine VODKA install directory"
        );
        if package.paired {
            ensure!(self.standalone_root()? == original_root, "Installation changed during download");
        }
        before_install()?;
        install::apply(package, original_root, Some(self.current), |_| {
            // The journal replaces this exact executable too. Relaunch it so
            // portable paths and renamed launchers retain their .old cleanup.
            // Only its bootstrap may migrate legacy settings.
            launch(self.current)
        })?;
        Ok(())
    }
}

// Both GNU launchers import this DLL at process startup. A clean MSVC install
// has no reason to carry it, and bootstrap DLLs are never updater-managed.
fn hold_legacy_loader(root: &Path, tag: &str) -> Result<Option<File>> {
    if !matches!(tag, "v0.8.0" | "v0.8.1") {
        return Ok(None);
    }
    const SIZE: u64 = 160_880;
    const SHA256: &str = "86545b66cdb0603bc26b626fb9ad610cb6e71f28d468f5ea66df23b03dda96d5";
    const HELP: &str = "Rollback requires the original WebView2Loader.dll. Extract the complete older release ZIP into a new folder instead.";
    let path = root.join("WebView2Loader.dll");
    let meta = fs::symlink_metadata(&path).context(HELP)?;
    ensure!(meta.is_file() && !install::linked(&meta) && meta.len() == SIZE, HELP);
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // Allow loading but not replacing the checked DLL until restart.
        options.share_mode(1); // FILE_SHARE_READ
    }
    let file = options.open(path).context(HELP)?;
    let mut digest = Sha256::new();
    let read = std::io::copy(&mut (&file).take(SIZE + 1), &mut digest).context(HELP)?;
    ensure!(read == SIZE && format!("{:x}", digest.finalize()) == SHA256, HELP);
    Ok(Some(file))
}

/// Resolve the selected tag again on the pinned NVIDIA channel.
pub fn install_and_restart(app: &AppHandle, base: &Path, core_exe: &Path, tag: &str) -> Result<UpdateInfo> {
    // Never use /latest here: it can change while the confirmation dialog is open.
    let info = history::selected_release(tag)?;

    let current_exe = std::env::current_exe().context("Locating current launcher executable")?;
    let target = UpdateTarget {
        base,
        current: &current_exe,
        selected: core_exe,
        rollback: (!info.update_available).then_some(tag),
    };
    let install_dir = target.standalone_root()?;
    let _legacy_loader = hold_legacy_loader(&install_dir, tag)?;

    let client = http_client(Duration::from_secs(300))?;
    let temp = download_verified_zip(app, &client, &info, &install_dir)?;
    let shaders = shader_inventory(temp.reopen()?)?;
    let archive = temp.reopen().context("Reopening downloaded update archive")?;
    let package = install::unpack(archive, Some(tag))?;

    let rollback_owner = crate::instance::rollback_owner(app, tag)?;
    let transaction = begin_file_transaction()?;
    target.apply(
        &install_dir,
        package,
        || {
            emit_progress(
                app,
                "installing",
                format!("Installing VODKA v{}…", info.latest_version),
                0,
                None,
            );
            let backup = crate::save_import::before_update(base, &info.latest_version)
                .context("Backing up saves before installing the update")?;
            if backup == crate::save_import::UpdateBackup::SkippedLink {
                let warning = "Installing update without a save backup: the save folder is linked.";
                eprintln!("{warning}");
                emit_progress(app, "installing", warning, 0, None);
            }
            Ok(())
        },
        |exe| {
            emit_progress(
                app,
                "restarting",
                format!("Installed v{} - restarting VODKA...", info.latest_version),
                0,
                None,
            );
            restart_with_clean_pack(&install_dir, &shaders, || {
                crate::instance::restart(app, exe, rollback_owner.as_ref())
            })
        },
    )?;
    drop(transaction);
    app.exit(0);
    Ok(info)
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_legacy_rollbacks_require_the_exact_existing_loader() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("WebView2Loader.dll");
        for tag in ["v0.8.2", "v0.8.3", "v0.8.4", "v0.8.10", "v0.9.0"] {
            assert!(hold_legacy_loader(dir.path(), tag).unwrap().is_none());
        }
        for tag in ["v0.8.0", "v0.8.1"] {
            let error = hold_legacy_loader(dir.path(), tag).unwrap_err();
            assert!(error.to_string().contains("WebView2Loader.dll"));
            assert!(!path.exists());
        }
        let wrong = vec![0u8; 160_880];
        fs::write(&path, &wrong).unwrap();
        for tag in ["v0.8.0", "v0.8.1"] {
            assert!(hold_legacy_loader(dir.path(), tag).is_err());
        }
        assert_eq!(fs::read(path).unwrap(), wrong);
    }

    #[test]
    fn cleanup_leaves_unrelated_backups_and_runners_untouched() {
        let folder = tempfile::tempdir().unwrap();
        let old = folder.path().join("vodka-launcher.exe.old");
        let runner = b"MZ...VODKA-BUILD-ID:123456789abc-20261212000000;";
        for data in [b"manual backup".as_slice(), runner.as_slice()] {
            fs::write(&old, data).unwrap();
            cleanup_backup(&old);
            assert_eq!(fs::read(&old).unwrap(), data);
        }
        let mut own = history::fixture_exe(true, "v0.8.0");
        own.extend_from_slice(b"launcher-config.json");
        let mut unrelated = own.clone();
        let marker = unrelated.windows(9).position(|s| s == b"RainCherb").unwrap();
        unrelated[marker] = b'Z';
        fs::write(&old, &unrelated).unwrap();
        cleanup_backup(&old);
        assert_eq!(fs::read(&old).unwrap(), unrelated);
        fs::write(&old, own).unwrap();
        cleanup_backup(&old);
        assert!(!old.exists());
    }

    #[test]
    fn closing_during_a_download_prevents_late_installation() {
        let gate = CloseGate::default();
        assert!(gate.begin_close());
        assert!(gate.begin_install().is_err());
    }

    #[test]
    fn close_is_blocked_through_install_and_restore_but_released_on_error() {
        let gate = CloseGate::default();
        let failed = (|| -> Result<()> {
            let _guard = gate.begin_install()?;
            assert!(!gate.begin_close());
            assert!(gate.begin_install().is_err());
            assert!(!gate.begin_close());
            bail!("install failure")
        })();
        assert!(failed.is_err());
        assert!(gate.begin_close());
    }

    #[test]
    fn portable_zip_only_updates_known_linux_helpers() {
        for name in ["setup.sh", "run.sh", "common.sh", "README.md"] {
            assert!(super::allowed_release_entry(&format!("linux/{name}")).is_some());
        }
        for path in ["linux/build.sh", "linux/local.env", "linux/run.sh/extra", "linux/../run.sh"] {
            assert!(super::allowed_release_entry(path).is_none());
        }
    }

    #[test]
    fn release_allowlist_excludes_win32_aliases() {
        for path in [
            "vodka.exe.",
            "vodka-launcher.exe ",
            "scripts/get-runtimes.ps1:stream",
            "scripts./get-runtimes.ps1",
            "scripts/get-runtimes.ps1.",
            "scripts/NUL",
            "licenses/CONOUT$",
            "scripts/COM1.txt",
            "scripts/.. /vodka.exe",
            "shader-replace/0123456789abcdef.pixel.dxil ",
            "shader-replace/LPT9.dxil",
            "shader-replace/0123456789abcdef.pixel.dxil::$DATA",
            "shader-replace/nvidia-od./191ecaed66eea3b1.compute.dxil",
        ] {
            assert!(allowed_release_entry(path).is_none(), "{path:?}");
        }
        assert!(allowed_release_entry(r".\scripts\get-runtimes.ps1").is_some());
    }

    use super::*;
    use zip::write::SimpleFileOptions;

    fn update_package() -> install::Package {
        let mut zip = zip::ZipWriter::new(tempfile::tempfile().unwrap());
        for name in ["vodka.exe", "vodka-launcher.exe"] {
            zip.start_file(name, SimpleFileOptions::default()).unwrap();
            zip.write_all(b"replacement").unwrap();
        }
        install::unpack(zip.finish().unwrap(), None).unwrap()
    }

    #[test]
    fn update_target_rejects_invalid_or_changed_runners_before_writes() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let current = base.join("launcher.exe");
        let runner = base.join("vodka.exe");
        let other = base.join("other");
        fs::create_dir(&other).unwrap();
        fs::write(&current, b"launcher").unwrap();
        fs::write(&runner, b"original").unwrap();
        fs::write(other.join("game.exe"), b"unrelated").unwrap();
        let target = UpdateTarget { base, current: &current, selected: &runner, rollback: None };
        for path in [
            other.clone(),
            other.join("game.exe"),
            other.join("larp.exe"),
            "vodka.exe".into(),
        ] {
            assert!(UpdateTarget { selected: &path, ..target }.root().is_err());
        }
        let root = target.root().unwrap();
        assert_eq!(root, base.canonicalize().unwrap());
        // A valid runner in a different directory cannot authorize the original destination.
        let changed = other.join("vodka.exe");
        fs::write(&changed, b"other").unwrap();
        let redirected = UpdateTarget { selected: &changed, ..target };
        assert!(redirected.apply(&root, update_package(), || panic!(), |_| panic!()).is_err());
        // Even an unchanged directory loses rollback authorization if the
        // saved external selection disappears while downloading.
        let config = base.join("launcher-config.json");
        let saved = serde_json::json!({"paths": {"larpExe": changed}});
        fs::write(&config, saved.to_string()).unwrap();
        let rollback = UpdateTarget { rollback: Some("v0.8.4"), ..redirected };
        let external = rollback.root().unwrap();
        fs::remove_file(&config).unwrap();
        assert!(rollback.apply(&external, update_package(), || panic!(), |_| panic!()).is_err());
        assert_eq!(fs::read(&changed).unwrap(), b"other");
        assert_eq!(fs::read(&runner).unwrap(), b"original");
        fs::remove_file(&runner).unwrap();
        assert!(target.apply(&root, update_package(), || panic!(), |_| panic!()).is_err());
        assert!(!runner.exists());
        fs::create_dir(&runner).unwrap();
        assert!(target.root().is_err());
        assert_eq!(fs::read(&current).unwrap(), b"launcher");
        assert!(!base.join("vodka-launcher.exe").exists());
    }

    #[test]
    fn v086_update_checks_lease_before_backup_and_keeps_it_through_restart() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let current = base.join("launcher.exe");
        let runtime = base.join("runtime");
        fs::create_dir(&runtime).unwrap();
        let core = runtime.join("vodka.exe");
        fs::write(&current, b"launcher").unwrap();
        fs::write(&core, b"core").unwrap();
        let target = UpdateTarget { base, current: &current, selected: &core, rollback: None };
        let root = target.root().unwrap();
        for busy in [base, runtime.as_path()] {
            let _playing = crate::instance::lock_install(busy).unwrap();
            let error = target.apply(
                &root,
                update_package(),
                || panic!("backed up saves while the installation was busy"),
                |_| panic!("restarted"),
            ).unwrap_err();
            assert!(error.to_string().contains("already in use"));
            assert_eq!(fs::read(&current).unwrap(), b"launcher");
            assert_eq!(fs::read(&core).unwrap(), b"core");
        }
        let still_locked = || {
            assert!(crate::instance::lock_install(base).is_err());
            assert!(crate::instance::lock_install(&runtime).is_err());
        };
        let error = target.apply(
            &root, update_package(), || {
                still_locked();
                bail!("save backup failed")
            },
            |_| panic!("restarted after backup failed"),
        ).unwrap_err();
        assert_eq!(error.to_string(), "save backup failed");
        assert_eq!(fs::read(&current).unwrap(), b"launcher");
        assert_eq!(fs::read(&core).unwrap(), b"core");
        target.apply(
            &root, update_package(), || {
                still_locked();
                assert_eq!(fs::read(&core).unwrap(), b"core");
                Ok(())
            },
            |_| {
                still_locked();
                assert_eq!(fs::read(&core).unwrap(), b"replacement");
                Ok(())
            },
        ).unwrap();
        assert!(crate::instance::lock_install(&runtime).is_ok());
    }

    #[test]
    fn v086_legacy_rollback_refuses_to_change_profile() {
        let install = tempfile::tempdir().unwrap();
        let app_config = tempfile::tempdir().unwrap();
        let root = install.path().canonicalize().unwrap();
        let core = root.join("vodka.exe");
        let current = root.join("vodka-launcher.exe");
        let tag = format!("v{CURRENT_VERSION}");
        for (path, launcher) in [(&current, true), (&core, false)] {
            fs::write(path, history::fixture_exe(launcher, &tag)).unwrap();
        }
        let target = UpdateTarget {
            base: app_config.path(),
            current: &current,
            selected: Path::new(""),
            rollback: Some("v0.8.4"),
        };
        let preflight = |target: UpdateTarget<'_>| {
            assert!(target.standalone_root().unwrap_err().to_string()
                .contains("different profile"));
        };
        preflight(UpdateTarget { ..target });
        fs::write(root.join("vodka-portable.txt"), b"").unwrap();
        // A marker added while we run does not change our already opened base.
        preflight(UpdateTarget { ..target });
        // v0.8.5 uses the same profile ID and can use this non-portable base.
        assert_eq!(
            UpdateTarget { rollback: Some("v0.8.5"), ..target }.standalone_root().unwrap(),
            root
        );
        assert_eq!(
            UpdateTarget { base: &root, ..target }.standalone_root().unwrap(),
            root
        );
    }

    #[test]
    fn update_target_empty_selection_keeps_renamed_launcher_on_update_and_rollback() {
        for rollback in [None, Some("v0.8.4")] {
            let dir = tempfile::tempdir().unwrap();
            let base = dir.path();
            let current = base.join("renamed.exe");
            fs::write(&current, b"launcher").unwrap();
            if rollback.is_some() {
                fs::write(base.join("vodka.exe"), b"original").unwrap();
            }
            let target = UpdateTarget { base, current: &current, selected: Path::new(""), rollback };
            let root = target.root().unwrap();
            target.apply(&root, update_package(), || Ok(()), |exe| {
                assert_eq!(exe, current);
                assert_eq!(fs::read(append_suffix(exe, ".old")).unwrap(), b"launcher");
                assert_eq!(fs::read(exe).unwrap(), b"replacement");
                Ok(())
            }).unwrap();
            assert_eq!(fs::read(base.join("vodka.exe")).unwrap(), b"replacement");
            assert_eq!(fs::read(base.join("vodka-launcher.exe")).unwrap(), b"replacement");
            assert!(!base.join("launcher-config.json").exists());
        }
    }

    #[test]
    fn update_target_portable_restart_leaves_legacy_config_to_bootstrap() {
        for saved in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let base = dir.path();
            let current = base.join("portable.exe");
            let config = base.join("launcher-config.json");
            let runner = base.join("separate/larp.exe");
            let core = runner.with_file_name("vodka.exe");
            let launcher = runner.with_file_name("vodka-launcher.exe");
            fs::create_dir(base.join("separate")).unwrap();
            fs::write(&runner, b"legacy").unwrap();
            fs::write(&current, b"portable").unwrap();
            fs::write(&launcher, b"old launcher").unwrap();
            let mut before = b"\xef\xbb\xbf".to_vec();
            serde_json::to_writer(&mut before, &serde_json::json!({
                "paths": {"larpExe": runner}, "futureSetting": true
            })).unwrap();
            if saved {
                fs::write(&config, &before).unwrap();
            }
            let unchanged = || {
                if saved {
                    assert_eq!(fs::read(&config).unwrap(), before);
                } else {
                    assert!(!config.try_exists().unwrap());
                }
            };
            let target = UpdateTarget { base, current: &current, selected: &runner, rollback: None };
            let root = target.root().unwrap();
            let restart = |exe: &Path| {
                assert_eq!(exe, current);
                assert_eq!(fs::read(exe).unwrap(), b"replacement");
                assert_eq!(fs::read(&core).unwrap(), b"replacement");
                unchanged();
                bail!("synthetic launch failure")
            };
            let error = target.apply(&root, update_package(), || Ok(()), restart).unwrap_err();
            assert_eq!(error.to_string(), "synthetic launch failure");
            unchanged();
            assert!(!core.exists());
            assert_eq!(fs::read(&runner).unwrap(), b"legacy");
            assert_eq!(fs::read(&current).unwrap(), b"portable");
            assert_eq!(fs::read(&launcher).unwrap(), b"old launcher");
            assert!(!append_suffix(&current, ".old").exists());
            target.apply(&root, update_package(), || Ok(()), |exe| {
                assert_eq!(exe, current);
                Ok(())
            }).unwrap();
            unchanged();
        }
    }

    #[test]
    fn semver_ordering_handles_v_prefix_and_prereleases() {
        assert!(is_newer("0.1.1", "0.2.0"));
        assert!(is_newer("0.1.1", "v0.2.0"));
        assert!(is_newer("0.2.9", "0.2.10"));
        assert!(is_newer("0.2.0-beta.1", "0.2.0"));
        assert!(!is_newer("0.2.0", "0.2.0"));
        assert!(!is_newer("0.2.0", "0.1.9"));
        assert!(!is_newer("0.2.0", "0.2.0-rc.1"));
        assert!(!is_newer("0.2.0", "not-a-version"));
    }

    #[test]
    fn prerelease_numbers_compare_by_value() {
        assert!(is_newer("0.6.0-beta.2", "0.6.0-beta.10"));
        assert!(!is_newer("0.6.0-beta.10", "0.6.0-beta.2"));
        assert!(is_newer("0.6.0-rc.9", "0.6.0-rc.11"));
        assert!(is_newer("1.0.0-1", "1.0.0-2"));
        assert!(is_newer("1.0.0-9", "1.0.0-10"));
        assert!(!is_newer("0.6.0-beta.10", "0.6.0-beta.10"));
        // Longer than u64 can hold: still compared by value, no overflow.
        assert!(is_newer(
            "1.0.0-alpha.99999999999999999999998",
            "1.0.0-alpha.99999999999999999999999"
        ));
    }

    #[test]
    fn prerelease_ordering_follows_semver_spec_example() {
        // The precedence chain from SemVer 2.0.0, section 11.4.
        let chain = [
            "1.0.0-alpha",
            "1.0.0-alpha.1",
            "1.0.0-alpha.beta",
            "1.0.0-beta",
            "1.0.0-beta.2",
            "1.0.0-beta.11",
            "1.0.0-rc.1",
            "1.0.0",
        ];
        for (i, older) in chain.iter().enumerate() {
            for newer in &chain[i + 1..] {
                assert!(
                    is_newer(older, newer),
                    "{newer} should be newer than {older}"
                );
                assert!(
                    !is_newer(newer, older),
                    "{older} should not be newer than {newer}"
                );
            }
        }
    }

    #[test]
    fn build_metadata_is_ignored_for_ordering() {
        assert!(!is_newer("0.6.0", "0.6.0+build.5"));
        assert!(!is_newer("0.6.0+build.5", "0.6.0"));
        assert!(is_newer("0.6.0-beta.2+abc", "0.6.0-beta.10+abc"));
        assert!(is_newer("0.5.5+win64", "v0.6.0"));
    }

    #[test]
    fn parses_sha256sums_lines() {
        let hash = "6d8e088e9e26c112fccf49f4655b974637f537947412da59fe8942ec71a720ae";
        let text = format!("# release sums\n{hash}  vodka-win64.zip\n");
        assert_eq!(parse_checksum(&text, ASSET_NAME).as_deref(), Some(hash));
        let star = format!("{} *vodka-win64.zip\n", hash.to_uppercase());
        assert_eq!(parse_checksum(&star, ASSET_NAME).as_deref(), Some(hash));
        assert_eq!(parse_checksum("badhash  vodka-win64.zip", ASSET_NAME), None);
    }

    #[test]
    fn incomplete_release_does_not_touch_installed_files() {
        for (core, launcher) in [
            (None, Some("launcher")),
            (Some(""), Some("launcher")),
            (Some("new"), Some("")),
            (Some("new"), None),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let exe = dir.path().join("vodka.exe");
            let readme = dir.path().join("README.md");
            fs::write(&exe, b"installed").unwrap();
            fs::write(&readme, b"original").unwrap();
            let zip = tempfile::tempfile().unwrap();
            let mut writer = zip::ZipWriter::new(zip);
            let options = SimpleFileOptions::default();
            writer.start_file("README.md", options).unwrap();
            writer.write_all(b"update").unwrap();
            if let Some(bytes) = launcher {
                writer.start_file("vodka-launcher.exe", options).unwrap();
                writer.write_all(bytes.as_bytes()).unwrap();
            }
            if let Some(bytes) = core {
                writer.start_file("vodka.exe", options).unwrap();
                writer.write_all(bytes.as_bytes()).unwrap();
            }
            assert!(apply_archive(writer.finish().unwrap(), dir.path()).is_err());
            assert_eq!(fs::read(&exe).unwrap(), b"installed");
            assert_eq!(fs::read(&readme).unwrap(), b"original");
        }
    }

    #[test]
    fn corrupt_late_zip_member_leaves_the_installed_release_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let core = dir.path().join("vodka.exe");
        fs::write(&core, b"installed").unwrap();
        let mut writer = zip::ZipWriter::new(tempfile::tempfile().unwrap());
        let options =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        for name in [
            "vodka.exe",
            "vodka-launcher.exe",
            "scripts/get-runtimes.ps1",
        ] {
            writer.start_file(name, options).unwrap();
            writer.write_all(b"complete").unwrap();
        }
        let mut zip = ZipArchive::new(writer.finish().unwrap()).unwrap();
        let offset = zip.by_index(2).unwrap().data_start();
        let mut file = zip.into_inner();
        file.seek(SeekFrom::Start(offset)).unwrap();
        file.write_all(b"partial").unwrap();
        let err = apply_archive(file, dir.path()).unwrap_err();
        assert!(err.to_string().contains("get-runtimes.ps1"));
        assert_eq!(fs::read(core).unwrap(), b"installed");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn legacy_core_archive_still_installs() {
        let dir = tempfile::tempdir().unwrap();
        let mut writer = zip::ZipWriter::new(tempfile::tempfile().unwrap());
        writer.start_file("larp.exe", SimpleFileOptions::default()).unwrap();
        writer.write_all(b"legacy").unwrap();
        let (launcher, migrated) = apply_archive(writer.finish().unwrap(), dir.path()).unwrap();
        assert!(launcher.is_none() && !migrated);
        assert_eq!(fs::read(dir.path().join("larp.exe")).unwrap(), b"legacy");
    }

    #[test]
    fn incoming_inventory_rejects_orphaned_empty_and_unsupported_shader_members() {
        let inventory = |names: &[&str], bytes: &[u8]| {
            let mut zip = zip::ZipWriter::new(tempfile::tempfile().unwrap());
            for name in names {
                zip.start_file(format!("shader-replace/{name}"), SimpleFileOptions::default()).unwrap();
                zip.write_all(bytes).unwrap();
            }
            shader_inventory(zip.finish().unwrap())
        };
        let shader = "191ecaed66eea3b1.compute.dxil";
        let sidecar = "191ecaed66eea3b1.compute.views";
        let od = crate::pcsetup::SHADOW_OD;
        assert!(inventory(&[], b"").is_err());
        assert!(inventory(&[shader], b"").is_err());
        assert!(inventory(&[sidecar], b"view").is_err());
        assert!(inventory(&[od], b"guard").is_err());
        assert!(inventory(&[shader, "191ecaed66eea3b1.compute.new"], b"data").is_err());
        let future = "191ecaed66eea3b1.compute.samplers";
        assert!(inventory(&[future], b"data").is_err());
        assert!(inventory(&[shader, "191ecaed66eea3b1.pixel.meta"], b"data").is_err());
        assert_eq!(inventory(&[shader, future], b"data").unwrap().len(), 2);
        assert_eq!(inventory(&[od, sidecar, shader], b"data").unwrap().len(), 3);
    }

    #[test]
    fn future_sidecars_keep_the_strict_audit_and_reject_unsafe_names() {
        assert!(!crate::pcsetup::release_shader_name("0123456789abcdef.compute.meta"));
        for ext in [
            "bak", "tmp", "old", "new", "exe", "dll", "bat", "cmd", "lnk", "vbs", "scr",
            "com", "msi", "pif", "reg", "sh", "py", "js", "ps1", "hlsl", "dxil.bak",
            "a", "abcdefghijklm", "meta2", "Meta", "meta ", "meta::$DATA", "méta",
        ] {
            let path = format!("shader-replace/0123456789abcdef.compute.{ext}");
            assert!(allowed_release_entry(&path).is_none(), "{path}");
        }
        for name in [
            "0123456789ABCDEF.compute.meta", "0123456789abcdef.unknown.meta",
            "custom.compute.meta", "../0123456789abcdef.compute.meta",
            "nvidia-od/0123456789abcdef.compute.meta",
        ] {
            assert!(allowed_release_entry(&format!("shader-replace/{name}")).is_none(), "{name}");
        }
    }

    #[test]
    fn future_sidecars_install_roll_back_and_retire_with_the_incoming_pack() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let current = root.join("vodka-launcher.exe");
        fs::write(&current, b"launcher").unwrap();
        let shader = "shader-replace/0123456789abcdef.compute.dxil";
        let sidecar = "shader-replace/0123456789abcdef.compute.meta";
        let apply = |include: bool, fail: bool| {
            let mut zip = zip::ZipWriter::new(tempfile::tempfile().unwrap());
            for name in ["vodka-launcher.exe", "vodka.exe", shader]
                .into_iter()
                .chain(include.then_some(sidecar))
            {
                zip.start_file(name, SimpleFileOptions::default()).unwrap();
                zip.write_all(name.as_bytes()).unwrap();
            }
            let file = zip.finish().unwrap();
            let inventory = shader_inventory(file.try_clone().unwrap()).unwrap();
            let package = install::unpack(file, None).unwrap();
            install::apply(package, root, Some(&current), |_| {
                restart_with_clean_pack(root, &inventory, || {
                    assert_eq!(root.join(sidecar).exists(), include);
                    ensure!(!fail, "restart failed");
                    Ok(())
                })
            })
        };
        assert!(apply(true, true).unwrap_err().to_string().contains("restart failed"));
        assert!(!root.join(sidecar).exists());
        apply(true, false).unwrap();
        assert_eq!(fs::read(root.join(sidecar)).unwrap(), sidecar.as_bytes());
        fs::remove_file(append_suffix(&current, ".old")).unwrap();
        assert!(apply(false, true).unwrap_err().to_string().contains("restart failed"));
        assert_eq!(fs::read(root.join(sidecar)).unwrap(), sidecar.as_bytes());
        apply(false, false).unwrap();
        assert!(!root.join(sidecar).exists());
        assert!(root.join(shader).is_file());
    }

    #[test]
    fn restart_failure_restores_mixed_pack_then_retry_quarantines_only_stale_members() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let dir = root.join("shader-replace");
        fs::create_dir_all(dir.join("nvidia-od")).unwrap();
        let stale = [
            "0123456789abcdef.pixel.dxil",
            "0123456789abcdef.pixel.views",
            "2dc364df5d3278b8.compute.srvs",
            crate::pcsetup::SHADOW_OD,
            ".shader-pack-version",
        ];
        let current = root.join("vodka-launcher.exe");
        let new = "2dc364df5d3278b8.compute.dxil";
        for name in stale.into_iter().chain([new, "custom.dxil", "notes.txt"]) {
            fs::write(dir.join(name), name).unwrap();
        }
        fs::write(&current, b"original launcher").unwrap();
        fs::write(root.join("vodka.exe"), b"original core").unwrap();
        let attempt = |fail: bool| {
            let mut zip = zip::ZipWriter::new(tempfile::tempfile().unwrap());
            for name in ["vodka-launcher.exe", "vodka.exe", &format!("shader-replace/{new}")] {
                zip.start_file(name, SimpleFileOptions::default()).unwrap();
                zip.write_all(b"new").unwrap();
            }
            let file = zip.finish().unwrap();
            let inventory = shader_inventory(file.try_clone().unwrap()).unwrap();
            let package = install::unpack(file, None).unwrap();
            install::apply(package, root, Some(&current), |_| {
                restart_with_clean_pack(root, &inventory, || {
                    assert_eq!(fs::read(dir.join(new))?, b"new");
                    assert!(stale.iter().all(|name| !dir.join(name).exists()));
                    ensure!(!fail, "restart failed");
                    Ok(())
                })
            })
        };
        assert!(attempt(true).unwrap_err().to_string().contains("restart failed"));
        for name in stale.into_iter().chain([new]) {
            assert_eq!(fs::read(dir.join(name)).unwrap(), name.as_bytes());
        }
        assert_eq!(fs::read(root.join("vodka.exe")).unwrap(), b"original core");
        attempt(false).unwrap();
        assert!(stale.iter().all(|name| !dir.join(name).exists()));
        for name in ["custom.dxil", "notes.txt"] {
            assert_eq!(fs::read(dir.join(name)).unwrap(), name.as_bytes());
        }
        let backup = fs::read_dir(root).unwrap().flatten().find(|e| {
            e.file_name().to_string_lossy().starts_with("vodka-previous-shaders-")
        }).unwrap();
        assert_eq!(fs::read(backup.path().join(stale[0])).unwrap(), stale[0].as_bytes());
    }

    #[test]
    fn promoted_sidecars_install_restore_on_failure_and_retire_on_downgrade() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let stem = "shader-replace/2dc364df5d3278b8.compute";
        let sidecars = ["cbvs", "srvs", "tsrvs", "tuavs"].map(|ext| format!("{stem}.{ext}"));
        let package = |promoted: bool| {
            let mut zip = zip::ZipWriter::new(tempfile::tempfile().unwrap());
            let mut add = |name: &str| {
                zip.start_file(name, SimpleFileOptions::default()).unwrap();
                zip.write_all(name.as_bytes()).unwrap();
            };
            add("vodka.exe");
            add("vodka-launcher.exe");
            add(&format!("{stem}.dxil"));
            if promoted {
                for name in &sidecars {
                    assert!(allowed_release_entry(name).is_some());
                    assert!(allowed_release_entry(&format!("{name}.bak")).is_none());
                    add(name);
                }
            }
            install::unpack(zip.finish().unwrap(), None).unwrap()
        };
        install::apply(package(true), root, None, |_| Ok(())).unwrap();
        for name in &sidecars {
            assert_eq!(fs::read(root.join(name)).unwrap(), name.as_bytes());
        }
        let current = root.join("vodka-launcher.exe");
        fs::write(&current, b"running launcher").unwrap();
        let failed = install::apply(package(false), root, Some(&current), |_| {
            assert!(sidecars.iter().all(|name| !root.join(name).exists()));
            anyhow::bail!("restart failed")
        });
        assert!(failed.unwrap_err().to_string().contains("restart failed"));
        for name in &sidecars {
            assert_eq!(fs::read(root.join(name)).unwrap(), name.as_bytes());
        }
        install::apply(package(false), root, None, |_| Ok(())).unwrap();
        assert!(sidecars.iter().all(|name| !root.join(name).exists()));
        assert!(root.join(format!("{stem}.dxil")).is_file());
    }

    #[test]
    fn archive_extraction_updates_release_files_and_preserves_user_data() {
        let dir = tempfile::tempdir().unwrap();
        let shaders = dir.path().join("shader-replace");
        fs::create_dir(&shaders).unwrap();
        let retired = ["adc5c689b0552cc2.mesh.dxil", "adc5c689b0552cc2.mesh.views", "adc5c689b0552cc2.mesh.interface"];
        let custom = ["notes.txt", "custom.dxil", "0123456789abcdef.pixel.dxil.bak", "not-a-valid-hash.pixel.dxil"];
        for name in retired.into_iter().chain(custom) {
            fs::write(shaders.join(name), b"old").unwrap();
        }
        let data_dir = dir.path().join("data");
        fs::create_dir_all(&data_dir).unwrap();
        let save_file = data_dir.join("settings.ini");
        fs::write(&save_file, b"heat_haze=off\n").unwrap();

        let zip_path = dir.path().join("release.zip");
        {
            let f = File::create(&zip_path).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            let opts = SimpleFileOptions::default();
            zw.start_file("vodka.exe", opts).unwrap();
            zw.write_all(b"NEW-VODKA-CORE").unwrap();
            zw.start_file("vodka-launcher.exe", opts).unwrap();
            zw.write_all(b"NEW-LAUNCHER").unwrap();
            zw.start_file("shader-replace/0123456789abcdef.pixel.dxil", opts)
                .unwrap();
            zw.write_all(b"SHADER").unwrap();
            // Disallowed entries (traversal and user data) must be ignored.
            zw.start_file("../escape.txt", opts).unwrap();
            zw.write_all(b"NOPE").unwrap();
            zw.start_file("data/settings.ini", opts).unwrap();
            zw.write_all(b"OVERWRITE").unwrap();
            zw.finish().unwrap();
        }

        let (launcher, installed_vodka) =
            apply_archive(File::open(&zip_path).unwrap(), dir.path()).unwrap();
        assert!(installed_vodka);
        assert_eq!(launcher.as_deref(), Some(b"NEW-LAUNCHER".as_slice()));
        assert_eq!(fs::read(dir.path().join("vodka.exe")).unwrap(), b"NEW-VODKA-CORE");
        assert_eq!(
            fs::read(dir.path().join("shader-replace/0123456789abcdef.pixel.dxil")).unwrap(),
            b"SHADER"
        );
        // User data untouched!
        for name in custom {
            assert_eq!(fs::read(shaders.join(name)).unwrap(), b"old", "{name}");
        }
        for name in retired {
            assert!(!shaders.join(name).exists(), "{name}");
        }
        assert_eq!(fs::read(&save_file).unwrap(), b"heat_haze=off\n");
        assert!(!dir.path().parent().unwrap().join("escape.txt").exists());
    }

    #[test]
    fn only_exact_single_checksum_records_pass() {
        let hex = "f".repeat(64);
        for bad in [
            format!("{hex}  dist/{ASSET_NAME}"),
            format!("{hex}  {ASSET_NAME} more"),
            format!("{hex}  {ASSET_NAME}\n{hex} *{ASSET_NAME}"),
            format!("{hex}  VODKA-WIN64.ZIP"),
            format!("{hex}  **{ASSET_NAME}"),
        ] {
            assert!(parse_checksum(&bad, ASSET_NAME).is_none());
        }
    }

    #[test]
    fn only_the_pinned_release_paths_pass() {
        for name in [CHECKSUMS_NAME, ASSET_NAME] {
            let good = format!("https://github.com/RainCherb/VODKA-0.8-NVIDIA-ver/releases/download/v0.8.1/{name}");
            assert!(canonical_asset("0.8.1", name, &good));
            for other in [
                good.replace(REPO, "other/project"),
                good.replace(REPO, "RainCherb/vodka-rtx"),
                good.replace("github.com", "github.com.evil.example"),
                good.replace("github.com", "evil@example.com"),
                good.replace("v0.8.1", "v0.8.2"),
                good.replace("https:", "http:"),
                format!("{good}?other=1"), format!("{good}#x"),
            ] {
                assert!(!canonical_asset("0.8.1", name, &other));
            }
        }
    }

    #[test]
    fn github_redirects_are_limited_to_the_same_repository() {
        let url = "https://release-assets.githubusercontent.com/github-production-release-asset/1497128153/903bddad-13af-4f4e-9dec-fe43bffa3811?rscd=attachment%3B%20filename%3Dvodka-win64.zip&sig=a";
        assert!(cdn_location(url, ASSET_NAME).is_some());
        assert!(cdn_location(url, CHECKSUMS_NAME).is_none());
        for other in [
            url.replace("1497128153", "1234"), url.replace("https:", "http:"),
            url.replace(".com/", ".com:443/"), url.replace(".com/", ".com.example/"),
            url.replace(".com/", ".com/other/../"), url.replace("https://", "https://user@"),
            url.replace("github-production-release-asset", "other"),
            url.replace("903bddad", "foo/903bddad"),
            format!("{url}#x"), url.split_once('?').unwrap().0.to_owned(),
        ] {
            assert!(cdn_location(&other, ASSET_NAME).is_none(), "{other}");
        }
    }

    #[test]
    fn only_named_distribution_supplements_can_be_replaced() {
        for file in ["Check-Running.ps1", "Verify-Portable.ps1", "SHA256SUMS.txt", "START-RU.txt",
            "docs/BUILD-GNU.txt", "docs/release-rtx-ru.md", "tools/benchmark/Compare-Frames.html",
            "tools/benchmark/compare.py", "licenses/DEPENDENCIES.txt"] {
            assert!(allowed_release_entry(file).is_some(), "{file}");
        }
        for file in ["vodka-portable.txt", "launcher-config.json", "WebView2Loader.dll", "tools/evil.py",
            "tools/benchmark/custom.py", "docs/../README.md", "docs//BUILD-GNU.txt",
            "docs/./BUILD-GNU.txt", "licenses/DEPENDENCIES.txt/extra"] {
            assert!(allowed_release_entry(file).is_none(), "{file}");
        }
    }
}
