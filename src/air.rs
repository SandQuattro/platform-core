//! Atmospheric particles around the camera: wrapping dust/pollen motes and tumbling
//! drifting particles (leaves, ash, petals) that shed from swaying foliage and land
//! on solid tiles.

use std::collections::HashMap;
use std::f32::consts::TAU;

use bevy::prelude::*;

use crate::CoreSystemSet;
use crate::assets::{Pixel, rgba_image};
use crate::camera::CameraRig;
use crate::particles::Dice;
use crate::sway::Sway;
use crate::tilemap::WorldMap;

const MAX_DT: f32 = 1.0 / 30.0;

/// Configuration for the atmospheric motes and tumbling drifters around the camera.
#[derive(Resource, Debug, Clone)]
pub struct AirConfig {
    /// Camera viewport size in world pixels.
    pub view: Vec2,
    pub mid_z: f32,
    pub far_z: f32,
    pub mote_count: usize,
    pub mote_margin: f32,
    pub mote_fade: f32,
    pub mid_mote_colors: Vec<Color>,
    pub far_mote_colors: Vec<Color>,
    pub initial_drifters: usize,
    pub ambient_drifters: usize,
    pub max_drifters: usize,
    pub drifter_margin: f32,
    /// Minimum sway speed (pixels/sec) of an [`AirShedder`] to shed drifters.
    pub shed_speed: f32,
    pub shed_cooldown: f32,
}

impl Default for AirConfig {
    fn default() -> Self {
        Self {
            view: Vec2::new(384.0, 216.0),
            mid_z: 11.5,
            far_z: -0.7,
            mote_count: 16,
            mote_margin: 16.0,
            mote_fade: 18.0,
            mid_mote_colors: vec![Color::srgb(0.85, 0.85, 0.55)],
            far_mote_colors: vec![Color::srgb(0.55, 0.75, 0.85)],
            initial_drifters: 3,
            ambient_drifters: 5,
            max_drifters: 16,
            drifter_margin: 44.0,
            shed_speed: 12.0,
            shed_cooldown: 3.0,
        }
    }
}

/// Pre-built 4-orientation tumbling sprite sets for midground and far drifters.
#[derive(Resource, Debug, Clone, Default)]
pub struct AirArt {
    pub mid_frames: Vec<[Handle<Image>; 4]>,
    pub far_frames: Vec<[Handle<Image>; 4]>,
}

/// Builds 4-frame 4×3 pixel-art tumbling sprite sets from ASCII shapes (`H`, `B`, `S`)
/// and `(highlight, body, shadow)` tint triples.
pub fn build_quad_frames(
    shapes: &[[&str; 3]; 4],
    tints: &[[Pixel; 3]],
    images: &mut Assets<Image>,
) -> Vec<[Handle<Image>; 4]> {
    tints
        .iter()
        .map(|&tint| {
            std::array::from_fn(|i| {
                let pixels = quad_pixels(shapes[i], tint);
                images.add(rgba_image(4, pixels))
            })
        })
        .collect()
}

/// Expands one 4×3 ASCII sprite shape (`H`, `B`, `S`) into RGBA pixels.
pub fn quad_pixels(shape: [&str; 3], tint: [Pixel; 3]) -> Vec<Pixel> {
    shape
        .into_iter()
        .flat_map(str::chars)
        .map(|dot| match dot {
            'H' => tint[0],
            'B' => tint[1],
            'S' => tint[2],
            _ => [0; 4],
        })
        .collect()
}

/// Marks a [`Sway`] entity as a source that sheds [`Drifter`]s when disturbed.
#[derive(Component, Debug, Default, Clone, Copy)]
pub struct AirShedder;

/// Radial impulse that pushes nearby midground [`Mote`]s outward.
#[derive(Message, Debug, Clone, Copy, PartialEq)]
pub struct AirBurst {
    pub at: Vec2,
    pub radius: f32,
    pub strength: f32,
}

#[derive(Resource, Default)]
struct AirState {
    dice: Dice,
    next_drifter: f32,
    shed_at: HashMap<Entity, f32>,
}

