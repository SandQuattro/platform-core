//! Things that bend and swing back: leaves, grass, moss, the free end of a rope.
//!
//! The library moves the free end. The wind, a body that goes through and a shock
//! push it aside, a spring brings it back. The game bends the picture.

use std::f32::consts::TAU;

use bevy::asset::{AssetPath, embedded_asset, embedded_path};
use bevy::prelude::*;
use bevy::render::render_resource::AsBindGroup;
use bevy::shader::ShaderRef;
use bevy::sprite_render::{AlphaMode2d, Material2d, Material2dPlugin};

use crate::assets::Pixel;
use crate::physics::PlatformerBody;

/// Longer frames are cut, so that nothing jumps.
const MAX_DT: f32 = 1.0 / 30.0;

/// The damping ratio of the spring: a free end swings four or five times.
const DAMPING: f32 = 0.16;
/// Nothing bends farther than this, in parts of its reach.
const FARTHEST: f32 = 1.6;
/// A body as fast as this takes a free end along for its whole reach.
const FULL_SPEED: f32 = 100.0;
/// A body that falls through pushes this much less than one that runs.
const PARTING: f32 = 0.6;
/// Pixels a second at which a shock runs outwards.
const SHOCK_SPEED: f32 = 380.0;
/// Pixels from one gust of the wind to the next.
const GUST: f64 = 420.0;

/// The wind over the whole level. There is none until the game sets it.
#[derive(Resource, Debug, Default, Clone, Copy, PartialEq)]
pub struct Wind {
    /// How far a gust pushes a free end, in parts of its reach. Below zero it blows
    /// to the left.
    pub strength: f32,
    /// Pixels a second at which the gusts go over the level.
    pub speed: f32,
}

impl Wind {
    /// How hard it blows at a place, in parts of a reach.
    pub(crate) fn at(self, place: Vec2, seconds: f64) -> f32 {
        let along = f64::from(place.x * self.strength.signum());
        let way = (seconds * f64::from(self.speed) - along) / GUST * std::f64::consts::TAU;
        // The second wave is out of step, so that no two gusts are alike.
        let ripple = way * 2.7 + f64::from(place.y) * 0.05;
        self.strength * (0.4 + 0.4 * way.sin() + 0.2 * ripple.sin()) as f32
    }
}

/// Something with a free end that sways.
#[derive(Component, Debug, Clone, PartialEq)]
pub struct Sway {
    /// Where a body touches it, in the world.
    pub area: Rect,
    /// How far a running body takes the free end along, in pixels.
    pub reach: f32,
    /// Swings a second.
    pub rate: f32,
    aside: f32,
    speed: f32,
}

impl Sway {
    pub fn new(area: Rect, reach: f32, rate: f32) -> Self {
        Self {
            area,
            reach,
            rate,
            aside: 0.0,
            speed: 0.0,
        }
    }

    /// How far the free end is from its place, to the right, in pixels.
    pub fn aside(&self) -> f32 {
        self.aside
    }

    /// How fast it moves, in pixels a second.
    pub fn speed(&self) -> f32 {
        self.speed
    }

    /// How a body pushes it, from `-1.0` to `1.0`.
    fn touch(&self, body: &PlatformerBody) -> f32 {
        if self.area.intersect(body.aabb()).is_empty() {
            return 0.0;
        }
        let part = (body.vel / FULL_SPEED).clamp(Vec2::NEG_ONE, Vec2::ONE);
        let away = (self.area.center().x - body.pos.x).signum();
        let parting = part.y.abs() * PARTING;
        if part.x.abs() >= parting {
            part.x
        } else {
            away * parting
        }
    }

    fn hit(&mut self, shock: &Shock, distance: f32) {
        let side = (self.area.center().x - shock.at.x).signum();
        let part = shock.strength * (1.0 - distance / shock.radius);
        // From rest this speed takes a spring as far as `part` of the reach.
        self.speed += side * part * self.reach * TAU * self.rate;
    }

    /// `push` is where the spring wants to be, in parts of the reach.
    fn step(&mut self, push: f32, dt: f32) {
        let pull = TAU * self.rate;
        let force = pull * pull * (push * self.reach - self.aside);
        self.speed += (force - 2.0 * DAMPING * pull * self.speed) * dt;
        let farthest = FARTHEST * self.reach;
        let next = self.aside + self.speed * dt;
        self.aside = next.clamp(-farthest, farthest);
        if self.aside != next {
            self.speed = 0.0;
        }
    }
}

