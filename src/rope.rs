//! Ropes that hang from their pins, swing, carry a body and can be cut.
//!
//! A rope is a net of points tied by links that keep their length. The game gives
//! its shape, cuts it and draws it. The library moves it in the steps of the
//! physics, so that a body on a rope and the rope itself never come apart.

use bevy::prelude::*;

use crate::physics::{
    LedgeState, MoveInput, MoveResult, PhysicsClock, PhysicsConfig, PhysicsConfigOverride,
    PlatformerBody, move_against_tiles,
};
use crate::sway::{Fronts, Shock, Wind};
use crate::tilemap::{TileMap, WorldMap};

/// Parts of a physics step. Many short parts keep a loaded rope from stretching.
const PARTS: u32 = 8;
/// How often every link is set to its length in such a part.
const PASSES: u32 = 2;
/// Share of its speed that a point loses in a second.
const DRAG: f32 = 0.5;
/// Sideways pull of a wind of strength `1.0`, in parts of the gravity.
const WIND_PULL: f32 = 0.5;
/// Speed that a shock of strength `1.0` gives to a point at its middle.
const SHOCK_KICK: f32 = 260.0;
/// A body as fast as this takes a rope along.
const FULL_SPEED: f32 = 100.0;
/// Share of the speed of such a body that a point takes over in one step.
const BRUSH: f32 = 0.2;

/// A loose part of a rope vanishes after so many seconds, one point after another.
const LOOSE_TIME: f32 = 6.0;
const LOOSE_SPREAD: f32 = 1.5;
/// Its points start with up to this speed to either side. Without it a rope that
/// falls straight down would stand on the floor.
const LOOSE_KICK: f32 = 24.0;
/// Size of a point of a loose part, which falls on floors.
const POINT_HALF: Vec2 = Vec2::splat(0.5);
/// Share of its speed that a point keeps in a step on a floor.
const SLIDE: f32 = 0.7;

/// A body climbs along a link that leads its way at least so much. It swings on
/// steeper links and lets go of flatter ones.
const LEADS: f32 = 0.5;
/// A body rising faster than this passes a rope without taking it.
const MAX_RISE_SPEED: f32 = 120.0;
/// Time after letting go of a rope during which none is taken.
const RELEASE_COOLDOWN: f32 = 0.3;
/// Share of the way to the rope that is left after each step.
const PULL_IN: f32 = 0.75;
/// Friction of the hands that slide, in parts of the weight.
const FRICTION: f32 = 0.2;
/// How fast the hands stop a slide, in pixels a second each second.
const BRAKE: f32 = 900.0;
/// So far to either side the rope shows where a slide leads.
const BESIDE: f32 = 12.0;
/// A body that a wall holds back so far from its rope lets go.
const FARTHEST_HANDS: f32 = 10.0;

/// A point of a rope.
#[derive(Debug, Clone, PartialEq)]
pub struct Point {
    pos: Vec2,
    /// Where it was before the last step.
    before: Vec2,
    vel: Vec2,
    pinned: bool,
    /// Lands on floors, also while it hangs.
    lands: bool,
    /// How much heavier a body makes it.
    load: f32,
    /// Seconds until it vanishes, once nothing holds it.
    left: Option<f32>,
}

impl Point {
    pub fn pos(&self) -> Vec2 {
        self.pos
    }

    /// The place between the last two steps of the physics, see
    /// [`PhysicsClock::accumulator`].
    pub fn between(&self, part: f32) -> Vec2 {
        self.before.lerp(self.pos, part)
    }

    /// Pixels a second.
    pub fn vel(&self) -> Vec2 {
        self.vel
    }

    pub fn is_pinned(&self) -> bool {
        self.pinned
    }

    /// No pin holds it any more. It falls.
    pub fn is_loose(&self) -> bool {
        self.left.is_some()
    }

    /// Fell with a loose part and vanished.
    pub fn is_gone(&self) -> bool {
        self.left.is_some_and(|left| left <= 0.0)
    }

    /// How easily it gives way to a link.
    fn ease(&self) -> f32 {
        if self.pinned {
            0.0
        } else {
            1.0 / (1.0 + self.load)
        }
    }
}

/// Ties two points at a fixed distance.
#[derive(Debug, Clone, PartialEq)]
pub struct Link {
    ends: [usize; 2],
    length: f32,
    cut: bool,
}

impl Link {
    pub fn ends(&self) -> [usize; 2] {
        self.ends
    }

    pub fn length(&self) -> f32 {
        self.length
    }

    pub fn is_cut(&self) -> bool {
        self.cut
    }
}

/// One rope, or several that are tied together. Points and links keep their
/// numbers, also when they are cut or gone.
#[derive(Component, Debug, Clone, PartialEq)]
pub struct Rope {
    points: Vec<Point>,
    links: Vec<Link>,
}

/// A place on a rope: a link and how far along it, from `0.0` to `1.0`.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Place {
    link: usize,
    part: f32,
}

/// Where a climb along a rope ends.
enum Climb {
    To(Place),
    /// The rope ends, or none of its links leads there.
    End(Place),
}

/// What moves the free points in one step.
struct Forces<'a> {
    gravity: f32,
    dt: f32,
    /// Sideways acceleration at a place.
    wind: &'a dyn Fn(Vec2) -> f32,
    /// The bodies on the rope, and how each of them pushes itself sideways.
    pushes: &'a [(Place, f32)],
}

impl Rope {
    /// The points with a pin hold the rope. The links get the length that they have
    /// between the points.
    pub fn new(
        points: impl IntoIterator<Item = (Vec2, bool)>,
        links: impl IntoIterator<Item = [usize; 2]>,
    ) -> Self {
        let points: Vec<Point> = points
            .into_iter()
            .map(|(pos, pinned)| Point {
                pos,
                before: pos,
                vel: Vec2::ZERO,
                pinned,
                lands: false,
                load: 0.0,
                left: None,
            })
            .collect();
        let links = links
            .into_iter()
            .map(|ends| Link {
                ends,
                length: points[ends[0]].pos.distance(points[ends[1]].pos).max(0.1),
                cut: false,
            })
            .collect();
        let mut rope = Self { points, links };
        rope.find_loose();
        rope
    }

    /// Lets some points land on floors, for a net with something solid in it. Ropes hang
    /// in front of the walls and floors, and only their loose parts land.
    pub fn landing(mut self, points: impl IntoIterator<Item = usize>) -> Self {
        for number in points {
            self.points[number].lands = true;
        }
        self
    }

    pub fn points(&self) -> &[Point] {
        &self.points
    }

    pub fn links(&self) -> &[Link] {
        &self.links
    }

    /// The points that hang at the end of a rope.
    pub fn free_ends(&self) -> impl Iterator<Item = usize> {
        (0..self.points.len()).filter(|&number| {
            let point = &self.points[number];
            let links = self.links.iter().filter(|link| !link.cut);
            let ties = links.filter(|link| link.ends.contains(&number)).count();
            ties == 1 && !point.pinned && point.left.is_none()
        })
    }

