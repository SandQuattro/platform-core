//! Stealth and suspicious AI hearing state machine (`Doubts` / `Doubt`).
//!
//! Models an action-platformer enemy's reaction queue when hearing a nearby
//! sound: pausing, raising a curiosity indicator, turning toward the sound,
//! scanning for targets, and optionally walking to the sound's grid cell.

use std::collections::VecDeque;

use bevy::prelude::*;

use crate::parallax::hash_unit;
use crate::pathing::Cell;

/// Delay before a suspicious hunter checks sightlines.
pub const SIGHT_DELAY: f32 = 0.22;
/// Sounds within this horizontal margin are considered beside, not behind.
pub const BESIDE: f32 = 12.0;
/// Minimum seconds between successive `Go(cell)` redirects for a curious hunter.
pub const LEADS_FOR: f32 = 1.0;
/// Delay before an already-alerted enemy turns around toward a sound behind it.
pub const TURNS_AFTER: f32 = 0.35;

/// A single queued action executed by [`Doubts`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Doubt {
    /// Wait for the given number of seconds.
    Wait(f32),
    /// Show a curiosity/question-mark reaction bubble.
    Ask,
    /// Turn to face the given horizontal direction (`-1.0` or `+1.0`).
    Face(f32),
    /// Perform a sightline scan for enemies.
    Look,
    /// Pathfind and walk toward a target grid cell until [`Doubts::arrive`].
    Go(Cell),
}

/// Suspicious/curious action queue driven by nearby sounds.
#[derive(Clone, Debug, Default)]
pub struct Doubts {
    steps: VecDeque<Doubt>,
    /// Elapsed seconds since the last accepted redirect sound.
    heard: f32,
    /// Accumulated suspicious think cycles (used to occasionally look behind).
    thoughts: u8,
}

/// Horizontal direction (`-1.0` or `+1.0`) from `x` toward `sound_x`.
#[inline]
pub fn side_of(sound_x: f32, x: f32) -> f32 {
    if sound_x < x { -1.0 } else { 1.0 }
}

/// Returns `true` when `sound` lies behind a unit at `feet` facing `facing` (`-1.0` / `+1.0`).
#[inline]
pub fn is_behind(sound: Vec2, feet: Vec2, facing: f32) -> bool {
    let gap = sound.x - feet.x;
    gap.abs() > BESIDE && gap * facing < 0.0
}

fn moment(seed: f32) -> Doubt {
    Doubt::Wait(0.1 + 0.3 * hash_unit(seed))
}

impl Doubts {
    fn new(steps: impl Into<VecDeque<Doubt>>) -> Self {
        Self {
            steps: steps.into(),
            ..default()
        }
    }

    /// Creates a queue containing a single pause of `time` seconds.
    pub fn pausing(time: f32) -> Self {
        Self::new([Doubt::Wait(time)])
    }

    /// Reaction queue for a calm stalker/hunter hearing a sound at `sound_x` (`target_cell`).
    pub fn of_hunter(sound_x: f32, feet_x: f32, target_cell: Cell, seed: f32) -> Self {
        Self::new([
            Doubt::Wait(0.1 + hash_unit(seed)),
            Doubt::Ask,
            Doubt::Face(side_of(sound_x, feet_x)),
            moment(seed + 0.3),
            Doubt::Look,
            moment(seed + 0.7),
            Doubt::Look,
            moment(seed + 1.1),
            Doubt::Go(target_cell),
        ])
    }

    /// Redirects an already-curious hunter toward a new sound `target_cell` if
    /// idle or past the [`LEADS_FOR`] cooldown.
    pub fn follow(&mut self, target_cell: Cell, seed: f32) {
        let is_free = match self.steps.front() {
            None => true,
            Some(Doubt::Go(_)) => self.heard > LEADS_FOR,
            Some(_) => false,
        };
        if is_free {
            self.heard = 0.0;
            let way = [Doubt::Ask, moment(seed), Doubt::Go(target_cell)];
            self.steps.extend(way);
        }
    }

    /// Periodic peek-and-look queue for a hiding unit.
    pub fn watching(seed: f32) -> Self {
        Self::new([Doubt::Wait(0.25 + 0.05 * hash_unit(seed)), Doubt::Look])
    }

    /// Sound reaction queue for a unit currently hiding.
    pub fn in_hiding(seed: f32) -> Self {
        Self::new([
            Doubt::Wait(0.1 + hash_unit(seed)),
            Doubt::Ask,
            Doubt::Wait(0.4),
        ])
    }

