//! Portable asset directory discovery and on-demand pack downloader for private
//! S3 / Cloudflare R2 / HTTPS servers.
//!
//! Games keep a lightweight binary and let the player supply the HTTPS URL (and
//! optional auth token) of their own private bucket serving `manifest.json` and
//! `.tar.gz` asset packs. Downloaded packs are SHA-256 verified, safely unpacked
//! into the user's application cache directory, and reused offline on future runs.

use std::collections::{BTreeMap, VecDeque};
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use bevy::input::ButtonState;
use bevy::input::keyboard::{Key, KeyboardInput};
use bevy::prelude::*;
use bevy::sprite::Anchor;
use bevy::text::{FontSize, TextBounds};
use flate2::read::GzDecoder;
use sha2::{Digest, Sha256};
use tar::Archive;

use crate::json::{JsonValue, parse_json};
use crate::layers::OffStage;
use crate::saves::SaveFile;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const READ_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_CONCURRENT_DOWNLOADS: usize = 4;
const MAX_DOWNLOAD_RETRIES: usize = 5;
const INITIAL_RETRY_BACKOFF: Duration = Duration::from_millis(500);
const SPEED_SAMPLE_INTERVAL: Duration = Duration::from_millis(250);
const INSTALLED_FILE: &str = ".installed.json";
const SOURCE_FILE: &str = "asset_source.json";

/// Lifecycle state driven by [`AssetBootstrapPlugin`].
#[derive(States, Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum AssetState {
    /// Waiting for the user to enter or fix their private asset server URL/token.
    #[default]
    Setup,
    /// Fetching `manifest.json` and downloading/extracting required packs.
    Downloading,
    /// All required assets are available locally under [`AssetRoot`].
    Ready,
}

/// Run condition that returns `true` when [`AssetState::Ready`] is active, or when
/// [`AssetBootstrapPlugin`] is not installed (e.g. headless unit tests).
pub fn assets_ready(state: Option<Res<State<AssetState>>>) -> bool {
    state.is_none_or(|s| *s.get() == AssetState::Ready)
}

/// Resolved local directory holding the game's assets.
#[derive(Resource, Debug, Clone, PartialEq, Eq)]
pub struct AssetRoot(pub PathBuf);

/// Game-specific configuration for locating and downloading assets.
#[derive(Resource, Debug, Clone)]
pub struct AssetSpec {
    /// Application directory name under the OS user data folder (e.g. `"flashback-rs"`).
    pub app_name: String,
    /// Human-readable title shown on the bootstrap screen (e.g. `"Flashback"`).
    pub display_name: String,
    /// Prefix for env vars: `<PREFIX>_ASSETS`, `<PREFIX>_ASSETS_URL`,
    /// `<PREFIX>_ASSETS_TOKEN`, `<PREFIX>_ASSETS_HEADER`.
    pub env_prefix: String,
    /// Relative asset path inside a repo or portable folder (e.g. `"assets/local/flashback"`).
    pub local_rel: PathBuf,
    /// Subdirectory under macOS `.app/Contents/Resources/` or beside the binary.
    pub bundle_subdir: String,
    /// Optional compile-time `CARGO_MANIFEST_DIR` fallback for development builds.
    pub manifest_dir: Option<PathBuf>,
    /// File relative to the asset root whose presence proves base assets are installed.
    pub sentinel: PathBuf,
    /// Extra non-required pack IDs to download alongside required packs.
    pub optional_packs: Vec<String>,
}

impl AssetSpec {
    /// Default user cache directory (`~/Library/Application Support/<app_name>/assets`).
    pub fn cache_dir(&self) -> Option<PathBuf> {
        SaveFile::of_user(&self.app_name, "assets").map(|file| file.path().to_path_buf())
    }

    /// File storing the user's configured private asset server URL and optional token.
    pub fn source_file(&self) -> Option<SaveFile> {
        SaveFile::of_user(&self.app_name, SOURCE_FILE)
    }

    /// Searches candidate directories in priority order and returns `(root, is_ready)`.
    ///
    /// Priority:
    /// 1. `<PREFIX>_ASSETS` environment variable
    /// 2. Next to the executable (`../Resources/<bundle_subdir>`, `<local_rel>`, `<bundle_subdir>`)
    /// 3. Current working directory (`./<local_rel>`)
    /// 4. User cache directory (if it already contains `sentinel`)
    /// 5. Compile-time `manifest_dir/<local_rel>` (if it contains `sentinel`)
    /// 6. User cache directory (not ready yet — triggers remote bootstrap)
    pub fn resolve_dir(&self) -> (PathBuf, bool) {
        if let Some(explicit) = env::var_os(format!("{}_ASSETS", self.env_prefix)) {
            let path = PathBuf::from(explicit);
            let ready = path.join(&self.sentinel).exists();
            return (path, ready);
        }

        let mut candidates = Vec::new();
        if let Ok(exe) = env::current_exe()
            && let Some(exe_dir) = exe.parent()
        {
            candidates.push(exe_dir.join("../Resources").join(&self.bundle_subdir));
            candidates.push(exe_dir.join(&self.local_rel));
            candidates.push(exe_dir.join(&self.bundle_subdir));
        }
        if let Ok(cwd) = env::current_dir() {
            candidates.push(cwd.join(&self.local_rel));
        }
        if let Some(cache) = self.cache_dir() {
            candidates.push(cache);
        }
        if let Some(manifest) = &self.manifest_dir {
            candidates.push(manifest.join(&self.local_rel));
        }

        for dir in candidates {
            if dir.join(&self.sentinel).exists() {
                return (dir, true);
            }
        }

        let fallback = self
            .cache_dir()
            .or_else(|| self.manifest_dir.as_ref().map(|m| m.join(&self.local_rel)))
            .unwrap_or_else(|| self.local_rel.clone());
        (fallback, false)
    }

    /// Loads [`AssetSource`] from `<PREFIX>_ASSETS_URL`/`_TOKEN`/`_HEADER` env vars,
    /// falling back to the user's saved `asset_source.json`.
    pub fn load_source(&self) -> AssetSource {
        let mut source = self
            .source_file()
            .and_then(|file| AssetSource::load(&file))
            .unwrap_or_default();
        if let Ok(url) = env::var(format!("{}_ASSETS_URL", self.env_prefix)) {
            source.base_url = url.trim().to_owned();
        }
        if let Ok(token) = env::var(format!("{}_ASSETS_TOKEN", self.env_prefix)) {
            source.auth_token = token.trim().to_owned();
        }
        if let Ok(header) = env::var(format!("{}_ASSETS_HEADER", self.env_prefix)) {
            source.auth_header = header.trim().to_owned();
        }
        source
    }
}

/// User-configured private S3 / Cloudflare R2 / HTTPS endpoint serving `manifest.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AssetSource {
    pub base_url: String,
    pub auth_token: String,
    pub auth_header: String,
}

impl AssetSource {
    pub fn is_configured(&self) -> bool {
        !self.base_url.trim().is_empty()
    }

    /// Validates that `base_url` uses `https://` or `http://` and returns it without
    /// trailing slashes.
    pub fn normalized_url(&self) -> Result<String, String> {
        let trimmed = self.base_url.trim().trim_end_matches('/');
        if trimmed.is_empty() {
            return Err("asset server URL is empty".into());
        }
        if !(trimmed.starts_with("https://") || trimmed.starts_with("http://")) {
            return Err("asset server URL must start with https:// or http://".into());
        }
        Ok(trimmed.to_owned())
    }

    fn auth_header_pair(&self) -> Option<(String, String)> {
        let token = self.auth_token.trim();
        if token.is_empty() {
            return None;
        }
        let header = self.auth_header.trim();
        let header = if header.is_empty() {
            "Authorization"
        } else {
            header
        };
        let value = if header.eq_ignore_ascii_case("authorization") && !token.contains(' ') {
            format!("Bearer {token}")
        } else {
            token.to_owned()
        };
        Some((header.to_owned(), value))
    }

    pub fn load(file: &SaveFile) -> Option<Self> {
        let value = file.read()?;
        Some(Self {
            base_url: value
                .get("base_url")
                .and_then(JsonValue::as_str)
                .unwrap_or("")
                .trim()
                .to_owned(),
            auth_token: value
                .get("auth_token")
                .and_then(JsonValue::as_str)
                .unwrap_or("")
                .trim()
                .to_owned(),
            auth_header: value
                .get("auth_header")
                .and_then(JsonValue::as_str)
                .unwrap_or("")
                .trim()
                .to_owned(),
        })
    }

    pub fn save(&self, file: &SaveFile) -> Result<(), String> {
        let json = JsonValue::object([
            ("base_url", self.base_url.trim().into()),
            ("auth_token", self.auth_token.trim().into()),
            ("auth_header", self.auth_header.trim().into()),
        ]);
        file.write(&json).map_err(|err| err.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(file.path(), fs::Permissions::from_mode(0o600));
        }
        Ok(())
    }
}

