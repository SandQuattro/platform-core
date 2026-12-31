//! 2D layered rain veils rendered as velocity-stretched vertex-colored meshes
//! that bounce off solid tiles and respect roofs/cover.

use bevy::asset::RenderAssetUsages;
use bevy::camera::visibility::NoFrustumCulling;
use bevy::mesh::{Indices, PrimitiveTopology};
use bevy::prelude::*;

use crate::tilemap::TileMap;

/// Static visual and physical parameters for one layer (veil) of falling rain.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RainVeil {
    /// World Z depth of the rain mesh.
    pub z: f32,
    /// Horizontal emitter offset in addition to [`Self::emitter_offset`].
    pub x_offset: f32,
    /// Emitter origin relative to the camera center (typically above and slightly upwind).
    pub emitter_offset: Vec2,
    /// Half-width of the horizontal spawn band above the camera.
    pub half_width: f32,
    /// Base initial drop velocity in world pixels per second.
    pub velocity: Vec2,
    /// Maximum vertical velocity jitter (`±random_vy`).
    pub random_vy: f32,
    /// Constant acceleration (wind X, gravity Y) in world pixels per second².
    pub force: Vec2,
    /// Initial drop lifetime in seconds.
    pub life: f32,
    /// Drops emitted per second at `amount = 1.0`.
    pub rate: f32,
    /// Velocity-to-streak-length scale factor.
    pub stretch: f32,
    /// Multiplicative velocity retention per second (`1.0` = no damping).
    pub damping: f32,
    /// Velocity restitution multiplier upon colliding with a solid tile.
    pub bounce: f32,
    /// Seconds of lifetime subtracted upon hitting a solid tile.
    pub hit_life_loss: f32,
    /// sRGB base color `[r, g, b]` (`0..=255`).
    pub color: [u8; 3],
    /// 5-keyframe alpha curve (`0..=255`) sampled across drop lifetime (`0..=1`).
    pub alphas: [f32; 5],
    /// Overall material opacity multiplier (`0.0..=1.0`).
    pub cover: f32,
}

impl RainVeil {
    /// Evaluates opacity (`0.0..=1.0`) at normalized drop age `progress` (`0.0..=1.0`).
    pub fn alpha(&self, progress: f32) -> f32 {
        let at = progress.clamp(0.0, 1.0) * 4.0;
        let key = (at as usize).min(3);
        let alpha = self.alphas[key].lerp(self.alphas[key + 1], at - key as f32);
        alpha / 255.0 * self.cover
    }
}

/// One simulated raindrop belonging to a [`RainShower`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RainDrop {
    pub pos: Vec2,
    pub velocity: Vec2,
    /// Remaining lifetime in seconds.
    pub life: f32,
}

/// Live simulation and mesh builder for a single [`RainVeil`].
#[derive(Component, Debug)]
pub struct RainShower {
    pub veil: &'static RainVeil,
    pub drops: Vec<RainDrop>,
    /// Fractional emission accumulator (starts at `1.0` so initial mesh is non-empty).
    pub due: f32,
    fallen: u32,
}

fn deterministic_unit(seed: f32) -> f32 {
    (seed.sin() * 43_758.547).rem_euclid(1.0)
}

impl RainShower {
    pub fn new(veil: &'static RainVeil) -> Self {
        Self {
            veil,
            drops: Vec::new(),
            due: 1.0,
            fallen: 0,
        }
    }

