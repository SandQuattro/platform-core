//! 2D platformer grid A* pathfinding and steering agent (`find_path`, `PathAgent`).
//!
//! Supports walking, jumping up/across gaps, dropping down ledges with configurable
//! maximum drop depth, climbing ladders, wall climbing, and ceiling crawling. Works
//! with any tile grid implementing [`PathGrid`] (including [`crate::tilemap::TileMap`]).

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};

use bevy::prelude::*;

use crate::tilemap::TileMap;

/// Column and row in a tile grid.
pub type Cell = (i32, i32);

/// Grid interface required by [`find_path`] and [`PathAgent`].
pub trait PathGrid {
    fn width(&self) -> usize;
    fn height(&self) -> usize;
    fn tile_size(&self) -> f32;
    fn is_solid(&self, col: i32, row: i32) -> bool;
    fn is_ladder(&self, col: i32, row: i32) -> bool;
    /// World-space center of `(col, row)`.
    fn cell_center(&self, cell: Cell) -> Vec2;
    /// Grid cell containing a unit standing at world-space `feet`.
    fn cell_at_feet(&self, feet: Vec2) -> Cell;
}

impl PathGrid for TileMap {
    fn width(&self) -> usize {
        self.width
    }

    fn height(&self) -> usize {
        self.height
    }

    fn tile_size(&self) -> f32 {
        self.tile_size
    }

    fn is_solid(&self, col: i32, row: i32) -> bool {
        TileMap::is_solid(self, col as isize, row as isize)
    }

    fn is_ladder(&self, col: i32, row: i32) -> bool {
        TileMap::is_ladder(self, col as isize, row as isize)
    }

    fn cell_center(&self, (col, row): Cell) -> Vec2 {
        Vec2::new(
            (col as f32 + 0.5) * self.tile_size,
            (row as f32 + 0.5) * self.tile_size,
        )
    }

    fn cell_at_feet(&self, feet: Vec2) -> Cell {
        let cell = self.world_to_cell(feet + Vec2::new(0.0, 1.0));
        (cell.x, cell.y)
    }
}

/// Movement mode used to enter a path [`Node`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Mode {
    Normal,
    ClimbLeft,
    ClimbRight,
    /// Crawling along the ceiling above the cell.
    Roof,
    Jump,
}

impl Mode {
    /// Returns `true` when clinging to a wall or ceiling.
    fn clings(self) -> bool {
        matches!(self, Self::ClimbLeft | Self::ClimbRight | Self::Roof)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Node {
    pub cell: Cell,
    pub mode: Mode,
}

/// Maximum number of expanded A* nodes per search.
const MAX_STEPS: usize = 2000;

/// Base movement cost for one horizontal floor step (tenths of a cell).
pub const STEP_COST: u32 = 10;

/// Movement capabilities of a pathfinding agent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Skills {
    /// Maximum vertical jump reach in cells (capped at 2 when jumping right beside a wall).
    pub jump_height: i32,
    /// Maximum drop height for non-wall-climbers; `None` enables wall climbing and unlimited drops.
    pub max_drop: Option<i32>,
    /// Ceiling-crawl step cost when ceiling climbing is enabled (`< STEP_COST` prefers ceilings).
    /// Agents with ceiling climbing ignore ladders.
    pub roof_cost: Option<u32>,
}

impl Skills {
    /// Grounded walker/jumper that uses ladders and respects `max_drop`.
    pub const fn walker(jump_height: i32, max_drop: i32) -> Self {
        Self {
            jump_height,
            max_drop: Some(max_drop),
            roof_cost: None,
        }
    }

    /// Agent that climbs walls and ladders and drops from any height.
    pub const fn wall_climber(jump_height: i32) -> Self {
        Self {
            jump_height,
            max_drop: None,
            roof_cost: None,
        }
    }

    /// Wall-and-ceiling crawler (ignores ladders). Pass `roof_cost < STEP_COST`
    /// to prefer ceiling paths over floors.
    pub const fn ceiling_climber(jump_height: i32, roof_cost: u32) -> Self {
        Self {
            jump_height,
            max_drop: None,
            roof_cost: Some(roof_cost),
        }
    }

    pub fn climbs_walls(self) -> bool {
        self.max_drop.is_none()
    }

    pub fn prefers_roofs(self) -> bool {
        self.roof_cost.is_some_and(|cost| cost < STEP_COST)
    }

