//! Small things that fly, hit the level and disappear: debris, parts of a body
//! and drops of a liquid. Drops wet the tiles they hit, and a wet ceiling drips.
//!
//! The library moves them. The game gives debris and wet tiles their pictures and
//! picks the [`Liquid`]: thin water and thick blood differ only in its numbers.

use std::collections::HashMap;
use std::ops::Range;

use bevy::prelude::*;

use crate::physics::{MovingPlatforms, PlatformerBody, SKIN, find_deck, move_against_tiles};
use crate::tilemap::{TileMap, WorldMap};

/// Drops in the air at a time. The bits beyond them are left out.
pub const MAX_DROPS: usize = 1500;

/// Longer frames are cut, so that nothing jumps.
const MAX_DT: f32 = 1.0 / 30.0;

/// The part of its speed along a floor that debris keeps when it bounces.
const FLOOR_GRIP: f32 = 0.65;
/// Debris that leaves a floor slower than this stays there.
const REST_SPEED: f32 = 24.0;
/// A torn part loses a bit after every so many pixels while it is wet.
const BLEED_WAY: f32 = 5.0;

/// Seconds that a whole drop and a bit of it fly at most.
const DROP_LIFE: f32 = 4.0;
const BIT_LIFE: Range<f32> = 0.7..2.0;
/// What a hit leaves of the speed of a drop, and what it takes of its life.
const DROP_BOUNCE: f32 = 0.35;
const DROP_WEAR: f32 = 0.5;
/// The width of a bit in parts of a whole drop.
const BIT_WIDTH: Range<f32> = 0.35..0.7;
/// A falling drop is twice as long as wide at this speed.
const STRETCH_SPEED: f32 = 250.0;
/// Bits take this part of the speed of what they come from.
const BIT_SPEED: f32 = 0.6;

/// How much of a stain shows more after a second.
const SEEP_SPEED: f32 = 0.2;
/// A wet ceiling drips once for so many pixels of its width.
const DRIP_WIDTH: f32 = 8.0;
/// Every drip of a ceiling comes this much later than the one before, up to the
/// longest time.
const DRIP_SLOWER: f32 = 1.2;
const DRIP_SLOWEST: f32 = 4.0;

/// Seconds that a drop swells before it falls.
const SWELL: f32 = 0.6;

/// Numbers that only have to look random. The same start gives the same numbers.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Dice(u32);

impl Dice {
    pub fn new(seed: u32) -> Self {
        Self(seed)
    }

    pub fn roll(&mut self, range: Range<f32>) -> f32 {
        // One step of splitmix32.
        self.0 = self.0.wrapping_add(0x9e37_79b9);
        let mut mix = self.0;
        mix = (mix ^ mix >> 16).wrapping_mul(0x21f0_aaad);
        mix = (mix ^ mix >> 15).wrapping_mul(0x735a_2d97);
        mix ^= mix >> 15;
        range.start + (range.end - range.start) * (mix as f32 / u32::MAX as f32)
    }
}

/// A side of a tile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Side {
    Top,
    Bottom,
    Left,
    Right,
}

impl Side {
    /// The way out of the tile.
    pub fn out(self) -> IVec2 {
        match self {
            Self::Top => IVec2::Y,
            Self::Bottom => IVec2::NEG_Y,
            Self::Left => IVec2::NEG_X,
            Self::Right => IVec2::X,
        }
    }
}

/// Something solid that flies, bounces and disappears. The game draws it.
#[derive(Component, Debug, Clone, PartialEq)]
#[require(Transform)]
pub struct Debris {
    pub velocity: Vec2,
    /// Radians a second.
    pub spin: f32,
    /// Seconds until it disappears.
    pub life: f32,
    /// It shrinks for this long at the end of its life.
    pub shrink: f32,
    /// Half the side of the box that hits the level.
    pub half: f32,
    pub gravity: f32,
    /// The part of its speed that a hit leaves.
    pub bounce: f32,
}

/// Debris with this loses drops on its way, fewer and fewer: a torn part of a body.
#[derive(Component, Debug, Clone, PartialEq)]
pub struct Bleeding {
    pub liquid: Liquid,
    /// From `1.0`, full, to `0.0`.
    pub left: f32,
    /// How much of it runs out in a second.
    pub speed: f32,
    way: f32,
}

impl Bleeding {
    pub fn new(liquid: Liquid, speed: f32) -> Self {
        Self {
            liquid,
            left: 1.0,
            speed,
            way: 0.0,
        }
    }
}