    /// Sound reaction queue for a calm patrol enemy hearing a sound at `sound_x`.
    pub fn of_enemy(sound_x: f32, feet_x: f32, seed: f32) -> Self {
        Self::new([
            Doubt::Wait(0.2 + 0.9 * hash_unit(seed)),
            Doubt::Ask,
            Doubt::Face(side_of(sound_x, feet_x)),
            Doubt::Wait(0.4),
        ])
    }

    /// Reaction queue for an alerted enemy turning toward a sound behind it.
    pub fn turning(sound_x: f32, feet_x: f32, seed: f32) -> Self {
        Self::new([
            Doubt::Wait(TURNS_AFTER),
            Doubt::Face(side_of(sound_x, feet_x)),
            Doubt::Wait(looks_for(seed)),
        ])
    }

    /// Returns `true` if a [`Doubt::Face`] turn is still pending in the queue.
    pub fn turns(&self) -> bool {
        self.steps.iter().any(|step| matches!(step, Doubt::Face(_)))
    }

    /// Returns `true` when all queued actions have finished.
    pub fn is_over(&self) -> bool {
        self.steps.is_empty()
    }

    /// Returns `true` when the front action is [`Doubt::Go`].
    pub fn goes(&self) -> bool {
        matches!(self.steps.front(), Some(Doubt::Go(_)))
    }

    /// Pops the active [`Doubt::Go`] action once the unit reaches its destination.
    pub fn arrive(&mut self) {
        self.steps.pop_front();
    }

    /// Advances the queue by `dt` seconds and returns the next non-wait action.
    /// [`Doubt::Go`] remains at the front until [`Self::arrive`] is called.
    pub fn step(&mut self, dt: f32) -> Option<Doubt> {
        self.heard += dt;
        match self.steps.front_mut()? {
            Doubt::Wait(left) => {
                *left -= dt;
                if *left <= 0.0 {
                    self.steps.pop_front();
                }
                None
            }
            Doubt::Go(cell) => Some(Doubt::Go(*cell)),
            _ => self.steps.pop_front(),
        }
    }

    /// Appends a suspicious think cycle (pause, look, occasional look-behind, pause).
    pub fn think(&mut self, facing: f32, seed: f32) {
        self.steps.extend([Doubt::Wait(0.3), Doubt::Look]);
        if turns_round(&mut self.thoughts, hash_unit(seed)) {
            self.steps.push_back(Doubt::Face(-facing));
        }
        self.steps.push_back(Doubt::Wait(0.3));
    }
}

/// Decides whether a suspicious unit glances behind itself after accumulating
/// enough `thoughts` cycles.
pub fn turns_round(thoughts: &mut u8, roll: f32) -> bool {
    *thoughts += 1;
    let turns = *thoughts > 10 && roll > 0.8;
    if turns {
        *thoughts = 8;
    }
    turns
}

/// Duration an alerted unit stares in the direction of a sound behind it.
pub fn looks_for(seed: f32) -> f32 {
    SIGHT_DELAY * 0.3 + 0.1 + 0.4 * hash_unit(seed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enemy_doubts_step_through_wait_ask_face_and_finish() {
        let mut doubts = Doubts::of_enemy(10.0, 100.0, 0.5);
        assert!(doubts.turns());
        let mut seen = Vec::new();
        for _ in 0..200 {
            if let Some(d) = doubts.step(0.05) {
                seen.push(d);
            }
            if doubts.is_over() {
                break;
            }
        }
        assert!(doubts.is_over());
        assert_eq!(seen, vec![Doubt::Ask, Doubt::Face(-1.0)]);
    }

    #[test]
    fn hunter_go_persists_until_arrive_and_is_behind_respects_margin() {
        let mut doubts = Doubts::of_hunter(200.0, 50.0, (12, 4), 1.0);
        for _ in 0..200 {
            if matches!(doubts.step(0.05), Some(Doubt::Go((12, 4)))) {
                break;
            }
        }
        assert!(doubts.goes());
        assert_eq!(doubts.step(0.05), Some(Doubt::Go((12, 4))));
        doubts.arrive();
        assert!(doubts.is_over());

        assert!(!is_behind(
            Vec2::new(105.0, 0.0),
            Vec2::new(100.0, 0.0),
            -1.0
        ));
        assert!(is_behind(
            Vec2::new(120.0, 0.0),
            Vec2::new(100.0, 0.0),
            -1.0
        ));
        assert!(!is_behind(
            Vec2::new(120.0, 0.0),
            Vec2::new(100.0, 0.0),
            1.0
        ));
    }
}
