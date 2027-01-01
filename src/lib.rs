//! Reusable 2D platformer building blocks on top of Bevy `0.20.1`.
//!
//! Add [`PlatformerCorePlugin`] to register the core headless-safe resources,
//! messages, and [`CoreSystemSet`] schedule (`HotReload` -> `Input` ->
//! `Interact` -> `Cutscene` -> `Physics` -> `Camera`), then attach any
//! optional render or lifecycle plugins you need:
//! - [`window::WindowControlsPlugin`] — borderless fullscreen toggle and startup maximize.
//! - [`layers::LayersPlugin`] — 4-camera `Backdrop`/`World`/`Front`/`Overlay` depth sorting.
//! - `remote_assets::AssetBootstrapPlugin` *(feature `remote_assets`)* — HTTPS pack sync UI.
//! - [`air::AirPlugin`] — ambient wrapping motes and foliage drifters.
//! - [`sway::SwayRenderPlugin`] — GPU bend/turn shader for [`sway::SwayMaterial`].
//! - [`force_field::ForceFieldRenderPlugin`] — animated fresnel force-field shader for [`force_field::ForceFieldMaterial`].
//! - [`distortion::DistortionRenderPlugin`] — radial space-warp shockwaves.
//! - [`heat_haze::HeatHazeRenderPlugin`] — shimmering heat-haze emitters.
//! - [`grade::GradeRenderPlugin`] — 3D-LUT color grading and lighting tint.
//! - [`glow::GlowRenderPlugin`] — multi-pass sRGB bloom and card vignette.
//!
//! See the repository `README.md` and `docs/COMPONENTS.md` for a full
//! module-by-module guide and examples.

pub mod air;
pub mod assets;
pub mod autotile;
pub mod bridge;
pub mod camera;
pub mod capture;
pub mod chains;
pub mod collapse;
pub mod combat;
pub mod coop;
pub mod curve;
pub mod cutscene;
pub mod destruct;
pub mod distortion;
pub mod editor;
pub mod fire;
pub mod footsteps;
pub mod force_field;
pub mod glow;
pub mod grade;
pub mod hazards;
pub mod health_bar;
pub mod hearing;
pub mod heat_haze;
pub mod hot_reload;
pub mod input;
pub mod interact;
pub mod json;
pub mod layers;
pub mod ldtk;
pub mod net;
pub mod parallax;
pub mod particles;
pub mod pathing;
pub mod physics;
pub mod rain;
#[cfg(all(feature = "remote_assets", not(target_arch = "wasm32")))]
pub mod remote_assets;
#[cfg(all(feature = "remote_assets", target_arch = "wasm32"))]
#[path = "remote_assets_wasm.rs"]
pub mod remote_assets;
pub mod rope;
pub mod saves;
pub mod sound;
pub mod sway;
pub mod tiled;
pub mod tilemap;
pub mod weather;
pub mod window;
pub mod zipline;

use bevy::prelude::*;

use crate::assets::PngAssetCache;
use crate::camera::{CameraRig, CameraShake, update_platformer_camera};
use crate::cutscene::{
    CutsceneDirector, CutsceneFinishedEvent, CutsceneInput, CutsceneLibrary, PlayCutsceneEvent,
    start_cutscene_director, update_cutscene_director,
};
use crate::distortion::{DistortionWaves, update_distortion_waves};
use crate::hot_reload::{HotReloadWatcher, ReloadEvent, poll_hot_reload};
use crate::interact::{
    DoorLockedEvent, EntitySpriteRegistry, Inventory, PendingSceneActions, PickupEvent,
    SceneActionEvent, clear_interact_inputs, dispatch_scene_actions, update_interactables,
    update_pickups, update_trigger_volumes,
};
use crate::particles::{DropLanded, move_debris, move_drops, wet_tiles, work_drips, work_stains};
use crate::physics::{
    MovingPlatforms, PhysicsClock, PhysicsConfig, step_fixed_simulation, sync_tilemap_visuals,
};
use crate::rope::swing_ropes;
use crate::sound::{Hearing, PlaySound, hold_sounds, hum, play_sounds};
use crate::sway::{Shock, Wind, sway};
use crate::tilemap::TileMapDirty;

