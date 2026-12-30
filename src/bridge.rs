//! Bridges and platforms supported by ropes and posts.
//!
//! A [`Bridge`] sits on the entity of a [`Rope`] whose points are initially pinned,
//! with a solid floor stamped onto the [`TileMap`] along each [`Deck`]. When ropes
//! or posts are cut or unpinned, unsupported spans break, lose their pins and floor
//! cells, and swing or fall under the rope physics.

use std::ops::Range;

use bevy::prelude::*;

use crate::rope::{Link, Rope};
use crate::tilemap::{TileKind, TileMap};

/// Default maximum distance between two supports before a deck breaks in between.
pub const DEFAULT_SPAN: f32 = 56.0;
/// Default distance a deck can cantilever past its outermost support.
pub const DEFAULT_OVERHANG: f32 = 24.0;

/// One horizontal deck of a [`Bridge`] backed by a row of points in a [`Rope`].
#[derive(Debug, Clone, PartialEq)]
pub struct Deck {
    /// Indices of its points and links in the owning [`Rope`], from left to right.
    pub points: Vec<usize>,
    pub links: Vec<usize>,
    /// Rest positions of the points while the deck is held.
    pub rest: Vec<Vec2>,
    /// World Y of the solid floor along this deck.
    pub floor: f32,
}

impl Deck {
    /// World rectangle of the thin floor slab along this deck.
    pub fn area(&self) -> Rect {
        let [left, right] = [0, self.rest.len() - 1].map(|index| self.rest[index].x);
        Rect::new(left, self.floor - 2.0, right, self.floor)
    }

    /// Clears floor cells where either endpoint of a deck link is no longer pinned,
    /// skipping cells protected by `keep`.
    fn open_floor(&self, rope: &Rope, map: &mut TileMap, keep: &impl Fn(Vec2) -> bool) {
        let is_held = |index: usize| rope.points()[self.points[index]].is_pinned();
        for index in 1..self.points.len() {
            if is_held(index - 1) && is_held(index) {
                continue;
            }
            let row = map.world_to_cell(Vec2::Y * (self.floor - 1.0)).y as usize;
            let [from, to] = [index - 1, index].map(|index| self.rest[index].x / map.tile_size);
            for col in from as usize..to.ceil() as usize {
                if !keep(map.cell_bounds(col, row).center()) {
                    map.set(col, row, TileKind::Empty);
                }
            }
        }
    }
}

/// Decks hanging on ropes or standing on posts, attached to the entity of their [`Rope`].
#[derive(Component, Debug, Clone, PartialEq)]
pub struct Bridge {
    pub decks: Vec<Deck>,
    /// Indices of rope and post links that hold the decks.
    pub hangers: Vec<usize>,
    /// Indices of post links standing on something below.
    pub posts: Vec<usize>,
    /// Points fixed to external anchors (far ends of ropes/posts, or deck points
    /// embedded in solid supports).
    pub pins: Vec<usize>,
    /// Deck points anchored on indestructible supports.
    pub on_steel: Vec<Vec2>,
    /// Last observed `[whole_links, pinned_points]` counts of the [`Rope`].
    pub seen: Option<[usize; 2]>,
    /// Maximum unsupported distance between two supports before a deck breaks.
    pub span: f32,
    /// Maximum cantilever distance beyond a deck's outermost support.
    pub overhang: f32,
}

impl Default for Bridge {
    fn default() -> Self {
        Self {
            decks: Vec::new(),
            hangers: Vec::new(),
            posts: Vec::new(),
            pins: Vec::new(),
            on_steel: Vec::new(),
            seen: None,
            span: DEFAULT_SPAN,
            overhang: DEFAULT_OVERHANG,
        }
    }
}

/// A contiguous segment of a deck between two cuts.
struct Part {
    deck: usize,
    points: Range<usize>,
    fixed: Vec<usize>,
    tied: Vec<usize>,
}

impl Part {
    fn supports(&self) -> Vec<usize> {
        let mut supports = [self.fixed.as_slice(), &self.tied].concat();
        supports.sort_unstable();
        supports.dedup();
        supports
    }
}

impl Bridge {
    /// Pins deck points whose floor cells touch a protected support (`keep`).
    pub fn lay_on(&mut self, keep: impl Fn(Vec2) -> bool) {
        for deck in &self.decks {
            for (&number, &place) in deck.points.iter().zip(&deck.rest) {
                let beside = [-1.0, 1.0].map(|x| Vec2::new(place.x + x, deck.floor - 1.0));
                if beside.iter().any(|&point| keep(point)) {
                    self.pins.push(number);
                    self.on_steel.push(place);
                }
            }
        }
    }

