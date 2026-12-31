//! Reusable 2–4 player local co-op building blocks: player slot identity,
//! roster & death-order revival queue, multi-target camera focus, offscreen
//! catch-up leash, and 4-corner HUD layout helpers.

use bevy::prelude::*;

use crate::input::MAX_LOCAL_PLAYERS;

/// Classic 4-player slot colors (P1 Blue, P2 Red, P3 Orange, P4 Purple).
pub const DEFAULT_COOP_COLORS: [Color; MAX_LOCAL_PLAYERS] = [
    Color::srgba(0.0, 0.5, 1.0, 1.0),
    Color::srgba(1.0, 0.0, 0.0, 1.0),
    Color::srgba(1.0, 0.45, 0.0, 1.0),
    Color::srgba(0.55, 0.0, 1.0, 1.0),
];

/// Component identifying which local player slot (`0..MAX_LOCAL_PLAYERS`) owns
/// an entity (hero body, weapon visual, indicator bubble, HUD panel, projectile).
#[derive(Component, Debug, Default, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PlayerSlot(pub u8);

impl PlayerSlot {
    pub const P1: Self = Self(0);
    pub const P2: Self = Self(1);
    pub const P3: Self = Self(2);
    pub const P4: Self = Self(3);

    #[inline]
    pub fn index(self) -> usize {
        (self.0 as usize).min(MAX_LOCAL_PLAYERS - 1)
    }

    #[inline]
    pub fn label(self) -> &'static str {
        match self.0 {
            0 => "P1",
            1 => "P2",
            2 => "P3",
            _ => "P4",
        }
    }
}

/// Screen corner assigned to a local player's HUD panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CornerAnchor {
    BottomLeft,
    BottomRight,
    TopLeft,
    TopRight,
}

impl CornerAnchor {
    /// Horizontal sign (`-1.0` for left corners, `+1.0` for right corners).
    #[inline]
    pub fn x_sign(self) -> f32 {
        match self {
            Self::BottomLeft | Self::TopLeft => -1.0,
            Self::BottomRight | Self::TopRight => 1.0,
        }
    }

    /// Vertical sign (`-1.0` for bottom corners, `+1.0` for top corners).
    #[inline]
    pub fn y_sign(self) -> f32 {
        match self {
            Self::BottomLeft | Self::BottomRight => -1.0,
            Self::TopLeft | Self::TopRight => 1.0,
        }
    }
}

/// Returns `(corner, inward_direction)` for a 4-corner local co-op HUD:
/// - P1 (`0`): bottom-left, grows rightward (`+1.0`)
/// - P2 (`1`): bottom-right, grows leftward (`-1.0`)
/// - P3 (`2`): top-left, grows rightward (`+1.0`)
/// - P4 (`3`): top-right, grows leftward (`-1.0`)
#[inline]
pub fn corner_for_slot(slot: u8) -> (CornerAnchor, f32) {
    match slot {
        0 => (CornerAnchor::BottomLeft, 1.0),
        1 => (CornerAnchor::BottomRight, -1.0),
        2 => (CornerAnchor::TopLeft, 1.0),
        _ => (CornerAnchor::TopRight, -1.0),
    }
}

/// Per-slot life and participation state tracked by [`CoopRoster`].
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct SlotState {
    pub joined: bool,
    pub alive: bool,
    pub lives: i32,
    pub offscreen_secs: f32,
}

/// Tracks up to [`MAX_LOCAL_PLAYERS`] local co-op players, their lives, colors,
/// and FIFO death order for teammate-revival mechanics (e.g. rescue cages).
#[derive(Resource, Debug, Clone, PartialEq)]
pub struct CoopRoster {
    pub slots: [SlotState; MAX_LOCAL_PLAYERS],
    pub colors: [Color; MAX_LOCAL_PLAYERS],
    pub death_order: Vec<u8>,
}

impl Default for CoopRoster {
    fn default() -> Self {
        Self::single_player(1)
    }
}

