//! Destructible 2D pixel-and-tile worlds: uneven holes punched simultaneously in
//! a [`TileMap`] and its RGBA scene textures, indestructible steel frames, detached
//! pixel-island collapse, bouncing debris chips and RLE save/load serialization.

use std::collections::BTreeMap;
use std::ops::Range;

use bevy::prelude::*;

use crate::assets::{Pixel, image_pixels};
use crate::json::JsonValue;
use crate::particles::{Debris, Dice};
use crate::tilemap::{TileHit, TileKind, TileMap, WorldMap};

/// Parameters controlling hole shape, edge tinting, island detachment and debris chips.
#[derive(Resource, Debug, Clone)]
pub struct DestructConfig {
    /// RGB colour painted onto newly exposed hole edges.
    pub edge_color: [u8; 3],
    /// Amplitude of the wavy edge perturbation.
    pub rough: f32,
    /// Pixel pieces with at least this many connected pixels stay anchored as part of
    /// the main level instead of detaching.
    pub held_pixels: usize,
    /// Margin (in pixels) around a tile cell checked when deciding whether its visual
    /// floor is gone.
    pub picture_near: f32,
    /// Extra inflation around a torn area when scanning for newly bare floor cells.
    pub bare_floor: f32,
    /// Side length of each flying pixel chip in world pixels.
    pub chip_size: usize,
    pub chip_z: f32,
    pub chip_half: f32,
    /// Maximum chips spawned for `[direct hole, detached loose pieces]`.
    pub most_chips: [usize; 2],
    pub chip_gravity: f32,
    pub chip_life: Range<f32>,
    /// Final lifetime fraction over which chips shrink out.
    pub chip_end: f32,
    pub chip_bounce: f32,
}

impl Default for DestructConfig {
    fn default() -> Self {
        Self {
            edge_color: [34, 34, 0],
            rough: 0.16,
            held_pixels: 12_000,
            picture_near: 4.0,
            bare_floor: 16.0,
            chip_size: 5,
            chip_z: 21.0,
            chip_half: 1.5,
            most_chips: [26, 80],
            chip_gravity: 620.0,
            chip_life: 0.5..1.1,
            chip_end: 0.2,
            chip_bounce: 0.35,
        }
    }
}

/// Geometry of a shot-carved hole used by [`Blast::from_hit`].
#[derive(Debug, Clone, Copy)]
pub struct BlastShape {
    /// Half-width across the direction of the shot.
    pub half_across: f32,
    /// Penetration depth into a vertical wall.
    pub depth: f32,
    /// Visual thickness of a floor slab below its surface.
    pub log: f32,
    /// Grass/foliage thickness above a floor surface.
    pub grass: f32,
    /// Wall remnant shorter than this above the floor below is also cleared so a body
    /// can walk through.
    pub sill: f32,
    /// Distance before the hit point where the hole begins.
    pub lip: f32,
    /// Edge roughness passed to [`Blast::rough`].
    pub rough: f32,
}

/// Indestructible regions (machine frames, level ceiling) and beam anchor corners.
#[derive(Resource, Debug, Default, Clone)]
pub struct Steel {
    pub areas: Vec<Rect>,
    /// Top-left corners where structural beam artwork may be stamped under the scene.
    pub beams: Vec<Vec2>,
}

impl Steel {
    pub fn holds(&self, point: Vec2) -> bool {
        self.areas.iter().any(|area| area.contains(point))
    }
}

/// Bridge/platform deck rectangles whose collision cells should not be cleared just
/// because the background scene has no pixels behind them.
#[derive(Resource, Debug, Default, Clone)]
pub struct Decks(pub Vec<Rect>);

/// An uneven hole punched into the world.
#[derive(Message, Debug, Clone, Copy, PartialEq)]
pub struct Blast {
    pub area: Rect,
    /// Wall holes stop above this Y coordinate.
    pub floor: f32,
    /// Origin point of the impact (used to fling chips outward).
    pub from: Vec2,
    pub rough: f32,
}