/// One downloadable `.tar.gz` pack listed in `manifest.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackEntry {
    pub id: String,
    pub file: String,
    pub sha256: String,
    pub bytes: u64,
    pub required: bool,
}

/// Parsed `manifest.json` from the user's private asset server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetManifest {
    pub version: i64,
    pub packs: Vec<PackEntry>,
}

impl AssetManifest {
    pub fn parse(text: &str) -> Result<Self, String> {
        let root = parse_json(text).map_err(|err| format!("manifest.json: {err}"))?;
        let version = root
            .get("version")
            .and_then(JsonValue::as_i64)
            .ok_or("manifest.json: missing integer `version`")?;
        if version != 1 {
            return Err(format!("manifest.json: unsupported version {version}"));
        }
        let items = root
            .get("packs")
            .and_then(JsonValue::as_array)
            .ok_or("manifest.json: missing array `packs`")?;
        let mut packs = Vec::with_capacity(items.len());
        for (i, item) in items.iter().enumerate() {
            let str_field = |key: &str| {
                item.get(key)
                    .and_then(JsonValue::as_str)
                    .map(str::to_owned)
                    .ok_or_else(|| format!("manifest.json: pack {i} missing `{key}`"))
            };
            let id = str_field("id")?;
            let file = str_field("file")?;
            validate_relative_path(Path::new(&file)).map_err(|err| {
                format!("manifest.json: pack `{id}` invalid file `{file}`: {err}")
            })?;
            let sha256 = str_field("sha256")?.to_ascii_lowercase();
            if sha256.len() != 64 || !sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(format!("manifest.json: pack `{id}` has invalid sha256"));
            }
            let bytes = item
                .get("bytes")
                .and_then(JsonValue::as_i64)
                .and_then(|n| u64::try_from(n).ok())
                .ok_or_else(|| {
                    format!("manifest.json: pack `{id}` missing non-negative `bytes`")
                })?;
            let required = item
                .get("required")
                .and_then(JsonValue::as_bool)
                .unwrap_or(true);
            packs.push(PackEntry {
                id,
                file,
                sha256,
                bytes,
                required,
            });
        }
        Ok(Self { version, packs })
    }
}

/// Live progress reported from the background download threads.
#[derive(Debug, Clone, Default)]
pub struct SyncProgress {
    pub status: String,
    pub pack_index: usize,
    pub pack_count: usize,
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub bytes_per_sec: f64,
    pub finished: Option<Result<(), String>>,
}

#[derive(Debug)]
enum HttpError {
    RangeNotSatisfiable,
    Retryable(String),
    Fatal(String),
}

impl HttpError {
    fn into_message(self) -> String {
        match self {
            Self::RangeNotSatisfiable => "HTTP 416 Range Not Satisfiable".into(),
            Self::Retryable(msg) | Self::Fatal(msg) => msg,
        }
    }
}

fn http_agent() -> ureq::Agent {
    let config = ureq::Agent::config_builder()
        .timeout_connect(Some(CONNECT_TIMEOUT))
        .timeout_recv_response(Some(CONNECT_TIMEOUT))
        .timeout_per_read(Some(READ_TIMEOUT))
        .build();
    config.into()
}

fn http_get_range(
    agent: &ureq::Agent,
    url: &str,
    auth: Option<&(String, String)>,
    range_start: u64,
) -> Result<ureq::http::Response<ureq::Body>, HttpError> {
    let mut req = agent.get(url);
    if let Some((name, value)) = auth {
        req = req.header(name, value);
    }
    if range_start > 0 {
        req = req.header("Range", &format!("bytes={range_start}-"));
    }
    req.call().map_err(|err| match err {
        ureq::Error::StatusCode(416) => HttpError::RangeNotSatisfiable,
        ureq::Error::StatusCode(code @ (408 | 429 | 500..=599)) => {
            HttpError::Retryable(format!("GET {url}: HTTP {code}"))
        }
        ureq::Error::StatusCode(code) => HttpError::Fatal(format!("GET {url}: HTTP {code}")),
        other => HttpError::Retryable(format!("GET {url}: {other}")),
    })
}

fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file = File::open(path).map_err(|err| format!("open {}: {err}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|err| format!("read {}: {err}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex_lower(&hasher.finalize()))
}

fn sleep_or_cancel(duration: Duration, cancelled: &AtomicBool) -> bool {
    let deadline = Instant::now() + duration;
    while Instant::now() < deadline {
        if cancelled.load(Ordering::Acquire) {
            return true;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        thread::sleep(remaining.min(Duration::from_millis(50)));
    }
    cancelled.load(Ordering::Acquire)
}

fn backoff_delay(base: Duration, attempt: usize) -> Duration {
    let shift = attempt.min(5) as u32;
    base.saturating_mul(1u32 << shift)
}

fn parse_content_range_start(value: &str) -> Option<u64> {
    let rest = value.trim().strip_prefix("bytes ")?;
    let (start_str, _) = rest.split_once('-')?;
    start_str.trim().parse::<u64>().ok()
}

fn read_installed(dir: &Path) -> BTreeMap<String, String> {
    let file = SaveFile::new(dir.join(INSTALLED_FILE));
    let Some(JsonValue::Object(map)) = file.read() else {
        return BTreeMap::new();
    };
    map.into_iter()
        .filter_map(|(k, v)| Some((k, v.as_str()?.to_owned())))
        .collect()
}

fn write_installed(dir: &Path, installed: &BTreeMap<String, String>) -> Result<(), String> {
    let file = SaveFile::new(dir.join(INSTALLED_FILE));
    let json = JsonValue::Object(
        installed
            .iter()
            .map(|(k, v)| (k.clone(), JsonValue::from(v.as_str())))
            .collect(),
    );
    file.write(&json).map_err(|err| err.to_string())
}

fn validate_relative_path(path: &Path) -> Result<PathBuf, String> {
    let mut clean = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => clean.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!("unsafe path `{}`", path.display()));
            }
        }
    }
    if clean.as_os_str().is_empty() {
        return Err("empty path".into());
    }
    Ok(clean)
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Safely unpacks a `.tar.gz` archive into `dest`, rejecting path traversal, absolute
/// paths, symlinks and hardlinks.
pub fn unpack_tar_gz(archive_path: &Path, dest: &Path) -> Result<(), String> {
    let file =
        File::open(archive_path).map_err(|err| format!("{}: {err}", archive_path.display()))?;
    let mut archive = Archive::new(GzDecoder::new(file));
    let entries = archive.entries().map_err(|err| err.to_string())?;
    for entry in entries {
        let mut entry = entry.map_err(|err| err.to_string())?;
        let entry_type = entry.header().entry_type();
        let raw_path = entry.path().map_err(|err| err.to_string())?.into_owned();
        if entry_type.is_dir() {
            if let Ok(rel) = validate_relative_path(&raw_path) {
                fs::create_dir_all(dest.join(rel)).map_err(|err| err.to_string())?;
            }
            continue;
        }
        if !entry_type.is_file() {
            return Err(format!(
                "archive contains unsupported entry `{}`",
                raw_path.display()
            ));
        }
        let rel = validate_relative_path(&raw_path)?;
        let out_path = dest.join(rel);
        if let Some(parent) = out_path.parent() {
            fs::create_dir_all(parent).map_err(|err| err.to_string())?;
        }
        let mut out = File::create(&out_path)
            .map_err(|err| format!("create {}: {err}", out_path.display()))?;
        io::copy(&mut entry, &mut out)
            .map_err(|err| format!("write {}: {err}", out_path.display()))?;
    }
    Ok(())
}

/// Downloads and verifies all required packs (plus any IDs in `optional_packs`) from
/// `source` into `dest`, skipping packs already installed with matching SHA-256.
///
/// Downloads up to 4 packs concurrently with HTTP `Range` resume and automatic retries
/// on transient network errors. If the server is unreachable but `dest.join(sentinel)`
/// already exists, succeeds offline without failing.
pub fn sync_packs(
    source: &AssetSource,
    dest: &Path,
    sentinel: &Path,
    optional_packs: &[String],
    progress: Option<&Arc<Mutex<SyncProgress>>>,
) -> Result<(), String> {
    sync_packs_with_options(
        source,
        dest,
        sentinel,
        optional_packs,
        progress,
        MAX_CONCURRENT_DOWNLOADS,
        MAX_DOWNLOAD_RETRIES,
        INITIAL_RETRY_BACKOFF,
    )
}

