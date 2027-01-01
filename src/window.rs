//! Window lifecycle helpers shared across Bevy 2D platformers:
//! environment-driven initial borderless fullscreen, runtime fullscreen toggle
//! shortcuts (`F11`, `Alt+Enter`, `Cmd+F`), and optional startup maximization.

use bevy::prelude::*;
use bevy::window::{MonitorSelection, PrimaryWindow, WindowMode};

/// Parses a truthy env value (`1`, `true`, `yes`, `on`) into
/// [`WindowMode::BorderlessFullscreen`], forcing [`WindowMode::Windowed`]
/// whenever `disable_override` is `true` (e.g. during offscreen screenshots).
pub fn parse_fullscreen_flag(value: Option<&str>, disable_override: bool) -> WindowMode {
    if disable_override {
        return WindowMode::Windowed;
    }
    match value.map(str::trim) {
        Some(v)
            if v == "1"
                || v.eq_ignore_ascii_case("true")
                || v.eq_ignore_ascii_case("yes")
                || v.eq_ignore_ascii_case("on") =>
        {
            WindowMode::BorderlessFullscreen(MonitorSelection::Current)
        }
        _ => WindowMode::Windowed,
    }
}

/// Resolves the initial [`WindowMode`] from environment variable `fullscreen_env`,
/// forcing windowed mode if `disable_env` is present in the environment.
pub fn initial_window_mode(fullscreen_env: &str, disable_env: Option<&str>) -> WindowMode {
    let val = std::env::var(fullscreen_env).ok();
    let disabled = disable_env.is_some_and(|env| std::env::var_os(env).is_some());
    parse_fullscreen_flag(val.as_deref(), disabled)
}

/// Toggles borderless fullscreen on `Alt+Enter`, `Cmd+F`, or `F11`.
pub fn toggle_fullscreen(
    keys: Res<ButtonInput<KeyCode>>,
    mut windows: Query<&mut Window, With<PrimaryWindow>>,
) {
    let alt = keys.any_pressed([KeyCode::AltLeft, KeyCode::AltRight]);
    let cmd = keys.any_pressed([KeyCode::SuperLeft, KeyCode::SuperRight]);
    let triggered = keys.just_pressed(KeyCode::F11)
        || (alt && keys.just_pressed(KeyCode::Enter))
        || (cmd && keys.just_pressed(KeyCode::KeyF));
    if !triggered {
        return;
    }
    if let Ok(mut window) = windows.single_mut() {
        window.mode = match window.mode {
            WindowMode::Windowed => WindowMode::BorderlessFullscreen(MonitorSelection::Current),
            _ => WindowMode::Windowed,
        };
    }
}

/// Maximizes the primary window on startup when running in windowed mode.
pub fn maximize_window(mut windows: Query<&mut Window, With<PrimaryWindow>>) {
    #[cfg(not(target_arch = "wasm32"))]
    if let Ok(mut window) = windows.single_mut()
        && window.mode == WindowMode::Windowed
    {
        window.set_maximized(true);
    }
    #[cfg(target_arch = "wasm32")]
    let _ = &mut windows;
}

/// Optional plugin registering [`toggle_fullscreen`] and (when enabled)
/// [`maximize_window`].
#[derive(Debug, Clone, Copy, Default)]
pub struct WindowControlsPlugin {
    pub maximize_on_start: bool,
}

impl WindowControlsPlugin {
    pub fn maximized() -> Self {
        Self {
            maximize_on_start: true,
        }
    }
}

impl Plugin for WindowControlsPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(Update, toggle_fullscreen);
        if self.maximize_on_start {
            app.add_systems(Startup, maximize_window);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_fullscreen_flag_respects_env_and_disable_override() {
        assert_eq!(parse_fullscreen_flag(None, false), WindowMode::Windowed);
        assert_eq!(
            parse_fullscreen_flag(Some("0"), false),
            WindowMode::Windowed
        );
        assert_eq!(
            parse_fullscreen_flag(Some("1"), false),
            WindowMode::BorderlessFullscreen(MonitorSelection::Current)
        );
        assert_eq!(
            parse_fullscreen_flag(Some("true"), false),
            WindowMode::BorderlessFullscreen(MonitorSelection::Current)
        );
        assert_eq!(
            parse_fullscreen_flag(Some("yes"), false),
            WindowMode::BorderlessFullscreen(MonitorSelection::Current)
        );
        assert_eq!(
            parse_fullscreen_flag(Some("on"), false),
            WindowMode::BorderlessFullscreen(MonitorSelection::Current)
        );
        assert_eq!(parse_fullscreen_flag(Some("1"), true), WindowMode::Windowed);
    }

    #[test]
    fn toggle_fullscreen_responds_only_to_fullscreen_shortcuts() {
        let mut app = App::new();
        app.init_resource::<ButtonInput<KeyCode>>();
        app.add_plugins(WindowControlsPlugin::default());
        let win = app
            .world_mut()
            .spawn((Window::default(), PrimaryWindow))
            .id();

        // Plain Enter and plain F must not toggle fullscreen.
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .press(KeyCode::Enter);
        app.update();
        assert_eq!(
            app.world().entity(win).get::<Window>().unwrap().mode,
            WindowMode::Windowed
        );
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .reset_all();
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .press(KeyCode::KeyF);
        app.update();
        assert_eq!(
            app.world().entity(win).get::<Window>().unwrap().mode,
            WindowMode::Windowed
        );

        // Alt+Enter toggles to BorderlessFullscreen.
        {
            let mut keys = app.world_mut().resource_mut::<ButtonInput<KeyCode>>();
            keys.reset_all();
            keys.press(KeyCode::AltLeft);
            keys.press(KeyCode::Enter);
        }
        app.update();
        assert_eq!(
            app.world().entity(win).get::<Window>().unwrap().mode,
            WindowMode::BorderlessFullscreen(MonitorSelection::Current)
        );

        // Cmd+F toggles back to Windowed.
        {
            let mut keys = app.world_mut().resource_mut::<ButtonInput<KeyCode>>();
            keys.reset_all();
            keys.press(KeyCode::SuperLeft);
            keys.press(KeyCode::KeyF);
        }
        app.update();
        assert_eq!(
            app.world().entity(win).get::<Window>().unwrap().mode,
            WindowMode::Windowed
        );

        // F11 toggles to BorderlessFullscreen.
        {
            let mut keys = app.world_mut().resource_mut::<ButtonInput<KeyCode>>();
            keys.reset_all();
            keys.press(KeyCode::F11);
        }
        app.update();
        assert_eq!(
            app.world().entity(win).get::<Window>().unwrap().mode,
            WindowMode::BorderlessFullscreen(MonitorSelection::Current)
        );
    }
}