    fn reach(self) -> f32 {
        if self.roof_cost.is_some() { 5.0 } else { 9.0 }
    }
}

struct Reached {
    node: Node,
    from: Option<usize>,
    cost: u32,
}

/// Searches for a platformer path from `from` to `to` using A*.
/// Falls back to the nearest reachable standing cell when `to` is unreachable.
pub fn find_path<G: PathGrid>(grid: &G, from: Cell, to: Cell, skills: Skills) -> Option<Vec<Node>> {
    let solid = |col, row| is_solid(grid, col, row);
    let gap = |cell: Cell| cell.0.abs_diff(to.0) + cell.1.abs_diff(to.1);
    let climbs = skills.climbs_walls();
    let mode = if solid(from.0, from.1 - 1) {
        Mode::Normal
    } else if skills.roof_cost.is_some() && solid(from.0, from.1 + 1) {
        Mode::Roof
    } else if climbs && solid(from.0 + 1, from.1) {
        Mode::ClimbRight
    } else if climbs && solid(from.0 - 1, from.1) {
        Mode::ClimbLeft
    } else {
        Mode::Jump
    };
    let start = Node { cell: from, mode };
    let mut reached = vec![Reached {
        node: start,
        from: None,
        cost: 0,
    }];
    let mut best = HashMap::from([(start, 0)]);
    let mut done = HashSet::new();
    let mut open = BinaryHeap::from([Reverse((0, 0))]);
    while let Some(Reverse((_, at))) = open.pop() {
        let node = reached[at].node;
        if node.cell == to {
            return Some(way_to(&reached, at));
        }
        if done.len() == MAX_STEPS {
            break;
        }
        if !done.insert(node) {
            continue;
        }
        for (node, cost) in next_steps(grid, &reached, at, skills) {
            let cost = reached[at].cost + cost;
            if done.contains(&node) || best.get(&node).is_some_and(|&known| known <= cost) {
                continue;
            }
            best.insert(node, cost);
            open.push(Reverse((cost + gap(node.cell) * STEP_COST, reached.len())));
            reached.push(Reached {
                node,
                from: Some(at),
                cost,
            });
        }
    }
    let stands = |&at: &usize| {
        let Reached { node, from, .. } = &reached[at];
        let leaps = from.is_none_or(|from| reached[from].node.mode == Mode::Jump);
        node.mode == Mode::Normal
            && node.cell != start.cell
            && !leaps
            && solid(node.cell.0, node.cell.1 - 1)
    };
    let nearest = (0..reached.len())
        .filter(stands)
        .min_by_key(|&at| gap(reached[at].node.cell))?;
    Some(way_to(&reached, nearest))
}

fn is_solid<G: PathGrid>(grid: &G, col: i32, row: i32) -> bool {
    let is_inside =
        (0..grid.width() as i32).contains(&col) && (0..grid.height() as i32).contains(&row);
    !is_inside || grid.is_solid(col, row)
}

fn way_to(reached: &[Reached], last: usize) -> Vec<Node> {
    let back = std::iter::successors(Some(last), |&at| reached[at].from);
    let mut way: Vec<Node> = back.map(|at| reached[at].node).collect();
    way.reverse();
    way
}

fn next_steps<G: PathGrid>(
    grid: &G,
    reached: &[Reached],
    at: usize,
    skills: Skills,
) -> Vec<(Node, u32)> {
    let Node {
        cell: (col, row),
        mode,
    } = reached[at].node;
    let solid = |dx, dy| is_solid(grid, col + dx, row + dy);
    let ladder = |dy| grid.is_ladder(col, row + dy);
    let climbs_ladders = skills.roof_cost.is_none();
    let to_roof = |is_under_roof: bool, cost: u32| {
        if is_under_roof && skills.prefers_roofs() {
            cost * 3 / 10
        } else {
            cost
        }
    };
    let mut steps = Vec::new();
    let mut go = |dx, dy, mode, cost| {
        let cell = (col + dx, row + dy);
        steps.push((Node { cell, mode }, cost));
    };
    let sides = [(1, Mode::ClimbRight), (-1, Mode::ClimbLeft)];
    if solid(0, -1) || ladder(-1) {
        for (side, _) in sides {
            if !solid(side, 0) {
                go(side, 0, Mode::Normal, 10);
            }
        }
        if !ladder(0) {
            for up in (1..skills.jump_height).take_while(|&up| !solid(0, up)) {
                let cost = to_roof(solid(0, up + 1), 20 + 10 * up as u32);
                go(0, up, Mode::Jump, cost);
            }
        }
        for (side, _) in sides {
            let height = skills
                .jump_height
                .min(if solid(side, 0) { 2 } else { i32::MAX });
            let is_free = |&up: &i32| {
                let has_room = skills.prefers_roofs() || !solid(side * up, up + 1);
                has_room && !solid(side * up, up) && !solid(side * (up - 1), up)
            };
            for up in (1..height).take_while(is_free) {
                let cost = to_roof(solid(side * up, up + 1), 15 + 15 * up as u32);
                go(side * up, up, Mode::Jump, cost);
            }
        }
    } else {
        let before = std::iter::successors(Some(at), |&at| reached[at].from).skip(1);
        let flies = before.take(2).any(|at| {
            let Node { cell, mode } = reached[at].node;
            mode == Mode::Jump || is_solid(grid, cell.0, cell.1 - 1)
        });
        if flies || at == 0 || reached[at].from == Some(0) {
            for (side, _) in sides {
                if !solid(side, 0) && !solid(side, -1) {
                    go(side, -1, Mode::Normal, 15);
                }
            }
        }
    }
    let is_inside = col > 0 && col < grid.width() as i32 - 1;
    if ladder(0) {
        if climbs_ladders && !solid(0, 1) {
            go(0, 1, Mode::Normal, 8);
        }
    } else if skills.climbs_walls() && is_inside && (mode != Mode::Normal || !solid(0, -1)) {
        for (side, climb) in sides {
            if !solid(side, 0) {
                continue;
            }
            if !solid(side, 1) {
                go(side, 1, climb, 20);
            } else if !solid(0, 1) && !solid(0, 2) {
                let changes = mode != climb && mode != Mode::Normal && mode != Mode::Jump;
                if !(changes && solid(-side, 1)) {
                    go(0, 1, climb, 20);
                }
            }
            if skills.roof_cost.is_some() && !solid(0, -1) {
                if solid(side, -1) && !solid(0, -2) {
                    go(0, -1, climb, 10);
                } else if !solid(side, -1) && mode == climb {
                    go(0, -1, climb, 20);
                }
            }
        }
    }
    let may_drop = || {
        let depth = (1..row).find(|&down| solid(0, -down)).unwrap_or(row);
        skills.max_drop.is_none_or(|limit| depth < limit)
    };
    if ladder(-1) {
        if climbs_ladders {
            go(0, -1, Mode::Normal, 10);
        }
    } else if !solid(0, -1) && may_drop() {
        go(0, -1, Mode::Normal, 10);
    }
    let Some(roof_cost) = skills.roof_cost else {
        return steps;
    };
    for (side, climb) in sides {
        if solid(0, 1) && !solid(0, -1) && solid(side, 1) && !solid(side, 0) && !solid(side, -1) {
            go(side, 0, Mode::Roof, roof_cost);
        }
        if mode == climb && solid(side, 1) {
            if !solid(0, 1) && solid(0, 2) {
                go(0, 1, Mode::Roof, 12);
            }
            if !solid(side, 0) {
                go(side, 0, Mode::Roof, 12);
            }
        }
        if mode == Mode::Roof {
            if solid(0, 1) && !solid(side, 0) && !solid(side, 1) {
                go(side, 0, Mode::Roof, 12);
            }
            let before = reached[at].from.map(|from| reached[from].node.cell.0);
            let has_come = before.is_some_and(|before| (before - col) * side > 0);
            if has_come && !solid(0, 1) && solid(side, 1) {
                go(0, 1, climb, 12);
            }
        }
    }
    steps
}

const CLIMBS_PAST: f32 = 12.0;
const SLIDES_PAST: f32 = 10.0;

/// Virtual directional/action inputs produced by [`PathAgent::steer`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Keys {
    pub left: bool,
    pub right: bool,
    pub up: bool,
    pub down: bool,
    pub jump: bool,
    /// Hold onto walls and ceilings.
    pub climb: bool,
    /// Fresh jump press edge.
    pub leaps: bool,
    /// Slow down cleanly at the waypoint center.
    pub brakes: bool,
}