/// A push that runs outwards from a point, like that of an explosion.
#[derive(Message, Debug, Clone, Copy, PartialEq)]
pub struct Shock {
    pub at: Vec2,
    pub radius: f32,
    /// How far it throws a free end at the point itself, in parts of its reach.
    pub strength: f32,
}

/// The shocks on their way outwards, and how far each of them has come.
#[derive(Default)]
pub struct Fronts(Vec<(Shock, f32)>);

impl Fronts {
    pub fn start(&mut self, shocks: &mut MessageReader<Shock>) {
        self.0.extend(shocks.read().map(|&shock| (shock, 0.0)));
    }

    /// The shocks that come to an area within `dt`, with the distance to them.
    pub fn at(&self, area: Rect, dt: f32) -> impl Iterator<Item = (&Shock, f32)> {
        self.0.iter().filter_map(move |(shock, from)| {
            let nearest = shock.at.clamp(area.min, area.max);
            let distance = nearest.distance(shock.at);
            let front = *from..from + SHOCK_SPEED * dt;
            (front.contains(&distance) && distance < shock.radius).then_some((shock, distance))
        })
    }

    pub fn run(&mut self, dt: f32) {
        self.0.retain_mut(|(shock, from)| {
            *from += SHOCK_SPEED * dt;
            *from < shock.radius
        });
    }
}

pub(crate) fn sway(
    time: Res<Time>,
    wind: Res<Wind>,
    mut shocks: MessageReader<Shock>,
    mut fronts: Local<Fronts>,
    bodies: Query<&PlatformerBody>,
    mut sways: Query<&mut Sway>,
) {
    let dt = time.delta_secs().min(MAX_DT);
    fronts.start(&mut shocks);
    for mut sway in &mut sways {
        for (shock, distance) in fronts.at(sway.area, dt) {
            sway.hit(shock, distance);
        }
        let touch = bodies
            .iter()
            .map(|body| sway.touch(body))
            .max_by(|a, b| a.abs().total_cmp(&b.abs()))
            .unwrap_or(0.0);
        let wind = wind.at(sway.area.center(), time.elapsed_secs_f64());
        sway.step(touch + wind, dt);
    }
    fronts.run(dt);
}

/// How a GPU-warped swaying sprite deforms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwayMode {
    /// Bends from the top edge toward the free lower end (moss, vines, grass).
    Bend,
    /// Rotates smoothly around the top-center pivot (palms, fronds).
    Turn,
}

/// GPU 2D material that smoothly bends or rotates a sprite at window resolution while
/// keeping a static foreground occlusion mask on the original pixel grid.
#[derive(Asset, TypePath, AsBindGroup, Debug, Clone)]
pub struct SwayMaterial {
    /// `(width, height, aside, mode)` where `mode` is `0.0` for [`SwayMode::Bend`] and
    /// `1.0` for [`SwayMode::Turn`].
    #[uniform(0)]
    pub params: Vec4,
    /// Sprite pixels in the top half (`0..height`) and static occlusion mask in the
    /// bottom half (`height..2*height`).
    #[texture(1)]
    pub sheet: Handle<Image>,
}

impl SwayMaterial {
    pub fn new(width: usize, height: usize, mode: SwayMode, sheet: Handle<Image>) -> Self {
        Self {
            params: Vec4::new(
                width as f32,
                height as f32,
                0.0,
                match mode {
                    SwayMode::Bend => 0.0,
                    SwayMode::Turn => 1.0,
                },
            ),
            sheet,
        }
    }

    pub fn set_aside(&mut self, aside: f32) {
        self.params.z = aside;
    }
}

impl Material2d for SwayMaterial {
    fn fragment_shader() -> ShaderRef {
        ShaderRef::Path(
            AssetPath::from_path_buf(embedded_path!("sway.wgsl")).with_source("embedded"),
        )
    }

    fn alpha_mode(&self) -> AlphaMode2d {
        AlphaMode2d::Blend
    }
}

/// Registers [`SwayMaterial`] and its embedded `sway.wgsl` shader. Add this in apps
/// that render with Bevy's 2D pipeline (kept separate from [`crate::PlatformerCorePlugin`]
/// so headless tests stay render-free).
pub struct SwayRenderPlugin;