/// How a liquid flies, splashes and sticks.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Liquid {
    pub color: Color,
    /// The width of a whole drop.
    pub width: f32,
    pub gravity: f32,
    /// The part of its speed that a drop loses in a second.
    pub drag: f32,
    /// Bits that fly from a whole drop when it falls on a floor, and their speed.
    pub splash: u32,
    pub splash_speed: f32,
    /// Seconds between the bits that a flying drop leaves behind. A thin liquid
    /// leaves none.
    pub trail: Option<f32>,
    /// How much a whole drop wets a dry side of a tile, up to `1.0`.
    pub soak: f32,
    /// How much of a wet side dries in a second.
    pub drying: f32,
}

impl Liquid {
    /// A whole drop: it splashes, wets the tiles and leaves a trail.
    pub fn drop(self, place: Vec3, velocity: Vec2) -> impl Bundle {
        self.part(place, velocity, self.width, DROP_LIFE, true)
    }

    /// Throws bits to all sides, on top of the speed of what they come from.
    pub fn burst(
        self,
        commands: &mut Commands,
        dice: &mut Dice,
        place: Vec3,
        velocity: Vec2,
        (count, speed): (u32, f32),
    ) {
        for _ in 0..count {
            let way = Vec2::new(dice.roll(-1.0..1.0), dice.roll(-1.0..1.0));
            commands.spawn(self.bit(dice, place, velocity + way * speed));
        }
    }

    fn bit(self, dice: &mut Dice, place: Vec3, velocity: Vec2) -> impl Bundle {
        let width = self.width * dice.roll(BIT_WIDTH);
        self.part(place, velocity, width, dice.roll(BIT_LIFE), false)
    }

    fn part(self, place: Vec3, velocity: Vec2, width: f32, life: f32, whole: bool) -> impl Bundle {
        let drop = LiquidDrop {
            liquid: self,
            velocity,
            width,
            life,
            whole,
            since_bit: 0.0,
        };
        let sprite = Sprite::from_color(self.color, drop.size());
        (drop, sprite, Transform::from_translation(place))
    }
}

/// A drop in the air: [`Liquid::drop`] and [`Liquid::burst`] make them.
#[derive(Component, Debug, Clone, PartialEq)]
pub struct LiquidDrop {
    pub liquid: Liquid,
    pub velocity: Vec2,
    width: f32,
    life: f32,
    whole: bool,
    since_bit: f32,
}

impl LiquidDrop {
    /// Only a whole drop splashes and wets the tiles.
    pub fn is_whole(&self) -> bool {
        self.whole
    }

    fn size(&self) -> Vec2 {
        let long = 1.0 + (self.velocity.y.abs() / STRETCH_SPEED).min(1.5);
        Vec2::new(self.width, self.width * long)
    }
}

/// A whole drop has hit the level, for its sound and its picture.
#[derive(Message, Debug, Clone, Copy, PartialEq)]
pub struct DropLanded {
    pub liquid: Liquid,
    pub at: Vec2,
    pub side: Side,
    /// The tile that gets wet. A deck has none.
    pub cell: Option<IVec2>,
}

/// A wet side of a tile, at the middle of this side. It goes with the tile. The
/// game draws it as far as it is `shown`.
#[derive(Component, Debug, Clone, PartialEq)]
#[require(Transform, Visibility)]
pub struct Stain {
    pub liquid: Liquid,
    pub cell: IVec2,
    pub side: Side,
    /// How wet it is, up to `1.0`.
    pub amount: f32,
    /// The part of `amount` that has come through.
    pub shown: f32,
    /// The time to the next drip of a ceiling, and how much later each one comes.
    wait: f32,
    slower: f32,
}

/// A place where a liquid gathers and drips, like the end of a leaf. It draws the
/// drop that swells there.
#[derive(Component, Debug, Clone, PartialEq)]
#[require(Transform, Sprite)]
pub struct Drip {
    pub liquid: Liquid,
    /// Seconds between two drops.
    pub every: Range<f32>,
    wait: f32,
}

impl Drip {
    pub fn new(liquid: Liquid, every: Range<f32>, dice: &mut Dice) -> Self {
        let wait = dice.roll(0.0..every.end);
        Self {
            liquid,
            every,
            wait,
        }
    }

    /// The next drop falls not later than this.
    pub fn shake(&mut self, seconds: f32) {
        self.wait = self.wait.min(seconds);
    }
}

/// Where a flight ends, and what was in its way.
struct Flight {
    at: Vec2,
    wall: Option<Side>,
    floor: Option<Side>,
    on_deck: bool,
}

