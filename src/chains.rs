//! Vertical hanging chains with damped bounce physics (`Bouncy`) and cascading
//! top-to-bottom link collapse (`ChainLinkState`).

use std::f32::consts::{FRAC_PI_2, TAU};

use bevy::prelude::*;

use crate::parallax::hash_unit;

/// Vertical spacing between adjacent chain links in pixels.
pub const LINK_STEP: f32 = 6.0;
/// Hitbox half-size of a single chain link.
pub const LINK_HALF: Vec2 = Vec2::new(1.5, 2.0);
/// Cascade delay between one breaking link and the link immediately below it.
pub const LINK_DELAY: f32 = 0.05;
/// Cooldown between successive step-on bounces of a hanging platform/cage.
pub const STEP_INTERVAL: f32 = 0.3;

/// Marker component for individual hanging chain-link entities.
#[derive(Component, Debug, Default, Clone, Copy)]
pub struct ChainLink;

/// Per-link state tracked along a vertical hanging chain (ordered from lowest to highest).
#[derive(Debug, Clone, Copy)]
pub struct ChainLinkState {
    pub entity: Entity,
    pub y: f32,
    pub fuse: Option<f32>,
    pub gone: bool,
}

/// Picks a deterministic odd weak-link index (between 5 and 11 links up, clamped
/// to `len`) that cracks under repeated strain.
pub fn pick_weak_link(len: usize, seed: f32) -> usize {
    let far = 2 * (2 + (hash_unit(seed) * 4.0) as usize) + 1;
    let weak = far.min(len.saturating_sub(1));
    if weak > 0 && weak.is_multiple_of(2) {
        weak - 1
    } else {
        weak
    }
}

/// Vertical display coordinate of link `index` (out of `count` links, bottom-up)
/// under a hanging object vertical `lift` offset.
#[inline]
pub fn chain_link_y(base_y: f32, lift: f32, index: usize, count: usize) -> f32 {
    base_y + lift * (count - index) as f32 / count as f32
}

/// Steps all active break fuses in `links` from top to bottom, cascading
/// `delay` down to each link below. Returns `(link_index, entity)` for every
/// link that broke on this frame.
pub fn step_chain_collapse(
    links: &mut [ChainLinkState],
    dt: f32,
    delay: f32,
) -> Vec<(usize, Entity)> {
    let mut broken = Vec::new();
    for i in (0..links.len()).rev() {
        let link = &mut links[i];
        if link.gone {
            continue;
        }
        let Some(fuse) = &mut link.fuse else {
            continue;
        };
        *fuse -= dt;
        if *fuse > 0.0 {
            continue;
        }
        link.gone = true;
        broken.push((i, link.entity));
        if let Some(below) = i.checked_sub(1) {
            links[below].fuse.get_or_insert(delay);
        }
    }
    broken
}

/// Damped vertical bounce and strain counter for hanging cages, platforms, or bells.
#[derive(Debug, Default, Clone, Copy)]
pub struct Bouncy {
    steps: u32,
    wait: f32,
    phase: f32,
    speed: f32,
    height: f32,
}

impl Bouncy {
    /// Total number of step-on strains recorded so far.
    #[inline]
    pub fn steps(&self) -> u32 {
        self.steps
    }

    /// Triggers a bounce/strain impulse if the cooldown has elapsed.
    /// Returns `Some(total_steps)` when a new impulse starts, or `None` while cooling down.
    pub fn trigger(&mut self) -> Option<u32> {
        if self.wait > 0.0 {
            return None;
        }
        self.wait = STEP_INTERVAL;
        (self.phase, self.speed, self.height) = (FRAC_PI_2, 20.0, 1.0);
        self.steps += 1;
        Some(self.steps)
    }

    /// Advances the damped spring by `dt` seconds and returns the current vertical lift.
    pub fn lift(&mut self, dt: f32) -> f32 {
        self.wait -= dt;
        self.phase = (self.phase + dt * self.speed) % TAU;
        self.speed -= self.speed * 1.2 * dt;
        self.height -= self.height * 1.2 * dt;
        if self.height < 0.001 {
            self.height = 0.0;
        }
        self.phase.sin() * self.height
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bouncy_respects_cooldown_and_damps_to_zero() {
        let mut bouncy = Bouncy::default();
        assert_eq!(bouncy.trigger(), Some(1));
        assert_eq!(bouncy.trigger(), None);
        let initial = bouncy.lift(0.016);
        assert!(initial.abs() > 0.1);
        for _ in 0..500 {
            bouncy.lift(0.05);
        }
        assert_eq!(bouncy.lift(0.05), 0.0);
        assert_eq!(bouncy.trigger(), Some(2));
    }

    #[test]
    fn chain_collapse_cascades_top_to_bottom() {
        let mut links: Vec<_> = (0..3)
            .map(|i| ChainLinkState {
                entity: Entity::from_bits(i + 1),
                y: i as f32 * LINK_STEP,
                fuse: None,
                gone: false,
            })
            .collect();
        links[2].fuse = Some(0.0);
        let b1 = step_chain_collapse(&mut links, 0.016, LINK_DELAY);
        assert_eq!(b1.len(), 1);
        assert_eq!(b1[0].0, 2);
        assert!((links[1].fuse.unwrap() - (LINK_DELAY - 0.016)).abs() < 1e-6);

        let b2 = step_chain_collapse(&mut links, 0.035, LINK_DELAY);
        assert_eq!(b2.len(), 1);
        assert_eq!(b2[0].0, 1);
        assert!(links[0].fuse.is_some());

        let b3 = step_chain_collapse(&mut links, 0.035, LINK_DELAY);
        assert_eq!(b3.len(), 1);
        assert_eq!(b3[0].0, 0);
        assert!(links.iter().all(|l| l.gone));
    }
}