impl Keys {
    /// Holds only the horizontal direction matching `side`'s sign.
    pub fn turn(&mut self, side: f32) {
        (self.left, self.right) = (side < 0.0, side > 0.0);
    }

    pub fn side(&self) -> f32 {
        f32::from(self.right) - f32::from(self.left)
    }
}

/// Instantaneous physical pose of an agent passed to [`PathAgent::steer`].
#[derive(Clone, Copy, Debug)]
pub struct Place {
    pub feet: Vec2,
    pub grounded: bool,
    pub airborne: bool,
    pub on_wall: bool,
    pub on_roof: bool,
}

impl Place {
    pub fn cell_on<G: PathGrid>(&self, grid: &G) -> Cell {
        grid.cell_at_feet(self.feet)
    }

    fn hangs(&self) -> bool {
        !self.grounded && !self.airborne
    }
}

/// Stateful waypoint follower converting a [`Vec<Node>`] path into per-frame [`Keys`].
#[derive(Debug)]
pub struct PathAgent {
    skills: Skills,
    way: Vec<Node>,
    at: usize,
    stuck: f32,
    is_ready: bool,
    flies_to: f32,
}

impl PathAgent {
    pub fn new(skills: Skills) -> Self {
        Self {
            skills,
            way: Vec::new(),
            at: 0,
            stuck: 0.0,
            is_ready: false,
            flies_to: 0.0,
        }
    }