/// Moves a box with its middle at `from`. What begins inside of a tile, like the
/// debris of its neighbour, flies out of it.
fn fly(map: &TileMap, decks: &MovingPlatforms, from: Vec2, half: f32, way: Vec2) -> Flight {
    let (low, half) = (Vec2::new(0.0, half), Vec2::splat(half));
    let feet = from - low;
    let mut flight = Flight {
        at: from + way,
        wall: None,
        floor: None,
        on_deck: false,
    };
    if !PlatformerBody::is_aabb_clear(map, feet, half) {
        return flight;
    }
    let (mut at, hit_x, hit_y) = move_against_tiles(feet, half, way, map);
    let falls = way.y < 0.0;
    if hit_x {
        flight.wall = Some(if way.x > 0.0 { Side::Left } else { Side::Right });
    }
    if hit_y {
        flight.floor = Some(if falls { Side::Top } else { Side::Bottom });
    } else if falls && let Some((top, _)) = find_deck(map, decks, at, half, feet.y) {
        at.y = top + SKIN;
        flight.floor = Some(Side::Top);
        flight.on_deck = true;
    }
    flight.at = at + low;
    flight
}

pub(crate) fn move_debris(
    mut commands: Commands,
    time: Res<Time>,
    world: Option<Res<WorldMap>>,
    decks: Res<MovingPlatforms>,
    mut dice: Local<Dice>,
    mut debris: Query<(Entity, &mut Debris, Option<&mut Bleeding>, &mut Transform)>,
) {
    let Some(world) = world else {
        return;
    };
    let dt = time.delta_secs().min(MAX_DT);
    for (entity, mut debris, bleeding, mut transform) in &mut debris {
        debris.life -= dt;
        if debris.life <= 0.0 {
            commands.entity(entity).despawn();
            continue;
        }
        debris.velocity.y -= debris.gravity * dt;
        let from = transform.translation.truncate();
        let way = debris.velocity * dt;
        let flight = fly(&world.tilemap, &decks, from, debris.half, way);
        if flight.wall.is_some() {
            debris.velocity.x *= -debris.bounce;
        }
        if flight.floor.is_some() {
            debris.velocity.x *= FLOOR_GRIP;
            debris.velocity.y *= -debris.bounce;
            debris.spin *= FLOOR_GRIP;
            if debris.velocity.y.abs() < REST_SPEED {
                (debris.velocity.y, debris.spin) = (0.0, 0.0);
            }
        }
        transform.translation = flight.at.extend(transform.translation.z);
        transform.rotate_z(debris.spin * dt);
        let left = (debris.life / debris.shrink).min(1.0);
        transform.scale = Vec2::splat(left).extend(1.0);

        let Some(mut bleeding) = bleeding else {
            continue;
        };
        bleeding.way += flight.at.distance(from) * bleeding.left;
        bleeding.left = (bleeding.left - bleeding.speed * dt).max(0.0);
        while bleeding.way >= BLEED_WAY {
            bleeding.way -= BLEED_WAY;
            let speed = debris.velocity * BIT_SPEED;
            commands.spawn(bleeding.liquid.bit(&mut dice, transform.translation, speed));
        }
    }
}

pub(crate) fn move_drops(
    mut commands: Commands,
    time: Res<Time>,
    world: Option<Res<WorldMap>>,
    decks: Res<MovingPlatforms>,
    mut dice: Local<Dice>,
    mut landed: MessageWriter<DropLanded>,
    mut drops: Query<(Entity, &mut LiquidDrop, &mut Transform, &mut Sprite)>,
) {
    let Some(world) = world else {
        return;
    };
    let map = &world.tilemap;
    let dt = time.delta_secs().min(MAX_DT);
    let mut room = MAX_DROPS.saturating_sub(drops.iter().len()) as u32;
    for (number, (entity, mut drop, mut transform, mut sprite)) in drops.iter_mut().enumerate() {
        let liquid = drop.liquid;
        drop.life -= dt;
        drop.velocity *= 1.0 - (liquid.drag * dt).min(1.0);
        drop.velocity.y -= liquid.gravity * dt;
        let from = transform.translation.truncate();
        let half = drop.width * 0.5;
        let flight = fly(map, &decks, from, half, drop.velocity * dt);
        let place = flight.at.extend(transform.translation.z);
        for side in [flight.wall, flight.floor].into_iter().flatten() {
            if drop.whole {
                let out = side.out().as_vec2();
                let beyond = map.world_to_cell(flight.at - out * (half + 2.0 * SKIN));
                landed.write(DropLanded {
                    liquid,
                    at: flight.at - out * half,
                    side,
                    cell: (!flight.on_deck || Some(side) == flight.wall).then_some(beyond),
                });
            }
            let back = 1.0 - 2.0 * side.out().as_vec2().abs();
            drop.velocity *= back * DROP_BOUNCE;
            drop.life -= DROP_WEAR;
        }
        if drop.whole && flight.floor == Some(Side::Top) {
            let count = liquid.splash.min(room);
            room -= count;
            for _ in 0..count {
                let way = Vec2::new(dice.roll(-1.0..1.0), dice.roll(0.4..1.0));
                commands.spawn(liquid.bit(&mut dice, place, way * liquid.splash_speed));
            }
            drop.life = 0.0;
        }
        if drop.life <= 0.0 || flight.at.y < 0.0 || number >= MAX_DROPS {
            commands.entity(entity).despawn();
            continue;
        }
        transform.translation = place;
        sprite.custom_size = Some(drop.size());

        let Some(pause) = liquid.trail.filter(|_| drop.whole) else {
            continue;
        };
        drop.since_bit += dt;
        if drop.since_bit >= pause && room > 0 {
            room -= 1;
            drop.since_bit = 0.0;
            commands.spawn(liquid.bit(&mut dice, place, drop.velocity * BIT_SPEED));
        }
    }
}