#[allow(clippy::too_many_arguments)]
fn sync_packs_with_options(
    source: &AssetSource,
    dest: &Path,
    sentinel: &Path,
    optional_packs: &[String],
    progress: Option<&Arc<Mutex<SyncProgress>>>,
    concurrency: usize,
    max_retries: usize,
    initial_backoff: Duration,
) -> Result<(), String> {
    let report = |update: &dyn Fn(&mut SyncProgress)| {
        if let Some(shared) = progress
            && let Ok(mut guard) = shared.lock()
        {
            update(&mut guard);
        }
    };

    let base_url = source.normalized_url()?;
    let auth = source.auth_header_pair();
    let agent = http_agent();

    report(&|p| p.status = "Fetching manifest.json...".into());
    let manifest_url = format!("{base_url}/manifest.json");
    let manifest_retries = if dest.join(sentinel).exists() {
        0
    } else {
        max_retries
    };
    let manifest_text = match fetch_manifest_with_retries(
        &agent,
        &manifest_url,
        auth.as_ref(),
        manifest_retries,
        initial_backoff,
    ) {
        Ok(text) => text,
        Err(err) => {
            if dest.join(sentinel).exists() {
                report(&|p| p.status = "Offline - using cached assets".into());
                return Ok(());
            }
            return Err(err);
        }
    };

    let manifest = AssetManifest::parse(&manifest_text)?;
    fs::create_dir_all(dest).map_err(|err| format!("create {}: {err}", dest.display()))?;

    let mut installed = read_installed(dest);
    let mut wanted: Vec<&PackEntry> = manifest
        .packs
        .iter()
        .filter(|pack| pack.required || optional_packs.iter().any(|id| id == &pack.id))
        .filter(|pack| installed.get(&pack.id).map(String::as_str) != Some(&pack.sha256))
        .collect();

    if wanted.is_empty() {
        if dest.join(sentinel).exists() {
            return Ok(());
        }
        // Cache metadata claims installed, but files were removed: re-download required packs.
        installed.clear();
        wanted = manifest
            .packs
            .iter()
            .filter(|pack| pack.required || optional_packs.iter().any(|id| id == &pack.id))
            .collect();
    }

    sync_packs_parallel(
        &agent,
        &base_url,
        auth.as_ref(),
        dest,
        &wanted,
        &mut installed,
        progress,
        concurrency,
        max_retries,
        initial_backoff,
    )?;

    if !dest.join(sentinel).exists() {
        return Err(format!(
            "packs unpacked, but expected file `{}` is still missing",
            sentinel.display()
        ));
    }
    Ok(())
}

fn fetch_manifest_with_retries(
    agent: &ureq::Agent,
    url: &str,
    auth: Option<&(String, String)>,
    max_retries: usize,
    initial_backoff: Duration,
) -> Result<String, String> {
    let never_cancelled = AtomicBool::new(false);
    let mut attempt = 0;
    loop {
        match http_get_range(agent, url, auth, 0) {
            Ok(mut response) => match response.body_mut().read_to_string() {
                Ok(text) => return Ok(text),
                Err(err) if attempt < max_retries => {
                    let _ = err;
                    sleep_or_cancel(backoff_delay(initial_backoff, attempt), &never_cancelled);
                    attempt += 1;
                }
                Err(err) => return Err(format!("read manifest.json: {err}")),
            },
            Err(HttpError::Retryable(_)) if attempt < max_retries => {
                sleep_or_cancel(backoff_delay(initial_backoff, attempt), &never_cancelled);
                attempt += 1;
            }
            Err(err) => return Err(err.into_message()),
        }
    }
}

struct SpeedMeter {
    last_time: Instant,
    last_bytes: u64,
    ema_bps: f64,
}

impl SpeedMeter {
    fn new(initial_bytes: u64) -> Self {
        Self {
            last_time: Instant::now(),
            last_bytes: initial_bytes,
            ema_bps: 0.0,
        }
    }

    fn sample(&mut self, current_bytes: u64) -> Option<f64> {
        let now = Instant::now();
        let dt = now.saturating_duration_since(self.last_time);
        if dt < SPEED_SAMPLE_INTERVAL {
            return None;
        }
        let delta = current_bytes.saturating_sub(self.last_bytes) as f64;
        let instant_bps = delta / dt.as_secs_f64();
        self.ema_bps = if self.ema_bps <= 0.0 {
            instant_bps
        } else {
            self.ema_bps * 0.65 + instant_bps * 0.35
        };
        self.last_time = now;
        self.last_bytes = current_bytes;
        Some(self.ema_bps)
    }
}

struct SyncShared<'a> {
    dest: &'a Path,
    tmp_dir: PathBuf,
    total_packs: usize,
    total_bytes: u64,
    bytes_done: AtomicU64,
    completed_packs: AtomicUsize,
    active_downloads: AtomicUsize,
    cancelled: AtomicBool,
    speed: Mutex<SpeedMeter>,
    unpack_lock: Mutex<&'a mut BTreeMap<String, String>>,
    progress: Option<&'a Arc<Mutex<SyncProgress>>>,
}

impl<'a> SyncShared<'a> {
    fn add_bytes(&self, delta: u64) {
        let total = self.bytes_done.fetch_add(delta, Ordering::Relaxed) + delta;
        self.publish_progress(total, None);
    }

    fn sub_bytes(&self, delta: u64) {
        let mut cur = self.bytes_done.load(Ordering::Relaxed);
        loop {
            let next = cur.saturating_sub(delta);
            match self.bytes_done.compare_exchange_weak(
                cur,
                next,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => {
                    self.publish_progress(next, None);
                    break;
                }
                Err(actual) => cur = actual,
            }
        }
    }

    fn set_status(&self, status: String) {
        let done = self.bytes_done.load(Ordering::Relaxed);
        self.publish_progress(done, Some(status));
    }

    fn publish_default_status(&self) {
        let active = self.active_downloads.load(Ordering::Relaxed);
        let done = self.completed_packs.load(Ordering::Relaxed);
        let status = if active > 1 {
            format!(
                "Downloading ({active} threads, {done}/{} done)...",
                self.total_packs
            )
        } else {
            format!("Downloading ({done}/{} done)...", self.total_packs)
        };
        self.set_status(status);
    }