    /// Indices of all deck points.
    pub fn boards(&self) -> impl Iterator<Item = usize> + '_ {
        self.decks.iter().flat_map(|deck| &deck.points).copied()
    }

    fn deck_of(&self, point: usize) -> Option<usize> {
        let mut decks = self.decks.iter();
        decks.position(|deck| deck.points.contains(&point))
    }

    /// Returns `true` when `point` is pinned solely by the bridge itself rather than
    /// an external anchor.
    pub fn keeps(&self, rope: &Rope, point: usize) -> bool {
        let mut hangers = self.hangers.iter().map(|&link| rope.links()[link].ends());
        rope.points()[point].is_pinned()
            && !self.pins.contains(&point)
            && (self.deck_of(point).is_some() || hangers.any(|ends| ends.contains(&point)))
    }

    fn is_anchor(&self, rope: &Rope, point: usize) -> bool {
        rope.points()[point].is_pinned()
            && self.pins.contains(&point)
            && self.deck_of(point).is_none()
    }

    fn whole(&self, rope: &Rope, links: &[usize]) -> Vec<[usize; 2]> {
        let links = links.iter().map(|&link| &rope.links()[link]);
        links
            .filter(|link| !link.is_cut())
            .map(Link::ends)
            .collect()
    }

    fn chains(&self, links: &[[usize; 2]]) -> Vec<Vec<usize>> {
        let mut chains: Vec<Vec<usize>> = Vec::new();
        for ends in links {
            let mut joints = ends.to_vec();
            joints.retain(|&end| self.deck_of(end).is_none());
            let goes_on = |chain: &Vec<usize>| joints.iter().any(|joint| chain.contains(joint));
            let (tied, others): (Vec<_>, Vec<_>) = chains.into_iter().partition(goes_on);
            chains = others;
            chains.push([tied.concat(), ends.to_vec()].concat());
        }
        chains
    }

    fn decks_at<'a>(&'a self, rope: &Rope, chain: &'a [usize]) -> Vec<usize> {
        let standing = chain
            .iter()
            .filter(|&&point| rope.points()[point].is_pinned());
        standing.filter_map(|&point| self.deck_of(point)).collect()
    }

    fn parts(&self, rope: &Rope, chains: &[Vec<usize>]) -> Vec<Part> {
        let is_fixed = |point: usize| {
            let mut tied = chains.iter().filter(|chain| chain.contains(&point));
            self.pins.contains(&point) && rope.points()[point].is_pinned()
                || tied.any(|chain| chain.iter().any(|&end| self.is_anchor(rope, end)))
        };
        let mut parts = Vec::new();
        for (number, deck) in self.decks.iter().enumerate() {
            let is_tied = |point: usize| {
                let mut tied = chains.iter().filter(|chain| chain.contains(&point));
                tied.any(|chain| self.decks_at(rope, chain).iter().any(|&at| at != number))
            };
            let links = deck.links.iter().enumerate();
            let cuts = links.filter(|&(_, &link)| rope.links()[link].is_cut());
            let mut ends = vec![0];
            ends.extend(cuts.map(|(index, _)| index + 1));
            ends.push(deck.points.len());
            for ends in ends.windows(2) {
                let points = ends[0]..ends[1];
                let of = |holds: &dyn Fn(usize) -> bool| {
                    let points = points.clone();
                    points.filter(|&index| holds(deck.points[index])).collect()
                };
                parts.push(Part {
                    deck: number,
                    fixed: of(&is_fixed),
                    tied: of(&is_tied),
                    points,
                });
            }
        }
        parts
    }

    fn weak_links(&self, rope: &Rope, parts: &[Part]) -> Vec<[Vec2; 2]> {
        let mut weak = Vec::new();
        for part in parts {
            let deck = &self.decks[part.deck];
            let is_joint = |&index: &usize| {
                let mut hangers = self.hangers.iter().map(|&link| rope.links()[link].ends());
                hangers.any(|ends| ends.contains(&deck.points[index]))
            };
            let x = |index: usize| deck.rest[index].x;
            for span in part.supports().windows(2) {
                if x(span[1]) - x(span[0]) <= self.span {
                    continue;
                }
                let middle = (x(span[0]) + x(span[1])) * 0.5;
                let away = |index: &usize| (x(*index) - middle).abs();
                let lost = (span[0] + 1..span[1]).filter(is_joint);
                let nearest = lost.min_by(|a, b| away(a).total_cmp(&away(b)));
                weak.extend(nearest.map(|index| [deck.rest[index - 1], deck.rest[index]]));
            }
        }
        weak
    }

    fn contacts(&self, rope: &Rope, parts: &[Part], chains: &[Vec<usize>]) -> Vec<usize> {
        let mut groups: Vec<usize> = (0..parts.len()).collect();
        for chain in chains {
            let holds = |part: &Part| {
                let points = &self.decks[part.deck].points[part.points.clone()];
                let mut held = points.iter().filter(|point| chain.contains(point));
                held.any(|&point| rope.points()[point].is_pinned())
            };
            let tied: Vec<_> = (0..parts.len()).filter(|&at| holds(&parts[at])).collect();
            for pair in tied.windows(2) {
                let [to, from] = [groups[pair[0]], groups[pair[1]]];
                let same = groups.iter_mut().filter(|group| **group == from);
                same.for_each(|group| *group = to);
            }
        }
        let contacts = |group: &usize| {
            let parts = parts.iter().zip(&groups).filter(|(_, of)| *of == group);
            parts.map(|(part, _)| part.fixed.len()).sum()
        };
        groups.iter().map(contacts).collect()
    }

    /// Clears floor tiles for any deck links that have lost pins and snapshots the
    /// current rope topology into [`Self::seen`].
    pub fn open_floors(&mut self, rope: &Rope, map: &mut TileMap, keep: impl Fn(Vec2) -> bool) {
        for deck in &self.decks {
            deck.open_floor(rope, map, &keep);
        }
        self.seen = Self::look(rope);
    }

    /// Updates this bridge whenever its [`Rope`] has been cut or unpinned since the
    /// last check: breaks over-spanned decks, unpins unsupported segments and clears
    /// their floor cells from `map` (except where `keep` returns `true`).
    pub fn update(&mut self, rope: &mut Rope, map: &mut TileMap, keep: impl Fn(Vec2) -> bool) {
        if self.seen != Self::look(rope) {
            self.sink(rope);
            self.open_floors(rope, map, keep);
        }
    }

    fn look(rope: &Rope) -> Option<[usize; 2]> {
        let whole = rope.links().iter().filter(|link| !link.is_cut());
        let pinned = rope.points().iter().filter(|point| point.is_pinned());
        Some([whole.count(), pinned.count()])
    }

    fn sink(&self, rope: &mut Rope) {
        let chains = self.chains(&self.whole(rope, &self.hangers));
        loop {
            let weak = self.weak_links(rope, &self.parts(rope, &chains));
            if !weak.is_empty() {
                rope.cut(|a, b| weak.contains(&[a, b]));
            }
            let parts = self.parts(rope, &chains);
            let contacts = self.contacts(rope, &parts, &chains);
            let mut lost = Vec::new();
            for (part, contacts) in parts.into_iter().zip(contacts) {
                let deck = &self.decks[part.deck];
                let level = match part.supports().as_slice() {
                    [first, .., last] if contacts > 1 => {
                        deck.rest[*first].x - self.overhang..=deck.rest[*last].x + self.overhang
                    }
                    _ => f32::INFINITY..=f32::NEG_INFINITY,
                };
                let points = part.points;
                let points = points.filter(|&index| !level.contains(&deck.rest[index].x));
                lost.extend(points.map(|index| deck.points[index]));
            }
            if !self.unpin(rope, &lost) {
                break;
            }
        }
        let still = self.still(rope);
        let slack: Vec<_> = (0..still.len()).filter(|&point| !still[point]).collect();
        self.unpin(rope, &slack);
    }

    fn still(&self, rope: &Rope) -> Vec<bool> {
        let points = rope.points();
        let is_deck = |point: usize| self.deck_of(point).is_some();
        let mut still: Vec<bool> = (0..points.len())
            .map(|point| is_deck(point) || self.is_anchor(rope, point))
            .collect();
        let ends = still.clone();
        let is_end = |point: usize| ends[point] && points[point].is_pinned();

        let mut links = self.whole(rope, &self.hangers);
        loop {
            let ties = |point: usize| links.iter().filter(|ends| ends.contains(&point)).count();
            let leads_on = |&point: &usize| is_end(point) || ties(point) > 1;
            let tight = links.iter().filter(|ends| ends.iter().all(leads_on));
            let tight: Vec<_> = tight.copied().collect();
            if tight.len() == links.len() {
                break;
            }
            links = tight;
        }
        for chain in self.chains(&links) {
            let decks = self.decks_at(rope, &chain);
            let is_between = decks.iter().any(|&deck| deck != decks[0]);
            if is_between || chain.iter().any(|&point| self.is_anchor(rope, point)) {
                chain.iter().for_each(|&point| still[point] = true);
            }
        }

        let posts = self.whole(rope, &self.posts);
        let mut stands: Vec<bool> = (0..points.len()).map(is_end).collect();
        let mut grows = true;
        while grows {
            grows = false;
            for &[a, b] in &posts {
                for (foot, top) in [(a, b), (b, a)] {
                    let is_up =
                        points[top].is_pinned() && points[top].pos().y > points[foot].pos().y;
                    if stands[foot] && !stands[top] && is_up {
                        (stands[top], still[top], grows) = (true, true, true);
                    }
                }
            }
        }
        still
    }

    fn unpin(&self, rope: &mut Rope, points: &[usize]) -> bool {
        let lost = points.iter().filter(|&&point| self.keeps(rope, point));
        let lost: Vec<_> = lost.map(|&point| rope.points()[point].pos()).collect();
        if !lost.is_empty() {
            rope.unpin(|pin| lost.contains(&pin));
        }
        !lost.is_empty()
    }
}
