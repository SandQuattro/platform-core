//! Sounds of the level: the farther from the camera, the quieter.
//!
//! A clip sounds once at a time, so a crowd does not add up to noise. A film silences
//! the level, and a pause of the game time holds its sounds.

use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use bevy::audio::Volume;
use bevy::prelude::*;

use crate::camera::CameraRig;
use crate::cutscene::CutsceneDirector;

/// Plays a clip once. One that sounds already starts again, unless it is louder than
/// this one would be.
#[derive(Message, Debug, Clone, PartialEq)]
pub struct PlaySound {
    pub clip: Handle<AudioSource>,
    pub at: Vec2,
    pub volume: f32,
    /// `1.0` is the pitch of the clip.
    pub speed: f32,
}

/// A clip that goes on and on at the place of its entity, as long as this component is
/// there.
#[derive(Component, Debug, Clone, PartialEq)]
#[require(Transform)]
pub struct Hum {
    pub clip: Handle<AudioSource>,
    pub volume: f32,
    /// Only this much of the clip is repeated.
    pub length: Option<Duration>,
}

/// How far the level is heard. Until the game sets it, everything is heard everywhere.
#[derive(Resource, Debug, Clone, Copy, PartialEq)]
pub struct Hearing {
    /// Half the size of the area around the camera where everything is heard in full.
    pub near: Vec2,
    /// Pixels from this area to where nothing is heard any more.
    pub fade: f32,
    pub volume: f32,
}

impl Default for Hearing {
    fn default() -> Self {
        Self {
            near: Vec2::INFINITY,
            fade: 1.0,
            volume: 1.0,
        }
    }
}

impl Hearing {
    /// How loud a sound of this `volume` is for a camera at `ear`.
    fn loudness(&self, ear: Vec2, at: Vec2, volume: f32) -> f32 {
        let beyond = ((at - ear).abs() - self.near).max(Vec2::ZERO).length();
        self.volume * volume * (1.0 - beyond / self.fade).max(0.0)
    }
}

/// A clip that sounds now.
#[derive(Component)]
pub(crate) struct Voice {
    clip: AssetId<AudioSource>,
    volume: f32,
}

/// Reads a PCM WAV file that playback can decode.
pub fn load_wav(path: &Path) -> Result<AudioSource, String> {
    let bytes = std::fs::read(path).map_err(|err| err.to_string())?;
    validate_pcm_wav(&bytes)?;
    Ok(AudioSource {
        bytes: bytes.into(),
    })
}

/// Checks that `bytes` is a PCM WAV that playback can decode.
///
/// Bevy unwraps the decoder of an [`AudioSource`], so anything `hound` rejects
/// would panic. Chunks are walked the way `hound` walks them: it skips no pad
/// byte after an odd-sized chunk.
pub fn validate_pcm_wav(bytes: &[u8]) -> Result<(), String> {
    if bytes.len() < 12 || &bytes[..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err("not a RIFF WAVE file".to_owned());
    }
    let mut rest = &bytes[12..];
    let mut block_align = None;
    loop {
        let Some((header, body)) = rest.split_at_checked(8) else {
            return Err("no `data` chunk".to_owned());
        };
        let len = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as usize;
        let Some((chunk, next)) = body.split_at_checked(len) else {
            return Err("a chunk is longer than the file".to_owned());
        };
        match &header[..4] {
            b"fmt " => block_align = Some(validate_fmt_chunk(chunk)?),
            b"fact" if len != 4 => return Err(format!("`fact` chunk of {len} bytes")),
            b"data" => {
                let Some(align) = block_align else {
                    return Err("`data` precedes `fmt `".to_owned());
                };
                if len == 0 || !len.is_multiple_of(align) {
                    return Err(format!("`data` holds {len} bytes, not whole frames"));
                }
                return Ok(());
            }
            _ => {}
        }
        rest = next;
    }
}