impl Blast {
    /// Constructs a wall or floor blast from a [`TileHit`] and travel `direction`.
    /// `floor_below` returns the floor height beneath `hit.point.y` for wall hits.
    pub fn from_hit(
        map: &TileMap,
        hit: TileHit,
        direction: Vec2,
        shape: BlastShape,
        floor_below: impl FnOnce(f32) -> f32,
    ) -> Self {
        let Vec2 { x, y } = hit.point;
        if hit.wall {
            let side = direction.x.signum();
            let floor = floor_below(y);
            let low = y - shape.half_across;
            let bottom = if low - floor < shape.sill {
                floor - shape.sill
            } else {
                low
            };
            return Self {
                area: Rect::from_corners(
                    Vec2::new(x - side * shape.lip, bottom),
                    Vec2::new(x + side * shape.depth, y + shape.half_across),
                ),
                floor,
                from: hit.point,
                rough: shape.rough,
            };
        }
        let from_below = direction.y > 0.0;
        let slab = (0..3)
            .map(|step| y + step as f32 * map.tile_size)
            .find(|&above| !map.solid_at(Vec2::new(x, above + 0.5 * map.tile_size)));
        let (bottom, top) = match slab {
            Some(top) if from_below => (top - shape.log, top + shape.grass),
            _ if from_below => (y - shape.lip, y + shape.log),
            _ => (y - shape.log, y + shape.grass),
        };
        Self {
            area: Rect::new(x - shape.half_across, bottom, x + shape.half_across, top),
            floor: f32::NEG_INFINITY,
            from: hit.point,
            rough: shape.rough,
        }
    }

    /// Whether `point` lies on the 1-pixel outer rim of this hole.
    pub fn is_edge(&self, point: Vec2) -> bool {
        let steps = [Vec2::X, Vec2::NEG_X, Vec2::Y, Vec2::NEG_Y];
        !self.contains(point) && steps.iter().any(|&step| self.contains(point + step))
    }

    pub fn contains(&self, point: Vec2) -> bool {
        let from = (point - self.area.center()) / self.area.half_size();
        let turn = from.to_angle();
        let seed = self.area.min.x + self.area.min.y;
        let wave = (5.0 * turn + seed).sin() + (11.0 * turn + 2.0 * seed).sin();
        from.x.powi(4) + from.y.powi(4) < 1.0 + self.rough * wave && point.y > self.floor
    }

    pub fn from(&self) -> Vec2 {
        self.from
    }

    /// Bounding rectangle covering the hole and its wavy edge.
    pub fn reach(&self) -> Rect {
        self.area.inflate(4.0)
    }

    /// Clears every non-steel solid cell inside this blast from `map`.
    pub fn break_cells(&self, map: &mut TileMap, steel: &Steel) {
        let reach = self.reach();
        let from = map.world_to_cell(reach.min).max(IVec2::ZERO);
        let to = map.world_to_cell(reach.max);
        for row in from.y..=to.y {
            for col in from.x..=to.x {
                let middle = (Vec2::new(col as f32, row as f32) + 0.5) * map.tile_size;
                if self.contains(middle) && !steel.holds(middle) {
                    map.set(col as usize, row as usize, TileKind::Empty);
                }
            }
        }
    }
}

/// Read-only view over a top-left-origin RGBA scene pixel buffer.
pub struct Scene<'a> {
    pub width: usize,
    pub pixels: &'a [Pixel],
}

impl Scene<'_> {
    pub fn height(&self) -> usize {
        self.pixels.len() / self.width
    }

    /// Returns `true` if `pixel` is inside the scene and has non-zero alpha.
    pub fn is_drawn(&self, pixel: IVec2) -> bool {
        let inside = (0..self.width as i32).contains(&pixel.x) && pixel.y >= 0;
        let at = inside.then(|| pixel.y as usize * self.width + pixel.x as usize);
        at.and_then(|at| self.pixels.get(at))
            .is_some_and(|pixel| pixel[3] > 0)
    }

    /// Top-left pixel coordinate corresponding to world `point`.
    pub fn pixel_at(&self, point: Vec2) -> IVec2 {
        let (x, y) = (point.x.floor() as i32, point.y.floor() as i32);
        IVec2::new(x, self.height() as i32 - 1 - y)
    }

    /// World position of the center of `pixel`.
    pub fn point_of(&self, pixel: IVec2) -> Vec2 {
        Vec2::new(pixel.x as f32, (self.height() as i32 - 1 - pixel.y) as f32) + 0.5
    }
}