    /// Cuts the links that `hits` chooses by their ends, and returns their middles.
    pub fn cut(&mut self, hits: impl Fn(Vec2, Vec2) -> bool) -> Vec<Vec2> {
        let mut middles = Vec::new();
        for link in self.links.iter_mut().filter(|link| !link.cut) {
            let [a, b] = link.ends.map(|end| &self.points[end]);
            if !a.is_gone() && !b.is_gone() && hits(a.pos, b.pos) {
                link.cut = true;
                middles.push(a.pos.midpoint(b.pos));
            }
        }
        if !middles.is_empty() {
            self.find_loose();
        }
        middles
    }

    /// Takes away the pins that `lost` chooses by their place.
    pub fn unpin(&mut self, lost: impl Fn(Vec2) -> bool) {
        let pins = self.points.iter_mut().filter(|point| point.pinned);
        let mut any = false;
        for pin in pins.filter(|pin| lost(pin.pos)) {
            pin.pinned = false;
            any = true;
        }
        if any {
            self.find_loose();
        }
    }

    /// Breaks a new rope as another one of the same shape was broken, for a game that is
    /// loaded: `cut` are the numbers of the links, `unpinned` those of the points that
    /// have lost their pins. What holds no more is gone already.
    ///
    /// # Panics
    ///
    /// If the rope has no link or point with such a number.
    pub fn break_again(&mut self, cut: &[usize], unpinned: &[usize]) {
        for &link in cut {
            self.links[link].cut = true;
        }
        for &point in unpinned {
            self.points[point].pinned = false;
        }
        self.find_loose();
        for point in self.points.iter_mut().filter(|point| point.is_loose()) {
            point.left = Some(0.0);
        }
    }

    /// Lets the rope come to rest, without wind and floors.
    pub fn settle(&mut self, gravity: f32) {
        self.come_to_rest(gravity, |_, _| {});
    }

    /// As [`Self::settle`], but the points that land on floors lie on those of the map.
    pub fn settle_on(&mut self, map: &TileMap, gravity: f32) {
        self.come_to_rest(gravity, |rope, dt| rope.land(map, dt));
    }

    fn come_to_rest(&mut self, gravity: f32, land: impl Fn(&mut Self, f32)) {
        let forces = Forces {
            gravity,
            dt: 1.0 / 60.0,
            wind: &|_| 0.0,
            pushes: &[],
        };
        for _ in 0..600 {
            self.swing(&forces);
            land(self, forces.dt);
            for point in &mut self.points {
                point.vel *= 0.95;
                point.before = point.pos;
            }
        }
        for point in &mut self.points {
            point.vel = Vec2::ZERO;
        }
    }

    /// Which points a pin holds, also when the link `without` is not there.
    fn held(&self, without: Option<usize>) -> Vec<bool> {
        let mut held: Vec<bool> = self.points.iter().map(|point| point.pinned).collect();
        let mut spreads = true;
        while spreads {
            spreads = false;
            for (number, link) in self.links.iter().enumerate() {
                let [a, b] = link.ends;
                if held[a] != held[b] && !link.cut && Some(number) != without {
                    (held[a], held[b]) = (true, true);
                    spreads = true;
                }
            }
        }
        held
    }

    /// A pin holds the rope on both sides of a link, so it does not just hang there.
    fn is_spanned(&self, link: usize) -> bool {
        let held = self.held(Some(link));
        self.links[link].ends.iter().all(|&end| held[end])
    }

    /// Starts the end of all points that no pin holds any more.
    fn find_loose(&mut self) {
        let held = self.held(None);
        for (number, (point, held)) in self.points.iter_mut().zip(held).enumerate() {
            if !held && point.left.is_none() {
                let turn = (number * 7 % 16) as f32 / 16.0;
                point.left = Some(LOOSE_TIME + LOOSE_SPREAD * turn);
                point.vel.x += LOOSE_KICK * (2.0 * turn - 1.0);
            }
        }
    }

    /// Hangs from a pin at this link.
    fn holds(&self, link: usize) -> bool {
        !self.links[link].cut && self.points[self.links[link].ends[0]].left.is_none()
    }

    fn mix(&self, place: Place, of: impl Fn(&Point) -> Vec2) -> Vec2 {
        let [a, b] = self.links[place.link].ends.map(|end| of(&self.points[end]));
        a.lerp(b, place.part)
    }

    /// From the first end of a link to the second.
    fn direction(&self, link: usize) -> Vec2 {
        let [a, b] = self.links[link].ends.map(|end| self.points[end].pos);
        (b - a).normalize_or_zero()
    }

    /// The place nearest to a point, on a part of the rope that hangs.
    fn nearest(&self, point: Vec2) -> Option<(Place, f32)> {
        (0..self.links.len())
            .filter(|&link| self.holds(link))
            .map(|link| {
                let [a, b] = self.links[link].ends.map(|end| self.points[end].pos);
                let along = (point - a).dot(b - a) / a.distance_squared(b).max(0.01);
                let part = along.clamp(0.0, 1.0);
                (Place { link, part }, a.lerp(b, part).distance(point))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1))
    }

    /// Goes `way` pixels along the rope, over its joints, to where `want` points.
    fn climb(&self, from: Place, want: Vec2, mut way: f32) -> Climb {
        let Place { mut link, mut part } = from;
        let along = self.direction(link).dot(want);
        if along.abs() < LEADS {
            return Climb::End(from);
        }
        let mut end = usize::from(along > 0.0);
        loop {
            let length = self.links[link].length;
            let rest = (end as f32 - part).abs() * length;
            if way <= rest {
                part += (end as f32 - part).signum() * way / length;
                return Climb::To(Place { link, part });
            }
            way -= rest;
            let joint = self.links[link].ends[end];
            let ways = (0..self.links.len()).filter(|&next| next != link && !self.links[next].cut);
            let next = ways
                .filter_map(|next| {
                    let start = self.links[next].ends.iter().position(|&end| end == joint)?;
                    let away = self.direction(next) * (1.0 - 2.0 * start as f32);
                    Some((next, start, away.dot(want)))
                })
                .filter(|&(_, _, leads)| leads >= LEADS)
                .max_by(|a, b| a.2.total_cmp(&b.2));
            let Some((next, start, _)) = next else {
                let part = end as f32;
                return Climb::End(Place { link, part });
            };
            (link, part, end) = (next, start as f32, 1 - start);
        }
    }

    /// Where a body that goes along the rope moves. Its weight bends the rope under
    /// its hands, so this lies between the ways on both sides of them.
    fn heading(&self, place: Place, want: Vec2) -> Vec2 {
        let here = self.mix(place, |point| point.pos);
        let beside = |want: Vec2| {
            let (Climb::To(there) | Climb::End(there)) = self.climb(place, want, BESIDE);
            (self.mix(there, |point| point.pos) - here).normalize_or_zero()
        };
        (beside(want) - beside(-want)).normalize_or_zero()
    }