    /// Advances emission, motion, and solid-tile collision using arbitrary cell
    /// mapping (`cell_at`) and solidity (`is_solid`) callbacks.
    pub fn step_with(
        &mut self,
        dt: f32,
        amount: f32,
        camera: Vec2,
        cell_at: impl Fn(Vec2) -> (i32, i32),
        is_solid: impl Fn(i32, i32) -> bool,
    ) {
        let veil = self.veil;
        self.due += veil.rate * amount * dt;
        while self.due >= 1.0 {
            self.due -= 1.0;
            self.fallen = (self.fallen + 1) % 10_000;
            let seed = self.fallen as f32;
            let across = (deterministic_unit(seed) * 2.0 - 1.0) * veil.half_width;
            let uneven = (deterministic_unit(seed + 0.5) * 2.0 - 1.0) * veil.random_vy;
            self.drops.push(RainDrop {
                pos: camera + veil.emitter_offset + Vec2::new(veil.x_offset + across, 0.0),
                velocity: veil.velocity + Vec2::new(0.0, uneven),
                life: veil.life,
            });
        }
        for drop in &mut self.drops {
            drop.life -= dt;
            drop.velocity = drop.velocity * veil.damping.powf(dt) + veil.force * dt;
            let next = drop.pos + drop.velocity * dt;
            let from = cell_at(drop.pos);
            let to = cell_at(next);
            if from == to || !is_solid(to.0, to.1) {
                drop.pos = next;
                continue;
            }
            drop.life -= veil.hit_life_loss;
            let away = if from.1 == to.1 {
                Vec2::new(-1.0, 1.0)
            } else {
                Vec2::new(1.0, -1.0)
            };
            drop.velocity *= away * veil.bounce;
        }
        self.drops.retain(|drop| drop.life > 0.0);
    }

    /// Convenience wrapper stepping this shower against a [`TileMap`].
    pub fn step_on_tilemap(&mut self, dt: f32, amount: f32, camera: Vec2, map: &TileMap) {
        self.step_with(
            dt,
            amount,
            camera,
            |p| {
                let c = map.world_to_cell(p);
                (c.x, c.y)
            },
            |col, row| map.is_solid(col as isize, row as isize),
        );
    }

    /// Builds a triangle-list mesh containing one velocity-stretched streak quad per
    /// active drop, fading linearly to transparent at its tail.
    pub fn mesh(&self) -> Mesh {
        let veil = self.veil;
        let [red, green, blue] = veil.color;
        let color = Color::srgb_u8(red, green, blue).to_linear();
        let count = self.drops.len();
        let mut points = Vec::with_capacity(count * 4);
        let mut colors = Vec::with_capacity(count * 4);
        let mut indices = Vec::with_capacity(count * 6);
        for drop in &self.drops {
            let along = drop.velocity.normalize_or(Vec2::NEG_Y);
            let tail = along * (1.0 + drop.velocity.length() * veil.stretch);
            let side = along.perp() * 0.5;
            let head = drop.pos;
            let start = points.len() as u32;
            for corner in [
                head - side,
                head + side,
                head - tail + side,
                head - tail - side,
            ] {
                points.push([corner.x, corner.y, 0.0]);
            }
            let alpha = veil.alpha(1.0 - drop.life / veil.life.max(1e-4));
            let [head_col, tail_col] = [alpha, 0.0].map(|a| color.with_alpha(a).to_f32_array());
            colors.extend([head_col, head_col, tail_col, tail_col]);
            indices.extend([0, 1, 2, 2, 3, 0].map(|corner| start + corner));
        }
        Mesh::new(
            PrimitiveTopology::TriangleList,
            RenderAssetUsages::default(),
        )
        .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, points)
        .with_inserted_attribute(Mesh::ATTRIBUTE_COLOR, colors)
        .with_inserted_indices(Indices::U32(indices))
    }
}