impl CoopRoster {
    /// Creates a roster with only Player 1 joined and `lives` starting lives.
    pub fn single_player(lives: i32) -> Self {
        Self::with_players(1, lives)
    }

    /// Creates a roster with `count` (`1..=MAX_LOCAL_PLAYERS`) players joined.
    pub fn with_players(count: usize, lives: i32) -> Self {
        let mut slots = [SlotState::default(); MAX_LOCAL_PLAYERS];
        let clamped = count.clamp(1, MAX_LOCAL_PLAYERS);
        for slot in slots.iter_mut().take(clamped) {
            slot.joined = true;
            slot.alive = true;
            slot.lives = lives.max(0);
        }
        Self {
            slots,
            colors: DEFAULT_COOP_COLORS,
            death_order: Vec::new(),
        }
    }

    #[inline]
    pub fn color(&self, slot: u8) -> Color {
        self.colors[(slot as usize).min(MAX_LOCAL_PLAYERS - 1)]
    }

    #[inline]
    pub fn is_joined(&self, slot: u8) -> bool {
        self.slots
            .get(slot as usize)
            .is_some_and(|state| state.joined)
    }

    #[inline]
    pub fn is_alive(&self, slot: u8) -> bool {
        self.slots
            .get(slot as usize)
            .is_some_and(|state| state.joined && state.alive)
    }

    #[inline]
    pub fn lives(&self, slot: u8) -> i32 {
        self.slots.get(slot as usize).map_or(0, |state| state.lives)
    }

    pub fn set_lives(&mut self, slot: u8, lives: i32) {
        if let Some(state) = self.slots.get_mut(slot as usize) {
            state.lives = lives.max(0);
        }
    }

    pub fn add_lives(&mut self, slot: u8, delta: i32) -> i32 {
        if let Some(state) = self.slots.get_mut(slot as usize) {
            state.lives = (state.lives + delta).max(0);
            state.lives
        } else {
            0
        }
    }

    /// Marks `slot` as joined and alive with `lives`. Returns `true` if the
    /// slot transitioned from unjoined to joined.
    pub fn join(&mut self, slot: u8, lives: i32) -> bool {
        let Some(state) = self.slots.get_mut(slot as usize) else {
            return false;
        };
        if state.joined {
            return false;
        }
        state.joined = true;
        state.alive = true;
        state.lives = lives.max(0);
        state.offscreen_secs = 0.0;
        self.death_order.retain(|&s| s != slot);
        true
    }

    /// Removes `slot` from active play. Returns `true` if it had been joined.
    pub fn leave(&mut self, slot: u8) -> bool {
        let Some(state) = self.slots.get_mut(slot as usize) else {
            return false;
        };
        if !state.joined {
            return false;
        }
        *state = SlotState::default();
        self.death_order.retain(|&s| s != slot);
        true
    }

    /// Records that `slot` died and enqueues it for teammate revival.
    pub fn record_death(&mut self, slot: u8) {
        let Some(state) = self.slots.get_mut(slot as usize) else {
            return;
        };
        if !state.joined {
            return;
        }
        state.alive = false;
        state.offscreen_secs = 0.0;
        if !self.death_order.contains(&slot) {
            self.death_order.push(slot);
        }
    }

    /// Marks a joined `slot` as alive again and clears it from the revival queue.
    pub fn mark_alive(&mut self, slot: u8) {
        let Some(state) = self.slots.get_mut(slot as usize) else {
            return;
        };
        if !state.joined {
            return;
        }
        state.alive = true;
        state.offscreen_secs = 0.0;
        self.death_order.retain(|&s| s != slot);
    }

    /// Pops the oldest joined dead slot waiting for revival (FIFO), falling back
    /// to the lowest-index joined dead slot if the queue was out of sync.
    pub fn take_revive_slot(&mut self) -> Option<u8> {
        while let Some(slot) = self.death_order.first().copied() {
            self.death_order.remove(0);
            if self.is_joined(slot) && !self.is_alive(slot) {
                return Some(slot);
            }
        }
        self.slots
            .iter()
            .enumerate()
            .find(|(_, s)| s.joined && !s.alive)
            .map(|(idx, _)| idx as u8)
    }