    fn publish_progress(&self, raw_bytes_done: u64, status: Option<String>) {
        let sampled_bps = self
            .speed
            .lock()
            .ok()
            .and_then(|mut meter| meter.sample(raw_bytes_done));
        let Some(shared) = self.progress else {
            return;
        };
        if let Ok(mut guard) = shared.lock() {
            guard.bytes_done = raw_bytes_done.min(self.total_bytes);
            guard.pack_index = self.completed_packs.load(Ordering::Relaxed);
            if let Some(bps) = sampled_bps {
                guard.bytes_per_sec = bps;
            }
            if let Some(text) = status {
                guard.status = text;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn sync_packs_parallel(
    agent: &ureq::Agent,
    base_url: &str,
    auth: Option<&(String, String)>,
    dest: &Path,
    wanted: &[&PackEntry],
    installed: &mut BTreeMap<String, String>,
    progress: Option<&Arc<Mutex<SyncProgress>>>,
    concurrency: usize,
    max_retries: usize,
    initial_backoff: Duration,
) -> Result<(), String> {
    if wanted.is_empty() {
        return Ok(());
    }

    let tmp_dir = dest.join(".tmp");
    fs::create_dir_all(&tmp_dir).map_err(|err| err.to_string())?;

    // Largest-pack-first (LPT) scheduling keeps all worker threads balanced.
    let mut ordered: Vec<&PackEntry> = wanted.to_vec();
    ordered.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.id.cmp(&b.id)));

    let total_bytes: u64 = ordered.iter().map(|p| p.bytes).sum();
    let mut initial_partial: u64 = 0;
    for pack in &ordered {
        let part = tmp_dir.join(format!("{}.tar.gz.part", pack.id));
        if let Ok(meta) = fs::metadata(&part) {
            if meta.len() <= pack.bytes {
                initial_partial += meta.len();
            } else {
                let _ = fs::remove_file(&part);
            }
        }
    }

    if let Some(shared) = progress
        && let Ok(mut guard) = shared.lock()
    {
        guard.pack_count = ordered.len();
        guard.pack_index = 0;
        guard.bytes_total = total_bytes;
        guard.bytes_done = initial_partial.min(total_bytes);
        guard.bytes_per_sec = 0.0;
    }

    let queue = Mutex::new(VecDeque::from(ordered));
    let first_error: Mutex<Option<String>> = Mutex::new(None);
    let shared = SyncShared {
        dest,
        tmp_dir,
        total_packs: wanted.len(),
        total_bytes,
        bytes_done: AtomicU64::new(initial_partial),
        completed_packs: AtomicUsize::new(0),
        active_downloads: AtomicUsize::new(0),
        cancelled: AtomicBool::new(false),
        speed: Mutex::new(SpeedMeter::new(initial_partial)),
        unpack_lock: Mutex::new(installed),
        progress,
    };

    let worker_count = concurrency.clamp(1, wanted.len());
    thread::scope(|scope| {
        for _ in 0..worker_count {
            scope.spawn(|| {
                while !shared.cancelled.load(Ordering::Acquire) {
                    let next_pack = queue.lock().ok().and_then(|mut q| q.pop_front());
                    let Some(pack) = next_pack else {
                        break;
                    };
                    if let Err(err) = download_and_install_pack(
                        agent,
                        base_url,
                        auth,
                        pack,
                        &shared,
                        max_retries,
                        initial_backoff,
                    ) {
                        shared.cancelled.store(true, Ordering::Release);
                        if let Ok(mut slot) = first_error.lock()
                            && slot.is_none()
                        {
                            *slot = Some(err);
                        }
                        break;
                    }
                }
            });
        }
    });

    if let Some(err) = first_error.into_inner().ok().flatten() {
        return Err(err);
    }

    let _ = fs::remove_dir_all(&shared.tmp_dir);
    Ok(())
}

fn download_and_install_pack(
    agent: &ureq::Agent,
    base_url: &str,
    auth: Option<&(String, String)>,
    pack: &PackEntry,
    shared: &SyncShared<'_>,
    max_retries: usize,
    initial_backoff: Duration,
) -> Result<(), String> {
    let pack_url = format!("{base_url}/{}", pack.file);
    let tmp_file = shared.tmp_dir.join(format!("{}.tar.gz.part", pack.id));

    shared.active_downloads.fetch_add(1, Ordering::Relaxed);
    shared.publish_default_status();
    let dl_result = download_pack_with_resume(
        agent,
        &pack_url,
        auth,
        pack,
        &tmp_file,
        shared,
        max_retries,
        initial_backoff,
    );
    shared.active_downloads.fetch_sub(1, Ordering::Relaxed);
    dl_result?;

    if shared.cancelled.load(Ordering::Acquire) {
        return Ok(());
    }

    let mut installed = shared
        .unpack_lock
        .lock()
        .map_err(|_| "unpack lock poisoned".to_owned())?;
    let done_before = shared.completed_packs.load(Ordering::Relaxed);
    shared.set_status(format!(
        "Unpacking {} ({}/{})...",
        pack.id,
        done_before + 1,
        shared.total_packs
    ));
    let unpack_result = unpack_tar_gz(&tmp_file, shared.dest);
    let _ = fs::remove_file(&tmp_file);
    unpack_result?;

    installed.insert(pack.id.clone(), pack.sha256.clone());
    write_installed(shared.dest, &installed)?;
    shared.completed_packs.fetch_add(1, Ordering::Relaxed);
    shared.publish_default_status();
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn download_pack_with_resume(
    agent: &ureq::Agent,
    pack_url: &str,
    auth: Option<&(String, String)>,
    pack: &PackEntry,
    tmp_file: &Path,
    shared: &SyncShared<'_>,
    max_retries: usize,
    initial_backoff: Duration,
) -> Result<(), String> {
    let mut existing = fs::metadata(tmp_file).map(|m| m.len()).unwrap_or(0);
    let mut resumed_from_prior = existing > 0;

    if existing > pack.bytes {
        let _ = fs::remove_file(tmp_file);
        shared.sub_bytes(existing);
        existing = 0;
        resumed_from_prior = false;
    } else if existing == pack.bytes && pack.bytes > 0 {
        if sha256_file(tmp_file).ok().as_deref() == Some(pack.sha256.as_str()) {
            return Ok(());
        }
        let _ = fs::remove_file(tmp_file);
        shared.sub_bytes(existing);
        existing = 0;
        resumed_from_prior = false;
    }

    let mut attempt = 0usize;
    loop {
        if shared.cancelled.load(Ordering::Acquire) {
            return Ok(());
        }

        let response = match http_get_range(agent, pack_url, auth, existing) {
            Ok(resp) => resp,
            Err(HttpError::RangeNotSatisfiable) if existing > 0 => {
                let _ = fs::remove_file(tmp_file);
                shared.sub_bytes(existing);
                existing = 0;
                resumed_from_prior = false;
                continue;
            }
            Err(HttpError::Retryable(err)) if attempt < max_retries => {
                attempt += 1;
                shared.set_status(format!("Retrying {} ({attempt}/{max_retries})...", pack.id));
                if sleep_or_cancel(
                    backoff_delay(initial_backoff, attempt - 1),
                    &shared.cancelled,
                ) {
                    return Ok(());
                }
                let _ = err;
                continue;
            }
            Err(err) => return Err(err.into_message()),
        };

        let status_code = response.status().as_u16();
        let append_mode = if existing > 0 && status_code == 206 {
            let range_ok = response
                .headers()
                .get("content-range")
                .and_then(|v| v.to_str().ok())
                .and_then(parse_content_range_start)
                == Some(existing);
            if range_ok {
                true
            } else {
                let _ = fs::remove_file(tmp_file);
                shared.sub_bytes(existing);
                existing = 0;
                resumed_from_prior = false;
                continue;
            }
        } else {
            if existing > 0 {
                // Server returned 200 OK instead of 206: restart this pack cleanly from byte 0.
                shared.sub_bytes(existing);
                existing = 0;
                resumed_from_prior = false;
            }
            false
        };

        let mut out = if append_mode {
            OpenOptions::new()
                .append(true)
                .open(tmp_file)
                .map_err(|err| err.to_string())?
        } else {
            File::create(tmp_file).map_err(|err| err.to_string())?
        };

        let mut response = response;
        let mut reader = response.body_mut().as_reader();
        let mut buf = [0u8; 64 * 1024];
        let mut read_error: Option<String> = None;

        loop {
            if shared.cancelled.load(Ordering::Acquire) {
                let _ = out.flush();
                return Ok(());
            }
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    out.write_all(&buf[..n]).map_err(|err| err.to_string())?;
                    existing += n as u64;
                    shared.add_bytes(n as u64);
                }
                Err(err) => {
                    read_error = Some(format!("download {}: {err}", pack.file));
                    break;
                }
            }
        }
        out.flush().map_err(|err| err.to_string())?;
        drop(out);

        if let Some(err) = read_error {
            if attempt < max_retries {
                attempt += 1;
                resumed_from_prior = existing > 0;
                shared.set_status(format!("Resuming {} ({attempt}/{max_retries})...", pack.id));
                if sleep_or_cancel(
                    backoff_delay(initial_backoff, attempt - 1),
                    &shared.cancelled,
                ) {
                    return Ok(());
                }
                continue;
            }
            return Err(err);
        }

        if existing < pack.bytes {
            if attempt < max_retries {
                attempt += 1;
                resumed_from_prior = existing > 0;
                shared.set_status(format!("Resuming {} ({attempt}/{max_retries})...", pack.id));
                if sleep_or_cancel(
                    backoff_delay(initial_backoff, attempt - 1),
                    &shared.cancelled,
                ) {
                    return Ok(());
                }
                continue;
            }
            return Err(format!(
                "download {}: truncated stream ({existing}/{} bytes)",
                pack.file, pack.bytes
            ));
        }

        let actual_sha = sha256_file(tmp_file)?;
        if actual_sha == pack.sha256 {
            return Ok(());
        }

        let _ = fs::remove_file(tmp_file);
        shared.sub_bytes(existing);
        existing = 0;

        if resumed_from_prior && attempt < max_retries {
            // Prior partial file on disk was corrupt/stale: recover once from byte 0.
            attempt += 1;
            resumed_from_prior = false;
            shared.set_status(format!(
                "Re-downloading {} ({attempt}/{max_retries})...",
                pack.id
            ));
            continue;
        }

        return Err(format!(
            "SHA-256 mismatch for `{}`: expected {}, got {}",
            pack.file, pack.sha256, actual_sha
        ));
    }
}

// --- Bevy Bootstrap Plugin & UI ---

#[derive(Component)]
struct BootstrapEntity;

#[derive(Component, Clone, Copy)]
enum SetupField {
    Url,
    Token,
    Error,
}

#[derive(Component)]
struct StatusText;

#[derive(Component)]
struct ProgressFill;

#[derive(Resource)]
struct BootstrapForm {
    source: AssetSource,
    focus_token: bool,
    error: Option<String>,
}

#[derive(Resource)]
struct ActiveDownload {
    progress: Arc<Mutex<SyncProgress>>,
}

type ReadyHook = Arc<dyn Fn(&Path) + Send + Sync>;

/// Optional callback invoked once the resolved [`AssetRoot`] is ready (useful for games
/// that mirror the asset root into a module-level helper).
#[derive(Resource, Clone)]
struct OnReadyCallback(ReadyHook);

/// Bevy plugin that resolves local/cached assets or displays a minimal setup & download
/// UI before transitioning to [`AssetState::Ready`].
pub struct AssetBootstrapPlugin {
    pub spec: AssetSpec,
    on_ready: Option<ReadyHook>,
}

impl AssetBootstrapPlugin {
    pub fn new(spec: AssetSpec) -> Self {
        Self {
            spec,
            on_ready: None,
        }
    }