/// Destructible scene layers and steel/edge masks owned by the level.
#[derive(Resource)]
pub struct Pictures {
    /// Current opaque/transparent pixels of the combined scene.
    pub scene: Vec<Pixel>,
    pub width: usize,
    /// Background scene layer (without separately animated cutouts).
    pub base: Handle<Image>,
    /// Foreground scene layer drawn in front of characters.
    pub front: Handle<Image>,
    /// Per-pixel mask of indestructible steel.
    pub steel: Vec<bool>,
    /// Per-pixel mask of freshly torn hole edges.
    pub edge: Vec<bool>,
    /// Unmodified combined scene image used as source art for flying chips.
    pub whole: Handle<Image>,
    /// RGB colour painted onto torn edges.
    pub edge_color: [u8; 3],
}

impl Pictures {
    pub fn scene(&self) -> Scene<'_> {
        Scene {
            width: self.width,
            pixels: &self.scene,
        }
    }

    pub fn height(&self) -> usize {
        self.scene.len() / self.width
    }

    /// Returns `true` if any scene or steel pixel remains within `reach` pixels of `point`.
    pub fn holds(&self, point: Vec2, reach: f32) -> bool {
        let scene = self.scene();
        let middle = scene.pixel_at(point);
        let reach = reach as i32;
        let mut around =
            (-reach..=reach).flat_map(|y| (-reach..=reach).map(move |x| middle + IVec2::new(x, y)));
        around.any(|pixel| {
            let at = pixel.y * self.width as i32 + pixel.x;
            scene.is_drawn(pixel) || self.steel.get(at as usize).is_some_and(|&steel| steel)
        })
    }

    /// Mirrors holes and edges from `self.scene` within world `area` into a sub-picture
    /// whose top-left pixel in the scene is `corner`. Calls `clear(index)` for each
    /// pixel removed.
    pub fn tear(
        &self,
        area: Rect,
        corner: IVec2,
        (width, picture): (usize, &mut [Pixel]),
        mut clear: impl FnMut(usize),
    ) {
        let scene = self.scene();
        let end = corner + IVec2::new(width as i32, (picture.len() / width) as i32);
        let from = scene.pixel_at(Vec2::new(area.min.x, area.max.y));
        let to = scene.pixel_at(Vec2::new(area.max.x, area.min.y)) + 1;
        let (from, to) = (from.max(corner), to.min(end));
        for y in from.y..to.y {
            for x in from.x..to.x {
                let pixel = IVec2::new(x, y);
                let place = pixel - corner;
                let at = place.y as usize * width + place.x as usize;
                if !scene.is_drawn(pixel) {
                    picture[at] = [0; 4];
                    clear(at);
                } else if picture[at][3] > 0 && self.edge[y as usize * self.width + x as usize] {
                    picture[at][..3].copy_from_slice(&self.edge_color);
                }
            }
        }
    }

    /// Returns `[scene, base, front]` pixel copies for testing.
    pub fn layers(&self, images: &Assets<Image>) -> [Vec<Pixel>; 3] {
        let layer = |handle| image_pixels(images.get(handle).unwrap()).unwrap().to_vec();
        [self.scene.clone(), layer(&self.base), layer(&self.front)]
    }

    fn edit<'a>(&'a mut self, front: &'a mut [Pixel]) -> TearBuffer<'a> {
        TearBuffer {
            width: self.width,
            height: self.scene.len() / self.width,
            scene: &mut self.scene,
            front,
            steel: &self.steel,
            edge: &mut self.edge,
            edge_color: self.edge_color,
        }
    }
}

