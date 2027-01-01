//! Reusable 2D tile-editor primitives, Undo/Redo history stack, grid brush
//! helpers (`paint_rect_u8`, `flood_fill_u8`), and deterministic procedural
//! level-generation RNG (`ProcgenRng`).

use std::collections::VecDeque;

use bevy::prelude::*;

/// Active brush category in a 2D tile & entity level editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EditorTool {
    #[default]
    Terrain,
    Backwall,
    Doodad,
    Spawn,
}

impl EditorTool {
    /// Human-readable HUD label for the active editor layer.
    pub fn label(self) -> &'static str {
        match self {
            Self::Terrain => "TERRAIN (FG)",
            Self::Backwall => "BACKWALL (BG)",
            Self::Doodad => "DOODAD / UNIT",
            Self::Spawn => "HERO SPAWN",
        }
    }

    /// Advances to the next editor tool in cyclic order.
    pub fn next(self) -> Self {
        match self {
            Self::Terrain => Self::Backwall,
            Self::Backwall => Self::Doodad,
            Self::Doodad => Self::Spawn,
            Self::Spawn => Self::Terrain,
        }
    }
}

/// Foreground or background tile palette entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TileBrush {
    pub raw: u8,
    pub label: &'static str,
}

/// Entity / doodad palette entry keyed by type ID and variation index.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DoodadBrush {
    pub dtype: u16,
    pub variation: i32,
    pub label: &'static str,
}

/// Wraps an index `current` by signed `delta` across `0..len`.
#[inline]
pub fn cycle_index(current: usize, len: usize, delta: isize) -> usize {
    if len == 0 {
        return 0;
    }
    (current as isize + delta).rem_euclid(len as isize) as usize
}

/// Converts a world position to an in-bounds editor grid cell `(col, row)`
/// where cell `(col, row)` is centered at `(col * tile_size, row * tile_size)`.
#[inline]
pub fn world_to_editor_cell(
    world: Vec2,
    tile_size: f32,
    width: usize,
    height: usize,
) -> Option<(i32, i32)> {
    let col = (world.x / tile_size).round() as i32;
    let row = (world.y / tile_size).round() as i32;
    if col >= 0 && row >= 0 && (col as usize) < width && (row as usize) < height {
        Some((col, row))
    } else {
        None
    }
}

/// Bounded snapshot-based Undo / Redo stack for level editor drafts.
#[derive(Debug, Clone)]
pub struct GridHistory<T> {
    undo_stack: VecDeque<T>,
    redo_stack: Vec<T>,
    max_entries: usize,
}

impl<T> Default for GridHistory<T> {
    fn default() -> Self {
        Self::new(64)
    }
}

impl<T> GridHistory<T> {
    /// Creates a history stack keeping at most `max_entries` undo snapshots.
    pub fn new(max_entries: usize) -> Self {
        Self {
            undo_stack: VecDeque::new(),
            redo_stack: Vec::new(),
            max_entries: max_entries.max(1),
        }
    }

    /// Records a snapshot before applying an edit, clearing any redo history.
    pub fn push(&mut self, snapshot: T) {
        if self.undo_stack.len() >= self.max_entries {
            self.undo_stack.pop_front();
        }
        self.undo_stack.push_back(snapshot);
        self.redo_stack.clear();
    }

    /// Restores the previous snapshot, pushing `current` onto the redo stack.
    pub fn undo(&mut self, current: T) -> Option<T> {
        let prev = self.undo_stack.pop_back()?;
        self.redo_stack.push(current);
        Some(prev)
    }

    /// Re-applies the most recently undone snapshot, pushing `current` back onto undo.
    pub fn redo(&mut self, current: T) -> Option<T> {
        let next = self.redo_stack.pop()?;
        if self.undo_stack.len() >= self.max_entries {
            self.undo_stack.pop_front();
        }
        self.undo_stack.push_back(current);
        Some(next)
    }

    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    pub fn clear(&mut self) {
        self.undo_stack.clear();
        self.redo_stack.clear();
    }
}