#[derive(Component)]
pub struct Mote {
    far: bool,
    base_color: Color,
    peak_alpha: f32,
    drift: Vec2,
    phase: f32,
    freq: f32,
    blink: f32,
    blink_freq: f32,
    push: Vec2,
}

#[derive(Component)]
pub struct Drifter {
    far: bool,
    ambient: bool,
    variant: usize,
    frame: usize,
    drift_x: f32,
    fall: f32,
    amp: f32,
    lift: f32,
    phase: f32,
    freq: f32,
    kick: Vec2,
    rest: Option<f32>,
}

/// Chooses one of 4 tumbling sprite frames (`0..4`) from oscillation phase `0..TAU`.
pub fn pick_tumble_frame(phase: f32) -> usize {
    let swing = phase.cos();
    if swing > 0.35 {
        0
    } else if swing < -0.35 {
        2
    } else if phase.sin() >= 0.0 {
        1
    } else {
        3
    }
}

/// Wraps `value` into `[center - half, center + half)`.
pub fn wrap_axis(value: f32, center: f32, half: f32) -> f32 {
    let span = 2.0 * half;
    let offset = (value - (center - half)).rem_euclid(span);
    center - half + offset
}

/// Smoothly fades alpha from `0.0` at the outer border `center ± half` to `1.0` once
/// `fade` pixels inside.
pub fn edge_fade(pos: Vec2, center: Vec2, half: Vec2, fade: f32) -> f32 {
    let dist = half - (pos - center).abs();
    (dist.x.min(dist.y) / fade).clamp(0.0, 1.0)
}

struct DrifterSpec {
    pos: Vec2,
    far: bool,
    ambient: bool,
    kick: Vec2,
}

impl AirConfig {
    fn spawn_drifter(
        &self,
        commands: &mut Commands,
        art: &AirArt,
        dice: &mut Dice,
        spec: DrifterSpec,
    ) {
        let DrifterSpec {
            pos,
            far,
            ambient,
            kick,
        } = spec;
        let set = if far {
            &art.far_frames
        } else {
            &art.mid_frames
        };
        if set.is_empty() {
            return;
        }
        let variant = (dice.roll(0.0..set.len() as f32) as usize).min(set.len() - 1);
        let phase = dice.roll(0.0..TAU);
        let frame = pick_tumble_frame(phase);
        let scale = if far { 0.75 } else { 1.0 };
        let z = if far { self.far_z } else { self.mid_z };
        commands.spawn((
            Sprite::from_image(set[variant][frame].clone()),
            Transform::from_translation(pos.extend(z)),
            Drifter {
                far,
                ambient,
                variant,
                frame,
                drift_x: dice.roll(4.5..10.5) * scale,
                fall: dice.roll(10.0..17.0) * scale,
                amp: dice.roll(13.0..23.0) * scale,
                lift: dice.roll(3.0..6.5) * scale,
                phase,
                freq: dice.roll(2.2..3.5),
                kick,
                rest: None,
            },
        ));
    }
}

