//! 2D combat primitives: rounded-box / circle [`Shell`] colliders, swept hit
//! sampling, segment distance, stepped terrain raycasting, and multi-phase
//! telegraphed laser beams ([`BeamState`]).

use bevy::prelude::*;

/// Rounded axis-aligned box collider (`half == Vec2::ZERO` gives a pure circle).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shell {
    pub center: Vec2,
    pub half: Vec2,
    pub round: f32,
}

impl Shell {
    /// Creates a circular shell of `radius` centered at `center`.
    #[inline]
    pub const fn circle(center: Vec2, radius: f32) -> Self {
        Self {
            center,
            half: Vec2::ZERO,
            round: radius,
        }
    }

    /// Creates an axis-aligned box shell with half-extents `half` and corner rounding `round`.
    #[inline]
    pub const fn rounded_box(center: Vec2, half: Vec2, round: f32) -> Self {
        Self {
            center,
            half,
            round,
        }
    }

    /// Returns `true` when this shell overlaps a box of half-size `reach` around `point`.
    #[inline]
    pub fn touches(&self, point: Vec2, reach: Vec2) -> bool {
        let gap = (self.center - point).abs() - self.half - reach;
        gap.max(Vec2::ZERO).length() <= self.round
    }
}

/// Samples evenly spaced points along `from ..= from + delta` with spacing at
/// most `step` so fast projectiles never tunnel past thin shells.
pub fn swept_samples(from: Vec2, delta: Vec2, step: f32) -> impl Iterator<Item = Vec2> {
    let steps = (delta.length() / step.max(f32::EPSILON)).ceil().max(1.0);
    (0..=steps as usize).map(move |i| from + delta * (i as f32 / steps))
}

/// Returns `(shell_index, hit_point)` for the first [`Shell`] intersected along
/// the swept segment `from ..= from + delta` with half-size `reach`.
pub fn first_shell_hit(
    shells: &[Shell],
    from: Vec2,
    delta: Vec2,
    reach: Vec2,
    step: f32,
) -> Option<(usize, Vec2)> {
    swept_samples(from, delta, step).find_map(|at| {
        shells
            .iter()
            .position(|shell| shell.touches(at, reach))
            .map(|i| (i, at))
    })
}

/// Shortest Euclidean distance from `point` to the closed line segment `a..=b`.
pub fn point_to_segment_dist(point: Vec2, a: Vec2, b: Vec2) -> f32 {
    let ab = b - a;
    let len_sq = ab.length_squared();
    if len_sq <= f32::EPSILON {
        return point.distance(a);
    }
    let t = ((point - a).dot(ab) / len_sq).clamp(0.0, 1.0);
    point.distance(a + ab * t)
}

/// Marches along `dir` from `origin` in increments of `step` up to `max_length`,
/// returning `(hit_distance, hit_solid)`.
pub fn raycast_stepped(
    origin: Vec2,
    dir: Vec2,
    max_length: f32,
    step: f32,
    is_solid: impl Fn(Vec2) -> bool,
) -> (f32, bool) {
    let step = step.max(f32::EPSILON);
    let mut dist = 0.0;
    while dist < max_length {
        if is_solid(origin + dir * dist) {
            return (dist.max(step), true);
        }
        dist += step;
    }
    (max_length, false)
}

/// Lifecycle phase of a telegraphed energy/laser beam.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaserPhase {
    Charging,
    Firing,
    Dissipating,
}

/// Configuration for a telegraphed [`BeamState`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BeamConfig {
    pub startup_delay: f32,
    pub dissipate_time: f32,
    pub beam_width: f32,
    pub damage_rate: f32,
    pub shake_rate: f32,
    pub max_length: f32,
}

impl Default for BeamConfig {
    fn default() -> Self {
        Self {
            startup_delay: 1.0,
            dissipate_time: 0.4,
            beam_width: 20.0,
            damage_rate: 0.025,
            shake_rate: 0.1,
            max_length: 1000.0,
        }
    }
}

/// Per-frame events emitted by [`BeamState::step`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BeamTick {
    /// `true` on the frame the beam transitions from `Charging` to `Firing`.
    pub ignited: bool,
    /// `true` when camera shake should be pulsed.
    pub shake: bool,
    /// `true` when periodic damage along the beam should be applied.
    pub damage_tick: bool,
    /// `true` once dissipation finishes and the beam entity should despawn.
    pub finished: bool,
}

/// Phase timers and geometry of an active telegraphed beam.
#[derive(Debug, Clone, Copy)]
pub struct BeamState {
    pub origin: Vec2,
    pub direction: Vec2,
    pub length: f32,
    pub startup: f32,
    pub life: f32,
    pub dissipate: f32,
    pub phase: LaserPhase,
    pub damage_counter: f32,
    pub shake_counter: f32,
}

