//! Fullscreen 2D 3D-LUT color grading and lighting tint post-process pass.
//!
//! Add [`GradeRenderPlugin`], insert a vertical strip of LUT textures via
//! [`GradeTables`], and attach [`Grade`] to any 2D camera.

use bevy::asset::{AssetPath, embedded_asset, embedded_path};
use bevy::core_pipeline::FullscreenShader;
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
use bevy::render::renderer::{RenderContext, ViewQuery};
use bevy::render::texture::GpuImage;
use bevy::render::view::ViewTarget;
use bevy::render::{RenderApp, RenderStartup};

use crate::heat_haze::HeatHazePass;

/// On a camera whose rendered output is color-graded through a pair of LUTs and
/// multiplied by a light tint.
#[derive(Component, Clone, Copy, PartialEq, Debug)]
pub struct Grade {
    /// RGB multiplier applied to the rendered picture.
    pub light: Vec3,
    /// Blend factor between [`Self::from`] (`0.0`) and [`Self::to`] (`1.0`).
    pub blend: f32,
    pub from: u32,
    pub to: u32,
    /// `1` = affect only pixels drawn by this camera (alpha mask), `0` = whole frame.
    pub own: u32,
}

/// 32-byte aligned GPU uniform extracted from [`Grade`] (required by WebGL 2.0).
#[derive(Component, ShaderType, Clone, Copy, Debug)]
struct GradeUniform {
    light: Vec3,
    blend: f32,
    from: u32,
    to: u32,
    own: u32,
    _pad: u32,
}

impl bevy::render::sync_component::SyncComponent<RenderApp> for GradeUniform {
    type Target = Self;
}

impl ExtractComponent<RenderApp> for GradeUniform {
    type QueryData = &'static Grade;
    type QueryFilter = ();
    type Out = Self;

    fn extract_component(
        grade: bevy::ecs::query::QueryItem<'_, '_, Self::QueryData>,
    ) -> Option<Self> {
        Some(Self {
            light: grade.light,
            blend: grade.blend,
            from: grade.from,
            to: grade.to,
            own: grade.own,
            _pad: 0,
        })
    }
}

impl Grade {
    /// Grades only what this camera draws itself (`own = 1`).
    pub fn of_layer(from: impl Into<u32>, to: impl Into<u32>, blend: f32, light: Vec3) -> Self {
        Self {
            light,
            blend,
            from: from.into(),
            to: to.into(),
            own: 1,
        }
    }

    /// Grades the entire picture from LUT `0` (neutral/blank) toward `to` (`own = 0`).
    pub fn of_picture(to: impl Into<u32>, blend: f32) -> Self {
        Self {
            own: 0,
            ..Self::of_layer(0u32, to, blend, Vec3::ONE)
        }
    }
}

/// Linear-sampled RGBA8Unorm vertical strip of LUT textures used by [`GradeRenderPlugin`].
#[derive(Resource, ExtractResource, Clone, Debug)]
#[extract_app(bevy::render::RenderApp)]
pub struct GradeTables(pub Handle<Image>);

/// Render pass ordering set for [`GradeRenderPlugin`].
#[derive(SystemSet, Clone, PartialEq, Eq, Hash, Debug)]
pub struct GradePass;

/// Registers [`Grade`] extraction, [`GradeTables`], and the embedded `grade.wgsl`
/// passes (`forget_cover` before `MainPass` and `draw_grade` after [`HeatHazePass`]).
/// Safe in headless apps.
pub struct GradeRenderPlugin;

impl Plugin for GradeRenderPlugin {
    fn build(&self, app: &mut App) {
        embedded_asset!(app, "grade.wgsl");
        app.add_plugins((
            ExtractComponentPlugin::<GradeUniform>::default(),
            UniformComponentPlugin::<GradeUniform>::default(),
            ExtractResourcePlugin::<GradeTables>::default(),
        ));
        let Some(render_app) = app.get_sub_app_mut(RenderApp) else {
            return;
        };
        render_app
            .add_systems(RenderStartup, init_pipelines)
            .add_systems(
                Core2d,
                (
                    forget_cover.before(Core2dSystems::MainPass),
                    draw_grade
                        .in_set(Core2dSystems::PostProcess)
                        .in_set(GradePass)
                        .after(Core2dSystems::MainPass)
                        .after(HeatHazePass)
                        .before(tonemapping),
                ),
            );
    }
}

