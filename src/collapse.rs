//! Delayed tile-collapse propagation queues and shaking loose-block timers.
//!
//! Tracks destroyed blocks waiting for their collapse delay ([`BrokenBlock`])
//! and shaking slabs/roofs ([`step_shaking_timers`]) without coupling to any
//! specific tile IDs or rendering.

use std::collections::BTreeMap;

/// A recently destroyed block queued to trigger delayed collapse on its neighbors.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BrokenBlock {
    pub cell: (usize, usize),
    pub raw: u8,
    /// Probability weight that an adjacent or overhead block collapses as well.
    pub chance: f32,
    /// Remaining delay seconds before propagation fires.
    pub delay: f32,
}

/// Propagation rule deciding whether a block above collapses when the block
/// beneath it disappears.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CollapseFollows {
    Never,
    ByChance,
    Always,
}

/// Advances all active shaking timers in `shaking` by `dt` seconds, removing
/// expired entries and returning their cells so the caller can spawn falling blocks.
pub fn step_shaking_timers(
    shaking: &mut BTreeMap<(usize, usize), f32>,
    dt: f32,
) -> Vec<(usize, usize)> {
    let mut done = Vec::new();
    shaking.retain(|&cell, left| {
        *left -= dt;
        if *left <= 0.0 {
            done.push(cell);
        }
        *left > 0.0
    });
    done
}

/// Advances every [`BrokenBlock::delay`] in `broken` by `dt` seconds and drains
/// the entries whose delay has elapsed (`<= 0.0`).
pub fn drain_ready_broken(broken: &mut Vec<BrokenBlock>, dt: f32) -> Vec<BrokenBlock> {
    let mut ready = Vec::new();
    let mut i = 0;
    while i < broken.len() {
        broken[i].delay -= dt;
        if broken[i].delay <= 0.0 {
            ready.push(broken.swap_remove(i));
        } else {
            i += 1;
        }
    }
    ready
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shaking_timers_and_broken_queue_drain_on_expiry() {
        let mut shaking = BTreeMap::from([((1, 2), 0.1), ((3, 4), 0.3)]);
        assert_eq!(step_shaking_timers(&mut shaking, 0.15), vec![(1, 2)]);
        assert_eq!(shaking.len(), 1);
        assert_eq!(step_shaking_timers(&mut shaking, 0.2), vec![(3, 4)]);
        assert!(shaking.is_empty());

        let mut broken = vec![
            BrokenBlock {
                cell: (0, 0),
                raw: 1,
                chance: 1.0,
                delay: 0.05,
            },
            BrokenBlock {
                cell: (1, 0),
                raw: 2,
                chance: 0.5,
                delay: 0.2,
            },
        ];
        let ready = drain_ready_broken(&mut broken, 0.1);
        assert_eq!(ready.len(), 1);
        assert_eq!(ready[0].cell, (0, 0));
        assert_eq!(broken.len(), 1);
    }
}