    /// Hangs a body on a place.
    fn load(&mut self, place: Place, weight: f32) {
        let [a, b] = self.links[place.link].ends;
        self.points[a].load += weight * (1.0 - place.part);
        self.points[b].load += weight * place.part;
    }

    fn unload(&mut self) {
        for point in &mut self.points {
            point.load = 0.0;
        }
    }

    /// Gives the points beside a place another speed.
    fn pull(&mut self, place: Place, vel: Vec2) {
        for end in self.links[place.link].ends {
            self.points[end].vel = vel;
        }
    }

    /// Moves the points beside a place, as far as nothing pins them, and stops them
    /// on that way.
    fn hold_back(&mut self, place: Place, by: Vec2) {
        let against = by.normalize_or_zero();
        for end in self.links[place.link].ends {
            let point = &mut self.points[end];
            if !point.pinned {
                point.pos += by;
                point.vel -= against * point.vel.dot(against).min(0.0);
            }
        }
    }

    fn swing(&mut self, forces: &Forces) {
        let dt = forces.dt / PARTS as f32;
        let kept = (-DRAG * dt).exp();
        let mut pulls: Vec<Vec2> = self
            .points
            .iter()
            .map(|point| Vec2::new((forces.wind)(point.pos) * point.ease(), -forces.gravity))
            .collect();
        for (place, push) in forces.pushes {
            for end in self.links[place.link].ends {
                pulls[end].x += push;
            }
        }
        for point in &mut self.points {
            point.before = point.pos;
        }
        let mut starts = vec![Vec2::ZERO; self.points.len()];
        for _ in 0..PARTS {
            for (number, point) in self.points.iter_mut().enumerate() {
                starts[number] = point.pos;
                if point.pinned || point.is_gone() {
                    continue;
                }
                point.vel = (point.vel + pulls[number] * dt) * kept;
                point.pos += point.vel * dt;
            }
            for pass in 0..PASSES {
                // There and back, so that no end is ahead of the other one.
                for number in 0..self.links.len() {
                    let last = self.links.len() - 1;
                    self.tighten(if pass % 2 == 0 { number } else { last - number });
                }
            }
            for (point, start) in self.points.iter_mut().zip(&starts) {
                point.vel = (point.pos - start) / dt;
            }
        }
    }

    /// Sets a link to its length.
    fn tighten(&mut self, link: usize) {
        let Link { ends, length, cut } = self.links[link];
        let [a, b] = ends;
        let ease = [a, b].map(|end| self.points[end].ease());
        let between = self.points[b].pos - self.points[a].pos;
        let distance = between.length();
        if cut || distance < 0.001 || ease[0] + ease[1] == 0.0 {
            return;
        }
        let shift = between * ((distance - length) / distance / (ease[0] + ease[1]));
        self.points[a].pos += shift * ease[0];
        self.points[b].pos -= shift * ease[1];
    }

    /// Points land on floors, and loose ones vanish later. A point inside a wall came
    /// from a rope in front of it and falls on.
    fn land(&mut self, map: &TileMap, dt: f32) {
        for point in &mut self.points {
            if let Some(left) = &mut point.left {
                *left -= dt;
            } else if !point.lands || point.pinned {
                continue;
            }
            let foot = Vec2::new(0.0, POINT_HALF.y);
            let start = point.before - foot;
            if !PlatformerBody::is_aabb_clear(map, start, POINT_HALF) {
                continue;
            }
            let way = point.pos - point.before;
            let (pos, hit_x, hit_y) = move_against_tiles(start, POINT_HALF, way, map);
            point.pos = pos + foot;
            if hit_x {
                point.vel.x = 0.0;
            }
            if hit_y {
                point.vel = Vec2::new(point.vel.x * SLIDE, 0.0);
            }
        }
    }

    /// A body that goes through takes the points along.
    fn brush(&mut self, area: Rect, vel: Vec2) {
        let share = BRUSH * (vel.length() / FULL_SPEED).min(1.0);
        for point in self.points.iter_mut().filter(|point| !point.pinned) {
            if area.contains(point.pos) {
                point.vel += (vel - point.vel) * share;
            }
        }
    }

    fn shake(&mut self, fronts: &Fronts, dt: f32) {
        for point in self.points.iter_mut().filter(|point| !point.pinned) {
            let area = Rect::from_corners(point.pos, point.pos);
            for (shock, distance) in fronts.at(area, dt) {
                let away = (point.pos - shock.at).normalize_or(Vec2::Y);
                let part = shock.strength * (1.0 - distance / shock.radius);
                // A point that flies ahead of the shock is not pushed again.
                let missing = part * SHOCK_KICK - point.vel.dot(away);
                point.vel += away * missing.max(0.0);
            }
        }
    }
}

/// A body that takes a rope in the air while `Up` is held, as it takes a ladder.
///
/// On the rope it climbs up and down, goes along where the rope is flat, and swings
/// itself with `Left` and `Right`. Along a rope that is fixed on both sides it slides
/// where the way leads down. Jump leaves the rope with its speed, `Down` lets go at the
/// lower end or where the rope is flat.
#[derive(Component, Debug, Clone, PartialEq)]
pub struct RopeClimber {
    /// Height of the raised hands over the feet.
    pub hands: f32,
    /// How far from the hands a rope is taken.
    pub reach: f32,
    /// Pixels a second along a rope, hand over hand.
    pub speed: f32,
    /// The fastest slide.
    pub slide: f32,
    /// Sideways acceleration of a body that swings itself.
    pub swing: f32,
    /// How much heavier the body is than a point of a rope.
    pub weight: f32,
    grip: Option<Grip>,
    cooldown: f32,
    /// From the rope to the hands, while they still reach for it.
    apart: Vec2,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Grip {
    rope: Entity,
    place: Place,
    /// Speed along the rope, below zero downwards or to the left.
    climbs: f32,
    /// The same of a slide, on the screen.
    slides: Vec2,
}

impl RopeClimber {
    pub fn new(hands: f32) -> Self {
        Self {
            hands,
            reach: 8.0,
            speed: 60.0,
            slide: 220.0,
            swing: 260.0,
            weight: 12.0,
            grip: None,
            cooldown: 0.0,
            apart: Vec2::ZERO,
        }
    }

    /// The rope it hangs on.
    pub fn rope(&self) -> Option<Entity> {
        self.grip.map(|grip| grip.rope)
    }

    /// Pixels a second along the rope, below zero downwards or to the left.
    pub fn climbs(&self) -> f32 {
        self.grip.map_or(0.0, |grip| grip.climbs)
    }

    fn let_go(&mut self, body: &mut PlatformerBody) {
        self.grip = None;
        self.cooldown = RELEASE_COOLDOWN;
        body.held = false;
    }

