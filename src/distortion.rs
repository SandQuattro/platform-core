//! Fullscreen radial space-warp shockwave post-processing for 2D cameras.
//!
//! Spawns world-space lensing rings (expanding shockwaves or inward pinches) that bend
//! the rendered frame around muzzle blasts, heavy explosions, or portals, without
//! distorting fullscreen cutscenes.
//!
//! Add [`DistortionRenderPlugin`] in apps with a 2D render pipeline and attach
//! [`DistortionUniform`] to the active `Camera2d`. Games enqueue effects through the
//! [`DistortionWaves`] resource (automatically initialized and updated by
//! [`crate::PlatformerCorePlugin`]).

use bevy::asset::{AssetPath, embedded_asset, embedded_path};
use bevy::core_pipeline::fullscreen_material::{FullscreenMaterial, FullscreenMaterialPlugin};
use bevy::core_pipeline::schedule::{Core2d, Core2dSystems};
use bevy::core_pipeline::tonemapping::tonemapping;
use bevy::ecs::schedule::{ScheduleConfigs, ScheduleLabel};
use bevy::ecs::system::BoxedSystem;
use bevy::prelude::*;
use bevy::render::RenderApp;
use bevy::render::extract_component::ExtractComponent;
use bevy::render::render_resource::ShaderType;
use bevy::shader::ShaderRef;

use crate::camera::CameraRig;
use crate::cutscene::CutsceneDirector;

/// Maximum number of simultaneous fullscreen distortion rings.
pub const MAX_DISTORTION_WAVES: usize = 4;

/// Default displacement scale per unit strength in screen UV coordinates.
const BASE_STRENGTH: f32 = 0.034;

/// Fullscreen space-warp post-process uniform attached to `Camera2d`.
#[derive(Component, ExtractComponent, Clone, Copy, ShaderType, Default, Debug, PartialEq)]
#[extract_app(bevy::render::RenderApp)]
pub struct DistortionUniform {
    /// Up to 4 simultaneous shockwave rings: `(center_u, center_v, radius_v, strength)`.
    pub waves: [Vec4; MAX_DISTORTION_WAVES],
    /// `(aspect_ratio, 0, 0, 0)`.
    pub params: Vec4,
}

impl FullscreenMaterial for DistortionUniform {
    fn fragment_shader() -> ShaderRef {
        ShaderRef::Path(
            AssetPath::from_path_buf(embedded_path!("distortion.wgsl")).with_source("embedded"),
        )
    }

    fn schedule() -> impl ScheduleLabel + Clone {
        Core2d
    }

    fn schedule_configs(system: ScheduleConfigs<BoxedSystem>) -> ScheduleConfigs<BoxedSystem> {
        system
            .in_set(Core2dSystems::PostProcess)
            .before(tonemapping)
    }
}

/// Live world-space shockwave ring driven at half-speed time (`t = dt * 0.5`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DistortionWave {
    pub world_pos: Vec2,
    /// Current diameter in world pixels.
    pub size: f32,
    /// Expansion (or contraction if negative) speed in world pixels per half-speed second.
    pub grow_rate: f32,
    /// Velocity damping rate.
    pub lerp_decrease: f32,
    /// Remaining half-speed lifetime (`0.34` => `0.68s` visible).
    pub alpha: f32,
    /// Peak shader UV displacement strength.
    pub peak_strength: f32,
}

/// Resource tracking active space-warp shockwave rings projected into [`DistortionUniform`].
#[derive(Resource, Default, Debug)]
pub struct DistortionWaves {
    pub waves: Vec<DistortionWave>,
}

impl DistortionWaves {
    /// Adds a custom shockwave ring, evicting the oldest if more than [`MAX_DISTORTION_WAVES`]
    /// are active.
    pub fn push(&mut self, wave: DistortionWave) {
        if self.waves.len() >= MAX_DISTORTION_WAVES {
            self.waves.remove(0);
        }
        self.waves.push(wave);
    }