/// Spawns initial [`Mote`]s and [`Drifter`]s around `rig.settled_pos` and resets the
/// internal air state. Call when starting or rebuilding a level.
pub fn fill_air(
    mut commands: Commands,
    rig: Res<CameraRig>,
    config: Res<AirConfig>,
    art: Res<AirArt>,
) {
    let mut state = AirState::default();
    let center = rig.settled_pos;
    let half = config.view * 0.5 + Vec2::splat(config.mote_margin);

    for index in 0..config.mote_count {
        let far = index % 2 == 1;
        let palette = if far {
            &config.far_mote_colors
        } else {
            &config.mid_mote_colors
        };
        if palette.is_empty() {
            continue;
        }
        let x = center.x + state.dice.roll(-half.x..half.x);
        let y = center.y + state.dice.roll(-half.y..half.y);
        let color =
            palette[(state.dice.roll(0.0..palette.len() as f32) as usize).min(palette.len() - 1)];
        let peak_alpha = if far {
            state.dice.roll(0.22..0.38)
        } else {
            state.dice.roll(0.32..0.52)
        };
        let z = if far { config.far_z } else { config.mid_z };
        let phase = state.dice.roll(0.0..TAU);
        let blink = state.dice.roll(0.0..TAU);
        let alpha = peak_alpha * edge_fade(Vec2::new(x, y), center, half, config.mote_fade);
        commands.spawn((
            Sprite::from_color(color.with_alpha(alpha), Vec2::ONE),
            Transform::from_xyz(x, y, z),
            Mote {
                far,
                base_color: color,
                peak_alpha,
                drift: Vec2::new(
                    state.dice.roll(3.0..6.5) * if far { 0.7 } else { 1.0 },
                    state.dice.roll(-1.2..1.6),
                ),
                phase,
                freq: state.dice.roll(0.6..1.3),
                blink,
                blink_freq: state.dice.roll(0.5..1.2),
                push: Vec2::ZERO,
            },
        ));
    }

    for index in 0..config.initial_drifters {
        let far = index == 0 && !art.far_frames.is_empty();
        let x = center.x + state.dice.roll(-config.view.x * 0.42..config.view.x * 0.42);
        let y = center.y + state.dice.roll(-config.view.y * 0.1..config.view.y * 0.42);
        config.spawn_drifter(
            &mut commands,
            &art,
            &mut state.dice,
            DrifterSpec {
                pos: Vec2::new(x, y),
                far,
                ambient: true,
                kick: Vec2::ZERO,
            },
        );
    }
    state.next_drifter = 1.4;
    commands.insert_resource(state);
}

fn drift_motes(
    time: Res<Time>,
    config: Res<AirConfig>,
    mut bursts: MessageReader<AirBurst>,
    camera: Single<&Transform, (With<Camera2d>, Without<Mote>)>,
    mut motes: Query<(&mut Mote, &mut Transform, &mut Sprite)>,
) {
    let dt = time.delta_secs().min(MAX_DT);
    if dt <= 0.0 {
        bursts.clear();
        return;
    }
    let bursts: Vec<AirBurst> = bursts.read().copied().collect();
    let center = camera.translation.truncate();
    let half = config.view * 0.5 + Vec2::splat(config.mote_margin);
    let decay = (-3.5 * dt).exp();

    for (mut mote, mut transform, mut sprite) in &mut motes {
        let mut pos = transform.translation.truncate();
        if !mote.far {
            for burst in &bursts {
                let away = pos - burst.at;
                let dist = away.length();
                if dist > 0.1 && dist < burst.radius {
                    let falloff = 1.0 - dist / burst.radius;
                    mote.push += (away / dist) * (burst.strength * falloff);
                }
            }
        }
        mote.phase = (mote.phase + mote.freq * dt) % TAU;
        mote.blink = (mote.blink + mote.blink_freq * dt) % TAU;
        let sway = Vec2::new(2.2 * mote.phase.sin(), 1.6 * (mote.phase * 0.7).cos());
        pos += (mote.drift + sway + mote.push) * dt;
        mote.push *= decay;
        pos.x = wrap_axis(pos.x, center.x, half.x);
        pos.y = wrap_axis(pos.y, center.y, half.y);
        transform.translation.x = pos.x;
        transform.translation.y = pos.y;

        let pulse = 0.35 + 0.65 * (0.5 + 0.5 * mote.blink.sin());
        let alpha = mote.peak_alpha * pulse * edge_fade(pos, center, half, config.mote_fade);
        sprite.color = mote.base_color.with_alpha(alpha);
    }
}

