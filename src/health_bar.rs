//! Arcade-style boss health gauge with a delayed trailing damage bar and
//! automatic post-death hide countdown.

use bevy::prelude::*;
use bevy::sprite::Anchor;

/// Visual and timing parameters for a [`HealthBar`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HealthBarStyle {
    /// Full inner bar width in world/camera pixels.
    pub width: f32,
    /// Inner bar height in world/camera pixels.
    pub height: f32,
    /// Outer border frame size behind the bar.
    pub frame_size: Vec2,
    /// Local translation relative to its parent (typically the active camera).
    pub offset: Vec3,
    pub fill_color: Color,
    pub trail_color: Color,
    pub frame_color: Color,
    /// Exponential fill catch-up rate when healing (`share > fill`).
    pub heal_rate: f32,
    /// Seconds the white damage trail pauses before shrinking after a hit.
    pub trail_delay: f32,
    /// Linear pixels-per-second decay speed of the white trail.
    pub trail_speed: f32,
    /// Seconds the bar remains visible after reaching `0.0` health.
    pub hide_after_death: f32,
}

impl Default for HealthBarStyle {
    fn default() -> Self {
        Self {
            width: 252.0,
            height: 4.0,
            frame_size: Vec2::new(255.0, 7.0),
            offset: Vec3::new(0.0, 120.0, 520.0),
            fill_color: Color::srgb(0.661_764_74, 0.0, 0.0),
            trail_color: Color::WHITE,
            frame_color: Color::BLACK,
            heal_rate: 5.0,
            trail_delay: 0.3,
            trail_speed: 40.0,
            hide_after_death: 3.0,
        }
    }
}

/// Marker distinguishing the primary fill bar from its delayed trailing damage bar.
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub enum HealthGauge {
    Fill,
    Trail,
}

/// Runtime state of a camera-attached boss [`HealthBar`].
#[derive(Component, Debug, Clone)]
pub struct HealthBar {
    fill: f32,
    trail: f32,
    delay: f32,
    death_left: f32,
    style: HealthBarStyle,
}

impl HealthBar {
    pub fn new(style: HealthBarStyle) -> Self {
        Self {
            fill: style.width,
            trail: style.width,
            delay: 0.0,
            death_left: style.hide_after_death,
            style,
        }
    }

    pub fn fill_width(&self) -> f32 {
        self.fill
    }

    pub fn trail_width(&self) -> f32 {
        self.trail
    }

    pub fn style(&self) -> &HealthBarStyle {
        &self.style
    }

    /// Returns `true` once health has reached zero and the post-death hold expired.
    pub fn is_finished(&self, share: f32) -> bool {
        share <= 0.0 && self.death_left <= 0.0
    }

    /// Returns the sprite size for either the [`HealthGauge::Fill`] or
    /// [`HealthGauge::Trail`] child sprite.
    pub fn gauge_size(&self, kind: HealthGauge) -> Vec2 {
        let width = match kind {
            HealthGauge::Fill => self.fill,
            HealthGauge::Trail => self.trail,
        };
        Vec2::new(width, self.style.height)
    }

    /// Advances the bar toward `share` (`0.0..=1.0`) over `dt` seconds.
    ///
    /// Damage snaps the fill immediately and holds the trail for `trail_delay`
    /// before decaying it smoothly; healing eases fill upward and snaps the trail.
    pub fn step(&mut self, share: f32, dt: f32) {
        if share <= 0.0 {
            self.death_left -= dt;
        }
        let full = self.style.width;
        let goal = share.clamp(0.0, 1.0) * full;
        if goal > self.fill {
            self.fill += (goal - self.fill) * (self.style.heal_rate * dt).min(1.0);
            self.trail = self.fill;
        } else if goal < self.fill {
            if self.trail <= self.fill {
                self.delay = self.style.trail_delay;
            }
            self.fill = goal;
        }
        self.delay -= dt;
        if self.delay <= 0.0 {
            let trail = (self.trail - self.style.trail_speed * dt).clamp(goal, full);
            self.trail = trail + (goal - trail) * dt.min(1.0);
        }
    }
}

/// Spawns a [`HealthBar`] attached to `parent` (typically the active camera),
/// initially hidden, with frame, trail, and fill child sprites.
pub fn spawn_health_bar(commands: &mut Commands, parent: Entity, style: HealthBarStyle) -> Entity {
    let full = style.width;
    let height = style.height;
    let gauge = |kind, color, z| {
        (
            kind,
            Sprite::from_color(color, Vec2::new(full, height)),
            Anchor::CENTER_LEFT,
            Transform::from_xyz(full * -0.5, 0.0, z),
        )
    };
    commands
        .spawn((
            HealthBar::new(style),
            Transform::from_translation(style.offset),
            Visibility::Hidden,
            ChildOf(parent),
            children![
                (
                    Sprite::from_color(style.frame_color, style.frame_size),
                    Transform::from_xyz(0.0, 0.0, 0.1),
                ),
                gauge(HealthGauge::Trail, style.trail_color, 0.2),
                gauge(HealthGauge::Fill, style.fill_color, 0.3),
            ],
        ))
        .id()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn damage_snaps_fill_and_trails_white_bar_after_delay() {
        let style = HealthBarStyle::default();
        let mut bar = HealthBar::new(style);
        bar.step(0.5, 0.05);
        assert!((bar.fill_width() - style.width * 0.5).abs() < 1e-3);
        assert!(
            (bar.trail_width() - style.width).abs() < 1e-3,
            "trail holds steady during initial delay"
        );

        for _ in 0..10 {
            bar.step(0.5, 0.05);
        }
        assert!(bar.trail_width() < style.width);
        assert!(bar.trail_width() > bar.fill_width());

        for _ in 0..120 {
            bar.step(0.5, 0.05);
        }
        assert!((bar.trail_width() - bar.fill_width()).abs() < 0.5);
    }

    #[test]
    fn healing_eases_fill_upward_and_matches_trail() {
        let style = HealthBarStyle::default();
        let mut bar = HealthBar::new(style);
        bar.step(0.25, 0.016);
        let damaged = bar.fill_width();
        bar.step(1.0, 0.1);
        assert!(bar.fill_width() > damaged);
        assert!((bar.trail_width() - bar.fill_width()).abs() < 1e-4);
    }

    #[test]
    fn post_death_hold_finishes_after_configured_duration() {
        let style = HealthBarStyle {
            hide_after_death: 1.0,
            ..Default::default()
        };
        let mut bar = HealthBar::new(style);
        bar.step(0.0, 0.4);
        assert!(!bar.is_finished(0.0));
        bar.step(0.0, 0.7);
        assert!(bar.is_finished(0.0));
    }

    #[test]
    fn spawn_health_bar_attaches_frame_trail_and_fill_children() {
        let mut app = App::new();
        let cam = app.world_mut().spawn_empty().id();
        let bar_entity = {
            let mut commands = app.world_mut().commands();
            spawn_health_bar(&mut commands, cam, HealthBarStyle::default())
        };
        app.world_mut().flush();

        let bar = app.world().entity(bar_entity).get::<HealthBar>().unwrap();
        assert_eq!(bar.gauge_size(HealthGauge::Fill), Vec2::new(252.0, 4.0));
        assert_eq!(bar.gauge_size(HealthGauge::Trail), Vec2::new(252.0, 4.0));
        let mut q = app.world_mut().query::<&HealthGauge>();
        assert_eq!(q.iter(app.world()).count(), 2);
    }
}
