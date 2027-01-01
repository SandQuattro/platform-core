//! Reusable 2D platformer trap & hazard state helpers: proximity land-mine
//! fuses and placement, distance-driven rolling boulder frames, and bounce math.

use bevy::prelude::*;

/// Result of advancing a proximity land mine for one tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MineOutcome {
    /// Quiet and buried; no trigger yet.
    Idle,
    /// Just triggered this frame (start beeping / swap sprite).
    Armed,
    /// Armed and counting down its fuse.
    Ticking,
    /// Detonate now (`was_buried == false` when the supporting block broke underneath).
    Detonate { was_buried: bool },
}

/// Checks whether a unit's `feet` are stepping over the top surface `top_y` of
/// a mine in column `mine_col` across horizontal probe offsets `rays`.
pub fn is_feet_over_mine(
    feet: Vec2,
    top_y: f32,
    mine_col: i32,
    step_height: f32,
    rays: &[f32],
    cell_of_x: impl Fn(f32) -> i32,
) -> bool {
    (-1.0..step_height).contains(&(feet.y - top_y))
        && rays.iter().any(|&ray| cell_of_x(feet.x + ray) == mine_col)
}

/// Collects valid mine placement cells in `(col - span ..= col + span, row - 1)`
/// expanding outward from `col` while adjacent surface tiles remain open.
pub fn find_mine_candidates(
    col: i32,
    row: i32,
    span: i32,
    is_open_surface: impl Fn(i32) -> bool,
    can_hold_mine: impl Fn((i32, i32)) -> bool,
) -> Vec<(i32, i32)> {
    let aside = |side: i32| {
        (1..=span)
            .map(move |far| col + side * far)
            .take_while(|&x| is_open_surface(x))
    };
    std::iter::once(col)
        .chain(aside(-1))
        .chain(aside(1))
        .map(|x| (x, row - 1))
        .filter(|&cell| can_hold_mine(cell))
        .collect()
}

/// Advances a land mine's optional `fuse` timer given whether its supporting tile
/// is still intact (`is_buried`) and whether anything triggered it (`is_touched`).
pub fn step_mine_fuse(
    fuse: &mut Option<f32>,
    is_buried: bool,
    is_touched: bool,
    dt: f32,
    beep_time: f32,
) -> MineOutcome {
    let mut just_armed = false;
    if fuse.is_none() && (!is_buried || is_touched) {
        *fuse = Some(beep_time);
        just_armed = true;
    }
    let Some(left) = fuse.as_mut() else {
        return MineOutcome::Idle;
    };
    *left -= dt;
    if *left > 0.0 && is_buried {
        return if just_armed {
            MineOutcome::Armed
        } else {
            MineOutcome::Ticking
        };
    }
    MineOutcome::Detonate {
        was_buried: is_buried,
    }
}

/// Advances a distance-driven rolling animation frame index (wrapping cleanly in
/// `0..frames`) whenever `|pos_x - *last_x| >= distance_per_frame`.
pub fn advance_roll_frame(
    pos_x: f32,
    last_x: &mut f32,
    frame: &mut i32,
    frames: i32,
    distance_per_frame: f32,
) -> bool {
    let dx = pos_x - *last_x;
    if dx.abs() < distance_per_frame || frames <= 0 {
        return false;
    }
    let step = if dx > 0.0 { 1 } else { -1 };
    *frame = (*frame + step).rem_euclid(frames);
    *last_x = pos_x;
    true
}

/// Applies vertical bounce when a falling hazard strikes ground with downward
/// velocity below `bounce_threshold` (negative). Returns `true` if it bounced.
pub fn apply_vertical_bounce(vel_y: &mut f32, bounce_threshold: f32, bounciness: f32) -> bool {
    if *vel_y < bounce_threshold {
        *vel_y = -*vel_y * bounciness;
        true
    } else {
        *vel_y = 0.0;
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mine_fuse_arms_ticks_and_detonates_immediately_when_unburied() {
        let mut fuse = None;
        assert_eq!(
            step_mine_fuse(&mut fuse, true, false, 0.016, 0.3),
            MineOutcome::Idle
        );
        assert_eq!(
            step_mine_fuse(&mut fuse, true, true, 0.016, 0.3),
            MineOutcome::Armed
        );
        assert_eq!(
            step_mine_fuse(&mut fuse, true, false, 0.1, 0.3),
            MineOutcome::Ticking
        );
        assert_eq!(
            step_mine_fuse(&mut fuse, true, false, 0.25, 0.3),
            MineOutcome::Detonate { was_buried: true }
        );

        let mut broken = None;
        assert_eq!(
            step_mine_fuse(&mut broken, false, false, 0.016, 0.3),
            MineOutcome::Detonate { was_buried: false }
        );
    }

    #[test]
    fn roll_frame_and_vertical_bounce_wrap_and_damp() {
        let mut last_x = 0.0;
        let mut frame = 0;
        assert!(!advance_roll_frame(4.0, &mut last_x, &mut frame, 24, 8.0));
        assert!(advance_roll_frame(9.0, &mut last_x, &mut frame, 24, 8.0));
        assert_eq!(frame, 1);
        assert!(advance_roll_frame(0.0, &mut last_x, &mut frame, 24, 8.0));
        assert_eq!(frame, 0);
        assert!(advance_roll_frame(-9.0, &mut last_x, &mut frame, 24, 8.0));
        assert_eq!(frame, 23);

        let mut vy = -120.0;
        assert!(apply_vertical_bounce(&mut vy, -90.0, 0.3));
        assert!((vy - 36.0).abs() < 1e-4);
        vy = -40.0;
        assert!(!apply_vertical_bounce(&mut vy, -90.0, 0.3));
        assert_eq!(vy, 0.0);
    }
}