#[derive(Resource)]
struct GradePipelines {
    layout: BindGroupLayoutDescriptor,
    forget: CachedRenderPipelineId,
    grade: CachedRenderPipelineId,
}

fn init_pipelines(
    mut commands: Commands,
    cache: Res<PipelineCache>,
    assets: Res<AssetServer>,
    fullscreen: Res<FullscreenShader>,
) {
    let layout = BindGroupLayoutDescriptor::new(
        "grade_layout",
        &BindGroupLayoutEntries::sequential(
            ShaderStages::FRAGMENT,
            (
                texture_2d(TextureSampleType::Float { filterable: false }),
                texture_2d(TextureSampleType::Float { filterable: true }),
                sampler(SamplerBindingType::Filtering),
                uniform_buffer::<GradeUniform>(true),
            ),
        ),
    );
    let shader =
        assets.load(AssetPath::from_path_buf(embedded_path!("grade.wgsl")).with_source("embedded"));
    let queue = |entry: &'static str, layout: Vec<BindGroupLayoutDescriptor>, writes| {
        cache.queue_render_pipeline(RenderPipelineDescriptor {
            label: Some(entry.into()),
            layout,
            vertex: fullscreen.to_vertex_state(),
            fragment: Some(FragmentState {
                shader: shader.clone(),
                entry_point: Some(entry.into()),
                targets: vec![Some(ColorTargetState {
                    format: TextureFormat::Rgba8UnormSrgb,
                    blend: None,
                    write_mask: writes,
                })],
                ..default()
            }),
            ..default()
        })
    };
    commands.insert_resource(GradePipelines {
        forget: queue("forget_cover", vec![], ColorWrites::ALPHA),
        grade: queue("grade", vec![layout.clone()], ColorWrites::ALL),
        layout,
    });
}

fn forget_cover(
    view: ViewQuery<&ViewTarget, With<GradeUniform>>,
    pipelines: Res<GradePipelines>,
    cache: Res<PipelineCache>,
    mut ctx: RenderContext,
) {
    let Some(ready) = cache.get_render_pipeline(pipelines.forget) else {
        return;
    };
    let target = view.into_inner();
    let mut pass = ctx
        .command_encoder()
        .begin_render_pass(&RenderPassDescriptor {
            label: Some("forget_cover_pass"),
            color_attachments: &[Some(RenderPassColorAttachment {
                view: target.main_texture_view(),
                depth_slice: None,
                resolve_target: None,
                ops: Operations {
                    load: LoadOp::Load,
                    store: StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
    pass.set_pipeline(ready);
    pass.draw(0..3, 0..1);
}

fn draw_grade(
    view: ViewQuery<(&ViewTarget, &DynamicUniformIndex<GradeUniform>), With<GradeUniform>>,
    pipelines: Res<GradePipelines>,
    cache: Res<PipelineCache>,
    tables: Option<Res<GradeTables>>,
    images: Res<RenderAssets<GpuImage>>,
    uniforms: Res<ComponentUniforms<GradeUniform>>,
    mut ctx: RenderContext,
) {
    let (target, index) = view.into_inner();
    let ready = cache.get_render_pipeline(pipelines.grade);
    let tables = tables.and_then(|tables| images.get(&tables.0));
    let (Some(ready), Some(tables), Some(uniforms)) =
        (ready, tables, uniforms.uniforms().binding())
    else {
        return;
    };
    let screen = target.post_process_write();
    let bind_group = ctx.render_device().create_bind_group(
        "grade_bind_group",
        &cache.get_bind_group_layout(&pipelines.layout),
        &BindGroupEntries::sequential((
            screen.source,
            &tables.texture_view,
            &tables.sampler,
            uniforms,
        )),
    );
    let mut pass = ctx
        .command_encoder()
        .begin_render_pass(&RenderPassDescriptor {
            label: Some("grade_pass"),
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
    fn grade_constructors_set_layer_and_picture_flags() {
        let layer = Grade::of_layer(2u32, 5u32, 0.4, Vec3::new(0.8, 0.9, 1.0));
        assert_eq!(layer.from, 2);
        assert_eq!(layer.to, 5);
        assert_eq!(layer.own, 1);

        let pic = Grade::of_picture(7u32, 0.75);
        assert_eq!(pic.from, 0);
        assert_eq!(pic.to, 7);
        assert_eq!(pic.own, 0);
        assert_eq!(pic.light, Vec3::ONE);
    }
}