/// Emitted after a [`Blast`] (or load) tears pixels out of [`Pictures`].
#[derive(Message, Debug, Clone)]
pub struct Torn {
    pub from: Vec2,
    pub area: Rect,
    /// Pixels removed directly by the blast.
    pub gone: Vec<UVec2>,
    /// Surrounding pixels that detached because nothing held them.
    pub loose: Vec<UVec2>,
    /// Height of the scene in pixels (for converting top-left pixels to world Y).
    pub scene_height: f32,
}

impl Torn {
    /// Returns `true` if any removed or detached pixel lies within `reach` of `point`.
    pub fn takes(&self, point: Vec2, reach: f32) -> bool {
        let mut taken = self.gone.iter().chain(&self.loose);
        taken.any(|pixel| {
            let place = Vec2::new(pixel.x as f32, self.scene_height - pixel.y as f32);
            place.distance(point) <= reach
        })
    }
}

/// Internal pixel-buffer editor used while carving holes and dropping loose islands.
pub struct TearBuffer<'a> {
    pub width: usize,
    pub height: usize,
    pub scene: &'a mut [Pixel],
    pub front: &'a mut [Pixel],
    pub steel: &'a [bool],
    pub edge: &'a mut [bool],
    pub edge_color: [u8; 3],
}

impl TearBuffer<'_> {
    pub fn point(&self, x: usize, y: usize) -> Vec2 {
        Vec2::new(x as f32 + 0.5, self.height as f32 - y as f32 - 0.5)
    }

    fn pixels(&self, area: Rect) -> (Range<usize>, Range<usize>) {
        let height = self.height as f32;
        let clip = |from: f32, to: f32, size: usize| {
            (from.max(0.0) as usize).min(size)..(to.ceil().max(0.0) as usize).min(size)
        };
        (
            clip(area.min.x, area.max.x, self.width),
            clip(height - area.max.y, height - area.min.y, self.height),
        )
    }

    pub fn erase(&mut self, at: usize) {
        self.scene[at] = [0; 4];
        if !self.steel[at] {
            self.front[at] = [0; 4];
        }
    }

    pub fn dye(&mut self, at: usize) {
        self.edge[at] = true;
        for layer in [&mut *self.scene, &mut *self.front] {
            if layer[at][3] > 0 && !self.steel[at] {
                layer[at][..3].copy_from_slice(&self.edge_color);
            }
        }
    }

    /// Removes pixels inside `blast`, dyes its outer edge and returns non-steel removed pixels.
    pub fn break_pixels(&mut self, blast: &Blast) -> Vec<UVec2> {
        let mut gone = Vec::new();
        let (columns, lines) = self.pixels(blast.reach());
        for y in lines {
            for x in columns.clone() {
                let at = y * self.width + x;
                if self.scene[at][3] == 0 && self.front[at][3] == 0 {
                    continue;
                }
                let point = self.point(x, y);
                if blast.contains(point) {
                    self.erase(at);
                    if !self.steel[at] {
                        gone.push(UVec2::new(x as u32, y as u32));
                    }
                } else if blast.is_edge(point) {
                    self.dye(at);
                }
            }
        }
        gone
    }

    /// Removes pixel islands around `blast` that touch neither steel nor a connected
    /// component of at least `held_pixels` pixels.
    pub fn drop_loose(&mut self, blast: &Blast, held_pixels: usize) -> Vec<UVec2> {
        let mut found = vec![0; self.scene.len()];
        let (columns, lines) = self.pixels(blast.reach());
        let starts = lines.flat_map(|y| columns.clone().map(move |x| (x, y)));
        let mut gone = Vec::new();
        for (number, start) in (1..).zip(starts) {
            let mut piece = Vec::new();
            let mut next = vec![start];
            let held = loop {
                let Some((x, y)) = next.pop() else {
                    break false;
                };
                let at = y * self.width + x;
                if self.steel[at] {
                    break true;
                }
                if found[at] == number || self.scene[at][3] == 0 && self.front[at][3] == 0 {
                    continue;
                }
                if found[at] != 0 || piece.len() == held_pixels {
                    break true;
                }
                found[at] = number;
                piece.push(UVec2::new(x as u32, y as u32));
                for y in y.saturating_sub(1)..(y + 2).min(self.height) {
                    for x in x.saturating_sub(1)..(x + 2).min(self.width) {
                        next.push((x, y));
                    }
                }
            };
            if !held {
                for pixel in &piece {
                    self.erase(pixel.y as usize * self.width + pixel.x as usize);
                }
                gone.extend(piece);
            }
        }
        gone
    }

    /// Finds solid tile cells around `area` whose visual scene pixels are completely gone.
    pub fn bare_cells(
        &self,
        area: Rect,
        map: &TileMap,
        bare_floor: f32,
        picture_near: f32,
    ) -> Vec<IVec2> {
        let around = area.inflate(bare_floor);
        let from = map.world_to_cell(around.min).max(IVec2::ZERO);
        let to = map.world_to_cell(around.max);
        let rows = from.y..=to.y;
        rows.flat_map(|row| (from.x..=to.x).map(move |col| IVec2::new(col, row)))
            .filter(|cell| map.is_solid(cell.x as isize, cell.y as isize))
            .filter(|cell| {
                let area = map.cell_bounds(cell.x as usize, cell.y as usize);
                let (columns, lines) = self.pixels(area.inflate(picture_near));
                !lines
                    .flat_map(|y| columns.clone().map(move |x| (x, y)))
                    .any(|(x, y)| self.scene[y * self.width + x][3] > 0)
            })
            .collect()
    }
}

