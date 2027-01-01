//! Tile-based block fire propagation, burn timers, and radial/cardinal ignition rays.
//!
//! Tracks burning cells in [`FireGrid`], ticks flame/damage/spread clocks via
//! [`BlockFire::tick`], and finds neighboring target blocks without tying fire
//! logic to any specific tile IDs or game VFX.

use std::collections::{BTreeMap, BTreeSet};
use std::f32::consts::TAU;

use bevy::prelude::*;

/// Grid coordinate `(col, row)` of a burning block.
pub type FireCell = (usize, usize);

/// Four cardinal ray directions (`up`, `down`, `left`, `right`).
pub const CARDINAL_RAYS: [Vec2; 4] = [Vec2::Y, Vec2::NEG_Y, Vec2::NEG_X, Vec2::X];

/// Timing constants governing a burning block's lifecycle.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FireConfig {
    /// Initial burn duration when lit by a blast (`4.0` s).
    pub lit_time: f32,
    /// Refreshed burn duration when catching fire from a neighbor (`8.0` s).
    pub caught_time: f32,
    /// Elapsed burn seconds before the first spread to neighbors (`1.0` s).
    pub spread_at: f32,
    /// Cooldown between subsequent spreads (`3.0` s).
    pub spread_pause: f32,
    /// Interval between flame-puff VFX ticks (`0.05` s).
    pub flame_rate: f32,
    /// Interval between unit-burning hazard pulses (`0.3` s).
    pub units_rate: f32,
}

impl Default for FireConfig {
    fn default() -> Self {
        Self {
            lit_time: 4.0,
            caught_time: 8.0,
            spread_at: 1.0,
            spread_pause: 3.0,
            flame_rate: 0.05,
            units_rate: 0.3,
        }
    }
}

/// Per-frame outputs from advancing a single [`BlockFire`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FireTick {
    /// `true` when the fire burned out on this frame (`left <= 0`).
    pub extinguished: bool,
    /// `true` when the fire should emit a unit-damage ground blaze.
    pub burns_units: bool,
    /// `true` when the fire should emit a visual flame puff.
    pub shows_flame: bool,
    /// `true` when the fire should spread to adjacent blocks and test burn collapse.
    pub spreads: bool,
}

/// Active fire state on a single tile/block.
#[derive(Debug, Clone, Default)]
pub struct BlockFire {
    /// Block ID when lit (used to drop stale fires if another block falls into the cell).
    pub raw: u8,
    /// Remaining burn time in seconds.
    pub left: f32,
    /// Accumulated burn damage.
    pub damage: i32,
    pub units_clock: f32,
    pub spread_clock: f32,
    pub flame_clock: f32,
}

impl BlockFire {
    /// Checks whether accumulated `damage` exceeds `burn_point`. If so, extinguishes
    /// the fire and returns the final damage to apply; otherwise returns `0`.
    pub fn bursts_past(&mut self, burn_point: i32) -> i32 {
        if self.damage <= burn_point {
            return 0;
        }
        self.left = 0.0;
        self.damage
    }

    /// Advances burn timers by `dt` seconds under `cfg`.
    pub fn tick(&mut self, dt: f32, cfg: &FireConfig) -> FireTick {
        self.left -= dt;
        if self.left <= 0.0 {
            return FireTick {
                extinguished: true,
                ..default()
            };
        }
        self.units_clock += dt;
        self.spread_clock += dt;
        self.flame_clock += dt;
        let burns_units = self.units_clock > cfg.units_rate;
        if burns_units {
            self.units_clock -= cfg.units_rate;
        }
        let shows_flame = self.flame_clock > cfg.flame_rate;
        if shows_flame {
            self.flame_clock -= cfg.flame_rate;
        }
        let spreads = self.spread_clock > cfg.spread_at;
        if spreads {
            self.spread_clock -= cfg.spread_pause;
        }
        FireTick {
            extinguished: false,
            burns_units,
            shows_flame,
            spreads,
        }
    }
}

/// Collection of active and recently extinguished block fires keyed by `(col, row)`.
#[derive(Debug, Clone, Default)]
pub struct FireGrid(pub BTreeMap<FireCell, BlockFire>);