/// Returns the frame size in bytes.
fn validate_fmt_chunk(chunk: &[u8]) -> Result<usize, String> {
    if !matches!(chunk.len(), 16 | 18 | 40) {
        return Err(format!("`fmt ` chunk of {} bytes", chunk.len()));
    }
    let short = |at: usize| u16::from_le_bytes([chunk[at], chunk[at + 1]]);
    let long = |at: usize| u32::from(short(at)) | (u32::from(short(at + 2)) << 16);
    let (format, channels, rate) = (short(0), short(2), long(4));
    let (byte_rate, block_align, bits) = (long(8), short(12), short(14));
    if format != 1 {
        return Err(format!("audio format {format} is not PCM"));
    }
    if !(1..=2).contains(&channels) || !(8_000..=96_000).contains(&rate) || !matches!(bits, 8 | 16)
    {
        return Err(format!(
            "unsupported layout: {channels} channels, {rate} Hz, {bits} bits"
        ));
    }
    if block_align != channels * (bits / 8) || byte_rate != rate * u32::from(block_align) {
        return Err("inconsistent block align or byte rate".to_owned());
    }
    Ok(usize::from(block_align))
}

pub(crate) fn play_sounds(
    mut commands: Commands,
    (hearing, rig, director): (Res<Hearing>, Res<CameraRig>, Res<CutsceneDirector>),
    mut sounds: MessageReader<PlaySound>,
    voices: Query<(Entity, &Voice)>,
) {
    if director.is_active() {
        sounds.clear();
        for (entity, _) in &voices {
            commands.entity(entity).try_despawn();
        }
        return;
    }
    let mut loudest = HashMap::new();
    for sound in sounds.read() {
        let volume = hearing.loudness(rig.settled_pos, sound.at, sound.volume);
        let best = loudest.entry(sound.clip.id()).or_insert((0.0, sound));
        if volume > best.0 {
            *best = (volume, sound);
        }
    }
    for (clip, (volume, sound)) in loudest {
        if volume == 0.0 {
            continue;
        }
        if let Some((entity, voice)) = voices.iter().find(|(_, voice)| voice.clip == clip) {
            if voice.volume > volume {
                continue;
            }
            commands.entity(entity).try_despawn();
        }
        commands.spawn((
            Voice { clip, volume },
            AudioPlayer::new(sound.clip.clone()),
            PlaybackSettings::DESPAWN
                .with_volume(Volume::Linear(volume))
                .with_speed(sound.speed),
        ));
    }
}

/// Only what is heard is played.
pub(crate) fn hum(
    mut commands: Commands,
    (hearing, rig, director): (Res<Hearing>, Res<CameraRig>, Res<CutsceneDirector>),
    hums: Query<(Entity, &Hum, &Transform)>,
    players: Query<(), With<AudioPlayer>>,
    mut sinks: Query<&mut AudioSink>,
    mut ended: RemovedComponents<Hum>,
) {
    for entity in ended.read() {
        if let Ok(mut entity) = commands.get_entity(entity) {
            entity.remove::<(AudioPlayer, AudioSink)>();
        }
    }
    for (entity, hum, place) in &hums {
        let at = place.translation.truncate();
        let volume = hearing.loudness(rig.settled_pos, at, hum.volume);
        let is_heard = volume > 0.0 && !director.is_active();
        let plays = players.contains(entity);
        if is_heard && !plays {
            let settings = PlaybackSettings {
                duration: hum.length,
                ..PlaybackSettings::LOOP.with_volume(Volume::Linear(volume))
            };
            let player = AudioPlayer::new(hum.clip.clone());
            commands.entity(entity).insert((player, settings));
        } else if !is_heard && plays {
            commands.entity(entity).remove::<(AudioPlayer, AudioSink)>();
        } else if let Ok(mut sink) = sinks.get_mut(entity) {
            sink.set_volume(Volume::Linear(volume));
        }
    }
}

/// Linear hush/fade envelope for background music channels (`hush` in `0.0..=1.0`,
/// where `0.0` is full volume and `1.0` is silent).
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct MusicFade {
    /// Attenuation fraction in `0.0..=1.0` (`0.0` = full volume, `1.0` = silent).
    pub hush: f32,
    /// Rate of change of [`Self::hush`] per second (positive fades out, negative fades in).
    pub rate: f32,
}

impl MusicFade {
    pub const fn new(hush: f32, rate: f32) -> Self {
        Self { hush, rate }
    }