    /// Takes the nearest rope within reach.
    fn take(&mut self, body: &mut PlatformerBody, ropes: &mut Query<(Entity, &mut Rope)>) {
        let hands = body.pos + Vec2::new(0.0, self.hands);
        let nearest = ropes
            .iter()
            .filter_map(|(entity, rope)| {
                let (place, distance) = rope.nearest(hands)?;
                Some((entity, place, distance))
            })
            .filter(|&(_, _, distance)| distance <= self.reach)
            .min_by(|a, b| a.2.total_cmp(&b.2));
        let Some((entity, place, _)) = nearest else {
            return;
        };
        let Ok((_, mut rope)) = ropes.get_mut(entity) else {
            return;
        };
        self.apart = hands - rope.mix(place, |point| point.pos);
        rope.pull(place, body.vel);
        self.grip = Some(Grip {
            rope: entity,
            place,
            climbs: body.vel.x * rope.direction(place.link).x.abs(),
            slides: Vec2::ZERO,
        });
        body.held = true;
        body.on_moving_platform = None;
        body.coyote_timer = 0.0;
        body.jump_buffer_timer = 0.0;
    }

    /// Follows the keys on the rope. Returns how the body pushes itself, or nothing
    /// when it leaves the rope.
    fn steer(
        &mut self,
        grip: Grip,
        rope: &Rope,
        body: &mut PlatformerBody,
        input: &MoveInput,
        gravity: f32,
        dt: f32,
    ) -> Option<(Place, f32)> {
        let want = Vec2::new(input.move_x, input.move_y).clamp_length_max(1.0);
        if input.move_x != 0.0 {
            body.facing = input.move_x.signum();
        }
        let braked = grip.climbs.abs() - BRAKE * dt;
        let way = if want == Vec2::ZERO && braked > self.speed {
            Vec2::X * grip.climbs.signum()
        } else {
            want.normalize_or_zero()
        };
        let is_steep = way.y.abs() > way.x.abs();
        let side = if is_steep { way.y } else { way.x }.signum();
        let heading = rope.heading(grip.place, way);
        let speed = if want == Vec2::ZERO {
            braked
        } else if is_steep || !rope.is_spanned(grip.place.link) {
            self.speed
        } else {
            let kept = (grip.climbs * side).max(0.0);
            let pull = -heading.y - FRICTION * heading.x.abs();
            (kept + gravity * pull * dt).clamp(self.speed, self.slide.max(self.speed))
        };
        let (place, moves) = if way == Vec2::ZERO {
            (grip.place, false)
        } else {
            match rope.climb(grip.place, way, speed * dt) {
                Climb::To(place) => (place, true),
                Climb::End(_) if input.move_y < -0.5 => return None,
                Climb::End(place) => (place, false),
            }
        };
        let speed = if moves { speed } else { 0.0 };
        self.grip = Some(Grip {
            place,
            climbs: side * speed,
            slides: if speed > self.speed {
                heading * speed
            } else {
                Vec2::ZERO
            },
            ..grip
        });
        let steep = 1.0 - rope.direction(place.link).x.abs();
        Some((place, want.x * steep * self.swing))
    }