    pub fn follow(&mut self, way: Option<Vec<Node>>) {
        *self = Self {
            way: way.unwrap_or_default(),
            ..Self::new(self.skills)
        };
    }

    pub fn has_way(&self) -> bool {
        !self.way.is_empty()
    }

    pub fn climbs(&self) -> bool {
        let node = self.way.get(self.at);
        node.is_some_and(|node| matches!(node.mode, Mode::ClimbLeft | Mode::ClimbRight))
    }

    fn go_on(&mut self) {
        self.at += 1;
        self.stuck = 0.0;
        self.is_ready = false;
    }

    fn has_arrived<G: PathGrid>(&self, grid: &G, place: &Place, at: Vec2) -> bool {
        let Some(node) = self.way.get(self.at) else {
            return false;
        };
        let gap = grid.cell_center(node.cell) - at;
        let reach = self.skills.reach();
        if node.mode != Mode::Roof {
            return gap.length_squared() < reach * reach;
        }
        let before = self.at.checked_sub(1).map(|at| self.way[at]);
        place.cell_on(grid) == node.cell
            && match before {
                Some(before) if before.cell.0 == node.cell.0 => {
                    let climbed = matches!(before.mode, Mode::ClimbLeft | Mode::ClimbRight);
                    climbed && place.on_roof
                }
                _ => gap.x.abs() < reach,
            }
    }

