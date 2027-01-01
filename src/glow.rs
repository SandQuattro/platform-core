//! Multi-pass sRGB 2D bloom/glow and optional card vignette post-processing.
//!
//! Add [`GlowRenderPlugin`] and attach [`Glow`] (and optionally [`CardLook`]) to
//! any 2D camera.

use bevy::asset::{AssetPath, embedded_asset, embedded_path};
use bevy::core_pipeline::FullscreenShader;
use bevy::core_pipeline::schedule::{Core2d, Core2dSystems};
use bevy::core_pipeline::tonemapping::tonemapping;
use bevy::prelude::*;
use bevy::render::camera::ExtractedCamera;
use bevy::render::extract_component::{
    ComponentUniforms, DynamicUniformIndex, ExtractComponent, ExtractComponentPlugin,
    UniformComponentPlugin,
};
use bevy::render::render_resource::binding_types::{sampler, texture_2d, uniform_buffer};
use bevy::render::render_resource::*;
use bevy::render::renderer::{RenderContext, RenderDevice, ViewQuery};
use bevy::render::texture::{CachedTexture, TextureCache};
use bevy::render::view::ViewTarget;
use bevy::render::{Render, RenderApp, RenderStartup, RenderSystems};

use crate::grade::GradePass;

/// Attached to a 2D camera whose bright pixels emit bloom/glow.
#[derive(Component, Clone, Copy, PartialEq, Debug)]
pub struct Glow {
    pub intensity: f32,
    /// Luminance threshold above which pixels contribute to glow.
    pub threshold: f32,
}

/// 16-byte aligned GPU uniform extracted from [`Glow`] (required by WebGL 2.0).
#[derive(Component, ShaderType, Clone, Copy, Debug)]
struct GlowUniform {
    intensity: f32,
    threshold: f32,
    _pad: Vec2,
}

impl bevy::render::sync_component::SyncComponent<RenderApp> for GlowUniform {
    type Target = Self;
}

impl ExtractComponent<RenderApp> for GlowUniform {
    type QueryData = &'static Glow;
    type QueryFilter = ();
    type Out = Self;

    fn extract_component(
        glow: bevy::ecs::query::QueryItem<'_, '_, Self::QueryData>,
    ) -> Option<Self> {
        Some(Self {
            intensity: glow.intensity,
            threshold: glow.threshold,
            _pad: Vec2::ZERO,
        })
    }
}

/// Optional companion to [`Glow`] enabling card-style screen-blend glow plus
/// corner vignetting, repeated `self.0` times.
#[derive(Component, ExtractComponent, Clone, Copy, PartialEq, Eq, Debug)]
#[extract_app(bevy::render::RenderApp)]
pub struct CardLook(pub u32);

#[derive(Clone, Copy, PartialEq)]
enum Slot {
    Screen,
    Picture,
    Glowing,
    Half,
    QuarterA,
    QuarterB,
    QuarterC,
}

const TEXTURES: [(Slot, u32); 6] = [
    (Slot::Picture, 1),
    (Slot::Glowing, 1),
    (Slot::Half, 2),
    (Slot::QuarterA, 4),
    (Slot::QuarterB, 4),
    (Slot::QuarterC, 4),
];

struct Pass {
    shader: &'static str,
    step: Vec2,
    picture: Slot,
    soft: Slot,
    to: Slot,
}

const fn pass(shader: &'static str, picture: Slot, to: Slot) -> Pass {
    Pass {
        shader,
        step: Vec2::ZERO,
        picture,
        soft: picture,
        to,
    }
}

const fn blur(shader: &'static str, x: f32, y: f32, picture: Slot, to: Slot) -> Pass {
    Pass {
        step: Vec2::new(x / 512.0, y / 512.0),
        ..pass(shader, picture, to)
    }
}

const fn mix(shader: &'static str, picture: Slot, soft: Slot, to: Slot) -> Pass {
    Pass {
        soft,
        ..pass(shader, picture, to)
    }
}

const SPREAD: f32 = 4.49;
const CARD_SPREAD: f32 = 2.47;
const CORNER_SPREAD: f32 = 1.5;