    /// Advances the fade envelope by `dt` seconds.
    pub fn step(&mut self, dt: f32) {
        self.hush = (self.hush + self.rate * dt).clamp(0.0, 1.0);
    }

    /// Linear gain multiplier in `0.0..=1.0` (`1.0 - hush`).
    pub fn gain(&self) -> f32 {
        (1.0 - self.hush).clamp(0.0, 1.0)
    }

    /// Starts fading out toward silence at `rate` per second.
    pub fn fade_out(&mut self, rate: f32) {
        self.rate = rate.abs();
    }

    /// Starts fading in toward full volume at `rate` per second.
    pub fn fade_in(&mut self, rate: f32) {
        self.rate = -rate.abs();
    }

    /// Resets immediately to full volume with no active fade.
    pub fn reset(&mut self) {
        self.hush = 0.0;
        self.rate = 0.0;
    }

    /// Returns `true` while fading toward silence.
    pub fn is_fading_out(&self) -> bool {
        self.rate > 0.0
    }

    /// Returns `true` when any fade rate is active.
    pub fn is_active(&self) -> bool {
        self.rate != 0.0
    }
}

/// Despawns all active entities marked with `M` and spawns a new music track when
/// `clip` is `Some`.
pub fn replace_music_track<M: Component + Default>(
    commands: &mut Commands,
    existing: &Query<(Entity, Option<&mut AudioSink>), With<M>>,
    clip: Option<Handle<AudioSource>>,
    looped: bool,
    volume: f32,
) {
    for (entity, _) in existing {
        commands.entity(entity).try_despawn();
    }
    if let Some(clip) = clip {
        let playback = if looped {
            PlaybackSettings::LOOP
        } else {
            PlaybackSettings::ONCE
        };
        commands.spawn((
            AudioPlayer::new(clip),
            playback.with_volume(Volume::Linear(volume.max(0.0))),
            M::default(),
        ));
    }
}

/// Updates the linear volume of all active audio sinks marked with `M`.
pub fn set_music_volume<M: Component>(
    existing: &mut Query<(Entity, Option<&mut AudioSink>), With<M>>,
    volume: f32,
) {
    let target = Volume::Linear(volume.max(0.0));
    for (_, sink) in existing.iter_mut() {
        if let Some(mut sink) = sink {
            sink.set_volume(target);
        }
    }
}