/// Returns solid cells of `map` whose top `6` pixel lines are at least half covered by
/// opaque steel pixels.
pub fn drawn_steel_cells(map: &TileMap, steel: &[bool], width: usize) -> Vec<Rect> {
    const LINES: usize = 6;
    let (side, height) = (map.tile_size as usize, steel.len() / width);
    let mut cells = Vec::new();
    for row in 0..height / side {
        for col in (0..map.width).filter(|&col| map.is_solid(col as isize, row as isize)) {
            let top = height - (row + 1) * side;
            let drawn = (top..height.min(top + LINES))
                .flat_map(|y| (0..side).map(move |x| y * width + col * side + x))
                .filter(|&at| steel[at]);
            if 2 * drawn.count() >= LINES * side {
                cells.push(map.cell_bounds(col, row));
            }
        }
    }
    cells
}

/// Stamps beam artwork into `frame` wherever `scene` has opaque pixels and `frame` is
/// still transparent, then builds [`Pictures`] and extends `steel.areas` with
/// [`drawn_steel_cells`].
pub fn build_pictures(
    images: &mut Assets<Image>,
    map: &TileMap,
    steel: &mut Steel,
    layers: [Handle<Image>; 5],
    edge_color: [u8; 3],
) -> Result<Pictures, String> {
    let [whole, base, front, frame_handle, beam_handle] = layers;
    let scene = images.get(&whole).ok_or("no scene")?.clone();
    let beam = images.get(&beam_handle).ok_or("no beam")?.clone();
    let mut frame = images.get_mut(&frame_handle).ok_or("no steel")?;
    let (width, height) = (scene.width() as usize, scene.height() as usize);
    let hidden = image_pixels(&scene)?;
    let shown = frame.data.as_mut().ok_or("no pixels")?.as_chunks_mut().0;
    if hidden.len() != shown.len() {
        return Err("the steel does not fit the scene".into());
    }
    let beam_width = beam.width() as usize;
    for corner in &steel.beams {
        let (left, top) = (corner.x as usize, height - corner.y as usize);
        for (number, pixel) in image_pixels(&beam)?.iter().enumerate() {
            let (x, y) = (left + number % beam_width, top + number / beam_width);
            let at = y * width + x;
            if x < width && y < height && hidden[at][3] > 0 && shown[at][3] == 0 {
                shown[at] = *pixel;
            }
        }
    }
    let shown: Vec<_> = shown.iter().map(|pixel| pixel[3] > 0).collect();
    drop(frame);
    let drawn = drawn_steel_cells(map, &shown, width);
    steel.areas.extend(drawn);
    Ok(Pictures {
        edge: vec![false; hidden.len()],
        scene: hidden.to_vec(),
        width,
        base,
        front,
        steel: shown,
        whole,
        edge_color,
    })
}