    pub fn joined_count(&self) -> usize {
        self.slots.iter().filter(|s| s.joined).count()
    }

    pub fn alive_count(&self) -> usize {
        self.slots.iter().filter(|s| s.joined && s.alive).count()
    }

    /// Returns `true` when at least one player is joined and every joined
    /// player is currently dead.
    pub fn all_dead(&self) -> bool {
        self.joined_count() > 0 && self.alive_count() == 0
    }

    /// Returns `true` when at least one joined player still has lives left.
    pub fn any_lives_remaining(&self) -> bool {
        self.slots.iter().any(|s| s.joined && s.lives > 0)
    }

    pub fn joined_slots(&self) -> impl Iterator<Item = u8> + '_ {
        self.slots
            .iter()
            .enumerate()
            .filter(|(_, s)| s.joined)
            .map(|(i, _)| i as u8)
    }

    pub fn alive_slots(&self) -> impl Iterator<Item = u8> + '_ {
        self.slots
            .iter()
            .enumerate()
            .filter(|(_, s)| s.joined && s.alive)
            .map(|(i, _)| i as u8)
    }
}

/// Axis-aligned bounding box of all active co-op camera targets.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CoopCameraExtents {
    pub min: Vec2,
    pub max: Vec2,
    pub center: Vec2,
    pub highest_y: f32,
    pub count: usize,
}

/// Computes the extents and midpoint of `positions`.
pub fn coop_camera_extents(positions: impl IntoIterator<Item = Vec2>) -> Option<CoopCameraExtents> {
    let mut min = Vec2::splat(f32::INFINITY);
    let mut max = Vec2::splat(f32::NEG_INFINITY);
    let mut count = 0usize;
    for pos in positions {
        min = min.min(pos);
        max = max.max(pos);
        count += 1;
    }
    if count == 0 {
        return None;
    }
    Some(CoopCameraExtents {
        min,
        max,
        center: (min + max) * 0.5,
        highest_y: max.y,
        count,
    })
}

/// Computes the co-op camera focus point from alive player positions.
///
/// Matches classic run-and-gun co-op framing: uses the bounding-box midpoint of
/// all active players, optionally preventing `y` from dropping more than
/// `max_drop_below_highest` below the highest active player (e.g. `Some(100.0)`
/// so a player falling into a pit doesn't drag the camera off teammates above).
pub fn coop_camera_focus(
    positions: impl IntoIterator<Item = Vec2>,
    max_drop_below_highest: Option<f32>,
) -> Option<Vec2> {
    let ext = coop_camera_extents(positions)?;
    let mut center = ext.center;
    if let Some(max_drop) = max_drop_below_highest {
        center.y = center.y.max(ext.highest_y - max_drop.max(0.0));
    }
    Some(center)
}

/// Configuration for pulling back a co-op player who drifts outside the camera view.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CoopLeashConfig {
    /// Extra world-unit grace margin beyond `view_half` before the timer starts.
    pub margin: Vec2,
    /// Seconds spent continuously offscreen before triggering [`OffscreenAction::PullTo`].
    pub grace_secs: f32,
}

impl Default for CoopLeashConfig {
    fn default() -> Self {
        Self {
            margin: Vec2::new(24.0, 32.0),
            grace_secs: 2.0,
        }
    }
}

/// Outcome of [`step_offscreen_leash`] for one lagging co-op player.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum OffscreenAction {
    /// Player is inside the allowed camera bounds.
    Inside,
    /// Player is outside bounds; still within the grace window (`elapsed_secs`).
    Grace(f32),
    /// Grace window expired; caller should warp/drop the player to this anchor.
    PullTo(Vec2),
}