    /// Brings the body to its hands on the rope. A wall holds both back.
    fn follow(&mut self, grip: Grip, rope: &mut Rope, body: &mut PlatformerBody, map: &TileMap) {
        let place = grip.place;
        self.apart *= PULL_IN;
        let hands = rope.mix(place, |point| point.pos) + self.apart;
        let way = hands - Vec2::new(0.0, self.hands) - body.pos;
        let (pos, hit_x, hit_y) = move_against_tiles(body.pos, body.standing_half, way, map);
        let back = body.pos + way - pos;
        body.pos = pos;
        if hit_x || hit_y {
            rope.hold_back(place, -back);
        }
        body.vel = rope.mix(place, |point| point.vel) + grip.slides;
        let on_floor = hit_y && way.y < 0.0;
        if on_floor || back.length() > FARTHEST_HANDS {
            self.let_go(body);
        }
    }
}

type Climber = (
    &'static mut PlatformerBody,
    &'static MoveInput,
    &'static mut MoveResult,
    &'static mut RopeClimber,
    Option<&'static PhysicsConfigOverride>,
    Option<&'static mut Transform>,
);

/// Runs the steps that [`crate::physics::step_fixed_simulation`] has just done, for
/// the ropes and for the bodies on them.
#[allow(clippy::too_many_arguments)]
pub fn swing_ropes(
    time: Res<Time>,
    clock: Res<PhysicsClock>,
    config: Res<PhysicsConfig>,
    wind: Res<Wind>,
    world_map: Option<Res<WorldMap>>,
    mut shocks: MessageReader<Shock>,
    mut fronts: Local<Fronts>,
    mut ropes: Query<(Entity, &mut Rope)>,
    mut climbers: Query<Climber>,
    passing: Query<&PlatformerBody, Without<RopeClimber>>,
) {
    let Some(world_map) = world_map else {
        return;
    };
    let map = &world_map.tilemap;
    let dt = clock.fixed_dt;
    fronts.start(&mut shocks);
    for _ in 0..clock.substeps {
        for (_, mut rope) in &mut ropes {
            rope.unload();
        }
        let mut pushes: Vec<(Entity, (Place, f32))> = Vec::new();
        for (mut body, input, mut result, mut climber, config_override, _) in &mut climbers {
            climber.cooldown = (climber.cooldown - dt).max(0.0);
            let Some(grip) = climber.grip else {
                continue;
            };
            let rope = ropes.get_mut(grip.rope).ok().map(|(_, rope)| rope);
            let Some(mut rope) = rope else {
                climber.let_go(&mut body);
                continue;
            };
            let push = if !rope.holds(grip.place.link) {
                None
            } else if std::mem::take(&mut body.pending_jump) {
                let cfg = config_override.map_or(&*config, |o| &o.0);
                body.vel.y = body.vel.y.max(0.0) + cfg.jump_velocity;
                body.jump_cut_applied = false;
                result.jumped = true;
                None
            } else {
                climber.steer(grip, &rope, &mut body, input, config.gravity, dt)
            };
            let Some((place, push)) = push else {
                climber.let_go(&mut body);
                continue;
            };
            rope.load(place, climber.weight);
            pushes.push((grip.rope, (place, push)));
        }

        for (entity, mut rope) in &mut ropes {
            rope.shake(&fronts, dt);
            // Its own rope would only be slowed down by a body.
            let others = climbers
                .iter()
                .filter(|(_, _, _, climber, ..)| climber.rope() != Some(entity))
                .map(|(body, ..)| body);
            for body in others.chain(&passing) {
                rope.brush(body.aabb(), body.vel);
            }
            let seconds = time.elapsed_secs_f64();
            let blow = config.gravity * WIND_PULL;
            let pushes = pushes.iter().filter(|(on, _)| *on == entity);
            rope.swing(&Forces {
                gravity: config.gravity,
                dt,
                wind: &|place| wind.at(place, seconds) * blow,
                pushes: &pushes.map(|&(_, push)| push).collect::<Vec<_>>(),
            });
            rope.land(map, dt);
        }
        fronts.run(dt);

        for (mut body, input, _, mut climber, ..) in &mut climbers {
            if let Some(grip) = climber.grip {
                if let Ok((_, mut rope)) = ropes.get_mut(grip.rope) {
                    climber.follow(grip, &mut rope, &mut body, map);
                }
            } else if input.move_y > 0.5
                && climber.cooldown == 0.0
                && !body.grounded
                && !body.on_ladder
                && body.ledge == LedgeState::None
                && body.vel.y <= MAX_RISE_SPEED
                && !(body.crouching || body.rolling)
            {
                climber.take(&mut body, &mut ropes);
            }
        }
    }
    for (body, _, _, _, _, transform) in &mut climbers {
        if let Some(mut transform) = transform.filter(|_| body.held) {
            let shown = body.pos + body.visual_offset;
            transform.translation.x = shown.x;
            transform.translation.y = shown.y;
        }
    }
}

/// Whether two 2D line segments cross strictly between their endpoints.
pub fn segments_cross([a, b]: [Vec2; 2], [c, d]: [Vec2; 2]) -> bool {
    let side = |from: Vec2, to: Vec2, place: Vec2| (to - from).perp_dot(place - from) > 0.0;
    side(a, b, c) != side(a, b, d) && side(c, d, a) != side(c, d, b)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::Duration;

    use bevy::time::TimeUpdateStrategy;

    use super::*;
    use crate::PlatformerCorePlugin;
    use crate::cutscene::{
        CutsceneDirector, CutsceneLibrary, PlayCutsceneEvent, parse_cutscene_json,
    };
    use crate::tilemap::TileKind;

    const HANDS: f32 = 26.0;
    /// Height of the floor of the scene.
    const FLOOR: f32 = 16.0;
    const LINK: f32 = 6.0;

    struct Scene {
        app: App,
    }

    impl Scene {
        fn new() -> Self {
            Self::with_frames(60.0)
        }

        /// A wide floor and nothing else.
        fn with_frames(a_second: f64) -> Self {
            let mut tilemap = TileMap::new(200, 200, 2.0);
            for col in 0..200 {
                for row in 0..8 {
                    tilemap.set(col, row, TileKind::Solid);
                }
            }
            let mut app = App::new();
            let frame = Duration::from_secs_f64(1.0 / a_second);
            app.add_plugins((MinimalPlugins, PlatformerCorePlugin))
                .insert_resource(TimeUpdateStrategy::ManualDuration(frame))
                .insert_resource(WorldMap {
                    tile_size: tilemap.tile_size,
                    tilemap,
                    rooms: Vec::new(),
                    layers: Vec::new(),
                    tilesets: Vec::new(),
                    entities: Vec::new(),
                    triggers: Vec::new(),
                    source_dir: PathBuf::new(),
                    dependencies: Vec::new(),
                });
            app.update();
            Self { app }
        }

        fn wall(&mut self, area: Rect) {
            let mut world = self.app.world_mut().resource_mut::<WorldMap>();
            let map = &mut world.tilemap;
            for row in 0..map.height {
                for col in 0..map.width {
                    if area.contains(map.cell_bounds(col, row).center()) {
                        map.set(col, row, TileKind::Solid);
                    }
                }
            }
        }

        fn hang(&mut self, rope: Rope) -> Entity {
            self.app.world_mut().spawn(rope).id()
        }

        /// Ropes along lines of points. Points at the same place are one point, and
        /// the places in `pins` are fixed.
        fn tie(&mut self, lines: &[&[Vec2]], pins: &[Vec2]) -> Entity {
            let mut points: Vec<Vec2> = Vec::new();
            let mut links = Vec::new();
            for line in lines {
                let mut before = None;
                for pair in line.windows(2) {
                    let count = (pair[0].distance(pair[1]) / LINK).round() as usize;
                    for step in 0..=count {
                        let place = pair[0].lerp(pair[1], step as f32 / count as f32);
                        let known = points.iter().position(|point| point.distance(place) < 0.1);
                        let number = known.unwrap_or(points.len());
                        if known.is_none() {
                            points.push(place);
                        }
                        links.extend(before.filter(|&b| b != number).map(|b| [b, number]));
                        before = Some(number);
                    }
                }
            }
            let points = points.iter().map(|&place| (place, pins.contains(&place)));
            self.hang(Rope::new(points.collect::<Vec<_>>(), links))
        }

        /// A rope that hangs straight down from a pin.
        fn hanging(&mut self, pin: Vec2, length: f32) -> Entity {
            self.tie(&[&[pin, pin - Vec2::Y * length]], &[pin])
        }

        /// A rope between two pins, a tenth longer than the way.
        fn sagging(&mut self, from: Vec2, to: Vec2) -> Entity {
            let middle = from.midpoint(to) - Vec2::Y * from.distance(to) * 0.23;
            let rope = self.tie(&[&[from, middle, to]], &[from, to]);
            self.rope_mut(rope).settle(780.0);
            rope
        }

        fn rope(&self, rope: Entity) -> &Rope {
            self.app.world().get::<Rope>(rope).unwrap()
        }

        fn rope_mut(&mut self, rope: Entity) -> Mut<'_, Rope> {
            self.app.world_mut().get_mut::<Rope>(rope).unwrap()
        }

        /// A body in the air with its hands at a place.
        fn body(&mut self, hands: Vec2, vel: Vec2) -> Entity {
            let climber = RopeClimber::new(HANDS);
            let body = PlatformerBody {
                pos: hands - Vec2::Y * climber.hands,
                vel,
                ..default()
            };
            self.app
                .world_mut()
                .spawn((
                    body,
                    MoveInput::default(),
                    MoveResult::default(),
                    climber,
                    Transform::default(),
                ))
                .id()
        }

        /// A body that already hangs there.
        fn hangs_on(&mut self, place: Vec2) -> Entity {
            let body = self.body(place, Vec2::ZERO);
            self.hold(body, 0.0, 1.0, 1);
            assert!(self.get(body).held, "no rope at {place}");
            self.hold(body, 0.0, 0.0, 60);
            body
        }

        fn get(&self, body: Entity) -> &PlatformerBody {
            self.app.world().get::<PlatformerBody>(body).unwrap()
        }

        fn hands(&self, body: Entity) -> Vec2 {
            self.get(body).pos + Vec2::Y * HANDS
        }

        /// Holds a direction for some frames and returns the hands after each.
        fn hold(&mut self, body: Entity, x: f32, y: f32, frames: usize) -> Vec<Vec2> {
            let mut input = self.app.world_mut().get_mut::<MoveInput>(body).unwrap();
            (input.move_x, input.move_y) = (x, y);
            let frame = |_| {
                self.app.update();
                self.hands(body)
            };
            (0..frames).map(frame).collect()
        }

        fn jump(&mut self, body: Entity) {
            let mut input = self.app.world_mut().get_mut::<MoveInput>(body).unwrap();
            input.jump_just_pressed = true;
            input.jump_held = true;
            self.app.update();
        }

        fn wait(&mut self, frames: usize) {
            (0..frames).for_each(|_| self.app.update());
        }

        /// How much longer than itself the most stretched link is.
        fn stretch(&self, rope: Entity) -> f32 {
            let rope = self.rope(rope);
            let stretched = rope.links.iter().filter(|link| !link.cut).map(|link| {
                let [a, b] = link.ends.map(|end| rope.points[end].pos);
                a.distance(b) / link.length
            });
            stretched.fold(0.0, f32::max)
        }

        fn lowest(&self, rope: Entity) -> Vec2 {
            let places = self.rope(rope).points.iter().map(|point| point.pos);
            places.min_by(|a, b| a.y.total_cmp(&b.y)).unwrap()
        }
    }

