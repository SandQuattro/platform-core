//! 8-neighbor (`256-mask`) and 4-neighbor autotiling helpers and 3×3 dirty
//! neighborhood iteration for tile grids.

/// Bit 0: North (`(0, +1)`).
pub const BIT_N: u8 = 1 << 0;
/// Bit 1: South (`(0, -1)`).
pub const BIT_S: u8 = 1 << 1;
/// Bit 2: West (`(-1, 0)`).
pub const BIT_W: u8 = 1 << 2;
/// Bit 3: East (`(+1, 0)`).
pub const BIT_E: u8 = 1 << 3;
/// Bit 4: North-West (`(-1, +1)`).
pub const BIT_NW: u8 = 1 << 4;
/// Bit 5: South-West (`(-1, -1)`).
pub const BIT_SW: u8 = 1 << 5;
/// Bit 6: North-East (`(+1, +1)`).
pub const BIT_NE: u8 = 1 << 6;
/// Bit 7: South-East (`(+1, -1)`).
pub const BIT_SE: u8 = 1 << 7;

/// Low 4 bits representing cardinal neighbors (`N | S | W | E`).
pub const CARDINAL_MASK: u8 = 0x0f;
/// High 4 bits representing diagonal corners (`NW | SW | NE | SE`).
pub const CORNER_MASK: u8 = 0xf0;
/// All 8 neighbors present (`0xff`).
pub const FULL_MASK: u8 = 0xff;

/// Neighbor offsets in canonical bit order `[N, S, W, E, NW, SW, NE, SE]`.
pub const NEIGHBORS_8: [(i32, i32); 8] = [
    (0, 1),
    (0, -1),
    (-1, 0),
    (1, 0),
    (-1, 1),
    (-1, -1),
    (1, 1),
    (1, -1),
];

/// Computes the 8-bit neighbor mask around `(x, y)` using `matches(nx, ny)`.
pub fn surrounds_mask(x: usize, y: usize, matches: impl Fn(i32, i32) -> bool) -> u8 {
    NEIGHBORS_8
        .iter()
        .enumerate()
        .filter(|(_, (dx, dy))| matches(x as i32 + dx, y as i32 + dy))
        .fold(0, |mask, (bit, _)| mask | (1 << bit))
}

/// Collapses diagonal bits to present (`mask | 0xf0`) when falling back from a
/// full 256-mask tileset to a 16-tile cardinal lookup.
#[inline]
pub const fn cardinal_fallback(mask: u8) -> u8 {
    mask | CORNER_MASK
}

/// Returns `[top_open, bottom_open, left_open, right_open]` for the cardinal
/// sides absent from `mask`.
#[inline]
pub const fn open_sides(mask: u8) -> [bool; 4] {
    [
        mask & BIT_N == 0,
        mask & BIT_S == 0,
        mask & BIT_W == 0,
        mask & BIT_E == 0,
    ]
}

/// Iterates over every in-bounds cell in the 3×3 neighborhood centered on `(x, y)`.
pub fn neighborhood_3x3(
    x: usize,
    y: usize,
    width: usize,
    height: usize,
) -> impl Iterator<Item = (usize, usize)> {
    let x0 = x.saturating_sub(1);
    let x1 = (x + 1).min(width.saturating_sub(1));
    let y0 = y.saturating_sub(1);
    let y1 = (y + 1).min(height.saturating_sub(1));
    (y0..=y1).flat_map(move |ny| (x0..=x1).map(move |nx| (nx, ny)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn surrounds_mask_sets_exact_cardinal_and_diagonal_bits() {
        let mask = surrounds_mask(5, 5, |nx, ny| matches!((nx, ny), (5, 6) | (4, 5) | (6, 4)));
        assert_eq!(mask, BIT_N | BIT_W | BIT_SE);
        assert_eq!(open_sides(mask), [false, true, false, true]);
        assert_eq!(cardinal_fallback(mask), BIT_N | BIT_W | CORNER_MASK);
    }

    #[test]
    fn neighborhood_3x3_clamps_to_grid_edges() {
        let corner: Vec<_> = neighborhood_3x3(0, 0, 10, 10).collect();
        assert_eq!(corner, vec![(0, 0), (1, 0), (0, 1), (1, 1)]);
        let center: Vec<_> = neighborhood_3x3(5, 5, 10, 10).collect();
        assert_eq!(center.len(), 9);
    }
}
