//! Fullscreen 2D heat-haze shimmer post-processing for regions above fires,
//! vents, or lava.
//!
//! Add [`HeatHazeRenderPlugin`], insert a tiling normal/noise texture via
//! [`HeatHazeNoise`], and attach [`HeatHaze`] to active 2D cameras (built from
//! world-space [`Haze`] emitters via [`build_heat_haze`]).

use bevy::asset::{AssetPath, embedded_asset, embedded_path};
use bevy::core_pipeline::FullscreenShader;
use bevy::core_pipeline::fullscreen_material::fullscreen_material_system;
use bevy::core_pipeline::schedule::{Core2d, Core2dSystems};
use bevy::core_pipeline::tonemapping::tonemapping;
use bevy::prelude::*;
use bevy::render::extract_component::{
    ComponentUniforms, DynamicUniformIndex, ExtractComponent, ExtractComponentPlugin,
    UniformComponentPlugin,
};
use bevy::render::extract_resource::{ExtractResource, ExtractResourcePlugin};
use bevy::render::render_asset::RenderAssets;
use bevy::render::render_resource::binding_types::{sampler, texture_2d, uniform_buffer};
use bevy::render::render_resource::*;
use bevy::render::renderer::{RenderContext, RenderDevice, ViewQuery};
use bevy::render::texture::GpuImage;
use bevy::render::view::ViewTarget;
use bevy::render::{RenderApp, RenderStartup};

use crate::distortion::DistortionUniform;

/// Maximum simultaneous on-screen heat-haze regions.
pub const MAX_HAZE_SLOTS: usize = 8;

/// World-space shimmering air region.
#[derive(Component, Clone, Copy, Debug, PartialEq)]
pub struct Haze {
    pub half: Vec2,
    /// Maximum UV displacement as a fraction of viewport size.
    pub strength: f32,
    /// Upper edge of the uniform fade band (`0` = center, `1` = top).
    pub even_to: f32,
}

impl Haze {
    pub const fn new(x: f32, y: f32, strength: f32, even_to: f32) -> Self {
        Self {
            half: Vec2::new(x, y),
            strength,
            even_to,
        }
    }
}

/// Camera-attached uniform describing visible heat-haze regions in screen UV space.
#[derive(Component, ExtractComponent, ShaderType, Clone, Copy, Default, Debug, PartialEq)]
#[extract_app(bevy::render::RenderApp)]
pub struct HeatHaze {
    /// `(center_u, center_v, half_u, half_v)` for each active haze region.
    pub areas: [Vec4; MAX_HAZE_SLOTS],
    /// `(strength, even_to, 0, 0)` for each active haze region.
    pub looks: [Vec4; MAX_HAZE_SLOTS],
    /// Vertical UV scroll offset of the distortion noise map.
    pub scroll: Vec4,
}

/// Projects world-space [`Haze`] regions into a [`HeatHaze`] uniform for a camera
/// centered at `cam_pos` with visible half-extents `half_view`. Returns `None` if
/// no region intersects the viewport.
pub fn build_heat_haze<'a>(
    cam_pos: Vec2,
    half_view: Vec2,
    elapsed_secs: f32,
    hazes: impl IntoIterator<Item = (&'a Haze, Vec2)>,
) -> Option<HeatHaze> {
    let picture = Rect::new(0.0, 0.0, 1.0, 1.0);
    let area = |at: Vec2, size: Vec2| {
        let away = at - cam_pos;
        let middle = 0.5 + away * Vec2::new(0.5, -0.5) / half_view;
        Rect::from_center_half_size(middle, size * 0.5 / half_view)
    };
    let seen: Vec<(&Haze, Rect)> = hazes
        .into_iter()
        .filter_map(|(haze, pos)| {
            let rect = area(pos, haze.half);
            (!rect.intersect(picture).is_empty()).then_some((haze, rect))
        })
        .take(MAX_HAZE_SLOTS)
        .collect();
    if seen.is_empty() {
        return None;
    }

    let mut uniform = HeatHaze {
        scroll: Vec4::new(0.0, (0.7 * elapsed_secs).fract(), 0.0, 0.0),
        ..default()
    };
    for (i, (kind, rect)) in seen.into_iter().enumerate() {
        uniform.areas[i] = (rect.center(), rect.half_size()).into();
        uniform.looks[i] = Vec4::new(kind.strength, kind.even_to, 0.0, 0.0);
    }
    Some(uniform)
}

/// Repeating linear-sampled RGBA8Unorm distortion noise texture used by [`HeatHazeRenderPlugin`].
#[derive(Resource, ExtractResource, Clone, Debug)]
#[extract_app(bevy::render::RenderApp)]
pub struct HeatHazeNoise(pub Handle<Image>);

/// Render pass ordering set for [`HeatHazeRenderPlugin`].
#[derive(SystemSet, Clone, PartialEq, Eq, Hash, Debug)]
pub struct HeatHazePass;

/// Registers [`HeatHaze`] extraction, [`HeatHazeNoise`], and the embedded `heat_haze.wgsl`
/// fullscreen pass. Safe in headless apps (skips render-graph setup when `RenderApp` is absent).
pub struct HeatHazeRenderPlugin;