/// System sets shared by the platformer systems.
#[derive(SystemSet, Debug, Clone, PartialEq, Eq, Hash)]
pub enum CoreSystemSet {
    HotReload,
    Input,
    Interact,
    Cutscene,
    Physics,
    Camera,
}

/// Registers the core resources, messages and systems. Runs without render or
/// audio plugins.
///
/// `Update` runs the [`CoreSystemSet`]s from `HotReload` to `Camera` in order;
/// games write their input in `Input`. Gameplay interactions, elevators and
/// bodies are paused while a cutscene plays. Files are reloaded only once a game
/// watches them through [`HotReloadWatcher`].
pub struct PlatformerCorePlugin;

impl Plugin for PlatformerCorePlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<Time>()
            .init_resource::<TileMapDirty>()
            .init_resource::<CameraShake>()
            .init_resource::<DistortionWaves>()
            .init_resource::<Wind>()
            .init_resource::<CameraRig>()
            .init_resource::<PngAssetCache>()
            .init_resource::<PhysicsConfig>()
            .init_resource::<PhysicsClock>()
            .init_resource::<MovingPlatforms>()
            .init_resource::<EntitySpriteRegistry>()
            .init_resource::<Inventory>()
            .init_resource::<PendingSceneActions>()
            .init_resource::<CutsceneLibrary>()
            .init_resource::<CutsceneDirector>()
            .init_resource::<CutsceneInput>()
            .init_resource::<HotReloadWatcher>()
            .init_resource::<Hearing>()
            .add_message::<ReloadEvent>()
            .add_message::<PickupEvent>()
            .add_message::<DoorLockedEvent>()
            .add_message::<PlayCutsceneEvent>()
            .add_message::<CutsceneFinishedEvent>()
            .add_message::<SceneActionEvent>()
            .add_message::<DropLanded>()
            .add_message::<Shock>()
            .add_message::<PlaySound>()
            .configure_sets(
                Update,
                (
                    CoreSystemSet::HotReload,
                    CoreSystemSet::Input,
                    CoreSystemSet::Interact,
                    CoreSystemSet::Cutscene,
                    CoreSystemSet::Physics,
                    CoreSystemSet::Camera,
                )
                    .chain(),
            )
            .add_systems(Update, poll_hot_reload.in_set(CoreSystemSet::HotReload))
            .add_systems(
                Update,
                (
                    (
                        update_pickups,
                        update_interactables,
                        update_trigger_volumes,
                        dispatch_scene_actions,
                    )
                        .chain()
                        .run_if(no_cutscene_playing),
                    // Also during a cutscene, so that no press is queued.
                    clear_interact_inputs.after(dispatch_scene_actions),
                )
                    .in_set(CoreSystemSet::Interact),
            )
            .add_systems(
                Update,
                (
                    (start_cutscene_director, update_cutscene_director)
                        .chain()
                        .in_set(CoreSystemSet::Cutscene),
                    (step_fixed_simulation, sync_tilemap_visuals)
                        .chain()
                        .in_set(CoreSystemSet::Physics),
                    (
                        swing_ropes,
                        (
                            sway,
                            (work_stains, work_drips, move_debris, move_drops, wet_tiles).chain(),
                        ),
                    )
                        .chain()
                        .run_if(no_cutscene_playing)
                        .after(step_fixed_simulation)
                        .in_set(CoreSystemSet::Physics),
                    update_platformer_camera.in_set(CoreSystemSet::Camera),
                    update_distortion_waves.after(CoreSystemSet::Camera),
                    (play_sounds, (hum, hold_sounds).chain()).after(CoreSystemSet::Camera),
                ),
            );
    }
}

fn no_cutscene_playing(director: Option<Res<CutsceneDirector>>) -> bool {
    !director.is_some_and(|director| director.is_active())
}
