//! Animated 2D fresnel energy force-field shader material (`ForceFieldMaterial`),
//! repeating raw-texture helper, and compact UV2 mesh loader.
//!
//! Add [`ForceFieldRenderPlugin`] to register the embedded `force_field.wgsl`
//! shader and [`ForceFieldMaterial`] pipeline.

use bevy::asset::{AssetPath, RenderAssetUsages, embedded_asset, embedded_path};
use bevy::image::{ImageAddressMode, ImageSampler, ImageSamplerDescriptor};
use bevy::mesh::{Indices, PrimitiveTopology};
use bevy::prelude::*;
use bevy::render::render_resource::{AsBindGroup, TextureFormat};
use bevy::shader::ShaderRef;
use bevy::sprite_render::{AlphaMode2d, Material2d, Material2dPlugin};

/// 2D material rendering a scrolling bump-distorted fresnel energy shield with
/// animated pattern overlay, opacity fade, and hit-flash tinting.
#[derive(Asset, TypePath, AsBindGroup, Debug, Clone)]
pub struct ForceFieldMaterial {
    /// `(seconds, pattern_tiling, opacity, hit_flash)`
    #[uniform(0)]
    pub look: Vec4,
    #[texture(1)]
    #[sampler(5)]
    pub pattern: Handle<Image>,
    #[texture(2)]
    pub bumps: Handle<Image>,
    #[texture(3)]
    pub mask: Handle<Image>,
    #[texture(4)]
    pub fresnel: Handle<Image>,
}

impl ForceFieldMaterial {
    pub fn new(
        pattern: Handle<Image>,
        bumps: Handle<Image>,
        mask: Handle<Image>,
        fresnel: Handle<Image>,
    ) -> Self {
        Self {
            look: Vec4::ZERO,
            pattern,
            bumps,
            mask,
            fresnel,
        }
    }

    /// Updates `(age_secs, tiling, opacity, hit_flash)` passed to `force_field.wgsl`.
    #[inline]
    pub fn set_look(&mut self, age: f32, tiling: f32, opacity: f32, hit_flash: f32) {
        self.look = Vec4::new(age, tiling, opacity, hit_flash);
    }
}

impl Material2d for ForceFieldMaterial {
    fn fragment_shader() -> ShaderRef {
        ShaderRef::Path(
            AssetPath::from_path_buf(embedded_path!("force_field.wgsl")).with_source("embedded"),
        )
    }

    fn alpha_mode(&self) -> AlphaMode2d {
        AlphaMode2d::Blend
    }
}

/// Registers [`ForceFieldMaterial`] and its embedded `force_field.wgsl` shader.
/// Kept separate from [`crate::PlatformerCorePlugin`] so headless tests stay render-free.
pub struct ForceFieldRenderPlugin;

impl Plugin for ForceFieldRenderPlugin {
    fn build(&self, app: &mut App) {
        embedded_asset!(app, "force_field.wgsl");
        app.init_asset::<Mesh>()
            .add_plugins(Material2dPlugin::<ForceFieldMaterial>::default());
    }
}

/// Converts an [`Image`] into a linear-sampled, U/V-repeating `Rgba8Unorm` texture
/// suitable for scrolling shader masks, bumps, and LUTs.
pub fn raw_repeating_image(mut image: Image) -> Image {
    image.texture_descriptor.format = TextureFormat::Rgba8Unorm;
    image.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
        address_mode_u: ImageAddressMode::Repeat,
        address_mode_v: ImageAddressMode::Repeat,
        ..ImageSamplerDescriptor::linear()
    });
    image
}

/// Decodes a compact little-endian 2D mesh carrying position `(x, y)`, normal `(nx, ny, nz)`,
/// primary UV `(u, v)`, and secondary UV `(u2, v2)` packed into vertex color RG.
///
/// Binary layout: `[vertex_count: u32, index_count: u32, vertices: [[f32; 9]; vertex_count], indices: [u32; index_count]]`.
pub fn decode_uv2_mesh(bytes: &[u8]) -> Option<Mesh> {
    let words = bytes.as_chunks::<4>().0;
    let (head, body) = words.split_at_checked(2)?;
    let [vertices, indices] = [head[0], head[1]].map(|n| u32::from_le_bytes(n) as usize);
    let (vertices, faces) = body.split_at_checked(vertices * 9)?;
    let vertices = vertices.as_chunks::<9>().0.iter();
    let vertices: Vec<[f32; 9]> = vertices.map(|v| v.map(f32::from_le_bytes)).collect();
    let faces: Vec<u32> = faces.iter().copied().map(u32::from_le_bytes).collect();
    if faces.len() != indices {
        return None;
    }
    let all = |pick: fn(&[f32; 9]) -> [f32; 3]| vertices.iter().map(pick).collect::<Vec<_>>();
    let uv: Vec<[f32; 2]> = vertices.iter().map(|v| [v[5], v[6]]).collect();
    let band: Vec<[f32; 4]> = vertices.iter().map(|v| [v[7], v[8], 0.0, 1.0]).collect();
    let mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::RENDER_WORLD,
    )
    .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, all(|v| [v[0], v[1], 0.0]))
    .with_inserted_attribute(Mesh::ATTRIBUTE_NORMAL, all(|v| [v[2], v[3], v[4]]))
    .with_inserted_attribute(Mesh::ATTRIBUTE_UV_0, uv)
    .with_inserted_attribute(Mesh::ATTRIBUTE_COLOR, band)
    .with_inserted_indices(Indices::U32(faces));
    Some(mesh)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_uv2_mesh_round_trips_valid_triangle_and_rejects_truncated_data() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&3u32.to_le_bytes());
        bytes.extend_from_slice(&3u32.to_le_bytes());
        for i in 0..3 {
            let v: [f32; 9] = [i as f32, 0.0, 0.0, 0.0, 1.0, 0.0, 1.0, 0.5, 0.5];
            for f in v {
                bytes.extend_from_slice(&f.to_le_bytes());
            }
        }
        for idx in [0u32, 1, 2] {
            bytes.extend_from_slice(&idx.to_le_bytes());
        }
        let mesh = decode_uv2_mesh(&bytes).expect("valid uv2 mesh");
        assert_eq!(mesh.count_vertices(), 3);
        assert!(decode_uv2_mesh(&bytes[..bytes.len() - 4]).is_none());
    }
}