    /// Registers a callback invoked with the resolved asset directory immediately upon
    /// startup (and before entering [`AssetState::Ready`]).
    pub fn on_ready(mut self, callback: impl Fn(&Path) + Send + Sync + 'static) -> Self {
        self.on_ready = Some(Arc::new(callback));
        self
    }
}

impl Plugin for AssetBootstrapPlugin {
    fn build(&self, app: &mut App) {
        let (root_dir, is_ready) = self.spec.resolve_dir();
        let source = self.spec.load_source();
        if let Some(cb) = &self.on_ready {
            cb(&root_dir);
        }
        let initial = if is_ready {
            AssetState::Ready
        } else if source.is_configured() {
            AssetState::Downloading
        } else {
            AssetState::Setup
        };

        app.insert_resource(self.spec.clone())
            .insert_resource(AssetRoot(root_dir))
            .insert_resource(BootstrapForm {
                source,
                focus_token: false,
                error: None,
            })
            .insert_state(initial);

        if let Some(cb) = &self.on_ready {
            app.insert_resource(OnReadyCallback(cb.clone()));
        }

        app.add_systems(OnEnter(AssetState::Setup), spawn_setup_ui)
            .add_systems(OnExit(AssetState::Setup), clear_bootstrap_ui)
            .add_systems(
                Update,
                (handle_setup_input, update_setup_ui)
                    .chain()
                    .run_if(in_state(AssetState::Setup)),
            )
            .add_systems(
                OnEnter(AssetState::Downloading),
                (spawn_download_ui, start_download).chain(),
            )
            .add_systems(OnExit(AssetState::Downloading), clear_bootstrap_ui)
            .add_systems(
                Update,
                poll_download.run_if(in_state(AssetState::Downloading)),
            );
    }
}

fn clear_bootstrap_ui(mut commands: Commands, entities: Query<Entity, With<BootstrapEntity>>) {
    for entity in &entities {
        commands.entity(entity).despawn();
    }
}

const CARD_W: f32 = 720.0;
const CARD_H: f32 = 380.0;
const FIELD_W: f32 = 660.0;
const FIELD_H: f32 = 36.0;
const BAR_W: f32 = 620.0;
const BAR_H: f32 = 20.0;

fn label_bundle(
    text: impl Into<String>,
    size: f32,
    color: Color,
    pos: Vec3,
    max_width: f32,
) -> impl Bundle {
    (
        BootstrapEntity,
        OffStage,
        Text2d::new(text),
        TextFont {
            font_size: FontSize::Px(size),
            ..default()
        },
        TextColor(color),
        TextBounds::new_horizontal(max_width),
        Anchor::CENTER_LEFT,
        Transform::from_translation(pos),
    )
}

fn spawn_setup_ui(mut commands: Commands, spec: Res<AssetSpec>, form: Res<BootstrapForm>) {
    commands.spawn((Camera2d, BootstrapEntity));
    let left = -FIELD_W * 0.5;

    // Backdrop & card
    commands.spawn((
        BootstrapEntity,
        OffStage,
        Sprite::from_color(Color::srgb(0.06, 0.07, 0.10), Vec2::new(4000.0, 4000.0)),
        Transform::from_xyz(0.0, 0.0, 0.0),
    ));
    commands.spawn((
        BootstrapEntity,
        OffStage,
        Sprite::from_color(
            Color::srgb(0.28, 0.34, 0.46),
            Vec2::new(CARD_W + 4.0, CARD_H + 4.0),
        ),
        Transform::from_xyz(0.0, 0.0, 1.0),
    ));
    commands.spawn((
        BootstrapEntity,
        OffStage,
        Sprite::from_color(Color::srgb(0.11, 0.13, 0.18), Vec2::new(CARD_W, CARD_H)),
        Transform::from_xyz(0.0, 0.0, 2.0),
    ));

    // Title & explanation
    commands.spawn(label_bundle(
        format!("{} - Private Asset Server", spec.display_name),
        24.0,
        Color::srgb(0.92, 0.95, 1.0),
        Vec3::new(left, 148.0, 5.0),
        FIELD_W,
    ));
    commands.spawn(label_bundle(
        "Enter the HTTPS URL of your private S3 / Cloudflare R2 / HTTP bucket serving manifest.json.",
        14.0,
        Color::srgb(0.72, 0.78, 0.88),
        Vec3::new(left, 108.0, 5.0),
        FIELD_W,
    ));

    // URL field
    commands.spawn(label_bundle(
        "Server URL:",
        14.0,
        Color::srgb(0.65, 0.88, 0.65),
        Vec3::new(left, 66.0, 5.0),
        FIELD_W,
    ));
    commands.spawn((
        BootstrapEntity,
        OffStage,
        Sprite::from_color(
            Color::srgb(0.35, 0.55, 0.40),
            Vec2::new(FIELD_W + 2.0, FIELD_H + 2.0),
        ),
        Transform::from_xyz(0.0, 34.0, 3.0),
    ));
    commands.spawn((
        BootstrapEntity,
        OffStage,
        Sprite::from_color(Color::srgb(0.05, 0.06, 0.09), Vec2::new(FIELD_W, FIELD_H)),
        Transform::from_xyz(0.0, 34.0, 4.0),
    ));
    commands.spawn((
        SetupField::Url,
        label_bundle(
            format!("{}_", form.source.base_url),
            15.0,
            Color::WHITE,
            Vec3::new(left + 10.0, 34.0, 5.0),
            FIELD_W - 20.0,
        ),
    ));

    // Token field
    commands.spawn(label_bundle(
        "Auth Token (optional - sent as Authorization: Bearer <token>):",
        14.0,
        Color::srgb(0.72, 0.78, 0.88),
        Vec3::new(left, -10.0, 5.0),
        FIELD_W,
    ));
    commands.spawn((
        BootstrapEntity,
        OffStage,
        Sprite::from_color(
            Color::srgb(0.28, 0.34, 0.46),
            Vec2::new(FIELD_W + 2.0, FIELD_H + 2.0),
        ),
        Transform::from_xyz(0.0, -42.0, 3.0),
    ));
    commands.spawn((
        BootstrapEntity,
        OffStage,
        Sprite::from_color(Color::srgb(0.05, 0.06, 0.09), Vec2::new(FIELD_W, FIELD_H)),
        Transform::from_xyz(0.0, -42.0, 4.0),
    ));
    let masked = "*".repeat(form.source.auth_token.chars().count());
    commands.spawn((
        SetupField::Token,
        label_bundle(
            masked,
            15.0,
            Color::WHITE,
            Vec3::new(left + 10.0, -42.0, 5.0),
            FIELD_W - 20.0,
        ),
    ));

    // Error & footer controls
    commands.spawn((
        SetupField::Error,
        label_bundle(
            form.error.clone().unwrap_or_default(),
            13.0,
            Color::srgb(1.0, 0.42, 0.42),
            Vec3::new(left, -100.0, 5.0),
            FIELD_W,
        ),
    ));
    commands.spawn(label_bundle(
        "Paste: Cmd+V / Ctrl+V   |   Switch field: Tab   |   Download: Enter",
        13.0,
        Color::srgb(0.55, 0.62, 0.72),
        Vec3::new(left, -152.0, 5.0),
        FIELD_W,
    ));
}

fn read_clipboard() -> Option<String> {
    #[cfg(target_os = "macos")]
    let candidates: &[(&str, &[&str])] = &[("pbpaste", &[])];
    #[cfg(target_os = "linux")]
    let candidates: &[(&str, &[&str])] = &[
        ("wl-paste", &["--no-newline"]),
        ("xclip", &["-o", "-selection", "clipboard"]),
    ];
    #[cfg(target_os = "windows")]
    let candidates: &[(&str, &[&str])] = &[("powershell", &["-Command", "Get-Clipboard"])];
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    let candidates: &[(&str, &[&str])] = &[];

    for &(cmd, args) in candidates {
        if let Ok(output) = std::process::Command::new(cmd).args(args).output()
            && output.status.success()
            && let Ok(text) = String::from_utf8(output.stdout)
        {
            return Some(text.trim().to_owned());
        }
    }
    None
}

fn handle_setup_input(
    keys: Res<ButtonInput<KeyCode>>,
    mut events: MessageReader<KeyboardInput>,
    spec: Res<AssetSpec>,
    mut form: ResMut<BootstrapForm>,
    mut next: ResMut<NextState<AssetState>>,
) {
    let modifier = keys.any_pressed([
        KeyCode::SuperLeft,
        KeyCode::SuperRight,
        KeyCode::ControlLeft,
        KeyCode::ControlRight,
    ]);
    if modifier && keys.just_pressed(KeyCode::KeyV) {
        if let Some(pasted) = read_clipboard() {
            let target = if form.focus_token {
                &mut form.source.auth_token
            } else {
                &mut form.source.base_url
            };
            target.push_str(&pasted);
            form.error = None;
        }
        events.clear();
        return;
    }

    for event in events.read() {
        if event.state != ButtonState::Pressed {
            continue;
        }
        match &event.logical_key {
            Key::Tab => form.focus_token = !form.focus_token,
            Key::Escape => form.error = None,
            Key::Backspace => {
                let target = if form.focus_token {
                    &mut form.source.auth_token
                } else {
                    &mut form.source.base_url
                };
                target.pop();
            }
            Key::Enter => match form.source.normalized_url() {
                Ok(_) => {
                    if let Some(file) = spec.source_file()
                        && let Err(err) = form.source.save(&file)
                    {
                        form.error = Some(format!("Could not save config: {err}"));
                        return;
                    }
                    form.error = None;
                    next.set(AssetState::Downloading);
                    return;
                }
                Err(err) => form.error = Some(err),
            },
            Key::Character(text) if !modifier => {
                let target = if form.focus_token {
                    &mut form.source.auth_token
                } else {
                    &mut form.source.base_url
                };
                for ch in text.chars().filter(|c| !c.is_control()) {
                    target.push(ch);
                }
                form.error = None;
            }
            _ => {}
        }
    }
}

fn update_setup_ui(form: Res<BootstrapForm>, mut texts: Query<(&mut Text2d, &SetupField)>) {
    if !form.is_changed() {
        return;
    }
    let url_cursor = if !form.focus_token { "_" } else { "" };
    let tok_cursor = if form.focus_token { "_" } else { "" };
    for (mut text, field) in &mut texts {
        match field {
            SetupField::Url => **text = format!("{}{url_cursor}", form.source.base_url),
            SetupField::Token => {
                let masked = "*".repeat(form.source.auth_token.chars().count());
                **text = format!("{masked}{tok_cursor}");
            }
            SetupField::Error => **text = form.error.clone().unwrap_or_default(),
        }
    }
}

fn spawn_download_ui(mut commands: Commands, spec: Res<AssetSpec>) {
    commands.spawn((Camera2d, BootstrapEntity));
    let left = -BAR_W * 0.5;

    commands.spawn((
        BootstrapEntity,
        OffStage,
        Sprite::from_color(Color::srgb(0.06, 0.07, 0.10), Vec2::new(4000.0, 4000.0)),
        Transform::from_xyz(0.0, 0.0, 0.0),
    ));
    commands.spawn((
        BootstrapEntity,
        OffStage,
        Sprite::from_color(Color::srgb(0.28, 0.34, 0.46), Vec2::new(684.0, 204.0)),
        Transform::from_xyz(0.0, 0.0, 1.0),
    ));
    commands.spawn((
        BootstrapEntity,
        OffStage,
        Sprite::from_color(Color::srgb(0.11, 0.13, 0.18), Vec2::new(680.0, 200.0)),
        Transform::from_xyz(0.0, 0.0, 2.0),
    ));
    commands.spawn(label_bundle(
        format!("{} - Downloading Assets", spec.display_name),
        22.0,
        Color::srgb(0.92, 0.95, 1.0),
        Vec3::new(left, 56.0, 5.0),
        BAR_W,
    ));
    commands.spawn((
        StatusText,
        label_bundle(
            "Connecting...",
            15.0,
            Color::srgb(0.76, 0.84, 0.94),
            Vec3::new(left, 14.0, 5.0),
            BAR_W,
        ),
    ));
    // Progress bar frame & fill
    commands.spawn((
        BootstrapEntity,
        OffStage,
        Sprite::from_color(
            Color::srgb(0.30, 0.38, 0.50),
            Vec2::new(BAR_W + 2.0, BAR_H + 2.0),
        ),
        Transform::from_xyz(0.0, -34.0, 3.0),
    ));
    commands.spawn((
        BootstrapEntity,
        OffStage,
        Sprite::from_color(Color::srgb(0.05, 0.06, 0.09), Vec2::new(BAR_W, BAR_H)),
        Transform::from_xyz(0.0, -34.0, 4.0),
    ));
    commands.spawn((
        BootstrapEntity,
        OffStage,
        ProgressFill,
        Sprite::from_color(Color::srgb(0.26, 0.76, 0.46), Vec2::new(0.0, BAR_H)),
        Anchor::CENTER_LEFT,
        Transform::from_xyz(left, -34.0, 5.0),
    ));
}

fn start_download(
    mut commands: Commands,
    spec: Res<AssetSpec>,
    root: Res<AssetRoot>,
    form: Res<BootstrapForm>,
) {
    let progress = Arc::new(Mutex::new(SyncProgress {
        status: "Connecting...".into(),
        ..default()
    }));
    let thread_progress = progress.clone();
    let source = form.source.clone();
    let dest = root.0.clone();
    let sentinel = spec.sentinel.clone();
    let optional = spec.optional_packs.clone();

    thread::spawn(move || {
        let result = sync_packs(&source, &dest, &sentinel, &optional, Some(&thread_progress));
        if let Ok(mut guard) = thread_progress.lock() {
            guard.finished = Some(result);
        }
    });

    commands.insert_resource(ActiveDownload { progress });
}

#[allow(clippy::too_many_arguments)]
fn poll_download(
    mut commands: Commands,
    download: Res<ActiveDownload>,
    root: Res<AssetRoot>,
    callback: Option<Res<OnReadyCallback>>,
    mut form: ResMut<BootstrapForm>,
    mut next: ResMut<NextState<AssetState>>,
    mut status_q: Query<&mut Text2d, With<StatusText>>,
    mut bar_q: Query<&mut Sprite, With<ProgressFill>>,
) {
    let snapshot = match download.progress.lock() {
        Ok(guard) => guard.clone(),
        Err(_) => return,
    };

    if let Ok(mut text) = status_q.single_mut() {
        if snapshot.bytes_total > 0 {
            let done_mb = snapshot.bytes_done as f64 / (1024.0 * 1024.0);
            let total_mb = snapshot.bytes_total as f64 / (1024.0 * 1024.0);
            let pct = ((snapshot.bytes_done as f64 / snapshot.bytes_total as f64) * 100.0)
                .clamp(0.0, 100.0);
            if snapshot.bytes_per_sec >= 1024.0 {
                let speed_mb = snapshot.bytes_per_sec / (1024.0 * 1024.0);
                **text = format!(
                    "{}  {done_mb:.1}/{total_mb:.1} MB ({pct:.0}%, {speed_mb:.1} MB/s)",
                    snapshot.status
                );
            } else {
                **text = format!(
                    "{}  {done_mb:.1}/{total_mb:.1} MB ({pct:.0}%)",
                    snapshot.status
                );
            }
        } else {
            **text = snapshot.status.clone();
        }
    }
    if let Ok(mut sprite) = bar_q.single_mut() {
        let ratio = if snapshot.bytes_total > 0 {
            (snapshot.bytes_done as f32 / snapshot.bytes_total as f32).clamp(0.0, 1.0)
        } else {
            0.0
        };
        sprite.custom_size = Some(Vec2::new(BAR_W * ratio, BAR_H));
    }

    if let Some(result) = snapshot.finished {
        commands.remove_resource::<ActiveDownload>();
        match result {
            Ok(()) => {
                if let Some(cb) = callback {
                    cb.0(&root.0);
                }
                next.set(AssetState::Ready);
            }
            Err(err) => {
                form.error = Some(err);
                next.set(AssetState::Setup);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use flate2::Compression;
    use flate2::write::GzEncoder;

    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = env::temp_dir().join(format!(
            "platformer_core_remote_{name}_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn make_tar_gz(entries: &[(&str, &[u8])]) -> (Vec<u8>, String) {
        let encoder = GzEncoder::new(Vec::new(), Compression::default());
        let mut builder = tar::Builder::new(encoder);
        for (path, data) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder.append_data(&mut header, path, *data).unwrap();
        }
        let bytes = builder.into_inner().unwrap().finish().unwrap();
        let sha = hex_lower(&Sha256::digest(&bytes));
        (bytes, sha)
    }

    fn start_mock_server(
        routes: BTreeMap<String, Vec<u8>>,
        expected_auth: Option<String>,
    ) -> (String, Arc<AtomicUsize>, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_bg = hits.clone();
        let handle = thread::spawn(move || {
            listener.set_nonblocking(false).unwrap();
            for stream in listener.incoming().take(6) {
                let Ok(mut stream) = stream else { break };
                let mut req_buf = [0u8; 4096];
                let n = stream.read(&mut req_buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&req_buf[..n]);
                let first_line = req.lines().next().unwrap_or("");
                let path = first_line.split_whitespace().nth(1).unwrap_or("/");
                if path == "/__stop" {
                    let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
                    break;
                }
                hits_bg.fetch_add(1, Ordering::SeqCst);
                let auth_ok = match &expected_auth {
                    Some(expected) => req.lines().any(|line| line.eq_ignore_ascii_case(expected)),
                    None => true,
                };
                if !auth_ok {
                    let _ = stream.write_all(
                        b"HTTP/1.1 403 Forbidden\r\nContent-Length: 9\r\nConnection: close\r\n\r\nForbidden",
                    );
                    continue;
                }
                match routes.get(path) {
                    Some(body) => {
                        let header = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = stream.write_all(header.as_bytes());
                        let _ = stream.write_all(body);
                    }
                    None => {
                        let _ = stream.write_all(
                            b"HTTP/1.1 404 Not Found\r\nContent-Length: 9\r\nConnection: close\r\n\r\nNot Found",
                        );
                    }
                }
            }
        });
        (format!("http://{addr}"), hits, handle)
    }

    #[test]
    fn sync_downloads_verifies_unpacks_and_caches_packs() {
        let (pack_bytes, pack_sha) = make_tar_gz(&[("fonts/fb_txt.png", b"PNGDATA")]);
        let manifest = format!(
            r#"{{"version":1,"packs":[{{"id":"base","file":"base.tar.gz","sha256":"{pack_sha}","bytes":{},"required":true}}]}}"#,
            pack_bytes.len()
        );
        let mut routes = BTreeMap::new();
        routes.insert("/manifest.json".into(), manifest.into_bytes());
        routes.insert("/base.tar.gz".into(), pack_bytes);
        let (url, hits, server) =
            start_mock_server(routes, Some("authorization: bearer secret123".into()));

        let dest = temp_dir("sync_ok");
        let source = AssetSource {
            base_url: url.clone(),
            auth_token: "secret123".into(),
            auth_header: String::new(),
        };

        // First sync fetches manifest + base.tar.gz (2 requests).
        sync_packs(&source, &dest, Path::new("fonts/fb_txt.png"), &[], None).unwrap();
        assert_eq!(fs::read(dest.join("fonts/fb_txt.png")).unwrap(), b"PNGDATA");
        assert_eq!(hits.load(Ordering::SeqCst), 2);

        // Second sync fetches only manifest.json (1 request) — pack is cached.
        sync_packs(&source, &dest, Path::new("fonts/fb_txt.png"), &[], None).unwrap();
        assert_eq!(hits.load(Ordering::SeqCst), 3);

        // Offline sync with dead server succeeds using cached files.
        let dead = AssetSource {
            base_url: "http://127.0.0.1:1".into(),
            ..default()
        };
        sync_packs(&dead, &dest, Path::new("fonts/fb_txt.png"), &[], None).unwrap();

        let _ = ureq::get(&format!("{url}/__stop")).call();
        let _ = server.join();
        let _ = fs::remove_dir_all(&dest);
    }

    #[test]
    fn sync_rejects_bad_sha256_and_path_traversal() {
        let (pack_bytes, _) = make_tar_gz(&[("fonts/fb_txt.png", b"PNGDATA")]);
        let bad_sha = "0".repeat(64);
        let manifest = format!(
            r#"{{"version":1,"packs":[{{"id":"base","file":"base.tar.gz","sha256":"{bad_sha}","bytes":{},"required":true}}]}}"#,
            pack_bytes.len()
        );
        let mut routes = BTreeMap::new();
        routes.insert("/manifest.json".into(), manifest.into_bytes());
        routes.insert("/base.tar.gz".into(), pack_bytes);
        let (url, _, server) = start_mock_server(routes, None);

        let dest = temp_dir("bad_sha");
        let source = AssetSource {
            base_url: url.clone(),
            ..default()
        };
        let err = sync_packs(&source, &dest, Path::new("fonts/fb_txt.png"), &[], None).unwrap_err();
        assert!(err.contains("SHA-256 mismatch"), "{err}");
        assert!(!dest.join("fonts/fb_txt.png").exists());

        assert!(validate_relative_path(Path::new("../escape.txt")).is_err());
        assert!(validate_relative_path(Path::new("/etc/passwd")).is_err());

        let _ = ureq::get(&format!("{url}/__stop")).call();
        let _ = server.join();
        let _ = fs::remove_dir_all(&dest);
    }

    #[test]
    fn source_persists_round_trip() {
        let dir = temp_dir("source_rt");
        let file = SaveFile::new(dir.join("asset_source.json"));
        let source = AssetSource {
            base_url: "https://r2.example.com/flashback".into(),
            auth_token: "tok_abc".into(),
            auth_header: "X-Api-Key".into(),
        };
        source.save(&file).unwrap();
        assert_eq!(AssetSource::load(&file), Some(source));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn bootstrap_ui_stays_on_default_layer_with_layers_plugin() {
        use bevy::camera::visibility::RenderLayers;

        use crate::layers::{LayerDepths, LayersPlugin};

        let mut app = App::new();
        app.add_plugins((
            TransformPlugin,
            LayersPlugin::new(LayerDepths {
                world: -260.0,
                front: -85.5,
                overlay: 500.0,
            }),
        ))
        .insert_resource(AssetSpec {
            app_name: "test-game".into(),
            display_name: "Test Game".into(),
            env_prefix: "TEST_GAME".into(),
            local_rel: PathBuf::from("assets/local"),
            bundle_subdir: "test".into(),
            manifest_dir: None,
            sentinel: PathBuf::from("sentinel.dat"),
            optional_packs: Vec::new(),
        })
        .insert_resource(BootstrapForm {
            source: AssetSource::default(),
            focus_token: false,
            error: None,
        })
        .add_systems(Startup, (spawn_setup_ui, spawn_download_ui));

        app.update();

        let world = app.world_mut();
        let mut query = world.query_filtered::<(Entity, Option<&RenderLayers>), (
            With<BootstrapEntity>,
            Or<(With<Sprite>, With<Text2d>)>,
        )>();
        let items: Vec<_> = query.iter(world).collect();
        assert!(!items.is_empty());
        for (entity, layers) in items {
            assert_eq!(
                layers.cloned().unwrap_or_default(),
                RenderLayers::default(),
                "bootstrap entity {entity:?} moved off layer 0"
            );
        }
    }

    fn parse_range_header(req: &str) -> Option<u64> {
        for line in req.lines() {
            if let Some((name, val)) = line.split_once(':')
                && name.trim().eq_ignore_ascii_case("range")
                && let Some(rest) = val.trim().strip_prefix("bytes=")
                && let Some((start, _)) = rest.split_once('-')
            {
                return start.trim().parse::<u64>().ok();
            }
        }
        None
    }

    #[test]
    fn sync_downloads_packs_in_parallel_and_tracks_progress() {
        let mut routes: BTreeMap<String, Vec<u8>> = BTreeMap::new();
        let mut manifest_packs = Vec::new();
        for i in 0..4 {
            let payload = vec![b'A' + i as u8; 16 * 1024];
            let (bytes, sha) = make_tar_gz(&[(&format!("f{i}.bin"), &payload)]);
            manifest_packs.push(format!(
                r#"{{"id":"p{i}","file":"p{i}.tar.gz","sha256":"{sha}","bytes":{},"required":true}}"#,
                bytes.len()
            ));
            routes.insert(format!("/p{i}.tar.gz"), bytes);
        }
        let manifest = format!(r#"{{"version":1,"packs":[{}]}}"#, manifest_packs.join(","));
        routes.insert("/manifest.json".into(), manifest.into_bytes());

        let routes = Arc::new(routes);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let in_flight = Arc::new(AtomicUsize::new(0));
        let peak_in_flight = Arc::new(AtomicUsize::new(0));

        let stop_bg = stop.clone();
        let in_flight_bg = in_flight.clone();
        let peak_bg = peak_in_flight.clone();
        let routes_bg = routes.clone();
        let server = thread::spawn(move || {
            let mut handlers = Vec::new();
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                if stop_bg.load(Ordering::Acquire) {
                    break;
                }
                let routes = routes_bg.clone();
                let in_flight = in_flight_bg.clone();
                let peak = peak_bg.clone();
                handlers.push(thread::spawn(move || {
                    let mut req_buf = [0u8; 4096];
                    let n = stream.read(&mut req_buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&req_buf[..n]);
                    let path = req
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("/");
                    if path == "/__stop" {
                        let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
                        return;
                    }
                    let is_pack = path.ends_with(".tar.gz");
                    if is_pack {
                        let now = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                        peak.fetch_max(now, Ordering::SeqCst);
                        thread::sleep(Duration::from_millis(80));
                    }
                    if let Some(body) = routes.get(path) {
                        let header = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = stream.write_all(header.as_bytes());
                        let _ = stream.write_all(body);
                    }
                    if is_pack {
                        in_flight.fetch_sub(1, Ordering::SeqCst);
                    }
                }));
            }
            for h in handlers {
                let _ = h.join();
            }
        });

        let dest = temp_dir("parallel");
        let source = AssetSource {
            base_url: format!("http://{addr}"),
            ..default()
        };
        let progress = Arc::new(Mutex::new(SyncProgress::default()));
        sync_packs_with_options(
            &source,
            &dest,
            Path::new("f0.bin"),
            &[],
            Some(&progress),
            4,
            2,
            Duration::from_millis(10),
        )
        .unwrap();

        stop.store(true, Ordering::Release);
        let _ = ureq::get(&format!("http://{addr}/__stop")).call();
        let _ = server.join();

        assert!(
            peak_in_flight.load(Ordering::SeqCst) >= 2,
            "expected concurrent downloads, peak was {}",
            peak_in_flight.load(Ordering::SeqCst)
        );
        for i in 0..4 {
            assert_eq!(
                fs::read(dest.join(format!("f{i}.bin"))).unwrap().len(),
                16 * 1024
            );
        }
        let snap = progress.lock().unwrap().clone();
        assert_eq!(snap.pack_count, 4);
        assert_eq!(snap.pack_index, 4);
        assert_eq!(snap.bytes_done, snap.bytes_total);
        let _ = fs::remove_dir_all(&dest);
    }

    #[test]
    fn sync_resumes_interrupted_download_with_range_and_retries() {
        // Use uncompressible pseudo-random bytes so the gzip archive is large enough to split.
        let mut payload = vec![0u8; 32 * 1024];
        let mut state: u32 = 0x1234_5678;
        for b in &mut payload {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            *b = (state >> 24) as u8;
        }
        let (pack_bytes, pack_sha) = make_tar_gz(&[("data.bin", &payload)]);
        let cut = pack_bytes.len() / 2;
        assert!(cut > 100);
        let manifest = format!(
            r#"{{"version":1,"packs":[{{"id":"big","file":"big.tar.gz","sha256":"{pack_sha}","bytes":{},"required":true}}]}}"#,
            pack_bytes.len()
        );

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let pack_attempts = Arc::new(AtomicUsize::new(0));
        let observed_ranges = Arc::new(Mutex::new(Vec::<Option<u64>>::new()));

        let attempts_bg = pack_attempts.clone();
        let ranges_bg = observed_ranges.clone();
        let pack_bg = pack_bytes.clone();
        let manifest_bg = manifest.into_bytes();
        let server = thread::spawn(move || {
            for stream in listener.incoming().take(6) {
                let Ok(mut stream) = stream else { break };
                let mut req_buf = [0u8; 4096];
                let n = stream.read(&mut req_buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&req_buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");
                if path == "/__stop" {
                    let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
                    break;
                }
                if path == "/manifest.json" {
                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        manifest_bg.len()
                    );
                    let _ = stream.write_all(header.as_bytes());
                    let _ = stream.write_all(&manifest_bg);
                    continue;
                }
                if path == "/big.tar.gz" {
                    let attempt = attempts_bg.fetch_add(1, Ordering::SeqCst);
                    let range_start = parse_range_header(&req);
                    ranges_bg.lock().unwrap().push(range_start);
                    match attempt {
                        0 => {
                            // Send only the first half and drop the connection mid-stream.
                            let header = format!(
                                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                pack_bg.len()
                            );
                            let _ = stream.write_all(header.as_bytes());
                            let _ = stream.write_all(&pack_bg[..cut]);
                        }
                        1 => {
                            // Transient 503 error on first retry.
                            let _ = stream.write_all(
                                b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 4\r\nConnection: close\r\n\r\nbusy",
                            );
                        }
                        _ => {
                            // Serve exact tail via 206 Partial Content.
                            let start = range_start.unwrap_or(0) as usize;
                            let tail = &pack_bg[start..];
                            let end = pack_bg.len() - 1;
                            let header = format!(
                                "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start}-{end}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                pack_bg.len(),
                                tail.len()
                            );
                            let _ = stream.write_all(header.as_bytes());
                            let _ = stream.write_all(tail);
                        }
                    }
                }
            }
        });

        let dest = temp_dir("resume_retry");
        let source = AssetSource {
            base_url: format!("http://{addr}"),
            ..default()
        };
        sync_packs_with_options(
            &source,
            &dest,
            Path::new("data.bin"),
            &[],
            None,
            2,
            4,
            Duration::from_millis(10),
        )
        .unwrap();

        let _ = ureq::get(&format!("http://{addr}/__stop")).call();
        let _ = server.join();

        assert_eq!(pack_attempts.load(Ordering::SeqCst), 3);
        let ranges = observed_ranges.lock().unwrap().clone();
        assert_eq!(ranges, vec![None, Some(cut as u64), Some(cut as u64)]);
        assert_eq!(fs::read(dest.join("data.bin")).unwrap(), payload);
        assert!(!dest.join(".tmp").exists());
        let _ = fs::remove_dir_all(&dest);
    }

    #[test]
    fn sync_recovers_from_corrupt_partial_and_range_fallback() {
        let (a_bytes, a_sha) = make_tar_gz(&[("a.txt", b"ALPHA_PAYLOAD_0123456789")]);
        let (b_bytes, b_sha) = make_tar_gz(&[("b.txt", b"BRAVO_PAYLOAD_0123456789")]);
        let (c_bytes, c_sha) = make_tar_gz(&[("c.txt", b"CHARLIE_PAYLOAD_0123456789")]);
        let manifest = format!(
            r#"{{"version":1,"packs":[
                {{"id":"a","file":"a.tar.gz","sha256":"{a_sha}","bytes":{},"required":true}},
                {{"id":"b","file":"b.tar.gz","sha256":"{b_sha}","bytes":{},"required":true}},
                {{"id":"c","file":"c.tar.gz","sha256":"{c_sha}","bytes":{},"required":true}}
            ]}}"#,
            a_bytes.len(),
            b_bytes.len(),
            c_bytes.len()
        );

        let dest = temp_dir("corrupt_partial");
        let tmp = dest.join(".tmp");
        fs::create_dir_all(&tmp).unwrap();
        // `a`: corrupt partial file (half size) -> resumed 206 fails SHA-256 -> auto re-downloads from 0.
        fs::write(tmp.join("a.tar.gz.part"), vec![0xFF; a_bytes.len() / 2]).unwrap();
        // `b`: valid first half -> server ignores Range and sends 200 OK full body -> truncates cleanly.
        fs::write(tmp.join("b.tar.gz.part"), &b_bytes[..b_bytes.len() / 2]).unwrap();
        // `c`: already completely downloaded on disk -> verified locally without any HTTP request!
        fs::write(tmp.join("c.tar.gz.part"), &c_bytes).unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let c_hits = Arc::new(AtomicUsize::new(0));
        let c_hits_bg = c_hits.clone();
        let a_bg = a_bytes.clone();
        let b_bg = b_bytes.clone();
        let manifest_bg = manifest.into_bytes();

        let server = thread::spawn(move || {
            for stream in listener.incoming().take(10) {
                let Ok(mut stream) = stream else { break };
                let mut req_buf = [0u8; 4096];
                let n = stream.read(&mut req_buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&req_buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");
                if path == "/__stop" {
                    let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
                    break;
                }
                match path {
                    "/manifest.json" => {
                        let header = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            manifest_bg.len()
                        );
                        let _ = stream.write_all(header.as_bytes());
                        let _ = stream.write_all(&manifest_bg);
                    }
                    "/a.tar.gz" => {
                        if let Some(start) = parse_range_header(&req) {
                            let tail = &a_bg[start as usize..];
                            let header = format!(
                                "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start}-{}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                a_bg.len() - 1,
                                a_bg.len(),
                                tail.len()
                            );
                            let _ = stream.write_all(header.as_bytes());
                            let _ = stream.write_all(tail);
                        } else {
                            let header = format!(
                                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                a_bg.len()
                            );
                            let _ = stream.write_all(header.as_bytes());
                            let _ = stream.write_all(&a_bg);
                        }
                    }
                    "/b.tar.gz" => {
                        // Deliberately ignore Range header and respond with full 200 OK.
                        let header = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            b_bg.len()
                        );
                        let _ = stream.write_all(header.as_bytes());
                        let _ = stream.write_all(&b_bg);
                    }
                    "/c.tar.gz" => {
                        c_hits_bg.fetch_add(1, Ordering::SeqCst);
                        let _ = stream.write_all(
                            b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        );
                    }
                    _ => {}
                }
            }
        });

        let source = AssetSource {
            base_url: format!("http://{addr}"),
            ..default()
        };
        sync_packs_with_options(
            &source,
            &dest,
            Path::new("a.txt"),
            &[],
            None,
            1,
            3,
            Duration::from_millis(5),
        )
        .unwrap();

        let _ = ureq::get(&format!("http://{addr}/__stop")).call();
        let _ = server.join();

        assert_eq!(c_hits.load(Ordering::SeqCst), 0);
        assert_eq!(
            fs::read(dest.join("a.txt")).unwrap(),
            b"ALPHA_PAYLOAD_0123456789"
        );
        assert_eq!(
            fs::read(dest.join("b.txt")).unwrap(),
            b"BRAVO_PAYLOAD_0123456789"
        );
        assert_eq!(
            fs::read(dest.join("c.txt")).unwrap(),
            b"CHARLIE_PAYLOAD_0123456789"
        );
        let _ = fs::remove_dir_all(&dest);
    }
}