/// What sounds when the game time stops goes on with it. A sound that starts during the
/// pause, of a menu for example, is heard.
pub(crate) fn hold_sounds(
    time: Option<Res<Time<Virtual>>>,
    sinks: Query<&AudioSink>,
    mut held: Local<bool>,
) {
    let is_paused = time.is_some_and(|time| time.is_paused());
    if std::mem::replace(&mut *held, is_paused) == is_paused {
        return;
    }
    for sink in &sinks {
        if is_paused {
            sink.pause();
        } else {
            sink.play();
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::PlatformerCorePlugin;
    use crate::cutscene::{CutsceneLibrary, PlayCutsceneEvent, parse_cutscene_json};
    use bevy::audio::Decodable;
    use bevy::ecs::system::RunSystemOnce;

    /// Everything within 100 pixels of the camera is heard in full, and nothing beyond
    /// 300.
    fn app() -> App {
        let mut app = App::new();
        app.add_plugins(PlatformerCorePlugin)
            .insert_resource(Hearing {
                near: Vec2::splat(100.0),
                fade: 200.0,
                volume: 0.5,
            });
        app
    }

    fn clip(number: u128) -> Handle<AudioSource> {
        Handle::Uuid(bevy::asset::uuid::Uuid::from_u128(number), default())
    }

    fn play(app: &mut App, number: u128, x: f32) {
        app.world_mut().write_message(PlaySound {
            clip: clip(number),
            at: Vec2::new(x, 0.0),
            volume: 1.0,
            speed: 1.0,
        });
    }

    fn voices(app: &mut App) -> Vec<(Entity, f32)> {
        let world = app.world_mut();
        let mut voices = world.query::<(Entity, &Voice)>();
        let voices = voices.iter(world);
        voices
            .map(|(entity, voice)| (entity, voice.volume))
            .collect()
    }

    #[test]
    fn sounds_fade_with_the_distance() {
        for (x, expected) in [(0.0, 0.5), (-100.0, 0.5), (200.0, 0.25), (300.0, 0.0)] {
            let mut app = app();
            play(&mut app, 1, x);
            app.update();
            let heard = voices(&mut app).first().map_or(0.0, |voice| voice.1);
            assert_eq!(heard, expected, "at {x}");
        }
    }

    #[test]
    fn a_clip_sounds_once_and_the_louder_one_goes_on() {
        let mut app = app();
        play(&mut app, 1, 200.0);
        play(&mut app, 1, 0.0);
        play(&mut app, 2, 200.0);
        app.update();
        assert_eq!(voices(&mut app).len(), 2);
        let near = voices(&mut app).into_iter().find(|voice| voice.1 == 0.5);

        play(&mut app, 1, 200.0);
        app.update();
        assert_eq!(voices(&mut app).len(), 2);
        assert!(voices(&mut app).contains(&near.unwrap()));

        play(&mut app, 1, 0.0);
        app.update();
        assert_eq!(voices(&mut app).len(), 2);
        assert!(!voices(&mut app).contains(&near.unwrap()));
    }

    fn hums(app: &App, entity: Entity) -> bool {
        app.world().get::<AudioPlayer>(entity).is_some()
    }

    #[test]
    fn a_hum_goes_on_while_it_is_near_and_there() {
        let mut app = app();
        let hum = Hum {
            clip: clip(1),
            volume: 1.0,
            length: None,
        };
        let entity = app.world_mut().spawn(hum.clone()).id();
        let step = |app: &mut App, x: f32| {
            app.world_mut()
                .get_mut::<Transform>(entity)
                .unwrap()
                .translation
                .x = x;
            app.update();
            hums(app, entity)
        };
        assert!(step(&mut app, 0.0));
        assert!(step(&mut app, 250.0));
        assert!(!step(&mut app, 400.0));
        assert!(step(&mut app, 0.0));
        app.world_mut().entity_mut(entity).remove::<Hum>();
        assert!(!step(&mut app, 0.0));
    }

    #[test]
    fn a_film_silences_the_level() {
        let mut app = app();
        let film = parse_cutscene_json(r#"{"id": "film", "duration": 10}"#).unwrap();
        let mut library = app.world_mut().resource_mut::<CutsceneLibrary>();
        library.insert(film, "".into());
        let hum = Hum {
            clip: clip(1),
            volume: 1.0,
            length: None,
        };
        let entity = app.world_mut().spawn(hum).id();
        play(&mut app, 2, 0.0);
        app.update();
        assert!(hums(&app, entity) && voices(&mut app).len() == 1);

        let id = "film".into();
        app.world_mut().write_message(PlayCutsceneEvent { id });
        play(&mut app, 3, 0.0);
        app.update();
        assert!(!hums(&app, entity) && voices(&mut app).is_empty());
    }

    fn chunk(id: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = id.to_vec();
        out.extend((body.len() as u32).to_le_bytes());
        out.extend(body);
        out
    }

    fn riff(chunks: &[Vec<u8>]) -> Vec<u8> {
        let body: Vec<u8> = chunks.concat();
        let mut out = b"RIFF".to_vec();
        out.extend((body.len() as u32 + 4).to_le_bytes());
        out.extend(b"WAVE");
        out.extend(body);
        out
    }

    /// A `fmt ` body; fields are format, channels, rate, byte rate, block
    /// align and bits.
    fn fmt_body(
        format: u16,
        channels: u16,
        rate: u32,
        byte_rate: u32,
        align: u16,
        bits: u16,
    ) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend(format.to_le_bytes());
        out.extend(channels.to_le_bytes());
        out.extend(rate.to_le_bytes());
        out.extend(byte_rate.to_le_bytes());
        out.extend(align.to_le_bytes());
        out.extend(bits.to_le_bytes());
        out
    }

    /// A canonical `fmt ` body padded to `size` bytes.
    fn pcm(channels: u16, rate: u32, bits: u16, size: usize) -> Vec<u8> {
        let align = channels * (bits / 8);
        let mut body = fmt_body(1, channels, rate, rate * u32::from(align), align, bits);
        body.resize(size, 0);
        body
    }

    pub(crate) fn wav(channels: u16, bits: u16) -> Vec<u8> {
        riff(&[
            chunk(b"fmt ", &pcm(channels, 22_050, bits, 16)),
            chunk(b"data", &[0; 16]),
        ])
    }

    /// Runs the decoder that playback uses; it panics on a file hound rejects.
    fn decode(bytes: &[u8]) -> usize {
        let source = AudioSource {
            bytes: bytes.to_vec().into(),
        };
        let mut samples = 0;
        for _ in source.decoder().by_ref().take(1024) {
            samples += 1;
        }
        samples
    }

    #[test]
    fn accepts_pcm_wav_that_playback_can_decode() {
        for channels in [1, 2] {
            for bits in [8, 16] {
                let bytes = wav(channels, bits);
                assert_eq!(validate_pcm_wav(&bytes), Ok(()), "{channels}ch {bits}bit");
                assert_eq!(decode(&bytes), 16 / usize::from(bits / 8));
            }
        }
        let data = chunk(b"data", &[0; 4]);
        for bytes in [
            riff(&[chunk(b"fmt ", &pcm(1, 8_000, 16, 18)), data.clone()]),
            riff(&[chunk(b"fmt ", &pcm(2, 96_000, 16, 40)), data.clone()]),
            riff(&[
                chunk(b"LIST", &[0; 6]),
                chunk(b"fmt ", &pcm(1, 22_050, 16, 16)),
                chunk(b"fact", &[0; 4]),
                chunk(b"junk", &[0; 3]),
                data.clone(),
            ]),
        ] {
            assert_eq!(validate_pcm_wav(&bytes), Ok(()));
            assert_eq!(decode(&bytes), 2);
        }
    }

    #[test]
    fn rejects_wav_that_playback_cannot_decode() {
        let fmt = chunk(b"fmt ", &pcm(1, 22_050, 16, 16));
        let data = chunk(b"data", &[0; 4]);
        let with_fmt = |body: Vec<u8>| riff(&[chunk(b"fmt ", &body), data.clone()]);
        let mut wrong_magic = wav(1, 16);
        wrong_magic[0] = b'X';
        let mut wrong_tag = wav(1, 16);
        wrong_tag[8] = b'X';
        let mut truncated = wav(1, 16);
        truncated.pop();
        let mut huge_chunk = riff(&[chunk(b"junk", &[]), fmt.clone(), data.clone()]);
        huge_chunk[16..20].copy_from_slice(&u32::MAX.to_le_bytes());
        for (name, bytes) in [
            ("empty", Vec::new()),
            ("short header", b"RIFF\0\0\0\0WAV".to_vec()),
            ("no RIFF", wrong_magic),
            ("no WAVE", wrong_tag),
            ("fmt size 14", with_fmt(pcm(1, 22_050, 16, 14))),
            ("fmt size 17", with_fmt(pcm(1, 22_050, 16, 17))),
            (
                "float format",
                with_fmt(fmt_body(3, 1, 22_050, 44_100, 2, 16)),
            ),
            ("no channels", with_fmt(fmt_body(1, 0, 22_050, 0, 0, 16))),
            (
                "3 channels",
                with_fmt(fmt_body(1, 3, 22_050, 132_300, 6, 16)),
            ),
            ("slow rate", with_fmt(pcm(1, 7_999, 16, 16))),
            ("fast rate", with_fmt(pcm(1, 96_001, 16, 16))),
            ("24 bit", with_fmt(pcm(1, 22_050, 24, 16))),
            ("12 bit", with_fmt(fmt_body(1, 1, 22_050, 22_050, 1, 12))),
            (
                "block align",
                with_fmt(fmt_body(1, 1, 22_050, 88_200, 4, 16)),
            ),
            ("byte rate", with_fmt(fmt_body(1, 1, 22_050, 44_101, 2, 16))),
            ("short fmt", riff(&[chunk(b"fmt ", &[1, 0])])),
            ("data first", riff(&[data.clone(), fmt.clone()])),
            ("no data", riff(std::slice::from_ref(&fmt))),
            ("empty data", riff(&[fmt.clone(), chunk(b"data", &[])])),
            ("truncated data", truncated),
            (
                "half frame",
                riff(&[
                    chunk(b"fmt ", &pcm(2, 22_050, 16, 16)),
                    chunk(b"data", &[0; 6]),
                ]),
            ),
            (
                "fact size",
                riff(&[fmt.clone(), chunk(b"fact", &[0; 8]), data.clone()]),
            ),
            ("huge chunk", huge_chunk),
            (
                // hound skips no pad byte after an odd chunk, so it loses its place.
                "padded odd chunk",
                riff(&[
                    fmt.clone(),
                    [chunk(b"junk", &[0; 3]), vec![0]].concat(),
                    data.clone(),
                ]),
            ),
        ] {
            assert!(validate_pcm_wav(&bytes).is_err(), "accepted {name}");
        }
    }

    #[test]
    fn whatever_it_accepts_decodes_without_panicking() {
        let base = riff(&[
            chunk(b"fmt ", &pcm(2, 22_050, 16, 18)),
            chunk(b"fact", &[2, 0, 0, 0]),
            chunk(b"data", &[0; 8]),
        ]);
        assert_eq!(validate_pcm_wav(&base), Ok(()));
        let mut variants: Vec<Vec<u8>> = (0..base.len()).map(|len| base[..len].to_vec()).collect();
        for i in 0..base.len() {
            for value in [
                0,
                1,
                2,
                4,
                8,
                16,
                18,
                40,
                0x7f,
                0xff,
                base[i].wrapping_add(1),
            ] {
                let mut mutated = base.clone();
                mutated[i] = value;
                variants.push(mutated);
            }
        }
        for bytes in variants {
            if validate_pcm_wav(&bytes).is_ok() {
                decode(&bytes);
            }
        }
    }

    #[derive(Component, Default)]
    struct TestMusic;

    #[test]
    fn music_fade_steps_clamps_and_computes_gain() {
        let mut fade = MusicFade::default();
        assert_eq!(fade.gain(), 1.0);
        assert!(!fade.is_active());

        fade.fade_out(0.5);
        assert!(fade.is_fading_out());
        fade.step(1.0);
        assert!((fade.hush - 0.5).abs() < 1e-5);
        assert!((fade.gain() - 0.5).abs() < 1e-5);

        fade.step(2.0);
        assert_eq!(fade.hush, 1.0);
        assert_eq!(fade.gain(), 0.0);

        fade.fade_in(1.0);
        assert!(!fade.is_fading_out());
        fade.step(0.25);
        assert!((fade.gain() - 0.25).abs() < 1e-5);

        fade.reset();
        assert_eq!(fade.gain(), 1.0);
        assert!(!fade.is_active());
    }

    #[test]
    fn replace_music_track_swaps_entities_and_clears_on_none() {
        let mut app = App::new();
        let a = clip(10);
        let b = clip(20);
        let run = |app: &mut App, next: Option<Handle<AudioSource>>, looped: bool, vol: f32| {
            app.world_mut()
                .run_system_once(
                    move |mut commands: Commands,
                          existing: Query<(Entity, Option<&mut AudioSink>), With<TestMusic>>| {
                        replace_music_track(&mut commands, &existing, next.clone(), looped, vol);
                    },
                )
                .unwrap();
        };

        run(&mut app, Some(a.clone()), true, 0.4);
        assert_eq!(
            app.world_mut()
                .query_filtered::<&AudioPlayer, With<TestMusic>>()
                .iter(app.world())
                .count(),
            1
        );

        run(&mut app, Some(b.clone()), false, 0.6);
        let players: Vec<_> = app
            .world_mut()
            .query_filtered::<(&AudioPlayer, &PlaybackSettings), With<TestMusic>>()
            .iter(app.world())
            .collect();
        assert_eq!(players.len(), 1);
        assert_eq!(players[0].0.0, b);
        assert!(matches!(players[0].1.mode, bevy::audio::PlaybackMode::Once));

        run(&mut app, None, true, 0.0);
        assert_eq!(
            app.world_mut()
                .query_filtered::<&AudioPlayer, With<TestMusic>>()
                .iter(app.world())
                .count(),
            0
        );
    }
}