const LEVEL: [Pass; 11] = {
    use Slot::*;
    [
        pass("encode", Screen, Picture),
        pass("shrink", Picture, Half),
        pass("shrink", Half, QuarterA),
        pass("bright", QuarterA, QuarterB),
        blur("blur_glow", 0.0, SPREAD, QuarterB, QuarterC),
        blur("blur_glow", SPREAD, 0.0, QuarterC, QuarterA),
        blur("blur_glow", 0.0, SPREAD * 1.5, QuarterA, QuarterC),
        blur("blur_glow", SPREAD * 1.5, 0.0, QuarterC, QuarterA),
        blur("blur_glow", 0.0, SPREAD * 2.0, QuarterA, QuarterC),
        blur("blur_glow", SPREAD * 2.0, 0.0, QuarterC, QuarterA),
        mix("add_glow", Picture, QuarterA, Screen),
    ]
};

const CARD: [Pass; 16] = {
    use Slot::*;
    [
        pass("encode", Screen, Picture),
        pass("shrink", Picture, Half),
        pass("shrink", Half, QuarterA),
        pass("bright", QuarterA, QuarterB),
        blur("blur_glow", 0.0, CARD_SPREAD, QuarterB, QuarterC),
        blur("blur_glow", CARD_SPREAD, 0.0, QuarterC, QuarterA),
        blur("blur_glow", 0.0, CARD_SPREAD * 1.5, QuarterA, QuarterC),
        blur("blur_glow", CARD_SPREAD * 1.5, 0.0, QuarterC, QuarterA),
        mix("screen_glow", Picture, QuarterA, Glowing),
        pass("shrink", Glowing, Half),
        pass("shrink", Half, QuarterA),
        blur("blur_corners", 0.0, CORNER_SPREAD, QuarterA, QuarterC),
        blur("blur_corners", CORNER_SPREAD, 0.0, QuarterC, QuarterA),
        blur("blur_corners", 0.0, CORNER_SPREAD, QuarterA, QuarterC),
        blur("blur_corners", CORNER_SPREAD, 0.0, QuarterC, QuarterA),
        mix("finish", Glowing, QuarterA, Screen),
    ]
};

const ENCODED: TextureFormat = TextureFormat::Rgba8Unorm;

/// Registers [`Glow`], [`CardLook`], and the embedded `glow.wgsl` multi-pass
/// pipeline ordered after [`GradePass`] and before `tonemapping`. Safe in headless apps.
pub struct GlowRenderPlugin;

impl Plugin for GlowRenderPlugin {
    fn build(&self, app: &mut App) {
        embedded_asset!(app, "glow.wgsl");
        app.add_plugins((
            ExtractComponentPlugin::<GlowUniform>::default(),
            UniformComponentPlugin::<GlowUniform>::default(),
            ExtractComponentPlugin::<CardLook>::default(),
        ));
        let Some(render_app) = app.get_sub_app_mut(RenderApp) else {
            return;
        };
        render_app
            .add_systems(RenderStartup, init_pipelines)
            .add_systems(
                Render,
                prepare_textures.in_set(RenderSystems::PrepareResources),
            )
            .add_systems(
                Core2d,
                draw_glow
                    .in_set(Core2dSystems::PostProcess)
                    .after(Core2dSystems::MainPass)
                    .after(GradePass)
                    .before(tonemapping),
            );
    }
}

#[derive(Resource)]
struct GlowPipelines {
    layout: BindGroupLayoutDescriptor,
    sampler: Sampler,
    level: Vec<CachedRenderPipelineId>,
    card: Vec<CachedRenderPipelineId>,
}

fn init_pipelines(
    mut commands: Commands,
    device: Res<RenderDevice>,
    cache: Res<PipelineCache>,
    assets: Res<AssetServer>,
    fullscreen: Res<FullscreenShader>,
) {
    let texture = || texture_2d(TextureSampleType::Float { filterable: true });
    let layout = BindGroupLayoutDescriptor::new(
        "glow_layout",
        &BindGroupLayoutEntries::sequential(
            ShaderStages::FRAGMENT,
            (
                texture(),
                texture(),
                sampler(SamplerBindingType::Filtering),
                uniform_buffer::<GlowUniform>(true),
            ),
        ),
    );
    let shader =
        assets.load(AssetPath::from_path_buf(embedded_path!("glow.wgsl")).with_source("embedded"));
    let queue = |pass: &Pass| {
        let format = match pass.to {
            Slot::Screen => TextureFormat::Rgba8UnormSrgb,
            _ => ENCODED,
        };
        let constants = [("STEP_X", pass.step.x), ("STEP_Y", pass.step.y)];
        cache.queue_render_pipeline(RenderPipelineDescriptor {
            label: Some(format!("glow_{}", pass.shader).into()),
            layout: vec![layout.clone()],
            vertex: fullscreen.to_vertex_state(),
            fragment: Some(FragmentState {
                shader: shader.clone(),
                entry_point: Some(pass.shader.into()),
                targets: vec![Some(format.into())],
                constants: constants.map(|(k, v)| (k.into(), v.into())).to_vec(),
                ..default()
            }),
            ..default()
        })
    };
    let level = LEVEL.iter().map(queue).collect();
    let card = CARD.iter().map(queue).collect();
    let sampler = device.create_sampler(&SamplerDescriptor {
        min_filter: FilterMode::Linear,
        mag_filter: FilterMode::Linear,
        ..default()
    });
    commands.insert_resource(GlowPipelines {
        layout,
        sampler,
        level,
        card,
    });
}