pub(crate) fn wet_tiles(
    mut commands: Commands,
    world: Option<Res<WorldMap>>,
    mut landed: MessageReader<DropLanded>,
    mut dice: Local<Dice>,
    mut stains: Query<&mut Stain>,
) {
    let Some(world) = world.filter(|_| !landed.is_empty()) else {
        landed.clear();
        return;
    };
    let map = &world.tilemap;
    let mut old: HashMap<_, _> = stains
        .iter_mut()
        .map(|stain| ((stain.cell, stain.side), stain))
        .collect();
    let mut new = HashMap::<_, Stain>::new();
    for drop in landed.read() {
        let Some(cell) = drop.cell.filter(|&cell| is_open(map, cell, drop.side)) else {
            continue;
        };
        let key = (cell, drop.side);
        if let Some(stain) = old.get_mut(&key) {
            stain.soak(drop.liquid);
            continue;
        }
        new.entry(key)
            .or_insert_with(|| Stain {
                liquid: drop.liquid,
                cell,
                side: drop.side,
                amount: 0.0,
                shown: 0.0,
                wait: next_drip(map, &mut dice, 0.0),
                slower: 0.0,
            })
            .soak(drop.liquid);
    }
    for stain in new.into_values() {
        let middle =
            (stain.cell.as_vec2() + 0.5 + stain.side.out().as_vec2() * 0.5) * map.tile_size;
        commands.spawn((stain, Transform::from_translation(middle.extend(0.0))));
    }
}

/// Narrow tiles drip less often, so that a ceiling drips alike with all sizes.
fn next_drip(map: &TileMap, dice: &mut Dice, slower: f32) -> f32 {
    (dice.roll(0.2..1.2) + slower) * DRIP_WIDTH / map.tile_size
}

fn is_open(map: &TileMap, cell: IVec2, side: Side) -> bool {
    let beside = cell + side.out();
    map.is_solid(cell.x as isize, cell.y as isize)
        && !map.is_solid(beside.x as isize, beside.y as isize)
}

impl Stain {
    fn soak(&mut self, liquid: Liquid) {
        self.amount = (self.amount + liquid.soak * (1.0 - 0.7 * self.amount)).min(1.0);
    }
}

pub(crate) fn work_stains(
    mut commands: Commands,
    time: Res<Time>,
    world: Option<Res<WorldMap>>,
    mut dice: Local<Dice>,
    mut stains: Query<(Entity, &mut Stain, &Transform)>,
) {
    let Some(world) = world else {
        return;
    };
    let dt = time.delta_secs().min(MAX_DT);
    for (entity, mut stain, transform) in &mut stains {
        stain.amount -= stain.liquid.drying * dt;
        if stain.amount <= 0.0 || !is_open(&world.tilemap, stain.cell, stain.side) {
            commands.entity(entity).despawn();
            continue;
        }
        stain.shown = (stain.shown + SEEP_SPEED * dt).min(stain.amount);
        if stain.side != Side::Bottom {
            continue;
        }
        stain.wait -= dt;
        if stain.wait <= 0.0 {
            stain.slower = (stain.slower + DRIP_SLOWER).min(DRIP_SLOWEST);
            stain.wait = next_drip(&world.tilemap, &mut dice, stain.slower);
            let below = Vec3::NEG_Y * (0.5 * stain.liquid.width + 2.0 * SKIN);
            let place = transform.translation + below;
            commands.spawn(stain.liquid.drop(place, Vec2::ZERO));
        }
    }
}