impl BeamState {
    /// Creates a new charging beam aimed from `origin` toward `aim_point`.
    pub fn new(origin: Vec2, aim_point: Vec2, duration: f32, cfg: &BeamConfig) -> Self {
        Self {
            origin,
            direction: (aim_point - origin).normalize_or(Vec2::NEG_X),
            length: cfg.max_length,
            startup: 0.0,
            life: duration.max(0.05),
            dissipate: cfg.dissipate_time,
            phase: LaserPhase::Charging,
            damage_counter: 0.0,
            shake_counter: 0.0,
        }
    }

    /// World-space tip of the beam (`origin + direction * length`).
    #[inline]
    pub fn end_point(&self) -> Vec2 {
        self.origin + self.direction * self.length
    }

    /// Aims `direction` toward `target` if `target != origin`.
    #[inline]
    pub fn aim_at(&mut self, target: Vec2) {
        let delta = target - self.origin;
        if delta.length_squared() > f32::EPSILON {
            self.direction = delta.normalize();
        }
    }

    /// Current `(visual_width, alpha)` for rendering the beam shafts and flare.
    pub fn visual_width(&self, cfg: &BeamConfig) -> (f32, f32) {
        match self.phase {
            LaserPhase::Charging => {
                let t = (self.startup / cfg.startup_delay).clamp(0.0, 1.0);
                (cfg.beam_width * (0.12 + 0.38 * t), 0.35 + 0.45 * t)
            }
            LaserPhase::Firing => (cfg.beam_width, 1.0),
            LaserPhase::Dissipating => {
                let t = (self.dissipate / cfg.dissipate_time).clamp(0.0, 1.0);
                (cfg.beam_width * t, t)
            }
        }
    }

    /// High-frequency width flicker multiplier while firing (`1.0` otherwise).
    #[inline]
    pub fn flicker(&self) -> f32 {
        if self.phase == LaserPhase::Firing {
            0.9 + 0.2 * ((self.life * 60.0).sin().abs())
        } else {
            1.0
        }
    }

    /// Advances the beam's phase timers by `dt` seconds.
    pub fn step(&mut self, dt: f32, cfg: &BeamConfig) -> BeamTick {
        let mut tick = BeamTick::default();
        match self.phase {
            LaserPhase::Charging => {
                self.startup += dt;
                if self.startup >= cfg.startup_delay {
                    self.phase = LaserPhase::Firing;
                    tick.ignited = true;
                }
            }
            LaserPhase::Firing => {
                self.life -= dt;
                self.shake_counter += dt;
                if self.shake_counter >= cfg.shake_rate {
                    self.shake_counter -= cfg.shake_rate;
                    tick.shake = true;
                }
                self.damage_counter += dt;
                if self.damage_counter >= cfg.damage_rate {
                    self.damage_counter -= cfg.damage_rate;
                    tick.damage_tick = true;
                }
                if self.life <= 0.0 {
                    self.phase = LaserPhase::Dissipating;
                }
            }
            LaserPhase::Dissipating => {
                self.dissipate -= dt;
                if self.dissipate <= 0.0 {
                    tick.finished = true;
                }
            }
        }
        tick
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_and_swept_hit_detect_fast_projectiles() {
        let shells = [
            Shell::circle(Vec2::new(50.0, 0.0), 6.0),
            Shell::rounded_box(Vec2::new(100.0, 0.0), Vec2::new(8.0, 8.0), 2.0),
        ];
        let hit = first_shell_hit(&shells, Vec2::ZERO, Vec2::new(120.0, 0.0), Vec2::ZERO, 4.0);
        assert_eq!(hit.map(|(i, _)| i), Some(0));
        assert!(
            point_to_segment_dist(Vec2::new(50.0, 5.0), Vec2::ZERO, Vec2::new(100.0, 0.0)) <= 5.01
        );
    }

    #[test]
    fn beam_state_transitions_charge_fire_dissipate() {
        let cfg = BeamConfig::default();
        let mut beam = BeamState::new(Vec2::ZERO, Vec2::X * 100.0, 0.1, &cfg);
        assert_eq!(beam.phase, LaserPhase::Charging);
        assert!(beam.step(1.0, &cfg).ignited);
        assert_eq!(beam.phase, LaserPhase::Firing);
        let fire_tick = beam.step(0.11, &cfg);
        assert!(fire_tick.damage_tick);
        assert!(fire_tick.shake);
        assert_eq!(beam.phase, LaserPhase::Dissipating);
        assert!(beam.step(0.5, &cfg).finished);
    }
}