impl Plugin for HeatHazeRenderPlugin {
    fn build(&self, app: &mut App) {
        embedded_asset!(app, "heat_haze.wgsl");
        app.add_plugins((
            ExtractComponentPlugin::<HeatHaze>::default(),
            UniformComponentPlugin::<HeatHaze>::default(),
            ExtractResourcePlugin::<HeatHazeNoise>::default(),
        ));
        let Some(render_app) = app.get_sub_app_mut(RenderApp) else {
            return;
        };
        render_app
            .add_systems(RenderStartup, init_pipeline)
            .add_systems(
                Core2d,
                draw_heat_haze
                    .in_set(Core2dSystems::PostProcess)
                    .in_set(HeatHazePass)
                    .after(Core2dSystems::MainPass)
                    .after(fullscreen_material_system::<DistortionUniform>)
                    .before(tonemapping),
            );
    }
}

#[derive(Resource)]
struct HazePipeline {
    layout: BindGroupLayoutDescriptor,
    sampler: Sampler,
    id: CachedRenderPipelineId,
}

fn init_pipeline(
    mut commands: Commands,
    device: Res<RenderDevice>,
    cache: Res<PipelineCache>,
    assets: Res<AssetServer>,
    fullscreen: Res<FullscreenShader>,
) {
    let texture = || texture_2d(TextureSampleType::Float { filterable: true });
    let filtering = || sampler(SamplerBindingType::Filtering);
    let layout = BindGroupLayoutDescriptor::new(
        "heat_haze_layout",
        &BindGroupLayoutEntries::sequential(
            ShaderStages::FRAGMENT,
            (
                texture(),
                filtering(),
                texture(),
                filtering(),
                uniform_buffer::<HeatHaze>(true),
            ),
        ),
    );
    let shader = assets
        .load(AssetPath::from_path_buf(embedded_path!("heat_haze.wgsl")).with_source("embedded"));
    let id = cache.queue_render_pipeline(RenderPipelineDescriptor {
        label: Some("heat_haze".into()),
        layout: vec![layout.clone()],
        vertex: fullscreen.to_vertex_state(),
        fragment: Some(FragmentState {
            shader,
            targets: vec![Some(TextureFormat::Rgba8UnormSrgb.into())],
            ..default()
        }),
        ..default()
    });
    commands.insert_resource(HazePipeline {
        layout,
        sampler: device.create_sampler(&SamplerDescriptor {
            min_filter: FilterMode::Linear,
            mag_filter: FilterMode::Linear,
            ..default()
        }),
        id,
    });
}

fn draw_heat_haze(
    view: ViewQuery<(&ViewTarget, &DynamicUniformIndex<HeatHaze>), With<HeatHaze>>,
    pipeline: Res<HazePipeline>,
    cache: Res<PipelineCache>,
    noise: Option<Res<HeatHazeNoise>>,
    images: Res<RenderAssets<GpuImage>>,
    uniforms: Res<ComponentUniforms<HeatHaze>>,
    mut ctx: RenderContext,
) {
    let (target, index) = view.into_inner();
    let ready = cache.get_render_pipeline(pipeline.id);
    let noise = noise.and_then(|noise| images.get(&noise.0));
    let (Some(ready), Some(noise), Some(uniforms)) = (ready, noise, uniforms.uniforms().binding())
    else {
        return;
    };
    let screen = target.post_process_write();
    let bind_group = ctx.render_device().create_bind_group(
        "heat_haze_bind_group",
        &cache.get_bind_group_layout(&pipeline.layout),
        &BindGroupEntries::sequential((
            screen.source,
            &pipeline.sampler,
            &noise.texture_view,
            &noise.sampler,
            uniforms,
        )),
    );
    let mut pass = ctx
        .command_encoder()
        .begin_render_pass(&RenderPassDescriptor {
            label: Some("heat_haze_pass"),
            color_attachments: &[Some(RenderPassColorAttachment {
                view: screen.destination,
                depth_slice: None,
                resolve_target: None,
                ops: Operations::default(),
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
    pass.set_pipeline(ready);
    pass.set_bind_group(0, &bind_group, &[index.index()]);
    pass.draw(0..3, 0..1);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_heat_haze_projects_visible_regions_and_culls_offscreen() {
        let h = Haze::new(135.0, 42.0, 0.0033, -0.073);
        let cam = Vec2::new(1000.0, 500.0);
        let half = Vec2::new(227.0, 130.0);

        let uniform = build_heat_haze(cam, half, 0.5, [(&h, Vec2::new(1113.5, 500.0))]).unwrap();
        assert!((uniform.areas[0].x - 0.75).abs() < 1e-5);
        assert!((uniform.areas[0].y - 0.5).abs() < 1e-5);
        assert!((uniform.areas[0].z - 135.0 / 454.0).abs() < 1e-5);
        assert!((uniform.looks[0].x - 0.0033).abs() < 1e-6);

        let far = Vec2::new(1000.0 + 227.0 + 136.0, 500.0);
        assert!(build_heat_haze(cam, half, 0.5, [(&h, far)]).is_none());
    }
}