pub(crate) fn work_drips(
    mut commands: Commands,
    time: Res<Time>,
    mut dice: Local<Dice>,
    mut drips: Query<(&mut Drip, &Transform, &mut Sprite)>,
) {
    let dt = time.delta_secs().min(MAX_DT);
    for (mut drip, transform, mut sprite) in &mut drips {
        drip.wait -= dt;
        if drip.wait <= 0.0 {
            let (liquid, every) = (drip.liquid, drip.every.clone());
            commands.spawn(liquid.drop(transform.translation, Vec2::ZERO));
            drip.wait = dice.roll(every);
        }
        let grown = (1.0 - drip.wait / SWELL).max(0.0);
        let size = Some(Vec2::splat(drip.liquid.width * grown));
        if sprite.custom_size != size {
            sprite.custom_size = size;
            sprite.color = drip.liquid.color;
        }
    }
}

/// Picks a subset of `places` in random order so that no two chosen points are
/// closer than `min_distance`.
pub fn spread_points(places: &[Vec2], min_distance: f32, dice: &mut Dice) -> Vec<bool> {
    let mut order: Vec<_> = (0..places.len())
        .map(|index| (dice.roll(0.0..1.0), index))
        .collect();
    order.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut picked = vec![false; places.len()];
    for (_, index) in order {
        let is_near = |(place, &is_picked): (&Vec2, &bool)| {
            is_picked && place.distance(places[index]) < min_distance
        };
        picked[index] = !places.iter().zip(&picked).any(is_near);
    }
    picked
}