    /// Removes all active waves immediately (e.g. on level reset).
    pub fn clear(&mut self) {
        self.waves.clear();
    }

    /// Bold space-compression lensing wave (Bro in Black / Noisy Cricket style).
    pub fn spawn_shockwave(&mut self, world_pos: Vec2) {
        self.spawn_shockwave_scaled(world_pos, 1.0);
    }

    /// Bold space-compression lensing wave scaled in world size by `scale`.
    pub fn spawn_shockwave_scaled(&mut self, world_pos: Vec2, scale: f32) {
        let s = scale.max(0.1);
        self.push(DistortionWave {
            world_pos,
            size: 52.0 * s,
            grow_rate: 680.0 * s,
            lerp_decrease: 2.0,
            alpha: 0.34,
            peak_strength: 2.0 * BASE_STRENGTH,
        });
    }

    /// Smaller distortion ripple for regular blasts.
    pub fn spawn_blast(&mut self, world_pos: Vec2) {
        self.push(DistortionWave {
            world_pos,
            size: 42.0,
            grow_rate: 520.0,
            lerp_decrease: 1.5,
            alpha: 0.18,
            peak_strength: 0.026,
        });
    }

    /// Inward implosion/pinch ring that compresses space toward `world_pos`.
    pub fn spawn_pinch(&mut self, world_pos: Vec2) {
        self.push(DistortionWave {
            world_pos,
            size: 144.0,
            grow_rate: -400.0,
            lerp_decrease: 3.0,
            alpha: 0.4,
            peak_strength: 0.6 * BASE_STRENGTH,
        });
    }
}

/// Steps all active [`DistortionWaves`] and projects them into any [`DistortionUniform`]
/// attached to a 2D camera. Suppressed automatically while a cutscene is playing.
pub fn update_distortion_waves(
    time: Res<Time>,
    rig: Option<Res<CameraRig>>,
    director: Option<Res<CutsceneDirector>>,
    mut waves: ResMut<DistortionWaves>,
    mut cameras: Query<(&Projection, &Transform, &mut DistortionUniform)>,
) {
    if director.is_some_and(|d| d.is_active()) {
        for (_, _, mut uniform) in &mut cameras {
            uniform.waves = [Vec4::ZERO; MAX_DISTORTION_WAVES];
        }
        return;
    }

    let dt = time.delta_secs().clamp(0.0, 0.05);
    let t = (dt * 0.5).clamp(0.0, 0.033);
    for w in &mut waves.waves {
        w.size = (w.size + w.grow_rate * t).max(2.0);
        w.grow_rate *= (1.0 - w.lerp_decrease * t).max(0.0);
        w.alpha = (w.alpha - t).max(0.0);
    }
    waves.waves.retain(|w| w.alpha > 0.002);

    let fallback_half = rig.map_or(Vec2::new(199.0, 112.0), |r| r.fallback_viewport * 0.5);
    for (projection, cam_tf, mut uniform) in &mut cameras {
        let half = match projection {
            Projection::Orthographic(ortho) => {
                let h = ortho.area.half_size();
                if h.x > 1.0 && h.y > 1.0 {
                    h
                } else {
                    fallback_half
                }
            }
            _ => fallback_half,
        };
        let aspect = half.x / half.y.max(1.0);
        let cam_pos = cam_tf.translation.truncate();

        uniform.waves = [Vec4::ZERO; MAX_DISTORTION_WAVES];
        uniform.params = Vec4::new(aspect, 0.0, 0.0, 0.0);
        for (slot, w) in uniform.waves.iter_mut().zip(waves.waves.iter()) {
            let u = 0.5 + (w.world_pos.x - cam_pos.x) / (2.0 * half.x);
            let v = 0.5 - (w.world_pos.y - cam_pos.y) / (2.0 * half.y);
            let radius_v = (w.size * 0.5) / (2.0 * half.y);
            let rendered_alpha = (w.alpha * 3.2).clamp(0.0, 1.0);
            let strength = rendered_alpha * w.peak_strength;
            *slot = Vec4::new(u, v, radius_v, strength);
        }
    }
}