    const PIN: Vec2 = Vec2::new(200.0, 300.0);

    #[test]
    fn a_rope_hangs_still_without_wind() {
        let mut scene = Scene::new();
        let rope = scene.hanging(PIN, 60.0);
        scene.wait(120);
        assert!((scene.lowest(rope) - Vec2::new(200.0, 240.0)).length() < 0.5);
        assert!(scene.stretch(rope) < 1.02);
    }

    #[test]
    fn a_rope_put_aside_swings_and_comes_to_rest_under_its_pin() {
        let mut scene = Scene::new();
        let end = PIN + Vec2::new(60.0, 0.0);
        let rope = scene.tie(&[&[PIN, end]], &[PIN]);
        let mut left = 0.0_f32;
        for _ in 0..120 {
            scene.wait(1);
            left = left.min(scene.lowest(rope).x - PIN.x);
            assert!(scene.stretch(rope) < 1.05, "{}", scene.stretch(rope));
        }
        assert!(left < -25.0, "swung only to {left}");
        scene.wait(1800);
        assert!((scene.lowest(rope) - (PIN - Vec2::Y * 60.0)).length() < 1.0);
    }

    #[test]
    fn a_body_takes_a_rope_only_in_the_air_with_up() {
        for (up, below, takes) in [
            (1.0, 30.0, true),
            (0.0, 30.0, false),
            // Past the lower end.
            (1.0, 75.0, false),
        ] {
            let mut scene = Scene::new();
            scene.hanging(PIN, 60.0);
            let hands = PIN - Vec2::new(5.0, below);
            let body = scene.body(hands, Vec2::ZERO);
            scene.hold(body, 0.0, up, 1);
            assert_eq!(
                scene.get(body).held,
                takes,
                "up {up}, {below} below the pin"
            );
        }
        // A rope over somebody who stands does not pull him up.
        let mut scene = Scene::new();
        scene.hanging(Vec2::new(200.0, 80.0), 44.0);
        let body = scene.body(Vec2::new(200.0, FLOOR + 26.0), Vec2::ZERO);
        scene.hold(body, 0.0, 0.0, 10);
        assert!(scene.get(body).grounded);
        scene.hold(body, 0.0, 1.0, 10);
        assert!(!scene.get(body).held);
    }

    #[test]
    fn a_body_hangs_by_its_hands_and_pulls_the_rope_tight() {
        let mut scene = Scene::new();
        let rope = scene.sagging(Vec2::new(140.0, 300.0), Vec2::new(260.0, 300.0));
        let free = scene.lowest(rope);
        let place = Vec2::new(200.0, free.y);
        let body = scene.hangs_on(place);
        let hands = scene.hold(body, 0.0, 0.0, 180)[179];
        let (_, distance) = scene.rope(rope).nearest(hands).unwrap();
        assert!(distance < 0.2, "the hands are {distance} from the rope");
        assert!(hands.y < free.y - 1.0, "{hands} under {free}");
        assert!(scene.stretch(rope) < 1.05, "{}", scene.stretch(rope));
        let transform = scene.app.world().get::<Transform>(body).unwrap();
        assert_eq!(transform.translation.truncate(), scene.get(body).pos);
    }

    #[test]
    fn a_body_swings_itself_wider_and_flies_off_with_a_jump() {
        let mut scene = Scene::new();
        scene.hanging(PIN, 90.0);
        let body = scene.hangs_on(PIN - Vec2::Y * 80.0);
        // Always to the side it swings to, as on a swing.
        let swing = |scene: &mut Scene, frames: usize| {
            let mut far = 0.0_f32;
            for _ in 0..frames {
                let side = if scene.get(body).vel.x < 0.0 {
                    -1.0
                } else {
                    1.0
                };
                let hands = scene.hold(body, side, 0.0, 1)[0];
                far = far.max((hands.x - PIN.x).abs());
            }
            far
        };
        let (first, last) = (swing(&mut scene, 60), swing(&mut scene, 240));
        assert!(first > 10.0 && last > first + 15.0, "{first} {last}");
        let fast = (0..240).any(|_| {
            scene.hold(body, 0.0, 0.0, 1);
            scene.get(body).vel.x > 80.0
        });
        assert!(fast, "never faster than 80");
        let from = scene.get(body).pos;
        scene.jump(body);
        assert!(!scene.get(body).held);
        assert!(scene.get(body).vel.x > 75.0 && scene.get(body).vel.y > 150.0);
        scene.hold(body, 1.0, 0.0, 30);
        let far = scene.get(body).pos - from;
        assert!(far.x > 40.0 && far.y > 0.0, "{far}");
    }

    #[test]
    fn a_body_climbs_to_the_pin_and_down_off_the_end() {
        let mut scene = Scene::new();
        scene.hanging(PIN, 90.0);
        let body = scene.hangs_on(PIN - Vec2::Y * 60.0);
        let up = scene.hold(body, 0.0, 1.0, 30)[29];
        assert!((up.y - (PIN.y - 30.0)).abs() < 3.0, "{up}");
        let top = scene.hold(body, 0.0, 1.0, 120)[119];
        assert!((top - PIN).length() < 1.0 && scene.get(body).held, "{top}");
        scene.hold(body, 0.0, -1.0, 80);
        assert!(scene.get(body).held);
        scene.hold(body, 0.0, -1.0, 40);
        assert!(!scene.get(body).held, "still at {}", scene.hands(body));
        scene.hold(body, 0.0, 0.0, 200);
        assert!(scene.get(body).grounded);
    }

    #[test]
    fn a_body_goes_along_a_flat_rope_and_lets_go_with_down() {
        let mut scene = Scene::new();
        let [a, b, c] = [100.0, 180.0, 260.0].map(|x| Vec2::new(x, 300.0));
        // Two ropes, and a third one that hangs from their knot.
        let end = b - Vec2::Y * 40.0;
        let rope = scene.tie(&[&[a, b], &[b, c], &[b, end]], &[a, b, c]);
        let ends: Vec<_> = scene.rope(rope).free_ends().collect();
        assert_eq!(ends.len(), 1);
        assert_eq!(scene.rope(rope).points[ends[0]].pos, end);
        let body = scene.hangs_on(Vec2::new(130.0, 300.0));
        let way = scene.hold(body, 1.0, 0.0, 120);
        assert!(way[119].x > 220.0, "stopped at {}", way[119]);
        assert_eq!(scene.get(body).facing, 1.0);
        scene.hold(body, 0.0, -1.0, 1);
        assert!(!scene.get(body).held);
        // Also with Up it does not take the rope again at once.
        scene.hold(body, 0.0, 1.0, 5);
        assert!(!scene.get(body).held);
    }