/// Finds narrow hanging tips in a 2D opacity mask (`is_drawn(x, y)`): at most
/// `tip_width` pixels wide, at least `length` pixels tall above, clear on both
/// sides, and with at least `clearance` empty pixels directly beneath.
pub fn hanging_tips(
    width: usize,
    height: usize,
    is_drawn: impl Fn(i32, i32) -> bool,
    tip_width: i32,
    length: i32,
    clearance: i32,
) -> Vec<IVec2> {
    let mut ends = Vec::new();
    for y in length..height as i32 - clearance {
        let mut x = 0;
        while x < width as i32 {
            let from = x;
            while is_drawn(x, y) && !is_drawn(x, y + 1) {
                x += 1;
            }
            let span = x - from;
            x += 1;
            if !(1..=tip_width).contains(&span) {
                continue;
            }
            let (left, middle, right) = (from - 3, from + (span - 1) / 2, from + span + 2);
            let hangs = (1..length).all(|up| (left + 2..right - 1).any(|x| is_drawn(x, y - up)));
            let alone =
                (0..length / 2).all(|up| !is_drawn(left, y - up) && !is_drawn(right, y - up));
            let is_last = (left + 2..right - 1).all(|x| !is_drawn(x, y + 1));
            let is_free = is_last && (1..=clearance).all(|down| !is_drawn(middle, y + down));
            if hangs && alone && is_free {
                ends.push(IVec2::new(middle, y));
            }
        }
    }
    ends
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use bevy::time::TimeUpdateStrategy;

    use super::*;
    use crate::PlatformerCorePlugin;
    use crate::physics::MovingPlatform;
    use crate::tilemap::TileKind;

    const TS: f32 = 16.0;
    const FRAME: f32 = 1.0 / 60.0;

    const WATER: Liquid = Liquid {
        color: Color::WHITE,
        width: 2.0,
        gravity: 400.0,
        drag: 0.5,
        splash: 4,
        splash_speed: 60.0,
        trail: None,
        soak: 0.2,
        drying: 0.0,
    };

    struct Scene {
        app: App,
    }

    impl Scene {
        /// Rows from top to bottom: `#` solid, `-` one-way.
        fn new(rows: &[&str]) -> Self {
            let mut tilemap = TileMap::new(rows[0].len(), rows.len(), TS);
            for (row, line) in rows.iter().rev().enumerate() {
                for (col, symbol) in line.chars().enumerate() {
                    let kind = match symbol {
                        '#' => TileKind::Solid,
                        '-' => TileKind::OneWay,
                        _ => TileKind::Empty,
                    };
                    tilemap.set(col, row, kind);
                }
            }
            let mut app = App::new();
            let frame = Duration::from_secs_f32(FRAME);
            app.add_plugins((MinimalPlugins, PlatformerCorePlugin))
                .insert_resource(TimeUpdateStrategy::ManualDuration(frame))
                .insert_resource(WorldMap {
                    tile_size: TS,
                    tilemap,
                    rooms: Vec::new(),
                    layers: Vec::new(),
                    tilesets: Vec::new(),
                    entities: Vec::new(),
                    triggers: Vec::new(),
                    source_dir: "".into(),
                    dependencies: Vec::new(),
                });
            app.update();
            Self { app }
        }

        /// A room of 8x8 tiles with walls, a floor and a ceiling.
        fn room() -> Self {
            let open = "#......#";
            Self::new(&["########", open, open, open, open, open, open, "########"])
        }

        fn run(&mut self, seconds: f32) {
            for _ in 0..(seconds / FRAME).round() as u32 {
                self.app.update();
            }
        }

        fn spawn(&mut self, bundle: impl Bundle) -> Entity {
            self.app.world_mut().spawn(bundle).id()
        }

        fn drop(&mut self, liquid: Liquid, at: (f32, f32), velocity: (f32, f32)) {
            let place = Vec2::from(at).extend(5.0);
            self.spawn(liquid.drop(place, velocity.into()));
        }

        fn get<T: Component>(&self, entity: Entity) -> &T {
            self.app.world().get(entity).unwrap()
        }

        fn height(&self, entity: Entity) -> f32 {
            self.get::<Transform>(entity).translation.y
        }

        fn all<T: Component + Clone>(&mut self) -> Vec<T> {
            let world = self.app.world_mut();
            world.query::<&T>().iter(world).cloned().collect()
        }

        /// Whole drops and bits in the air.
        fn drops(&mut self) -> (usize, usize) {
            let drops = self.all::<LiquidDrop>();
            let whole = drops.iter().filter(|drop| drop.is_whole()).count();
            (whole, drops.len() - whole)
        }

        fn landed(&mut self) -> Vec<DropLanded> {
            let mut landed = self.app.world_mut().resource_mut::<Messages<DropLanded>>();
            landed.drain().collect()
        }
    }

    fn debris(velocity: (f32, f32)) -> Debris {
        Debris {
            velocity: velocity.into(),
            spin: 3.0,
            life: 10.0,
            shrink: 0.5,
            half: 2.0,
            gravity: 600.0,
            bounce: 0.5,
        }
    }

    #[test]
    fn dice_stay_in_their_range_and_repeat() {
        let rolls = |seed| {
            let mut dice = Dice::new(seed);
            Vec::from_iter((0..100).map(|_| dice.roll(-3.0..5.0)))
        };
        assert_eq!(rolls(7), rolls(7));
        assert_ne!(rolls(7), rolls(8));
        assert!(rolls(7).iter().all(|roll| (-3.0..=5.0).contains(roll)));
        assert!(rolls(7).iter().any(|&roll| roll < -1.0));
        assert!(rolls(7).iter().any(|&roll| roll > 3.0));
    }

    #[test]
    fn debris_bounces_lower_and_lower_and_comes_to_rest() {
        let mut scene = Scene::room();
        let piece = scene.spawn((debris((20.0, 0.0)), Transform::from_xyz(40.0, 80.0, 3.0)));
        let mut tops = vec![];
        let mut last = [80.0; 2];
        for _ in 0..180 {
            scene.run(FRAME);
            let y = scene.height(piece);
            if last[0] < last[1] && y < last[1] {
                tops.push(last[1]);
            }
            last = [last[1], y];
        }
        assert!(tops.len() > 1 && tops[0] < 80.0, "{tops:?}");
        assert!(tops.windows(2).all(|pair| pair[1] < pair[0]), "{tops:?}");
        let rest = scene.get::<Debris>(piece);
        assert_eq!((rest.velocity.y, rest.spin), (0.0, 0.0));
        assert!((scene.height(piece) - (TS + 2.0)).abs() < 0.1);
        assert_eq!(scene.get::<Transform>(piece).translation.z, 3.0);
    }

    #[test]
    fn debris_flies_out_of_the_tile_it_begins_in() {
        let mut scene = Scene::room();
        let place = Transform::from_xyz(40.0, 10.0, 0.0);
        let piece = scene.spawn((debris((0.0, 250.0)), place));
        scene.run(0.2);
        assert!(scene.height(piece) > TS + 10.0);
        scene.run(3.0);
        assert!((scene.height(piece) - (TS + 2.0)).abs() < 0.1);
    }

    #[test]
    fn debris_lies_on_decks() {
        let mut scene = Scene::new(&["........", "........", "----....", "........", "########"]);
        let decks = [("lift", 80.0, 120.0, 40.0)].map(|(id, min_x, max_x, top)| MovingPlatform {
            id: id.into(),
            min_x,
            max_x,
            prev_top_y: top,
            cur_top_y: top,
            delta: default(),
        });
        scene
            .app
            .world_mut()
            .resource_mut::<MovingPlatforms>()
            .platforms = decks.into();
        for (x, floor) in [(30.0, 3.0 * TS), (100.0, 40.0), (70.0, TS)] {
            let place = Transform::from_xyz(x, 75.0, 0.0);
            let piece = scene.spawn((debris((0.0, 0.0)), place));
            scene.run(3.0);
            let y = scene.height(piece);
            assert!((y - (floor + 2.0)).abs() < 0.1, "{x}: {y}");
        }
    }

    #[test]
    fn debris_shrinks_and_disappears() {
        let mut scene = Scene::room();
        let piece = Debris {
            life: 1.0,
            ..debris((0.0, 0.0))
        };
        let piece = scene.spawn((piece, Transform::from_xyz(40.0, 40.0, 0.0)));
        scene.run(0.4);
        assert_eq!(scene.get::<Transform>(piece).scale.x, 1.0);
        scene.run(0.4);
        let scale = scene.get::<Transform>(piece).scale.x;
        assert!((0.3..0.5).contains(&scale), "{scale}");
        scene.run(0.3);
        assert!(scene.app.world().get_entity(piece).is_err());
    }

    #[test]
    fn a_torn_part_bleeds_until_it_is_dry() {
        let mut scene = Scene::room();
        let part = Debris {
            gravity: 0.0,
            bounce: 1.0,
            ..debris((150.0, 0.0))
        };
        let part = (part, Bleeding::new(WATER, 2.0));
        let part = scene.spawn((part, Transform::from_xyz(30.0, 70.0, 4.0)));
        scene.run(0.2);
        let early = scene.drops().1;
        assert!(early > 2, "{early}");
        scene.run(0.4);
        assert_eq!(scene.get::<Bleeding>(part).left, 0.0);
        scene.run(2.5);
        assert_eq!(scene.drops(), (0, 0));
    }

    #[test]
    fn a_drop_splashes_on_the_floor_and_wets_it() {
        let mut scene = Scene::room();
        scene.drop(WATER, (40.0, 60.0), (0.0, 0.0));
        scene.run(0.3);
        assert_eq!(scene.drops(), (1, 0));
        scene.run(0.25);
        assert_eq!(scene.drops(), (0, 4));
        scene.run(3.0);
        assert_eq!(scene.drops(), (0, 0));
        let stains = scene.all::<Stain>();
        assert_eq!(stains.len(), 1);
        let stain = &stains[0];
        assert_eq!((stain.cell, stain.side), (IVec2::new(2, 0), Side::Top));
        assert_eq!(stain.amount, WATER.soak);
    }

    #[test]
    fn a_drop_wets_the_side_it_hits() {
        for (velocity, cell, side) in [
            ((300.0, 0.0), (7, 4), Side::Left),
            ((-300.0, 0.0), (0, 4), Side::Right),
            ((0.0, 400.0), (4, 7), Side::Bottom),
        ] {
            let mut scene = Scene::room();
            let floating = Liquid {
                gravity: 0.0,
                ..WATER
            };
            scene.drop(floating, (70.0, 72.0), velocity);
            let mut landed = vec![];
            while landed.is_empty() {
                scene.run(FRAME);
                landed = scene.landed();
            }
            assert_eq!(landed[0].side, side);
            assert_eq!(landed[0].cell, Some(IVec2::from(cell)));
            // It goes on, slower, and does not burst.
            assert_eq!(scene.drops(), (1, 0));
        }
    }

    #[test]
    fn a_drop_splashes_on_a_deck_and_wets_nothing() {
        let mut scene = Scene::new(&["....", "....", "----", "....", "####"]);
        scene.drop(WATER, (30.0, 70.0), (0.0, 0.0));
        let mut landed = vec![];
        while landed.is_empty() {
            scene.run(FRAME);
            landed = scene.landed();
        }
        assert_eq!((landed[0].side, landed[0].cell), (Side::Top, None));
        assert!((landed[0].at.y - 3.0 * TS).abs() < 0.2);
        scene.run(2.0);
        assert!(scene.all::<Stain>().is_empty());
    }

    #[test]
    fn only_a_thick_drop_leaves_a_trail() {
        for (trail, bits) in [(None, 0), (Some(0.05), 6)] {
            let mut scene = Scene::room();
            scene.drop(Liquid { trail, ..WATER }, (40.0, 100.0), (0.0, 0.0));
            scene.run(0.3);
            assert_eq!(scene.drops(), (1, bits), "{trail:?}");
        }
    }

    #[test]
    fn a_stain_soaks_seeps_and_dries() {
        let mut scene = Scene::room();
        let dries = Liquid {
            drying: 0.05,
            ..WATER
        };
        let mut amounts = vec![];
        for _ in 0..12 {
            scene.drop(dries, (40.0, 20.0), (0.0, 0.0));
            scene.run(0.2);
            amounts.push(scene.all::<Stain>()[0].amount);
        }
        assert!(amounts[1] - amounts[0] > amounts[11] - amounts[10]);
        assert!(amounts[11] > 0.7 && amounts[11] <= 1.0, "{amounts:?}");
        let shown = scene.all::<Stain>()[0].shown;
        assert!(shown > 0.0 && shown < amounts[11]);
        scene.run(3.0);
        let stain = &scene.all::<Stain>()[0];
        assert!(stain.amount < amounts[11] && stain.shown <= stain.amount);
        scene.run(20.0);
        assert!(scene.all::<Stain>().is_empty());
    }

    #[test]
    fn a_stain_goes_with_its_tile() {
        let mut scene = Scene::room();
        scene.drop(WATER, (40.0, 30.0), (0.0, 0.0));
        scene.run(1.0);
        assert_eq!(scene.all::<Stain>().len(), 1);
        let mut world = scene.app.world_mut().resource_mut::<WorldMap>();
        world.tilemap.set(2, 0, TileKind::Empty);
        scene.run(FRAME);
        assert!(scene.all::<Stain>().is_empty());
    }

    #[test]
    fn a_wet_ceiling_drips_less_and_less() {
        let mut scene = Scene::room();
        scene.drop(WATER, (40.0, 100.0), (0.0, 300.0));
        let mut falls = vec![];
        let mut before = 1;
        for frame in 0..(20.0 / FRAME) as u32 {
            scene.run(FRAME);
            let now = scene.drops().0;
            if now > before {
                falls.push(frame as f32 * FRAME);
            }
            before = now;
        }
        let pauses = Vec::from_iter(falls.windows(2).map(|pair| pair[1] - pair[0]));
        assert!(pauses.len() >= 5, "{pauses:?}");
        assert!((0.6..1.3).contains(&pauses[0]), "{pauses:?}");
        assert!((2.0..2.7).contains(&pauses[4]), "{pauses:?}");
    }

    #[test]
    fn a_ceiling_drips_alike_with_all_sizes_of_tiles() {
        let pause = |size| next_drip(&TileMap::new(1, 1, size), &mut Dice::new(3), 1.0);
        assert!((pause(2.0) - 8.0 * pause(16.0)).abs() < 1e-3);
    }

    #[test]
    fn a_place_drips_again_and_again() {
        let mut scene = Scene::room();
        let mut drip = Drip::new(WATER, 2.0..2.5, &mut Dice::default());
        drip.wait = 1.0;
        let place = Transform::from_xyz(60.0, 100.0, 1.0);
        let drip = scene.spawn((drip, place));
        let width = |scene: &Scene| scene.get::<Sprite>(drip).custom_size.unwrap().x;
        scene.run(0.3);
        assert_eq!(width(&scene), 0.0);
        scene.run(0.6);
        assert!((1.2..2.0).contains(&width(&scene)));
        assert_eq!(scene.drops(), (0, 0));
        scene.run(0.2);
        assert_eq!((width(&scene), scene.drops()), (0.0, (1, 0)));
        scene.run(2.5);
        assert_eq!(scene.drops().0, 1);
        scene.run(0.7);
        assert_eq!(scene.drops().0, 0);

        let world = scene.app.world_mut();
        world.get_mut::<Drip>(drip).unwrap().shake(0.1);
        scene.run(0.15);
        assert_eq!(scene.drops().0, 1);
    }

    #[test]
    fn the_air_holds_only_so_many_drops() {
        let mut scene = Scene::room();
        for _ in 0..MAX_DROPS + 50 {
            scene.drop(WATER, (40.0, 60.0), (0.0, 0.0));
        }
        scene.run(FRAME);
        let (whole, bits) = scene.drops();
        assert_eq!(whole + bits, MAX_DROPS);
        // They all splash at once.
        scene.run(0.6);
        let (whole, bits) = scene.drops();
        assert!(whole + bits <= MAX_DROPS, "{whole} {bits}");
    }
}