/// Fills the inclusive rectangle between cells `a` and `b` in a row-major
/// `grid[row][col]` with `val`. Returns the number of modified cells.
pub fn paint_rect_u8(grid: &mut [Vec<u8>], a: (usize, usize), b: (usize, usize), val: u8) -> usize {
    let h = grid.len();
    if h == 0 {
        return 0;
    }
    let w = grid[0].len();
    let x0 = a.0.min(b.0).min(w.saturating_sub(1));
    let x1 = a.0.max(b.0).min(w.saturating_sub(1));
    let y0 = a.1.min(b.1).min(h.saturating_sub(1));
    let y1 = a.1.max(b.1).min(h.saturating_sub(1));
    let mut changed = 0;
    for row in &mut grid[y0..=y1] {
        for cell in &mut row[x0..=x1] {
            if *cell != val {
                *cell = val;
                changed += 1;
            }
        }
    }
    changed
}

/// 4-connected flood fill starting at `(col, row)` in a row-major `grid[row][col]`.
/// Returns the number of modified cells.
pub fn flood_fill_u8(grid: &mut [Vec<u8>], start: (usize, usize), fill_val: u8) -> usize {
    let h = grid.len();
    if h == 0 || start.1 >= h || start.0 >= grid[start.1].len() {
        return 0;
    }
    let target = grid[start.1][start.0];
    if target == fill_val {
        return 0;
    }
    let mut queue = VecDeque::from([start]);
    let mut changed = 0;
    grid[start.1][start.0] = fill_val;
    while let Some((x, y)) = queue.pop_front() {
        changed += 1;
        let w = grid[y].len();
        let neighbors = [
            (x > 0).then(|| (x - 1, y)),
            (x + 1 < w).then_some((x + 1, y)),
            (y > 0).then(|| (x, y - 1)),
            (y + 1 < h).then_some((x, y + 1)),
        ];
        for (nx, ny) in neighbors.into_iter().flatten() {
            if nx < grid[ny].len() && grid[ny][nx] == target {
                grid[ny][nx] = fill_val;
                queue.push_back((nx, ny));
            }
        }
    }
    changed
}

/// Deterministic 64-bit LCG tailored for procedural 2D level generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcgenRng(u64);

impl ProcgenRng {
    /// Creates a new deterministic generator from `seed`.
    pub const fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0xB40F_04CE_CAFE_BABE)
    }

    /// Advances the generator and returns the next 64-bit state value.
    pub fn next_u64(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0
    }

    /// Returns a uniform integer in `lo..hi_excl` (or `lo` when `hi_excl <= lo`).
    pub fn range(&mut self, lo: usize, hi_excl: usize) -> usize {
        if hi_excl <= lo {
            return lo;
        }
        lo + ((self.next_u64() >> 16) as usize % (hi_excl - lo))
    }

    /// Returns `true` with probability `num / den`.
    pub fn chance(&mut self, num: u64, den: u64) -> bool {
        (self.next_u64() >> 20) % den < num
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grid_history_supports_bounded_undo_and_redo() {
        let mut hist = GridHistory::new(2);
        hist.push(1);
        hist.push(2);
        hist.push(3); // evicts 1
        assert!(hist.can_undo());
        assert_eq!(hist.undo(4), Some(3));
        assert_eq!(hist.undo(3), Some(2));
        assert_eq!(hist.undo(2), None);
        assert!(hist.can_redo());
        assert_eq!(hist.redo(2), Some(3));
        assert_eq!(hist.redo(3), Some(4));
        assert_eq!(hist.redo(4), None);
    }

    #[test]
    fn paint_rect_and_flood_fill_modify_exact_regions() {
        let mut grid = vec![vec![0u8; 6]; 5];
        assert_eq!(paint_rect_u8(&mut grid, (1, 1), (3, 2), 9), 6);
        assert_eq!(grid[1][1], 9);
        assert_eq!(grid[0][0], 0);
        // Flood-filling the outside border fills all remaining 24 empty cells.
        assert_eq!(flood_fill_u8(&mut grid, (0, 0), 2), 24);
        assert_eq!(grid[1][1], 9);
    }

    #[test]
    fn procgen_rng_is_deterministic() {
        let mut a = ProcgenRng::new(1984);
        let mut b = ProcgenRng::new(1984);
        for _ in 0..32 {
            assert_eq!(a.range(0, 100), b.range(0, 100));
            assert_eq!(a.chance(1, 3), b.chance(1, 3));
        }
    }
}