    /// Pixels a second along the way of the hands, frame by frame.
    fn speeds(way: &[Vec2]) -> Vec<f32> {
        let steps = way.windows(2).map(|pair| pair[0].distance(pair[1]));
        steps.map(|step| step * 60.0).collect()
    }

    #[test]
    fn a_body_slides_down_a_slope_and_climbs_back_hand_over_hand() {
        for side in [1.0, -1.0] {
            let mut scene = Scene::new();
            let [top, end] =
                [(-100.0, 340.0), (100.0, 240.0)].map(|(x, y)| Vec2::new(200.0 + side * x, y));
            // Fixed in many places, a cable that hardly bends.
            let pins: Vec<Vec2> = (0..=4).map(|n| top.lerp(end, n as f32 / 4.0)).collect();
            scene.tie(&[&[top, end]], &pins);
            let body = scene.hangs_on(top.lerp(end, 0.1));
            let rest = scene.hold(body, 0.0, 0.0, 30);
            assert!(rest[0].distance(rest[29]) < 3.0, "slides without a key");

            let down = speeds(&scene.hold(body, side, 0.0, 50));
            assert!(down[1] < 75.0 && down[48] > 130.0, "{down:?}");
            let glide = scene.hold(body, 0.0, 0.0, 30);
            assert!((glide[20].x - glide[29].x).abs() < 2.0, "{glide:?}");
            let glides = glide[0].distance(glide[29]);
            assert!((3.0..30.0).contains(&glides), "glides on for {glides}");

            // The rope still swings a little, so this measures a longer way.
            let up = scene.hold(body, -side, 0.0, 40);
            let speed = up[9].distance(up[39]) * 2.0;
            assert!((50.0..70.0).contains(&speed), "climbs with {speed}");

            // A jump keeps the speed.
            scene.hold(body, side, 0.0, 40);
            scene.jump(body);
            assert!(
                scene.get(body).vel.x * side > 90.0,
                "{}",
                scene.get(body).vel
            );
        }
    }

    #[test]
    fn a_slide_carries_a_body_up_the_other_side() {
        let mut scene = Scene::new();
        let [left, right] = [Vec2::new(100.0, 340.0), Vec2::new(280.0, 340.0)];
        let rope = scene.sagging(left, right);
        let body = scene.hangs_on(scene.rope(rope).points[2].pos);
        let mut turned = None;
        for _ in 0..240 {
            let before = scene.hands(body);
            let after = scene.hold(body, 1.0, 0.0, 1)[0];
            if turned.is_none() && after.x > 200.0 {
                turned = Some(before.distance(after) * 60.0);
            }
            assert!(scene.stretch(rope) < 1.1, "{}", scene.stretch(rope));
        }
        assert!(turned.unwrap() > 90.0, "{turned:?} on the way up");
        // It also gets to the other end.
        assert!(
            scene.hands(body).distance(right) < 12.0,
            "{}",
            scene.hands(body)
        );
    }

    #[test]
    fn a_body_keeps_its_speed_when_it_takes_a_flat_rope() {
        let mut scene = Scene::new();
        let pins = [100.0, 160.0, 220.0, 280.0].map(|x| Vec2::new(x, 300.0));
        scene.tie(&[&[pins[0], pins[3]]], &pins);
        let body = scene.body(Vec2::new(120.0, 300.0), Vec2::new(115.0, 0.0));
        scene.hold(body, 1.0, 1.0, 1);
        assert!(scene.get(body).held);
        let way = speeds(&scene.hold(body, 1.0, 0.0, 60));
        assert!(way[5] > 90.0 && way[58] < 70.0, "{way:?}");
    }

    #[test]
    fn a_cut_rope_drops_its_body_and_its_loose_end_vanishes() {
        let mut scene = Scene::new();
        let rope = scene.hanging(PIN, 90.0);
        let body = scene.hangs_on(PIN - Vec2::Y * 60.0);
        let at = |a: Vec2, b: Vec2| (a.y - 270.0) * (b.y - 270.0) <= 0.0;
        let middles = scene.rope_mut(rope).cut(at);
        assert!(middles.iter().all(|middle| (middle.y - 270.0).abs() < LINK));
        assert!((1..=2).contains(&middles.len()), "{middles:?}");
        scene.wait(1);
        assert!(!scene.get(body).held);
        scene.wait(180);
        assert!(scene.get(body).grounded);
        let points = &scene.rope(rope).points;
        let upper = points.iter().filter(|point| point.pos.y > 265.0).count();
        assert!((4..=6).contains(&upper), "{upper} points still hang");
        let on_floor = |point: &Point| (FLOOR..FLOOR + 8.0).contains(&point.pos.y);
        assert_eq!(
            points.iter().filter(|p| on_floor(p)).count(),
            points.len() - upper
        );
        scene.wait(600);
        let gone = scene
            .rope(rope)
            .points
            .iter()
            .filter(|point| point.is_gone());
        assert_eq!(gone.count(), scene.rope(rope).points.len() - upper);
    }

    #[test]
    fn only_the_landing_points_of_a_rope_lie_on_the_floor_under_its_pin() {
        let mut scene = Scene::new();
        // Longer than the way to the floor.
        let pin = Vec2::new(200.0, FLOOR + 60.0);
        let way: &[Vec2] = &[pin, pin + Vec2::X * 100.0];
        let [hanging, landing] = [(); 2].map(|()| scene.tie(&[way], &[pin]));
        let rope = scene.rope(landing).clone();
        let points = 0..rope.points().len();
        *scene.rope_mut(landing) = rope.landing(points);
        scene.wait(300);
        assert!(scene.lowest(hanging).y < FLOOR - 30.0);
        assert!(scene.lowest(landing).y >= FLOOR);
        let points = scene.rope(landing).points();
        let lie = points.iter().filter(|point| point.pos.y < FLOOR + 4.0);
        assert!(lie.count() >= 4);
        assert!(!points.iter().any(Point::is_loose));
        assert!(scene.stretch(landing) < 1.1, "{}", scene.stretch(landing));
    }

    #[test]
    fn a_rope_comes_to_rest_on_the_floor_of_a_map() {
        let mut scene = Scene::new();
        let pin = Vec2::new(200.0, FLOOR + 60.0);
        let whole = scene.tie(&[&[pin, pin + Vec2::X * 100.0]], &[pin]);
        let points = 0..scene.rope(whole).points().len();
        let mut rope = scene.rope(whole).clone().landing(points);
        let world = scene.app.world().resource::<WorldMap>();
        rope.settle_on(&world.tilemap, 780.0);
        let lands = scene.hang(rope);
        assert!(scene.lowest(lands).y >= FLOOR);
        // It lies there already.
        let before = scene.rope(lands).clone();
        scene.wait(60);
        for (now, before) in scene.rope(lands).points().iter().zip(before.points()) {
            assert!(now.pos.distance(before.pos) < 1.0, "{now:?} {before:?}");
        }
    }

