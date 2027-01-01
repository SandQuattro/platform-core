//! Generic 2D weather transition primitives: interpolated value shifts,
//! full-screen flash decay, lightning storm cadence, bloom smoothing, and
//! slow-motion color-grade blend curves.

use bevy::prelude::*;

use crate::glow::Glow;
use crate::parallax::hash_unit;

/// Shortest interval between independent lightning strikes (`2.0` s).
pub const STRIKE_SECONDS: f32 = 2.0;
/// Duration clouds remain lit after a lightning strike (`1 / 14` s).
pub const LIT_SECONDS: f32 = 1.0 / 14.0;

/// Pair of `(from, to)` values interpolating across a transition.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shift<T> {
    pub from: T,
    pub to: T,
}

impl<T: Copy> Shift<T> {
    /// Creates a stationary transition already settled at `value`.
    #[inline]
    pub const fn still(value: T) -> Self {
        Self {
            from: value,
            to: value,
        }
    }
}

impl Shift<f32> {
    /// Linearly interpolates between `from` and `to` at progress `done` (`0..=1`).
    #[inline]
    pub fn at(self, done: f32) -> f32 {
        self.from.lerp(self.to, done)
    }
}

/// Decaying full-screen LUT flash (explosions, lightning, hits).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScreenFlash<T> {
    pub table: T,
    pub strength: f32,
    /// Seconds required for `strength` to decay by `1.0`.
    pub seconds: f32,
}

impl<T> ScreenFlash<T> {
    pub const fn new(table: T, strength: f32, seconds: f32) -> Self {
        Self {
            table,
            strength,
            seconds,
        }
    }

    /// Decays the flash by `dt` seconds. Returns `true` while still visible.
    pub fn step(&mut self, dt: f32) -> bool {
        self.strength -= dt / self.seconds;
        self.strength > 0.0
    }
}

/// Computes distance-attenuated hot-flash strength from camera offset `away`
/// between `near` (full strength) and `far` (zero).
#[inline]
pub fn hot_flash_strength(strength: f32, away: Vec2, near: f32, far: f32) -> f32 {
    let beyond = (away.abs().max_element() - near).max(0.0);
    strength * (1.0 - beyond / (far - near))
}

/// Procedural thunderstorm cadence with occasional double-strikes and cloud-lit timer.
#[derive(Clone, Copy, Default, Debug)]
pub struct LightningStorm {
    pub counter: f32,
    pub strikes: u16,
    pub lit: f32,
}

impl LightningStorm {
    /// Advances the storm clock by `dt` seconds. Returns `true` on the frame a
    /// lightning bolt strikes.
    pub fn step(&mut self, dt: f32) -> bool {
        self.lit -= dt;
        self.counter += dt;
        if self.counter <= STRIKE_SECONDS {
            return false;
        }
        self.strikes = self.strikes.wrapping_add(1);
        let seed = f32::from(self.strikes) + self.counter;
        self.counter -= match hash_unit(seed + 0.5) {
            // Two strikes in quick succession.
            luck if luck < 0.2 => 0.4 + hash_unit(seed),
            _ => 2.0 + hash_unit(seed) * 6.0,
        };
        self.lit = LIT_SECONDS;
        true
    }

    /// Returns `true` while clouds should show their lightning-lit variant.
    #[inline]
    pub fn is_lit(&self) -> bool {
        self.lit > 0.0
    }
}

/// Smooth ramp-in / ramp-out LUT blend factor for slow-motion effects.
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct TimeSlowBlend {
    pub elapsed: f32,
    pub blend: f32,
}

impl TimeSlowBlend {
    /// Updates the blend curve given `remaining` slow-mo seconds and frame `dt`.
    pub fn step(&mut self, remaining: f32, dt: f32) -> f32 {
        if remaining > 0.0 {
            self.elapsed += dt;
            let fade_in = (self.elapsed * 8.0).clamp(0.0, 1.0);
            let fade_out = 1.0 - (remaining * 4.0).clamp(0.0, 1.0);
            self.blend = (fade_in - fade_out).clamp(0.0, 1.0);
        } else {
            self.elapsed = 0.0;
            self.blend = 0.0;
        }
        self.blend
    }
}

/// Moves `value` toward `goal` by at most `max_delta`.
#[inline]
pub fn move_toward(value: f32, goal: f32, max_delta: f32) -> f32 {
    value + (goal - value).clamp(-max_delta, max_delta)
}

/// Smoothly slews [`Glow`] intensity (`1.0/s`) and threshold (`0.2/s`) toward target values.
#[inline]
pub fn step_glow(glow: &mut Glow, target_intensity: f32, target_threshold: f32, dt: f32) {
    glow.intensity = move_toward(glow.intensity, target_intensity, dt);
    glow.threshold = move_toward(glow.threshold, target_threshold, dt * 0.2);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn storm_strikes_and_lights_clouds_briefly() {
        let mut storm = LightningStorm::default();
        assert!(!storm.is_lit());
        assert!(!storm.step(1.5));
        assert!(storm.step(0.6));
        assert!(storm.is_lit());
        assert!(!storm.step(0.1));
        assert!(!storm.is_lit());
    }

    #[test]
    fn flash_and_time_slow_blend_decay_cleanly() {
        let mut flash = ScreenFlash::new(1u32, 1.0, 0.2);
        assert!(flash.step(0.1));
        assert!(!flash.step(0.15));

        let mut slow = TimeSlowBlend::default();
        assert!(slow.step(1.0, 0.1) > 0.5);
        assert_eq!(slow.step(0.0, 0.05), 0.0);
    }
}