impl Plugin for SwayRenderPlugin {
    fn build(&self, app: &mut App) {
        embedded_asset!(app, "sway.wgsl");
        app.init_asset::<Mesh>()
            .add_plugins(Material2dPlugin::<SwayMaterial>::default());
    }
}

/// Packs sprite pixels (top half) and a static occlusion mask (bottom half) into one
/// sheet image for [`SwayMaterial`].
pub fn pack_occluded_sheet(pixels: &[Pixel], covered: &[bool]) -> Vec<Pixel> {
    let mut combined = Vec::with_capacity(pixels.len() * 2);
    combined.extend_from_slice(pixels);
    combined.extend(
        covered
            .iter()
            .map(|&is_covered| if is_covered { [255; 4] } else { [0; 4] }),
    );
    combined
}

/// Returns the displacement (right and down, in world pixels) of `pixel` inside a
/// sprite of `size` under `mode` and tip displacement `aside`, matching `sway.wgsl`.
pub fn sway_offset(size: UVec2, mode: SwayMode, aside: f32, pixel: UVec2) -> Vec2 {
    let height = size.y as f32;
    let p = Vec2::new(pixel.x as f32 + 0.5, pixel.y as f32 + 0.5);
    match mode {
        SwayMode::Bend => {
            let along = (p.y / height).clamp(0.0, 1.0);
            Vec2::new(aside * along.powf(1.5), 0.0)
        }
        SwayMode::Turn => {
            let pivot = Vec2::new(size.x as f32 * 0.5, 0.0);
            let d = p - pivot;
            let angle = aside.atan2(height);
            let (s, c) = angle.sin_cos();
            let rotated = Vec2::new(d.x * c + d.y * s, -d.x * s + d.y * c);
            rotated - d
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use bevy::time::TimeUpdateStrategy;

    use super::*;
    use crate::PlatformerCorePlugin;

    const FRAME: f32 = 1.0 / 60.0;
    const REACH: f32 = 6.0;

    struct Scene {
        app: App,
    }

    impl Scene {
        fn new() -> Self {
            let mut app = App::new();
            let frame = Duration::from_secs_f32(FRAME);
            app.add_plugins((MinimalPlugins, PlatformerCorePlugin))
                .insert_resource(TimeUpdateStrategy::ManualDuration(frame));
            app.update();
            Self { app }
        }

        /// A leaf, 20 wide and 30 high, with its middle at this place.
        fn leaf(&mut self, x: f32, y: f32) -> Entity {
            let area = Rect::from_center_size(Vec2::new(x, y), Vec2::new(20.0, 30.0));
            let leaf = Sway::new(area, REACH, 1.0);
            self.app.world_mut().spawn(leaf).id()
        }

        /// Moves a body along a line at an even speed, without a level around it.
        fn pass(&mut self, from: Vec2, velocity: Vec2, seconds: f32) {
            let body = PlatformerBody {
                pos: from,
                vel: velocity,
                ..default()
            };
            let body = self.app.world_mut().spawn(body).id();
            for _ in 0..(seconds / FRAME) as u32 {
                self.app.update();
                let world = self.app.world_mut();
                world.get_mut::<PlatformerBody>(body).unwrap().pos += velocity * FRAME;
            }
            self.app.world_mut().despawn(body);
        }

        /// The places of the free end over this time.
        fn watch(&mut self, leaf: Entity, seconds: f32) -> Vec<f32> {
            let frames = 0..(seconds / FRAME) as u32;
            let place = |_| {
                self.app.update();
                self.aside(leaf)
            };
            frames.map(place).collect()
        }

        fn aside(&self, leaf: Entity) -> f32 {
            self.app.world().get::<Sway>(leaf).unwrap().aside()
        }

        fn shock(&mut self, x: f32, y: f32, strength: f32) {
            self.app.world_mut().write_message(Shock {
                at: Vec2::new(x, y),
                radius: 200.0,
                strength,
            });
        }
    }

    fn farthest(places: &[f32]) -> f32 {
        places.iter().copied().fold(
            0.0,
            |far: f32, place| {
                if place.abs() > far.abs() { place } else { far }
            },
        )
    }

    #[test]
    fn a_leaf_hangs_still_without_wind() {
        let mut scene = Scene::new();
        let leaf = scene.leaf(100.0, 50.0);
        assert!(scene.watch(leaf, 2.0).iter().all(|&place| place == 0.0));
    }

    #[test]
    fn a_running_body_takes_a_leaf_along_and_it_swings_back() {
        for side in [1.0, -1.0] {
            let mut scene = Scene::new();
            let leaf = scene.leaf(100.0, 50.0);
            let start = Vec2::new(100.0 - side * 20.0, 40.0);
            scene.pass(start, Vec2::new(side * 120.0, 0.0), 0.25);
            assert!(scene.aside(leaf) * side > 0.4 * REACH);
            let after = scene.watch(leaf, 8.0);
            let back = after.iter().any(|&place| place * side < -0.2 * REACH);
            assert!(back, "it does not swing to the other side");
            assert!(after[after.len() - 30..].iter().all(|p| p.abs() < 0.05));
        }
    }

    #[test]
    fn a_body_that_stands_or_passes_beside_does_not_move_a_leaf() {
        let mut scene = Scene::new();
        let leaf = scene.leaf(100.0, 50.0);
        scene.pass(Vec2::new(98.0, 40.0), Vec2::ZERO, 1.0);
        scene.pass(Vec2::new(60.0, 80.0), Vec2::new(120.0, 0.0), 0.7);
        assert_eq!(scene.aside(leaf), 0.0);
    }

    #[test]
    fn a_falling_body_parts_the_leaves_on_both_sides() {
        let mut scene = Scene::new();
        let [left, right] = [92.0, 108.0].map(|x| scene.leaf(x, 50.0));
        scene.pass(Vec2::new(100.0, 70.0), Vec2::new(0.0, -200.0), 0.2);
        assert!(scene.aside(left) < -1.0, "{}", scene.aside(left));
        assert!(scene.aside(right) > 1.0, "{}", scene.aside(right));
    }

    #[test]
    fn a_shock_runs_outwards_and_gets_weaker() {
        let mut scene = Scene::new();
        let places = [40.0, 130.0, 240.0, 330.0];
        let [left, near, far, out] = places.map(|x| scene.leaf(x, 50.0));
        scene.shock(100.0, 50.0, 1.0);
        scene.watch(near, 0.2);
        assert!(scene.aside(near) > 0.5 && scene.aside(left) < -0.5);
        assert_eq!(scene.aside(far), 0.0);
        let mut most = |leaf| {
            scene.shock(100.0, 50.0, 1.0);
            let places = scene.watch(leaf, 1.0);
            scene.watch(leaf, 10.0);
            farthest(&places)
        };
        let (near, far) = (most(near), most(far));
        assert!(far > 0.5 && near > far + 1.0, "{near} {far}");
        assert_eq!(most(out), 0.0);
    }

    #[test]
    fn a_leaf_has_a_farthest_place() {
        let mut scene = Scene::new();
        let leaf = scene.leaf(100.0, 50.0);
        for _ in 0..5 {
            scene.shock(90.0, 50.0, 4.0);
        }
        let most = farthest(&scene.watch(leaf, 1.0));
        assert_eq!(most, FARTHEST * REACH);
    }

    #[test]
    fn gusts_go_with_the_wind_and_push_to_its_side() {
        for side in [1.0, -1.0] {
            let mut scene = Scene::new();
            scene.app.insert_resource(Wind {
                strength: side * 0.5,
                speed: 60.0,
            });
            let [first, second] = [100.0, 160.0].map(|x| scene.leaf(x * side, 50.0));
            scene.watch(first, 5.0);
            let mut places = Vec::new();
            for _ in 0..1200 {
                scene.app.update();
                places.push([first, second].map(|leaf| side * scene.aside(leaf)));
            }
            let sum = places.iter().map(|[place, _]| place).sum::<f32>();
            assert!(sum / places.len() as f32 > 0.1 * REACH);
            // One second is 60 pixels: the second leaf does what the first one did.
            let differs = |late: usize| {
                let pairs = places.iter().zip(&places[late..]);
                let sum: f32 = pairs.map(|(old, new)| (old[0] - new[1]).abs()).sum();
                sum / (places.len() - late) as f32
            };
            assert!(differs(60) < 0.1, "{}", differs(60));
            assert!(differs(0) > 0.3, "{}", differs(0));
        }
    }
}
