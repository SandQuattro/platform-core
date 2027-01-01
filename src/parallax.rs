//! 2D camera-following parallax layers, piecewise depth interpolation, and
//! deterministic backdrop scatter RNG.
//!
//! Each [`ParallaxLayer`] follows a camera tagged with [`ParallaxCamera`] using
//! the invariant `P * (1 - factor) + camera * factor + center + (offset_x / factor.x, 0)`,
//! matching classic Unity `ParallaxFollow` controllers.

#[cfg(not(target_arch = "wasm32"))]
use std::time::{SystemTime, UNIX_EPOCH};

use bevy::prelude::*;

/// Global horizontal wind/drift offset applied to [`ParallaxLayer`]s (divided by
/// each layer's `factor.x` when non-zero).
#[derive(Resource, Default, Debug, Clone, Copy, PartialEq)]
pub struct ParallaxXOffset(pub f32);

/// Marks the primary follow-camera whose [`Transform`] drives [`ParallaxLayer`]s.
#[derive(Component, Debug, Default, Clone, Copy)]
pub struct ParallaxCamera;

/// A background entity that follows [`ParallaxCamera`] with independent X/Y
/// parallax factors and a deterministic Z depth.
#[derive(Component, Debug, Clone, Copy, PartialEq)]
pub struct ParallaxLayer {
    /// Placement origin `P` in world coordinates.
    pub base: Vec2,
    /// Horizontal and vertical follow factors (`0.0` = world-locked, `1.0` = camera-locked).
    pub factor: Vec2,
    /// Visual center offset relative to `base`.
    pub center: Vec2,
    /// Bevy Z depth for deterministic sorting.
    pub z: f32,
}

impl ParallaxLayer {
    /// Computes the world XY position of this layer for `camera` and horizontal `offset_x`.
    pub fn sprite_position(&self, camera: Vec2, offset_x: f32) -> Vec2 {
        let drift = if self.factor.x.abs() > f32::EPSILON {
            offset_x / self.factor.x
        } else {
            0.0
        };
        self.base * (Vec2::ONE - self.factor)
            + camera * self.factor
            + self.center
            + Vec2::new(drift, 0.0)
    }
}

/// Updates every [`ParallaxLayer`]'s [`Transform`] to track [`ParallaxCamera`]
/// and [`ParallaxXOffset`].
pub fn update_parallax_layers(
    camera: Query<&Transform, (With<ParallaxCamera>, Without<ParallaxLayer>)>,
    offset: Res<ParallaxXOffset>,
    mut layers: Query<(&ParallaxLayer, &mut Transform)>,
) {
    let Ok(cam) = camera.single() else {
        return;
    };
    let camera_pos = cam.translation.truncate();
    for (layer, mut transform) in &mut layers {
        let pos = layer.sprite_position(camera_pos, offset.0);
        transform.translation.x = pos.x;
        transform.translation.y = pos.y;
        transform.translation.z = layer.z;
    }
}

/// Piecewise-linearly maps a sorted table of `(source_depth, target_z)` anchor
/// pairs to a Bevy Z coordinate, extrapolating cleanly beyond the table ends.
pub fn interpolate_depth(anchors: &[(f32, f32)], depth: f32) -> f32 {
    debug_assert!(
        anchors.len() >= 2,
        "interpolate_depth requires at least 2 anchors"
    );
    let next = anchors.partition_point(|&(layer, _)| layer <= depth);
    let next = next.clamp(1, anchors.len() - 1);
    let ((near, z0), (far, z1)) = (anchors[next - 1], anchors[next]);
    z0.lerp(z1, (depth - near) / (far - near))
}

/// Deterministic trigonometric hash mapping any `f32` seed into `[0.0, 1.0)`.
#[inline]
pub fn hash_unit(seed: f32) -> f32 {
    (seed.sin() * 43_758.547).rem_euclid(1.0)
}

/// Lightweight 64-bit linear congruential generator for deterministic backdrop
/// scatter and visual variation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Lcg(pub u64);

impl Lcg {
    /// Seeds a fresh sequence from wall-clock nanoseconds (falling back to a
    /// fixed non-zero seed if the clock is unavailable).
    pub fn from_clock() -> Self {
        #[cfg(target_arch = "wasm32")]
        {
            Self((js_sys::Date::now() * 1_000_000.0) as u64 ^ 0x4252_4F46_4F52_4345)
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            Self(
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_nanos() as u64)
                    .unwrap_or(0x4252_4F46_4F52_4345),
            )
        }
    }

    /// Advances the generator and returns a float in `[0.0, 1.0)`.
    pub fn unit(&mut self) -> f32 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        ((self.0 >> 40) as f32) / ((1u32 << 24) as f32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parallax_formula_matches_follow_controller_math() {
        let layer = ParallaxLayer {
            base: Vec2::new(400.0, 200.0),
            factor: Vec2::new(0.5, 0.25),
            center: Vec2::new(10.0, -5.0),
            z: -310.0,
        };
        let c0 = Vec2::new(227.0, 168.0);
        let expected_at_c0 = layer.base + (c0 - layer.base) * layer.factor + layer.center;
        assert_eq!(layer.sprite_position(c0, 0.0), expected_at_c0);
        let c1 = c0 + Vec2::new(100.0, -40.0);
        assert_eq!(
            layer.sprite_position(c1, 0.0),
            expected_at_c0 + Vec2::new(50.0, -10.0)
        );
        assert_eq!(
            layer.sprite_position(c0, 20.0),
            expected_at_c0 + Vec2::new(40.0, 0.0)
        );
    }

    #[test]
    fn interpolate_depth_preserves_monotonic_order() {
        let anchors = [(46.0, -255.0), (48.0, -265.0), (60.0, -310.0)];
        assert_eq!(interpolate_depth(&anchors, 46.0), -255.0);
        assert_eq!(interpolate_depth(&anchors, 47.0), -260.0);
        assert_eq!(interpolate_depth(&anchors, 60.0), -310.0);
    }

    #[test]
    fn lcg_and_hash_unit_stay_in_unit_interval() {
        let mut rng = Lcg(0x4252_4F46_4F52_4345);
        for i in 0..512 {
            let v = rng.unit();
            assert!((0.0..1.0).contains(&v));
            let h = hash_unit(i as f32 * 0.37);
            assert!((0.0..1.0).contains(&h));
        }
    }
}