impl FireGrid {
    /// Returns `true` when `cell` currently has `left > 0.0`.
    pub fn is_burning(&self, cell: FireCell) -> bool {
        self.0.get(&cell).is_some_and(|f| f.left > 0.0)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Keeps only entries whose cell still holds the same block ID (`raw`).
    pub fn retain_matching(&mut self, mut raw_at: impl FnMut(FireCell) -> u8) {
        self.0.retain(|&cell, fire| raw_at(cell) == fire.raw);
    }

    /// Snapshot of every cell currently burning (`left > 0.0`).
    pub fn active_cells(&self) -> Vec<FireCell> {
        self.0
            .iter()
            .filter(|(_, fire)| fire.left > 0.0)
            .map(|(&cell, _)| cell)
            .collect()
    }

    /// Gets or creates the [`BlockFire`] entry for `cell` with block ID `raw`.
    pub fn fire_in(&mut self, cell: FireCell, raw: u8) -> &mut BlockFire {
        self.0
            .entry(cell)
            .or_insert_with(|| BlockFire { raw, ..default() })
    }

    /// Lights an untouched block (`damage == 0`) with initial `lit_time` and `damage = 1`.
    pub fn light_initial(&mut self, cell: FireCell, raw: u8, lit_time: f32) {
        let fire = self.fire_in(cell, raw);
        if fire.damage == 0 {
            (fire.left, fire.damage) = (lit_time, 1);
        }
    }

    /// Adds fire `damage`, resets burn timer to `caught_time`, and returns collapse
    /// damage if `burn_point` is exceeded.
    pub fn apply_burn(
        &mut self,
        cell: FireCell,
        raw: u8,
        damage: i32,
        caught_time: f32,
        burn_point: i32,
    ) -> i32 {
        let fire = self.fire_in(cell, raw);
        fire.left = caught_time;
        fire.damage += damage;
        fire.bursts_past(burn_point)
    }

    /// Force-burns any solid block by adding `extra_time` seconds and `1` burn damage.
    /// Returns collapse damage if `burn_point` is exceeded.
    pub fn apply_force_burn(
        &mut self,
        cell: FireCell,
        raw: u8,
        extra_time: f32,
        burn_point: i32,
    ) -> i32 {
        let fire = self.fire_in(cell, raw);
        fire.left = fire.left.max(0.0) + extra_time;
        fire.damage += 1;
        fire.bursts_past(burn_point)
    }
}

/// Steps 1-pixel samples along `dir` up to `range` and returns the first block
/// hit that differs from the starting block at `from`.
pub fn ray_first_block(
    from: Vec2,
    dir: Vec2,
    range: f32,
    mut block_at: impl FnMut(Vec2) -> Option<FireCell>,
) -> Option<FireCell> {
    let own = block_at(from);
    (0..range as i32)
        .map(|far| from + dir * (far as f32 + 0.5))
        .filter_map(&mut block_at)
        .find(|&block| Some(block) != own)
}

/// Returns the distinct neighboring blocks found along the 4 cardinal rays of
/// length `reach` from `middle`.
pub fn cardinal_blocks_beside(
    middle: Vec2,
    reach: f32,
    mut block_at: impl FnMut(Vec2) -> Option<FireCell>,
) -> BTreeSet<FireCell> {
    CARDINAL_RAYS
        .into_iter()
        .filter_map(|way| ray_first_block(middle, way, reach, &mut block_at))
        .collect()
}

/// Casts `ray_count` evenly spaced radial rays of length `range` around `center`
/// and collects the distinct first blocks struck.
pub fn radial_ray_blocks(
    center: Vec2,
    range: f32,
    ray_count: usize,
    mut block_at: impl FnMut(Vec2) -> Option<FireCell>,
) -> BTreeSet<FireCell> {
    (0..ray_count)
        .map(|ray| Vec2::from_angle(ray as f32 * TAU / ray_count as f32))
        .filter_map(|way| ray_first_block(center, way, range, &mut block_at))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fire_grid_ticks_spreads_and_bursts_past_burn_point() {
        let cfg = FireConfig::default();
        let mut grid = FireGrid::default();
        grid.light_initial((2, 3), 17, cfg.lit_time);
        assert!(grid.is_burning((2, 3)));

        let mut spread_count = 0;
        let mut flame_count = 0;
        for _ in 0..30 {
            let tick = grid.fire_in((2, 3), 17).tick(0.05, &cfg);
            if tick.spreads {
                spread_count += 1;
            }
            if tick.shows_flame {
                flame_count += 1;
            }
        }
        assert_eq!(spread_count, 1);
        assert!(flame_count >= 25);

        // Exceeding burn_point extinguishes the block and returns total damage.
        let collapse = grid.apply_burn((2, 3), 17, 10, cfg.caught_time, 5);
        assert_eq!(collapse, 11);
        assert!(!grid.is_burning((2, 3)));
    }
}