#[derive(Component)]
struct GlowTextures([CachedTexture; TEXTURES.len()]);

impl GlowTextures {
    fn view(&self, slot: Slot) -> Option<&TextureView> {
        let index = TEXTURES.iter().position(|t| t.0 == slot)?;
        Some(&self.0[index].default_view)
    }
}

fn prepare_textures(
    mut commands: Commands,
    mut cache: ResMut<TextureCache>,
    device: Res<RenderDevice>,
    views: Query<(
        Entity,
        &ExtractedCamera,
        Has<GlowUniform>,
        Has<GlowTextures>,
    )>,
) {
    for (view, camera, shown, prepared) in &views {
        let Some(size) = camera.physical_viewport_size.filter(|_| shown) else {
            if prepared {
                commands.entity(view).remove::<GlowTextures>();
            }
            continue;
        };
        let textures = TEXTURES.map(|(_, divisor)| {
            let size = (size / divisor).max(UVec2::ONE);
            cache.get(
                &device,
                TextureDescriptor {
                    label: Some("glow_texture"),
                    size: Extent3d {
                        width: size.x,
                        height: size.y,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: TextureDimension::D2,
                    format: ENCODED,
                    usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                },
            )
        });
        commands.entity(view).insert(GlowTextures(textures));
    }
}

fn draw_glow(
    view: ViewQuery<(
        &ViewTarget,
        &DynamicUniformIndex<GlowUniform>,
        Option<&CardLook>,
        &GlowTextures,
    )>,
    pipelines: Res<GlowPipelines>,
    cache: Res<PipelineCache>,
    uniforms: Res<ComponentUniforms<GlowUniform>>,
    mut ctx: RenderContext,
) {
    let (target, index, card, textures) = view.into_inner();
    let (passes, ids, runs) = match card {
        Some(card) => (&CARD[..], &pipelines.card, card.0),
        None => (&LEVEL[..], &pipelines.level, 1),
    };
    let ready = ids.iter().map(|&id| cache.get_render_pipeline(id));
    let ready = ready.collect::<Option<Vec<_>>>();
    let (Some(ready), Some(uniforms)) = (ready, uniforms.uniforms().binding()) else {
        return;
    };
    let layout = cache.get_bind_group_layout(&pipelines.layout);
    for _ in 0..runs {
        let screen = target.post_process_write();
        for (pass, pipeline) in passes.iter().zip(&ready) {
            let bind_group = ctx.render_device().create_bind_group(
                "glow_bind_group",
                &layout,
                &BindGroupEntries::sequential((
                    textures.view(pass.picture).unwrap_or(screen.source),
                    textures.view(pass.soft).unwrap_or(screen.source),
                    &pipelines.sampler,
                    uniforms.clone(),
                )),
            );
            let mut render_pass = ctx
                .command_encoder()
                .begin_render_pass(&RenderPassDescriptor {
                    label: Some("glow_pass"),
                    color_attachments: &[Some(RenderPassColorAttachment {
                        view: textures.view(pass.to).unwrap_or(screen.destination),
                        depth_slice: None,
                        resolve_target: None,
                        ops: Operations::default(),
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
            render_pass.set_pipeline(pipeline);
            render_pass.set_bind_group(0, &bind_group, &[index.index()]);
            render_pass.draw(0..3, 0..1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_pass_reads_the_texture_it_writes() {
        for pass in LEVEL.iter().chain(&CARD) {
            let read = [pass.picture, pass.soft];
            assert!(
                pass.to == Slot::Screen || !read.contains(&pass.to),
                "{}",
                pass.shader
            );
        }
    }
}