/// Clears [`TileMap`] cells hit by incoming [`Blast`]s (respecting [`Steel`]).
pub fn break_walls(
    mut blasts: MessageReader<Blast>,
    mut world: ResMut<WorldMap>,
    steel: Res<Steel>,
) {
    for blast in blasts.read() {
        blast.break_cells(&mut world.tilemap, &steel);
    }
}

/// Carves [`Blast`]s out of [`Pictures`], drops detached pixel islands, clears newly
/// bare floor tiles and emits [`Torn`].
pub fn break_scene(
    mut blasts: MessageReader<Blast>,
    mut world: ResMut<WorldMap>,
    (config, steel, decks): (Res<DestructConfig>, Res<Steel>, Res<Decks>),
    mut pictures: ResMut<Pictures>,
    mut images: ResMut<Assets<Image>>,
    mut torn: MessageWriter<Torn>,
) {
    let pictures = &mut *pictures;
    let scene_height = pictures.height() as f32;
    for blast in blasts.read() {
        let map = &mut world.tilemap;
        let Some(mut image) = images.get_mut(&pictures.front) else {
            continue;
        };
        let Some(front) = image.data.as_mut() else {
            continue;
        };
        let mut buffer = pictures.edit(front.as_chunks_mut().0);
        let gone = buffer.break_pixels(blast);
        let loose = buffer.drop_loose(blast, config.held_pixels);
        let area = loose.iter().fold(blast.reach(), |area, pixel| {
            area.union_point(buffer.point(pixel.x as usize, pixel.y as usize))
        });
        let bare = buffer.bare_cells(area, map, config.bare_floor, config.picture_near);
        torn.write(Torn {
            from: blast.from,
            area,
            gone,
            loose,
            scene_height,
        });
        for cell in bare {
            let (col, row) = (cell.x as usize, cell.y as usize);
            let middle = map.cell_bounds(col, row).center();
            if !steel.holds(middle) && !decks.0.iter().any(|deck| deck.contains(middle)) {
                map.set(col, row, TileKind::Empty);
            }
        }
    }
}

/// Mirrors [`Torn`] holes into `pictures.base`.
pub fn break_base(
    mut torn: MessageReader<Torn>,
    pictures: Res<Pictures>,
    mut images: ResMut<Assets<Image>>,
) {
    for hole in torn.read() {
        if let Some(mut base) = images.get_mut(&pictures.base)
            && let Some(base) = base.data.as_mut()
        {
            let base = (pictures.width, base.as_chunks_mut().0);
            pictures.tear(hole.area, IVec2::ZERO, base, |_| {});
        }
    }
}

/// Spawns flying pixel chips as [`Debris`] for each [`Torn`] hole.
pub fn throw_chips(
    mut commands: Commands,
    mut torn: MessageReader<Torn>,
    config: Res<DestructConfig>,
    pictures: Res<Pictures>,
    mut dice: Local<Dice>,
) {
    for hole in torn.read() {
        let place = |pixel: Vec2| Vec2::new(pixel.x, hole.scene_height - pixel.y);
        let [thrown, falling] = config.most_chips;
        for (pixels, most, thrown) in [(&hole.gone, thrown, true), (&hole.loose, falling, false)] {
            for corner in chips(pixels, config.chip_size, most) {
                let part = Rect::from_corners(corner, corner + config.chip_size as f32);
                let at = place(part.center());
                let mut speed = Vec2::new(dice.roll(-40.0..40.0), dice.roll(-20.0..60.0));
                if thrown {
                    let away = (at - hole.from).normalize_or(Vec2::Y);
                    speed += away * dice.roll(30.0..150.0) + Vec2::Y * dice.roll(20.0..120.0);
                }
                let sprite = Sprite {
                    image: pictures.whole.clone(),
                    rect: Some(part),
                    ..default()
                };
                throw_debris(&mut commands, &config, sprite, at, speed, &mut dice);
            }
        }
    }
}