/// Registers [`DistortionUniform`] and its embedded `distortion.wgsl` fullscreen pass.
/// Safe to add in headless test apps (skips GPU pipeline registration when `RenderApp`
/// is not present).
pub struct DistortionRenderPlugin;

impl Plugin for DistortionRenderPlugin {
    fn build(&self, app: &mut App) {
        embedded_asset!(app, "distortion.wgsl");
        if app.get_sub_app(RenderApp).is_some() {
            app.add_plugins(FullscreenMaterialPlugin::<DistortionUniform>::default());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use bevy::time::TimeUpdateStrategy;

    use super::*;
    use crate::PlatformerCorePlugin;

    #[test]
    fn shockwave_expands_projects_to_uv_and_decays() {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, PlatformerCorePlugin))
            .insert_resource(TimeUpdateStrategy::ManualDuration(Duration::from_secs_f32(
                1.0 / 60.0,
            )));
        app.world_mut()
            .resource_mut::<CameraRig>()
            .fallback_viewport = Vec2::new(400.0, 200.0);
        let cam = app
            .world_mut()
            .spawn((
                Camera2d,
                Projection::Orthographic(OrthographicProjection::default_2d()),
                Transform::from_xyz(100.0, 50.0, 0.0),
                DistortionUniform::default(),
            ))
            .id();

        app.world_mut()
            .resource_mut::<DistortionWaves>()
            .spawn_shockwave(Vec2::new(100.0, 50.0));
        app.update();

        let uniform = *app.world().get::<DistortionUniform>(cam).unwrap();
        // Centered on camera => UV (0.5, 0.5), aspect 2.0, positive radius and strength.
        assert!((uniform.waves[0].x - 0.5).abs() < 1e-4);
        assert!((uniform.waves[0].y - 0.5).abs() < 1e-4);
        assert!(uniform.waves[0].z > 0.1);
        assert!(uniform.waves[0].w > 0.05);
        assert!((uniform.params.x - 2.0).abs() < 1e-4);

        // Decays completely after ~1 second.
        for _ in 0..80 {
            app.update();
        }
        assert!(app.world().resource::<DistortionWaves>().waves.is_empty());
        assert_eq!(
            app.world().get::<DistortionUniform>(cam).unwrap().waves[0],
            Vec4::ZERO
        );
    }

    #[test]
    fn caps_at_four_waves_and_suppresses_during_cutscenes() {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, PlatformerCorePlugin))
            .insert_resource(TimeUpdateStrategy::ManualDuration(Duration::from_secs_f32(
                1.0 / 60.0,
            )));
        let cam = app
            .world_mut()
            .spawn((
                Camera2d,
                Projection::Orthographic(OrthographicProjection::default_2d()),
                Transform::default(),
                DistortionUniform::default(),
            ))
            .id();
        {
            let mut waves = app.world_mut().resource_mut::<DistortionWaves>();
            for i in 0..6 {
                waves.spawn_shockwave(Vec2::new(i as f32 * 10.0, 0.0));
            }
            assert_eq!(waves.waves.len(), MAX_DISTORTION_WAVES);
        }
        // Cutscene active => shader slots are zeroed.
        {
            let mut lib = app
                .world_mut()
                .resource_mut::<crate::cutscene::CutsceneLibrary>();
            let def = crate::cutscene::parse_cutscene_json(
                r#"{"id":"Intro","duration":1.0,"frames":[]}"#,
            )
            .unwrap();
            lib.insert(def, std::path::PathBuf::new());
            app.world_mut()
                .write_message(crate::cutscene::PlayCutsceneEvent { id: "Intro".into() });
        }
        app.update();
        assert!(app.world().resource::<CutsceneDirector>().is_active());
        assert_eq!(
            app.world().get::<DistortionUniform>(cam).unwrap().waves,
            [Vec4::ZERO; MAX_DISTORTION_WAVES]
        );
    }
}