    /// Computes steering [`Keys`] for the current frame.
    pub fn steer<G: PathGrid>(&mut self, grid: &G, place: &Place, dt: f32) -> Keys {
        let mut keys = Keys::default();
        let here = place.cell_on(grid);
        let at = place.feet + Vec2::new(0.0, grid.tile_size() * 0.5);
        if self.has_arrived(grid, place, at) {
            self.go_on();
        }
        if self.at == 0
            && let [first, second, ..] = self.way[..]
            && (first.mode, second.mode) == (Mode::Normal, Mode::Normal)
            && first.cell.1 == second.cell.1
        {
            let [first, second] = [first, second].map(|node| grid.cell_center(node.cell).x - at.x);
            if first * second < 0.0 {
                self.go_on();
            }
        }
        let Some(&node) = self.way.get(self.at) else {
            self.follow(None);
            return keys;
        };
        let goal = grid.cell_center(node.cell);
        let before = self.at.checked_sub(1).map(|at| self.way[at]);
        let from = grid.cell_center(before.map_or(here, |before| before.cell));
        let side = (node.cell.0 - here.0).signum();
        if node.mode == Mode::Jump && !self.is_ready {
            let is_too_far = (at.x - from.x) * side as f32 > 0.0;
            keys.turn(if is_too_far { -side } else { side } as f32);
            let is_in_middle = (at.x - from.x).abs() < 5.0 || side == 0;
            self.is_ready = !is_too_far || is_in_middle && place.grounded;
        } else {
            let gap = goal - at;
            if gap.x.abs() > 0.9 {
                keys.turn(gap.x);
            }
            keys.brakes = side == 0 && gap.x.abs() < 2.0 && place.grounded;
            keys.up = gap.y > 0.0;
            keys.down = gap.y < 0.0;
            if node.mode != Mode::Jump {
                let on_ladder = [here, node.cell]
                    .iter()
                    .any(|&(col, row)| grid.is_ladder(col, row));
                keys.down &= on_ladder || place.on_wall;
            } else if place.airborne {
                keys.jump = gap.y > 0.0;
            } else {
                keys.jump = side == 0
                    || is_solid(grid, here.0 + side, here.1)
                    || (at.x - from.x).abs() > self.skills.reach() * 0.75;
            }
            if node.mode == Mode::Roof {
                let clung = before.filter(|before| before.mode.clings());
                match clung.map(|before| before.cell) {
                    Some((_, row)) if row >= node.cell.1 => {
                        keys.up |= from.x < goal.x;
                        keys.down |= from.x > goal.x;
                    }
                    _ => (keys.up, keys.jump) = (true, true),
                }
                match before.map(|before| before.mode) {
                    Some(Mode::ClimbRight) if !place.hangs() => keys.turn(1.0),
                    Some(Mode::ClimbLeft) if !place.hangs() => keys.turn(-1.0),
                    _ => {}
                }
            }
            if node.mode == Mode::Normal && before.is_some_and(|before| before.mode == Mode::Roof) {
                keys.down = true;
            }
        }
        let is_past = (goal.x - from.x) * (at.x - goal.x) >= 0.0 && goal.x != from.x;
        if place.airborne && at.y >= goal.y && is_past {
            self.go_on();
            let next = self.way.get(self.at);
            let side = next.map_or(0, |next| (next.cell.0 - here.0).signum());
            if side != 0 {
                keys.turn(side as f32);
            }
        }
        if let Mode::ClimbLeft | Mode::ClimbRight = node.mode {
            keys.turn(if node.mode == Mode::ClimbLeft {
                -1.0
            } else {
                1.0
            });
            let rises = from.y < goal.y;
            (keys.up, keys.jump, keys.down) = (rises, rises, !rises);
            if at.y > goal.y + CLIMBS_PAST && rises || at.y < goal.y - SLIDES_PAST && !rises {
                self.go_on();
            }
        }
        let known = self.way.iter().position(|node| node.cell == here);
        if let Some(known) = known.filter(|&known| known > self.at) {
            self.at = known;
            self.stuck = 0.0;
        }
        self.stuck += dt;
        if self.stuck > 1.0 {
            self.follow(None);
        } else if (0.6..0.7).contains(&self.stuck)
            && self
                .way
                .get(self.at)
                .is_some_and(|node| node.mode != Mode::Roof)
        {
            keys = Keys::default();
        }
        let node = self.way.get(self.at);
        keys.climb = node.is_some_and(|node| node.mode.clings());
        if !place.airborne {
            self.flies_to = 0.0;
        } else if keys.side() * self.flies_to < 0.0 {
            keys.turn(0.0);
        } else if keys.side() != 0.0 {
            self.flies_to = keys.side();
        }
        keys
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tilemap::TileKind;

    const VILLAGER: Skills = Skills::wall_climber(3);
    const MOOK: Skills = Skills::walker(3, 4);
    const BOMBER: Skills = Skills::walker(4, 5);
    const SCOUT: Skills = Skills::walker(4, 3);
    const HUGGER: Skills = Skills::ceiling_climber(2, 3);
    const XENOMORPH: Skills = Skills::ceiling_climber(3, STEP_COST);

    fn map(rows: &[&str]) -> TileMap {
        let h = rows.len();
        let w = rows[0].len();
        let mut grid = TileMap::new(w, h, 16.0);
        for (row, line) in rows.iter().rev().enumerate() {
            for (col, ch) in line.chars().enumerate() {
                let kind = match ch {
                    '#' => TileKind::Solid,
                    'o' => TileKind::Ladder,
                    _ => TileKind::Empty,
                };
                grid.set(col, row, kind);
            }
        }
        grid
    }

    fn spot(rows: &[&str], mark: char) -> Cell {
        rows.iter()
            .rev()
            .enumerate()
            .find_map(|(row, line)| {
                let col = line.chars().position(|c| c == mark)?;
                Some((col as i32, row as i32))
            })
            .unwrap()
    }

    fn way(rows: &[&str]) -> Vec<Node> {
        way_of(VILLAGER, rows).unwrap()
    }

    fn way_of(skills: Skills, rows: &[&str]) -> Option<Vec<Node>> {
        find_path(&map(rows), spot(rows, 'a'), spot(rows, 'b'), skills)
    }

    fn arrives(skills: Skills, rows: &[&str]) -> bool {
        let way = way_of(skills, rows).unwrap_or_default();
        way.last().is_some_and(|node| node.cell == spot(rows, 'b'))
    }

    fn leads_to(rows: &[&str], mark: char) -> Vec<Mode> {
        let way = way(rows);
        assert_eq!(way.last().unwrap().cell, spot(rows, mark), "{way:?}");
        way.iter().map(|node| node.mode).collect()
    }

    #[test]
    fn walks_along_floor_ladders_jumps_walls_and_ledges() {
        let floor = way(&["........", ".a...b..", "########"]);
        let cells: Vec<Cell> = floor.iter().map(|node| node.cell).collect();
        assert_eq!(cells, [(1, 1), (2, 1), (3, 1), (4, 1), (5, 1)]);
        assert!(floor.iter().all(|node| node.mode == Mode::Normal));

        let ladder = [
            "..........",
            "..........",
            "......b...",
            "###o######",
            "...o......",
            "...o......",
            ".a.o......",
            "##########",
        ];
        assert!(leads_to(&ladder, 'b').iter().all(|&m| m == Mode::Normal));

        let block = [
            ".........",
            ".........",
            ".........",
            ".....b...",
            ".a...####",
            "#########",
        ];
        assert!(leads_to(&block, 'b').contains(&Mode::Jump));

        let wall = [
            "...........",
            "...........",
            "...........",
            "......b....",
            "....#######",
            "....#######",
            "....#######",
            "....#######",
            ".a..#######",
            "###########",
        ];
        assert!(leads_to(&wall, 'b').contains(&Mode::ClimbRight));

        leads_to(
            &[
                "..........",
                ".a........",
                "####......",
                "####......",
                "####......",
                "####...b..",
                "##########",
            ],
            'b',
        );
    }

    #[test]
    fn falls_back_to_nearest_standing_cell_or_none_when_shut_in() {
        leads_to(
            &[
                "......x...",
                "....#####.",
                "....#.b.#.",
                "....#####.",
                "..........",
                ".a........",
                "##########",
            ],
            'x',
        );
        let grid = map(&["#####", "##a##", "#####", "b...."]);
        assert_eq!(find_path(&grid, (2, 2), (0, 0), VILLAGER), None);
    }

    #[test]
    fn respects_jump_height_and_max_drop_limits() {
        let wall = |height: usize| {
            let mut rows = vec![".........", ".........", ".........", "......b.."];
            rows.extend(vec!["....#####"; height - 1]);
            rows.extend([".a..#####", "#########"]);
            rows
        };
        for (skills, highest) in [(VILLAGER, 9), (MOOK, 2), (BOMBER, 3), (SCOUT, 3)] {
            let climbs = (1..10).take_while(|&height| arrives(skills, &wall(height)));
            assert_eq!(climbs.count(), highest, "{skills:?}");
        }

        let shaft = |height: usize| {
            let mut rows = vec!["..........", ".a........"];
            rows.extend(vec!["####.#####"; height - 1]);
            rows.extend(["####...b..", "##########"]);
            rows
        };
        for (skills, deepest) in [(VILLAGER, 9), (MOOK, 2), (BOMBER, 3), (SCOUT, 1)] {
            let drops = (1..10).take_while(|&height| arrives(skills, &shaft(height)));
            assert_eq!(drops.count(), deepest, "{skills:?}");
        }
    }

    #[test]
    fn ceiling_crawlers_prefer_roofs_climb_around_slabs_and_steer_on_tilemap() {
        let hall = ["##########", "........b.", ".a........", "##########"];
        let hugger_modes: Vec<_> = way_of(HUGGER, &hall)
            .unwrap()
            .into_iter()
            .map(|n| n.mode)
            .collect();
        assert_eq!(hugger_modes[..2], [Mode::Normal, Mode::Jump]);
        assert!(hugger_modes[2..].iter().all(|&m| m == Mode::Roof));
        let xeno_modes: Vec<_> = way_of(XENOMORPH, &hall)
            .unwrap()
            .into_iter()
            .map(|n| n.mode)
            .collect();
        assert!(!xeno_modes.contains(&Mode::Roof));

        let grid = map(&["............"; 8]);
        let mut agent = PathAgent::new(XENOMORPH);
        agent.follow(Some(vec![
            Node {
                cell: (5, 3),
                mode: Mode::ClimbRight,
            },
            Node {
                cell: (5, 4),
                mode: Mode::Roof,
            },
        ]));
        agent.at = 1;
        let place = Place {
            feet: grid.cell_center((5, 3)) + Vec2::new(2.0, -8.0),
            grounded: false,
            airborne: true,
            on_wall: true,
            on_roof: false,
        };
        let keys = agent.steer(&grid, &place, 0.01);
        assert!(keys.right && keys.up && keys.jump && keys.climb);
    }
}
