//! Headless offscreen frame capture driven by scripted key sequences.
//!
//! Configured from environment variables `<PREFIX>_CAPTURE` (output directory),
//! `<PREFIX>_KEYS` (space-separated steps like `"R60 RJ20 .30"`), `<PREFIX>_EVERY`
//! (save every Nth frame) and `<PREFIX>_RATE` (fixed frame rate, default 60 Hz).

use std::collections::VecDeque;
use std::env;
use std::path::PathBuf;
use std::time::Duration;

use bevy::app::ScheduleRunnerPlugin;
use bevy::camera::{ImageRenderTarget, RenderTarget};
use bevy::prelude::*;
use bevy::render::render_resource::{TextureFormat, TextureUsages};
use bevy::render::view::screenshot::{Screenshot, save_to_disk};
use bevy::time::TimeUpdateStrategy;

use crate::CoreSystemSet;

/// Warm-up frames for render pipelines before the first frame is captured.
const WARM_UP: u32 = 30;
/// Maximum frames to wait for screenshots to hit disk before failing.
const FLUSH_LIMIT: u32 = 600;

/// One step of a scripted input sequence: hold `keys` for `frames` ticks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub keys: Vec<KeyCode>,
    pub frames: u32,
}

/// Parses a whitespace-separated sequence of steps such as `"R60 RJ20 .30"`,
/// resolving each non-`.` character through `key_of`.
pub fn parse_steps(
    text: &str,
    mut key_of: impl FnMut(char) -> Option<KeyCode>,
) -> Result<VecDeque<Step>, String> {
    text.split_whitespace()
        .map(|step| {
            let digits = step
                .find(|c: char| c.is_ascii_digit())
                .ok_or_else(|| format!("no number of frames in `{step}`"))?;
            let (letters, frames) = step.split_at(digits);
            let keys = letters
                .chars()
                .filter(|&letter| letter != '.')
                .map(|letter| {
                    key_of(letter).ok_or_else(|| format!("unknown key `{letter}` in `{step}`"))
                })
                .collect::<Result<_, _>>()?;
            let frames = frames.parse().map_err(|err| format!("`{step}`: {err}"))?;
            Ok(Step { keys, frames })
        })
        .collect()
}

/// Offscreen capture configuration and runtime state.
#[derive(Resource)]
pub struct Capture {
    folder: PathBuf,
    steps: VecDeque<Step>,
    every: u32,
    rate: u32,
    warm_up: u32,
    frame: u32,
    target: Handle<Image>,
    files: Vec<PathBuf>,
    waited: u32,
}

impl Capture {
    /// Reads `<prefix>_CAPTURE`, `<prefix>_KEYS`, `<prefix>_EVERY` and `<prefix>_RATE`.
    /// Returns `Ok(None)` when `<prefix>_CAPTURE` is unset.
    pub fn from_env(
        prefix: &str,
        key_of: impl FnMut(char) -> Option<KeyCode>,
    ) -> Result<Option<Self>, String> {
        let Some(folder) = env::var_os(format!("{prefix}_CAPTURE")) else {
            return Ok(None);
        };
        let keys_raw = env::var(format!("{prefix}_KEYS")).unwrap_or_else(|_| ".1".into());
        let steps = parse_steps(&keys_raw, key_of)?;
        let number = |suffix: &str, default: u32| {
            let name = format!("{prefix}_{suffix}");
            match env::var(&name) {
                Ok(text) => text
                    .parse()
                    .ok()
                    .filter(|&number| number > 0)
                    .ok_or_else(|| format!("{name} is not a positive number")),
                Err(_) => Ok(default),
            }
        };
        Ok(Some(Self {
            folder: folder.into(),
            steps,
            every: number("EVERY", 1)?,
            rate: number("RATE", 60)?,
            warm_up: WARM_UP,
            frame: 0,
            target: Handle::default(),
            files: Vec::new(),
            waited: 0,
        }))
    }

    /// Replaces the window loop with a deterministic fixed-step runner and installs
    /// scripted key playback and frame saving.
    pub fn install(self, app: &mut App) {
        let frame = Duration::from_secs(1) / self.rate;
        app.insert_resource(self)
            .add_plugins(ScheduleRunnerPlugin::run_loop(Duration::ZERO))
            .insert_resource(TimeUpdateStrategy::ManualDuration(frame))
            .add_systems(Update, press_keys.before(CoreSystemSet::Input))
            .add_systems(PostUpdate, save_frame);
    }

    /// Creates the offscreen texture the camera renders into.
    pub fn create_target(&mut self, size: UVec2, images: &mut Assets<Image>) -> RenderTarget {
        let mut image =
            Image::new_target_texture(size.x, size.y, TextureFormat::Rgba8UnormSrgb, None);
        image.texture_descriptor.usage |= TextureUsages::COPY_SRC;
        self.target = images.add(image);
        RenderTarget::Image(ImageRenderTarget {
            handle: self.target.clone(),
            scale_factor: 1.0,
        })
    }
}

fn press_keys(mut capture: ResMut<Capture>, mut keys: ResMut<ButtonInput<KeyCode>>) {
    if capture.warm_up > 0 {
        capture.warm_up -= 1;
        return;
    }
    while capture.steps.front().is_some_and(|step| step.frames == 0) {
        capture.steps.pop_front();
    }
    let wanted = match capture.steps.front_mut() {
        Some(step) => {
            step.frames -= 1;
            step.keys.clone()
        }
        None => Vec::new(),
    };
    let released: Vec<_> = keys
        .get_pressed()
        .filter(|key| !wanted.contains(key))
        .copied()
        .collect();
    for key in released {
        keys.release(key);
    }
    for key in wanted {
        keys.press(key);
    }
}

fn save_frame(
    mut capture: ResMut<Capture>,
    mut commands: Commands,
    mut exit: MessageWriter<AppExit>,
) {
    if capture.warm_up > 0 {
        return;
    }
    if !capture.steps.is_empty() {
        if capture.frame.is_multiple_of(capture.every) {
            let path = capture.folder.join(format!("{:05}.png", capture.frame));
            commands
                .spawn(Screenshot::image(capture.target.clone()))
                .observe(save_to_disk(path.clone()));
            capture.files.push(path);
        }
        capture.frame += 1;
        return;
    }
    capture.waited += 1;
    if capture.files.iter().all(|file| file.exists()) {
        exit.write(AppExit::Success);
    } else if capture.waited > FLUSH_LIMIT {
        error!("not all frames were saved to {}", capture.folder.display());
        exit.write(AppExit::error());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_keys(c: char) -> Option<KeyCode> {
        match c {
            'R' => Some(KeyCode::ArrowRight),
            'J' => Some(KeyCode::Space),
            _ => None,
        }
    }

    #[test]
    fn steps_parse_held_keys_and_frame_counts() {
        let step = |keys: &[KeyCode], frames| Step {
            keys: keys.to_vec(),
            frames,
        };
        assert_eq!(
            parse_steps("R60 RJ2 .30", test_keys),
            Ok(VecDeque::from([
                step(&[KeyCode::ArrowRight], 60),
                step(&[KeyCode::ArrowRight, KeyCode::Space], 2),
                step(&[], 30),
            ]))
        );
        for broken in ["R", "X5", "5R"] {
            assert!(parse_steps(broken, test_keys).is_err(), "{broken}");
        }
    }
}