fn release_drifters(
    mut commands: Commands,
    time: Res<Time>,
    (config, art, world): (Res<AirConfig>, Res<AirArt>, Option<Res<WorldMap>>),
    mut state: ResMut<AirState>,
    camera: Single<&Transform, With<Camera2d>>,
    shedders: Query<(Entity, &Sway, &ViewVisibility), With<AirShedder>>,
    drifters: Query<&Drifter>,
) {
    let Some(world) = world else {
        return;
    };
    let dt = time.delta_secs().min(MAX_DT);
    if dt <= 0.0 {
        return;
    }
    let now = time.elapsed_secs();
    let mut total = 0;
    let mut ambient_mid = 0;
    let mut ambient_far = 0;
    for drifter in &drifters {
        total += 1;
        if drifter.ambient {
            if drifter.far {
                ambient_far += 1;
            } else {
                ambient_mid += 1;
            }
        }
    }

    for (entity, sway, visibility) in &shedders {
        if total >= config.max_drifters {
            break;
        }
        if !visibility.get() || sway.speed().abs() <= config.shed_speed {
            continue;
        }
        if state.shed_at.get(&entity).is_some_and(|&until| until > now) {
            continue;
        }
        let cooldown = config.shed_cooldown + state.dice.roll(0.0..2.0);
        state.shed_at.insert(entity, now + cooldown);
        let count = if state.dice.roll(0.0..1.0) < 0.45 && total + 1 < config.max_drifters {
            2
        } else {
            1
        };
        for _ in 0..count {
            let x = state.dice.roll(sway.area.min.x..sway.area.max.x);
            let y = state.dice.roll(sway.area.min.y..sway.area.max.y);
            let pos = Vec2::new(x, y);
            if world.tilemap.solid_at(pos) {
                continue;
            }
            let kick = Vec2::new(
                sway.speed().clamp(-70.0, 70.0) * 0.55 + state.dice.roll(-12.0..12.0),
                state.dice.roll(8.0..22.0),
            );
            config.spawn_drifter(
                &mut commands,
                &art,
                &mut state.dice,
                DrifterSpec {
                    pos,
                    far: false,
                    ambient: false,
                    kick,
                },
            );
            total += 1;
        }
    }

    state.next_drifter -= dt;
    let ambient = ambient_mid + ambient_far;
    if state.next_drifter > 0.0
        || ambient >= config.ambient_drifters
        || total >= config.max_drifters
    {
        return;
    }
    state.next_drifter = state.dice.roll(1.2..2.6);

    let far = !art.far_frames.is_empty()
        && ambient_far < 2
        && (ambient_mid >= config.ambient_drifters.saturating_sub(2)
            || state.dice.roll(0.0..1.0) < 0.4);
    let center = camera.translation.truncate();
    let view = config.view;
    let pos = if !far {
        let visible: Vec<Rect> = shedders
            .iter()
            .filter(|(_, sway, vis)| vis.get() && sway.area.center().y > center.y - view.y * 0.1)
            .map(|(_, sway, _)| sway.area)
            .collect();
        if !visible.is_empty() && state.dice.roll(0.0..1.0) < 0.65 {
            let pick = (state.dice.roll(0.0..visible.len() as f32) as usize).min(visible.len() - 1);
            let area = visible[pick];
            let p = Vec2::new(
                state.dice.roll(area.min.x..area.max.x),
                state.dice.roll(area.min.y..area.max.y),
            );
            if world.tilemap.solid_at(p) {
                Vec2::new(
                    center.x + state.dice.roll(-view.x * 0.48..view.x * 0.38),
                    center.y + view.y * 0.5 + 8.0,
                )
            } else {
                p
            }
        } else {
            Vec2::new(
                center.x + state.dice.roll(-view.x * 0.48..view.x * 0.38),
                center.y + view.y * 0.5 + 8.0,
            )
        }
    } else if state.dice.roll(0.0..1.0) < 0.7 {
        Vec2::new(
            center.x + state.dice.roll(-view.x * 0.48..view.x * 0.38),
            center.y + view.y * 0.5 + 8.0,
        )
    } else {
        Vec2::new(
            center.x - view.x * 0.5 - 8.0,
            center.y + state.dice.roll(-view.y * 0.1..view.y * 0.48),
        )
    };
    config.spawn_drifter(
        &mut commands,
        &art,
        &mut state.dice,
        DrifterSpec {
            pos,
            far,
            ambient: true,
            kick: Vec2::ZERO,
        },
    );
}