    #[test]
    fn a_rope_without_a_pin_hangs_from_the_other_one() {
        let mut scene = Scene::new();
        let [left, right] = [Vec2::new(140.0, 300.0), Vec2::new(260.0, 300.0)];
        let rope = scene.sagging(left, right);
        scene
            .rope_mut(rope)
            .unpin(|place| place.distance(left) < 4.0);
        scene.wait(900);
        assert!((scene.lowest(rope).x - right.x).abs() < 12.0);
        assert!(scene.lowest(rope).y < 190.0);
        scene.rope_mut(rope).unpin(|_| true);
        scene.wait(120);
        assert!(
            scene
                .rope(rope)
                .points
                .iter()
                .all(|point| point.pos.y < 40.0)
        );
    }

    #[test]
    fn a_rope_breaks_again_as_it_was() {
        let mut scene = Scene::new();
        let [left, right] = [Vec2::new(140.0, 300.0), Vec2::new(260.0, 300.0)];
        let whole = scene.sagging(left, right);
        let new = scene.rope(whole).clone();
        // One pin is lost, and a cut near the other one lets the most of it fall.
        let mut rope = scene.rope_mut(whole);
        rope.unpin(|place| place.distance(left) < 4.0);
        assert_eq!(rope.cut(|a, b| a.x < 240.0 && b.x >= 240.0).len(), 1);
        scene.wait(600);
        let old = scene.rope(whole);
        let numbers = |of: &dyn Fn(usize) -> bool, count: usize| -> Vec<usize> {
            (0..count).filter(|&number| of(number)).collect()
        };
        let cut = numbers(&|link| old.links[link].cut, old.links.len());
        let was_pinned = |point: usize| new.points[point].pinned && !old.points[point].pinned;
        let unpinned = numbers(&was_pinned, old.points.len());
        assert_eq!((cut.len(), unpinned.len()), (1, 1));

        let mut again = new.clone();
        again.break_again(&cut, &unpinned);
        again.settle(780.0);
        assert_eq!(again.links, old.links);
        for (again, old) in again.points.iter().zip(&old.points) {
            assert_eq!(again.pinned, old.pinned);
            assert_eq!(again.is_gone(), old.is_gone());
            if !old.is_gone() {
                assert!(again.pos.distance(old.pos) < 2.0, "{again:?} {old:?}");
            }
        }
        assert!(again.points.iter().any(Point::is_gone));
    }

    #[test]
    fn a_wall_stops_a_swinging_body() {
        let mut scene = Scene::new();
        scene.wall(Rect::new(230.0, 100.0, 260.0, 320.0));
        let rope = scene.hanging(PIN, 90.0);
        let body = scene.hangs_on(PIN - Vec2::Y * 80.0);
        for turn in 0..8 {
            let side = if turn % 2 == 0 { -1.0 } else { 1.0 };
            for hands in scene.hold(body, side, 0.0, 50) {
                assert!(hands.x < 230.0 - 5.5, "in the wall at {hands}");
            }
            assert!(scene.stretch(rope) < 1.2, "{}", scene.stretch(rope));
        }
        assert!(scene.get(body).held);
    }

    #[test]
    fn a_shock_kicks_a_rope_only_once() {
        let mut scene = Scene::new();
        let rope = scene.hanging(Vec2::new(200.0, 100.0), 40.0);
        let strength = 1.4;
        scene.app.world_mut().write_message(Shock {
            at: Vec2::new(240.0, 60.0),
            radius: 130.0,
            strength,
        });
        let mut fastest: f32 = 0.0;
        for _ in 0..60 {
            scene.wait(1);
            let speeds = scene
                .rope(rope)
                .points()
                .iter()
                .map(|point| point.vel.length());
            fastest = speeds.fold(fastest, f32::max);
        }
        // The lower end is faster than what swings with it.
        let kick = strength * SHOCK_KICK;
        assert!((0.5 * kick..1.2 * kick).contains(&fastest), "{fastest}");
    }

    #[test]
    fn a_running_body_a_shock_and_the_wind_move_a_rope() {
        let start = |scene: &mut Scene| scene.hanging(Vec2::new(200.0, 80.0), 50.0);
        let aside = |scene: &Scene, rope| scene.lowest(rope).x - 200.0;

        let mut scene = Scene::new();
        let rope = start(&mut scene);
        let body = scene.body(Vec2::new(170.0, FLOOR + 26.0), Vec2::ZERO);
        scene.hold(body, 1.0, 0.0, 26);
        assert!(aside(&scene, rope) > 5.0, "{}", aside(&scene, rope));

        for side in [-1.0, 1.0] {
            let mut scene = Scene::new();
            let rope = start(&mut scene);
            scene.app.world_mut().write_message(Shock {
                at: Vec2::new(200.0 - side * 40.0, 40.0),
                radius: 100.0,
                strength: 1.0,
            });
            scene.wait(20);
            assert!(aside(&scene, rope) * side > 5.0, "{}", aside(&scene, rope));

            let mut scene = Scene::new();
            let rope = start(&mut scene);
            scene.app.insert_resource(Wind {
                strength: side * 0.5,
                speed: 60.0,
            });
            let mut sum = 0.0;
            for _ in 0..900 {
                scene.wait(1);
                sum += aside(&scene, rope) * side;
            }
            assert!(sum / 900.0 > 2.0, "{}", sum / 900.0);
        }
    }

    #[test]
    fn a_rope_moves_the_same_at_any_frame_rate() {
        let [slow, fast] = [30.0, 120.0].map(|frames| {
            let mut scene = Scene::with_frames(frames);
            let rope = scene.tie(&[&[PIN, PIN + Vec2::new(60.0, 0.0)]], &[PIN]);
            scene.wait(2 * frames as usize);
            scene.lowest(rope)
        });
        assert!(slow.distance(fast) < 6.0, "{slow} {fast}");
    }

    #[test]
    fn a_cutscene_stops_the_ropes() {
        let mut scene = Scene::new();
        let rope = scene.tie(&[&[PIN, PIN + Vec2::new(60.0, 0.0)]], &[PIN]);
        scene.wait(10);
        let talk = parse_cutscene_json(r#"{"id": "talk", "duration": 9}"#).unwrap();
        let mut library = scene.app.world_mut().resource_mut::<CutsceneLibrary>();
        library.insert(talk, PathBuf::new());
        scene
            .app
            .world_mut()
            .write_message(PlayCutsceneEvent { id: "talk".into() });
        scene.wait(2);
        assert!(scene.app.world().resource::<CutsceneDirector>().is_active());
        let before = scene.rope(rope).clone();
        scene.wait(30);
        assert_eq!(&before, scene.rope(rope));
    }
}