/// Steps all existing [`RainShower`] entities, despawns drained inactive veils,
/// updates active meshes, and spawns any newly requested veils in `active_veils`.
#[allow(clippy::too_many_arguments)]
pub fn sync_rain_showers(
    commands: &mut Commands,
    dt: f32,
    amount: f32,
    camera: Vec2,
    active_veils: &[&'static RainVeil],
    cell_at: impl Fn(Vec2) -> (i32, i32),
    is_solid: impl Fn(i32, i32) -> bool,
    meshes: &mut Assets<Mesh>,
    materials: &mut Assets<ColorMaterial>,
    showers: &mut Query<(Entity, &mut RainShower, &Mesh2d, &mut Visibility)>,
) {
    for (entity, mut shower, mesh, mut visibility) in showers.iter_mut() {
        let falls = active_veils
            .iter()
            .any(|veil| std::ptr::eq(*veil, shower.veil));
        let rate_scale = if falls { amount } else { 0.0 };
        shower.step_with(dt, rate_scale, camera, &cell_at, &is_solid);
        if shower.drops.is_empty() {
            *visibility = Visibility::Hidden;
            if !falls {
                commands.entity(entity).despawn();
            }
        } else if let Some(mut mesh) = meshes.get_mut(&mesh.0) {
            *visibility = Visibility::Inherited;
            *mesh = shower.mesh();
        }
    }
    for &veil in active_veils {
        if showers
            .iter()
            .any(|(_, shower, ..)| std::ptr::eq(shower.veil, veil))
        {
            continue;
        }
        let mut shower = RainShower::new(veil);
        shower.step_with(0.0, amount, camera, &cell_at, &is_solid);
        commands.spawn((
            Mesh2d(meshes.add(shower.mesh())),
            MeshMaterial2d(materials.add(ColorMaterial::default())),
            Transform::from_xyz(0.0, 0.0, veil.z),
            Visibility::default(),
            NoFrustumCulling,
            shower,
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tilemap::TileKind;

    const TEST_VEIL: RainVeil = RainVeil {
        z: 10.0,
        x_offset: 0.0,
        emitter_offset: Vec2::new(-94.0, 200.0),
        half_width: 400.0,
        velocity: Vec2::new(50.0, -250.0),
        random_vy: 90.0,
        force: Vec2::new(120.0, -600.0),
        life: 2.0,
        rate: 650.0,
        stretch: 0.015,
        damping: 1.0,
        bounce: 0.1,
        hit_life_loss: 0.5,
        color: [123, 155, 178],
        alphas: [162.0, 124.0, 86.0, 54.0, 22.0],
        cover: 0.47,
    };

    #[test]
    fn drop_bounces_off_tilemap_floor_and_expires() {
        let mut map = TileMap::new(100, 40, 16.0);
        for col in 0..100 {
            map.set(col, 0, TileKind::Solid);
        }
        let mut shower = RainShower {
            due: 0.0,
            ..RainShower::new(&TEST_VEIL)
        };
        shower.drops.push(RainDrop {
            pos: Vec2::new(800.0, 60.0),
            velocity: Vec2::new(50.0, -250.0),
            life: 1.0,
        });
        let mut rose = false;
        for _ in 0..60 {
            shower.step_on_tilemap(1.0 / 60.0, 0.0, Vec2::ZERO, &map);
            for drop in &shower.drops {
                assert!(drop.pos.y >= 16.0, "{drop:?} entered solid floor");
                rose |= drop.velocity.y > 0.0;
            }
        }
        assert!(rose);
        assert!(shower.drops.is_empty());
    }

    #[test]
    fn mesh_stretches_drop_along_velocity_and_fades_tail() {
        let mut shower = RainShower {
            due: 0.0,
            ..RainShower::new(&TEST_VEIL)
        };
        shower.drops.push(RainDrop {
            pos: Vec2::new(100.0, 50.0),
            velocity: Vec2::new(0.0, -400.0),
            life: TEST_VEIL.life,
        });
        let mesh = shower.mesh();
        let points = mesh
            .attribute(Mesh::ATTRIBUTE_POSITION)
            .unwrap()
            .as_float3()
            .unwrap();
        assert_eq!(points.len(), 4);
        let (low, high) = points
            .iter()
            .fold((f32::MAX, f32::MIN), |(a, b), p| (a.min(p[1]), b.max(p[1])));
        assert_eq!((low, high), (50.0, 57.0));
    }
}