fn drift_drifters(
    mut commands: Commands,
    time: Res<Time>,
    (config, art): (Res<AirConfig>, Res<AirArt>),
    mut state: ResMut<AirState>,
    world: Option<Res<WorldMap>>,
    camera: Single<&Transform, (With<Camera2d>, Without<Drifter>)>,
    mut drifters: Query<(Entity, &mut Drifter, &mut Transform, &mut Sprite)>,
) {
    let Some(world) = world else {
        return;
    };
    let dt = time.delta_secs().min(MAX_DT);
    if dt <= 0.0 {
        return;
    }
    let center = camera.translation.truncate();
    let bounds = config.view * 0.5 + Vec2::splat(config.drifter_margin);
    let decay = (-3.0 * dt).exp();

    for (entity, mut drifter, mut transform, mut sprite) in &mut drifters {
        let pos = transform.translation.truncate();
        if (pos - center).abs().cmpgt(bounds).any() {
            commands.entity(entity).despawn();
            continue;
        }
        if let Some(rest) = &mut drifter.rest {
            *rest -= dt;
            if *rest <= 0.0 {
                commands.entity(entity).despawn();
            } else {
                sprite.color = Color::WHITE.with_alpha((*rest).min(1.0));
            }
            continue;
        }

        drifter.phase = (drifter.phase + drifter.freq * dt) % TAU;
        let vx = drifter.drift_x + drifter.amp * drifter.phase.cos() + drifter.kick.x;
        let vy = -drifter.fall + drifter.lift * (2.0 * drifter.phase).sin() + drifter.kick.y;
        drifter.kick *= decay;
        let next = pos + Vec2::new(vx, vy) * dt;

        let frames = if drifter.far {
            &art.far_frames
        } else {
            &art.mid_frames
        };
        if !drifter.far && vy < 0.0 && !world.tilemap.solid_at(pos) && world.tilemap.solid_at(next)
        {
            drifter.rest = Some(state.dice.roll(2.5..4.5));
            if drifter.frame != 1
                && let Some(set) = frames.get(drifter.variant)
            {
                drifter.frame = 1;
                sprite.image = set[1].clone();
            }
            continue;
        }

        transform.translation.x = next.x;
        transform.translation.y = next.y;
        let frame = pick_tumble_frame(drifter.phase);
        if frame != drifter.frame
            && let Some(set) = frames.get(drifter.variant)
        {
            drifter.frame = frame;
            sprite.image = set[frame].clone();
        }
    }
}

/// Registers [`AirConfig`], [`AirArt`], [`AirBurst`] and the atmospheric particle
/// update systems (scheduled after [`CoreSystemSet::Camera`]).
pub struct AirPlugin;

impl Plugin for AirPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<AirConfig>()
            .init_resource::<AirArt>()
            .init_resource::<AirState>()
            .add_message::<AirBurst>()
            .add_systems(
                Update,
                (drift_motes, release_drifters, drift_drifters)
                    .chain()
                    .after(CoreSystemSet::Camera),
            );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tumble_frames_cover_all_four_orientations() {
        assert_eq!(pick_tumble_frame(0.0), 0);
        assert_eq!(pick_tumble_frame(TAU * 0.25), 1);
        assert_eq!(pick_tumble_frame(TAU * 0.5), 2);
        assert_eq!(pick_tumble_frame(TAU * 0.75), 3);
    }

    #[test]
    fn motes_wrap_and_fade_around_the_camera() {
        let wrapped = wrap_axis(250.0, 100.0, 100.0);
        assert!((wrapped - 50.0).abs() < 1e-4, "{wrapped}");
        let wrapped = wrap_axis(-10.0, 100.0, 100.0);
        assert!((wrapped - 190.0).abs() < 1e-4, "{wrapped}");
        assert_eq!(
            edge_fade(
                Vec2::new(100.0, 100.0),
                Vec2::splat(100.0),
                Vec2::splat(100.0),
                18.0
            ),
            1.0
        );
        assert_eq!(
            edge_fade(
                Vec2::new(200.0, 100.0),
                Vec2::splat(100.0),
                Vec2::splat(100.0),
                18.0
            ),
            0.0
        );
    }
}
