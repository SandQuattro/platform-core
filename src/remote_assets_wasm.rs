//! Browser (`wasm32`) companion surface for [`crate::remote_assets`].
//!
//! In the browser, asset packs are streamed and cached via `fetch` +
//! `CacheStorage` before Bevy boots into an in-memory VFS, so
//! [`AssetBootstrapPlugin`] transitions directly into [`AssetState::Ready`] and
//! fires the optional `on_ready` callback without pulling in `ureq`/`rustls`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use bevy::prelude::*;

use crate::saves::SaveFile;

/// Lifecycle state driven by [`AssetBootstrapPlugin`].
#[derive(States, Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum AssetState {
    /// Waiting for user configuration (unused when web loader pre-seeds VFS).
    Setup,
    /// Fetching/unpacking packs (handled by the web loader before boot).
    Downloading,
    /// All required assets are available in the browser VFS.
    #[default]
    Ready,
}

/// Run condition that returns `true` when [`AssetState::Ready`] is active, or when
/// [`AssetBootstrapPlugin`] is not installed.
pub fn assets_ready(state: Option<Res<State<AssetState>>>) -> bool {
    state.is_none_or(|s| *s.get() == AssetState::Ready)
}

/// Resolved logical root holding the game's assets.
#[derive(Resource, Debug, Clone, PartialEq, Eq)]
pub struct AssetRoot(pub PathBuf);

/// Game-specific configuration for locating assets.
#[derive(Resource, Debug, Clone)]
pub struct AssetSpec {
    pub app_name: String,
    pub display_name: String,
    pub env_prefix: String,
    pub local_rel: PathBuf,
    pub bundle_subdir: String,
    pub manifest_dir: Option<PathBuf>,
    pub sentinel: PathBuf,
    pub optional_packs: Vec<String>,
}

impl AssetSpec {
    pub fn cache_dir(&self) -> Option<PathBuf> {
        Some(PathBuf::from("vfs"))
    }

    pub fn source_file(&self) -> Option<SaveFile> {
        SaveFile::of_user(&self.app_name, "asset_source.json")
    }

    pub fn resolve_dir(&self) -> (PathBuf, bool) {
        (PathBuf::from("vfs"), true)
    }

    pub fn load_source(&self) -> AssetSource {
        AssetSource::default()
    }
}

/// Placeholder source descriptor mirroring the native `AssetSource`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AssetSource {
    pub base_url: String,
    pub auth_token: String,
    pub auth_header: String,
}

type ReadyCallback = Arc<dyn Fn(&Path) + Send + Sync + 'static>;

/// Registers [`AssetState`] (starting in [`AssetState::Ready`]) and inserts
/// [`AssetRoot`] on `wasm32`.
pub struct AssetBootstrapPlugin {
    spec: AssetSpec,
    on_ready: Option<ReadyCallback>,
}

impl AssetBootstrapPlugin {
    pub fn new(spec: AssetSpec) -> Self {
        Self {
            spec,
            on_ready: None,
        }
    }

    pub fn on_ready(mut self, callback: impl Fn(&Path) + Send + Sync + 'static) -> Self {
        self.on_ready = Some(Arc::new(callback));
        self
    }
}

impl Plugin for AssetBootstrapPlugin {
    fn build(&self, app: &mut App) {
        let (root, _) = self.spec.resolve_dir();
        if let Some(cb) = &self.on_ready {
            cb(&root);
        }
        app.insert_resource(self.spec.clone())
            .insert_resource(AssetRoot(root))
            .init_state::<AssetState>();
    }
}