/// Updates a player's offscreen timer against the current camera rectangle.
pub fn step_offscreen_leash(
    pos: Vec2,
    anchor: Vec2,
    cam_center: Vec2,
    view_half: Vec2,
    config: &CoopLeashConfig,
    offscreen_secs: &mut f32,
    dt: f32,
) -> OffscreenAction {
    let limit = view_half + config.margin;
    let delta = (pos - cam_center).abs();
    if delta.x <= limit.x && delta.y <= limit.y {
        *offscreen_secs = 0.0;
        return OffscreenAction::Inside;
    }
    *offscreen_secs += dt.max(0.0);
    if *offscreen_secs >= config.grace_secs {
        *offscreen_secs = 0.0;
        OffscreenAction::PullTo(anchor)
    } else {
        OffscreenAction::Grace(*offscreen_secs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roster_tracks_join_death_order_and_fifo_revival() {
        let mut roster = CoopRoster::single_player(1);
        assert_eq!(roster.joined_count(), 1);
        assert!(roster.join(1, 1));
        assert!(!roster.join(1, 1), "duplicate join is a no-op");
        assert!(roster.join(2, 1));
        assert_eq!(roster.joined_count(), 3);
        assert_eq!(roster.alive_count(), 3);

        roster.record_death(2);
        roster.record_death(0);
        assert_eq!(roster.alive_count(), 1);
        assert!(!roster.all_dead());

        assert_eq!(roster.take_revive_slot(), Some(2));
        roster.mark_alive(2);
        assert_eq!(roster.take_revive_slot(), Some(0));
        roster.mark_alive(0);
        assert_eq!(roster.take_revive_slot(), None);
        assert_eq!(roster.alive_count(), 3);

        assert!(roster.leave(2));
        assert_eq!(roster.joined_count(), 2);
    }

    #[test]
    fn coop_camera_focus_clamps_drop_below_highest_player() {
        let focus = coop_camera_focus(
            [Vec2::new(100.0, 400.0), Vec2::new(300.0, 0.0)],
            Some(100.0),
        )
        .unwrap();
        assert_eq!(focus.x, 200.0);
        // Midpoint y would be 200, but highest_y - 100 = 300 wins.
        assert_eq!(focus.y, 300.0);
    }

    #[test]
    fn offscreen_leash_pulls_player_after_grace_period() {
        let cfg = CoopLeashConfig {
            margin: Vec2::new(16.0, 16.0),
            grace_secs: 1.5,
        };
        let mut timer = 0.0;
        let anchor = Vec2::new(500.0, 120.0);
        let cam = Vec2::new(500.0, 120.0);
        let half = Vec2::new(200.0, 120.0);

        assert_eq!(
            step_offscreen_leash(
                Vec2::new(400.0, 120.0),
                anchor,
                cam,
                half,
                &cfg,
                &mut timer,
                0.5
            ),
            OffscreenAction::Inside
        );
        assert_eq!(
            step_offscreen_leash(
                Vec2::new(200.0, 120.0),
                anchor,
                cam,
                half,
                &cfg,
                &mut timer,
                1.0
            ),
            OffscreenAction::Grace(1.0)
        );
        assert_eq!(
            step_offscreen_leash(
                Vec2::new(200.0, 120.0),
                anchor,
                cam,
                half,
                &cfg,
                &mut timer,
                0.6
            ),
            OffscreenAction::PullTo(anchor)
        );
        assert_eq!(timer, 0.0);
    }

    #[test]
    fn corner_anchors_alternate_left_and_right_directions() {
        assert_eq!(corner_for_slot(0), (CornerAnchor::BottomLeft, 1.0));
        assert_eq!(corner_for_slot(1), (CornerAnchor::BottomRight, -1.0));
        assert_eq!(corner_for_slot(2), (CornerAnchor::TopLeft, 1.0));
        assert_eq!(corner_for_slot(3), (CornerAnchor::TopRight, -1.0));
    }
}