/// Picks up to `most` `chip_size × chip_size` square corners mostly filled by `gone`.
pub fn chips(gone: &[UVec2], chip_size: usize, most: usize) -> Vec<Vec2> {
    let mut squares = BTreeMap::<(u32, u32), usize>::new();
    for pixel in gone {
        let square = *pixel / chip_size as u32;
        *squares.entry((square.y, square.x)).or_default() += 1;
    }
    let full: Vec<_> = squares
        .iter()
        .filter(|&(_, &count)| count > chip_size * chip_size / 2)
        .map(|(&(y, x), _)| Vec2::new(x as f32, y as f32) * chip_size as f32)
        .collect();
    let step = full.len().div_ceil(most).max(1);
    full.into_iter().step_by(step).collect()
}

/// Spawns one small bouncing [`Debris`] piece using `config`.
pub fn throw_debris(
    commands: &mut Commands,
    config: &DestructConfig,
    sprite: Sprite,
    at: Vec2,
    speed: Vec2,
    dice: &mut Dice,
) {
    commands.spawn((
        Debris {
            velocity: speed,
            spin: dice.roll(-14.0..14.0),
            life: dice.roll(config.chip_life.clone()),
            shrink: config.chip_end,
            half: config.chip_half,
            gravity: config.chip_gravity,
            bounce: config.chip_bounce,
        },
        sprite,
        Transform::from_translation(at.extend(config.chip_z)),
    ));
}

/// Run-length encodes a boolean stream as alternating `[false_run, true_run, ...]` counts.
pub fn encode_runs(flags: impl IntoIterator<Item = bool>) -> JsonValue {
    let mut runs = vec![0_usize];
    let mut last = false;
    for flag in flags {
        if flag != last {
            last = flag;
            runs.push(0);
        }
        *runs.last_mut().expect("there is a first run") += 1;
    }
    runs.into_iter().collect()
}

/// Decodes a boolean RLE array stored under `key` in `part`, checking its total length.
pub fn decode_runs(part: &JsonValue, key: &str, count: usize) -> Result<Vec<bool>, String> {
    let items = part
        .get(key)
        .and_then(JsonValue::as_array)
        .ok_or_else(|| format!("no array `{key}`"))?;
    let mut runs = Vec::with_capacity(items.len());
    for item in items {
        let value = item
            .as_i64()
            .and_then(|n| usize::try_from(n).ok())
            .ok_or_else(|| format!("`{key}` has a non-integer entry"))?;
        runs.push(value);
    }
    let sum = runs
        .iter()
        .try_fold(0_usize, |sum, &run| sum.checked_add(run));
    if sum != Some(count) {
        return Err(format!("`{key}` does not fit the level"));
    }
    let run = |(number, &length): (usize, &usize)| std::iter::repeat_n(number % 2 == 1, length);
    Ok(runs.iter().enumerate().flat_map(run).collect())
}

/// Serializes the broken tilemap walls, missing scene pixels and hole edges via RLE.
pub fn save(
    world: Res<WorldMap>,
    pictures: Res<Pictures>,
    images: Res<Assets<Image>>,
) -> JsonValue {
    let map = &world.tilemap;
    let rows = 0..map.height as isize;
    let cells = rows.flat_map(|row| (0..map.width as isize).map(move |col| (col, row)));
    let whole = images.get(&pictures.whole).map(image_pixels);
    let whole = whole.and_then(Result::ok).unwrap_or_default();
    let drawn = || pictures.scene.iter().map(|pixel| pixel[3] > 0);
    let gone = whole
        .iter()
        .zip(drawn())
        .map(|(whole, is_drawn)| whole[3] > 0 && !is_drawn);
    let edge = pictures.edge.iter().zip(drawn());
    JsonValue::object([
        (
            "walls",
            encode_runs(cells.map(|(col, row)| map.is_solid(col, row))),
        ),
        ("gone", encode_runs(gone)),
        (
            "edge",
            encode_runs(edge.map(|(&is_edge, is_drawn)| is_edge && is_drawn)),
        ),
    ])
}

