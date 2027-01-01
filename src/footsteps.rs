//! Surface-aware footstep and movement sound primitives: surface materials
//! ([`SurfaceKind`]), character movement events ([`TreadMove`]), voice cooldown
//! gating ([`VoiceCooldowns`]), and solid-tile surface probing helpers.

use bevy::prelude::*;

/// Physical surface material under a character's feet, wall grip, or head.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SurfaceKind {
    Dirt,
    Stone,
    Metal,
    Wood,
    Grass,
    Slime,
}

/// Movement or contact action that can trigger footsteps or character voice clips.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TreadMove {
    Step,
    /// A step while climbing a ladder rung.
    Rung,
    /// Head bumping against a ceiling.
    Bump,
    Jump,
    WallJump,
    /// Driving a melee weapon/knife into a wall.
    Stab,
    /// Pulling up onto a ledge or wall.
    Climb,
    LeaveLadder,
    Land,
    Flip,
    Roll,
    Push,
}

/// Per-action timestamps and wall-stab counter used to rate-limit character voice
/// and effort clips.
#[derive(Debug, Default, Clone, Copy)]
pub struct VoiceCooldowns {
    pub jump: Option<f32>,
    pub climb: Option<f32>,
    pub roll: Option<f32>,
    pub push: Option<f32>,
    pub stabs: usize,
}

/// Records `now` into `last` and returns `true` when less than `gap` seconds
/// elapsed since the previous call.
#[inline]
pub fn is_soon(last: &mut Option<f32>, now: f32, gap: f32) -> bool {
    last.replace(now).is_some_and(|at| now - at < gap)
}

/// Returns the first solid surface found by probing `places` in order.
pub fn probe_first_surface<T>(
    places: impl IntoIterator<Item = Vec2>,
    cell_of: impl Fn(Vec2) -> (i32, i32),
    is_solid: impl Fn((i32, i32)) -> bool,
    surface_of: impl Fn((i32, i32)) -> T,
) -> Option<T> {
    places
        .into_iter()
        .map(cell_of)
        .find(|&cell| is_solid(cell))
        .map(surface_of)
}

/// Probes the wall beside a body of `body_height` standing at `feet` (checking
/// head, waist, and ankle heights on both left and right sides at `side_reach`).
pub fn probe_wall_beside<T>(
    feet: Vec2,
    body_height: f32,
    side_reach: f32,
    cell_of: impl Fn(Vec2) -> (i32, i32),
    is_solid: impl Fn((i32, i32)) -> bool,
    surface_of: impl Fn((i32, i32)) -> T,
) -> Option<T> {
    let places = [body_height - 1.0, body_height * 0.5, 1.0]
        .into_iter()
        .flat_map(|y| [-side_reach, side_reach].map(|x| feet + Vec2::new(x, y)));
    probe_first_surface(places, cell_of, is_solid, surface_of)
}

/// Probes the ceiling directly above a body of `body_height` standing at `feet`
/// (center, left, and right probes at `body_height + 2.0`).
pub fn probe_ceiling_above<T>(
    feet: Vec2,
    body_height: f32,
    spread_x: f32,
    cell_of: impl Fn(Vec2) -> (i32, i32),
    is_solid: impl Fn((i32, i32)) -> bool,
    surface_of: impl Fn((i32, i32)) -> T,
) -> Option<T> {
    let head = body_height + 2.0;
    let places = [0.0, -spread_x, spread_x].map(|x| feet + Vec2::new(x, head));
    probe_first_surface(places, cell_of, is_solid, surface_of)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn voice_cooldown_detects_rapid_repeats() {
        let mut last = None;
        assert!(!is_soon(&mut last, 1.0, 2.5));
        assert!(is_soon(&mut last, 2.0, 2.5));
        assert!(!is_soon(&mut last, 5.0, 2.5));
    }

    #[test]
    fn wall_and_ceiling_probes_find_nearest_solid_surface() {
        let cell_of = |p: Vec2| ((p.x / 16.0).floor() as i32, (p.y / 16.0).floor() as i32);
        let wall = probe_wall_beside(
            Vec2::new(16.0, 0.0),
            16.0,
            10.0,
            cell_of,
            |(c, _)| c == 0,
            |_| SurfaceKind::Stone,
        );
        assert_eq!(wall, Some(SurfaceKind::Stone));

        let ceiling = probe_ceiling_above(
            Vec2::new(16.0, 0.0),
            16.0,
            4.0,
            cell_of,
            |(_, r)| r == 1,
            |_| SurfaceKind::Metal,
        );
        assert_eq!(ceiling, Some(SurfaceKind::Metal));
    }
}
