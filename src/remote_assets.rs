//! Portable asset directory discovery and on-demand pack downloader for private
//! S3 / Cloudflare R2 / HTTPS servers.
//!
//! Games keep a lightweight binary and let the player supply the HTTPS URL (and
//! optional auth token) of their own private bucket serving `manifest.json` and
//! `.tar.gz` asset packs. Downloaded packs are SHA-256 verified, safely unpacked
//! into the user's application cache directory, and reused offline on future runs.

use std::collections::BTreeMap;
use std::env;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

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

/// Live progress reported from the background download thread.
#[derive(Debug, Clone, Default)]
pub struct SyncProgress {
    pub status: String,
    pub pack_index: usize,
    pub pack_count: usize,
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub finished: Option<Result<(), String>>,
}

fn http_agent() -> ureq::Agent {
    let config = ureq::Agent::config_builder()
        .timeout_connect(Some(CONNECT_TIMEOUT))
        .timeout_recv_response(Some(CONNECT_TIMEOUT))
        .timeout_per_read(Some(READ_TIMEOUT))
        .build();
    config.into()
}

fn http_get(
    agent: &ureq::Agent,
    url: &str,
    auth: Option<&(String, String)>,
) -> Result<ureq::http::Response<ureq::Body>, String> {
    let mut req = agent.get(url);
    if let Some((name, value)) = auth {
        req = req.header(name, value);
    }
    req.call().map_err(|err| format!("GET {url}: {err}"))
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
/// If the server is unreachable but `dest.join(sentinel)` already exists, succeeds
/// offline without failing.
pub fn sync_packs(
    source: &AssetSource,
    dest: &Path,
    sentinel: &Path,
    optional_packs: &[String],
    progress: Option<&Arc<Mutex<SyncProgress>>>,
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
    let manifest_text = match http_get(&agent, &manifest_url, auth.as_ref()) {
        Ok(mut response) => response
            .body_mut()
            .read_to_string()
            .map_err(|err| format!("read manifest.json: {err}"))?,
        Err(err) => {
            if dest.join(sentinel).exists() {
                report(&|p| p.status = "Offline — using cached assets".into());
                return Ok(());
            }
            return Err(err);
        }
    };

    let manifest = AssetManifest::parse(&manifest_text)?;
    fs::create_dir_all(dest).map_err(|err| format!("create {}: {err}", dest.display()))?;

    let mut installed = read_installed(dest);
    let wanted: Vec<&PackEntry> = manifest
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
        return sync_packs_list(
            &agent,
            &base_url,
            auth.as_ref(),
            dest,
            &manifest
                .packs
                .iter()
                .filter(|pack| pack.required || optional_packs.iter().any(|id| id == &pack.id))
                .collect::<Vec<_>>(),
            &mut installed,
            progress,
        );
    }

    sync_packs_list(
        &agent,
        &base_url,
        auth.as_ref(),
        dest,
        &wanted,
        &mut installed,
        progress,
    )?;

    if !dest.join(sentinel).exists() {
        return Err(format!(
            "packs unpacked, but expected file `{}` is still missing",
            sentinel.display()
        ));
    }
    Ok(())
}

fn sync_packs_list(
    agent: &ureq::Agent,
    base_url: &str,
    auth: Option<&(String, String)>,
    dest: &Path,
    wanted: &[&PackEntry],
    installed: &mut BTreeMap<String, String>,
    progress: Option<&Arc<Mutex<SyncProgress>>>,
) -> Result<(), String> {
    let report = |update: &dyn Fn(&mut SyncProgress)| {
        if let Some(shared) = progress
            && let Ok(mut guard) = shared.lock()
        {
            update(&mut guard);
        }
    };

    let tmp_dir = dest.join(".tmp");
    fs::create_dir_all(&tmp_dir).map_err(|err| err.to_string())?;
    let total_bytes: u64 = wanted.iter().map(|p| p.bytes).sum();
    let mut cumulative_done: u64 = 0;

    report(&|p| {
        p.pack_count = wanted.len();
        p.bytes_total = total_bytes;
        p.bytes_done = 0;
    });

    for (index, pack) in wanted.iter().enumerate() {
        let pack_url = format!("{base_url}/{}", pack.file);
        let tmp_file = tmp_dir.join(format!("{}.tar.gz.part", pack.id));
        report(&|p| {
            p.pack_index = index + 1;
            p.status = format!(
                "Downloading {} ({}/{})...",
                pack.id,
                index + 1,
                wanted.len()
            );
        });

        let mut response = http_get(agent, &pack_url, auth)?;
        let mut reader = response.body_mut().as_reader();
        let mut out = File::create(&tmp_file).map_err(|err| err.to_string())?;
        let mut hasher = Sha256::new();
        let mut buf = [0u8; 64 * 1024];
        let mut pack_done: u64 = 0;

        loop {
            let n = reader
                .read(&mut buf)
                .map_err(|err| format!("download {}: {err}", pack.file))?;
            if n == 0 {
                break;
            }
            out.write_all(&buf[..n]).map_err(|err| err.to_string())?;
            hasher.update(&buf[..n]);
            pack_done += n as u64;
            let done_now = cumulative_done + pack_done;
            report(&|p| p.bytes_done = done_now);
        }
        out.flush().map_err(|err| err.to_string())?;
        drop(out);

        let actual_sha = hex_lower(&hasher.finalize());
        if actual_sha != pack.sha256 {
            let _ = fs::remove_file(&tmp_file);
            return Err(format!(
                "SHA-256 mismatch for `{}`: expected {}, got {}",
                pack.file, pack.sha256, actual_sha
            ));
        }

        report(&|p| p.status = format!("Unpacking {}...", pack.id));
        let unpack_result = unpack_tar_gz(&tmp_file, dest);
        let _ = fs::remove_file(&tmp_file);
        unpack_result?;

        installed.insert(pack.id.clone(), pack.sha256.clone());
        write_installed(dest, installed)?;
        cumulative_done += pack.bytes.max(pack_done);
        report(&|p| p.bytes_done = cumulative_done.min(total_bytes));
    }

    let _ = fs::remove_dir_all(&tmp_dir);
    Ok(())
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
        format!("{} — Private Asset Server", spec.display_name),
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
        "Auth Token (optional — sent as Authorization: Bearer <token>):",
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
        format!("{} — Downloading Assets", spec.display_name),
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
            **text = format!(
                "{}  ({done_mb:.1} / {total_mb:.1} MB, {pct:.0}%)",
                snapshot.status
            );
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
}