/// Restores previously saved broken walls and scene holes into a freshly built level.
pub fn load(
    InRef(part): InRef<JsonValue>,
    mut world: ResMut<WorldMap>,
    mut pictures: ResMut<Pictures>,
    mut images: ResMut<Assets<Image>>,
    mut torn: MessageWriter<Torn>,
) -> Result<(), String> {
    let map = &mut world.tilemap;
    let walls = decode_runs(part, "walls", map.width * map.height)?;
    for (at, _) in walls.iter().enumerate().filter(|(_, is_solid)| !**is_solid) {
        map.set(at % map.width, at / map.width, TileKind::Empty);
    }
    let pictures = &mut *pictures;
    let world_size = Vec2::new(pictures.width as f32, pictures.height() as f32);
    let gone = decode_runs(part, "gone", pictures.scene.len())?;
    let edge = decode_runs(part, "edge", pictures.scene.len())?;
    let mut front = images.get_mut(&pictures.front).ok_or("no front")?;
    let front = front.data.as_mut().ok_or("no pixels")?;
    let mut buffer = pictures.edit(front.as_chunks_mut().0);
    for (at, (is_gone, is_edge)) in gone.into_iter().zip(edge).enumerate() {
        if is_gone {
            buffer.erase(at);
        } else if is_edge {
            buffer.dye(at);
        }
    }
    torn.write(Torn {
        from: Vec2::ZERO,
        area: Rect::from_corners(Vec2::ZERO, world_size),
        gone: Vec::new(),
        loose: Vec::new(),
        scene_height: world_size.y,
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn buffer_of(rows: &[&str]) -> (Vec<Pixel>, Vec<Pixel>, Vec<bool>) {
        let of = |marks: &str| -> Vec<bool> {
            rows.iter()
                .flat_map(|row| row.chars())
                .map(|cell| marks.contains(cell))
                .collect()
        };
        let paint = |marks: &str| -> Vec<Pixel> {
            of(marks)
                .into_iter()
                .map(|on| if on { [9, 9, 9, 255] } else { [0; 4] })
                .collect()
        };
        (paint("#S"), paint("fS"), of("S"))
    }

    #[test]
    fn encode_and_decode_runs_round_trip() {
        for drawing in ["", "..##.#", "#..", "....", "###"] {
            let flags: Vec<_> = drawing.chars().map(|mark| mark == '#').collect();
            let part = JsonValue::object([("walls", encode_runs(flags.iter().copied()))]);
            assert_eq!(decode_runs(&part, "walls", flags.len()), Ok(flags.clone()));
            assert!(decode_runs(&part, "walls", flags.len() + 1).is_err());
        }
        let huge = JsonValue::object([("walls", [usize::MAX / 2; 3].into_iter().collect())]);
        assert!(decode_runs(&huge, "walls", 6).is_err());
    }

    #[test]
    fn detached_island_falls_while_steel_anchored_stays() {
        let rows = [
            "............",
            ".##....##...",
            ".##....#S...",
            "............",
            "..f.........",
            "SSSSSSSSSSSS",
        ];
        let (mut scene, mut front, steel) = buffer_of(&rows);
        let mut edge = vec![false; steel.len()];
        let mut buffer = TearBuffer {
            width: 12,
            height: 6,
            scene: &mut scene,
            front: &mut front,
            steel: &steel,
            edge: &mut edge,
            edge_color: [34, 34, 0],
        };
        let blast = Blast {
            area: Rect::new(4.0, 2.0, 6.0, 4.0),
            floor: f32::NEG_INFINITY,
            from: Vec2::ZERO,
            rough: 0.16,
        };
        let gone = buffer.drop_loose(&blast, 12_000);
        assert_eq!(gone.len(), 4);
    }

    #[test]
    fn chips_picks_bounded_filled_squares() {
        let square = |side: u32| -> Vec<UVec2> {
            (0..side * side)
                .map(|at| UVec2::new(at % side, at / side))
                .collect()
        };
        assert_eq!(chips(&square(10), 5, 26).len(), 4);
        assert_eq!(chips(&square(10)[..10], 5, 26), []);
        let many = chips(&square(100), 5, 26).len();
        assert!((13..=26).contains(&many), "{many}");
    }
}
