//! Zipline cables and rider physics: catching a cable in mid-air, sliding under
//! gravity, climbing hand-over-hand, dynamic cable sag/bending, and detach impulses.

use bevy::prelude::*;

/// Vertical distance from the straight cable down to the rider's feet.
pub const HANGS: f32 = 16.0;
/// Distance from the end of the cable at which a sliding rider automatically detaches.
pub const END: f32 = 16.0;
/// Hand-over-hand climbing speed along a level or upward cable (px/s).
pub const CLIMB_SPEED: f32 = 60.0;
/// Maximum midpoint vertical sag under a rider's weight.
pub const SAG: f32 = 32.0;

/// A straight zipline segment anchored between two world points.
///
/// `from` is always the upper end (or the left end for a level cable).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ZiplineCable {
    pub from: Vec2,
    pub to: Vec2,
    pub speed: f32,
    pub is_telephone: bool,
}

impl ZiplineCable {
    /// Builds an oriented cable between endpoints `a` and `b`, applying symmetric
    /// horizontal/vertical `anchor_offset` and optional `lower_y_offset` on the lower end.
    pub fn between(
        a: Vec2,
        b: Vec2,
        anchor_offset: Vec2,
        lower_y_offset: f32,
        speed: f32,
        is_telephone: bool,
    ) -> Self {
        let is_first_upper = a.y > b.y || (a.y == b.y && a.x < b.x);
        let (from, to) = if is_first_upper { (a, b) } else { (b, a) };
        let aside = anchor_offset.x * (to.x - from.x).signum();
        Self {
            from: from + Vec2::new(aside, anchor_offset.y),
            to: to + Vec2::new(-aside, anchor_offset.y + lower_y_offset),
            speed,
            is_telephone,
        }
    }

    /// Unit direction vector from [`Self::from`] to [`Self::to`].
    #[inline]
    pub fn way(&self) -> Vec2 {
        (self.to - self.from).normalize()
    }

    /// Total Euclidean length of the cable.
    #[inline]
    pub fn length(&self) -> f32 {
        self.from.distance(self.to)
    }

    /// Returns `true` when both ends are nearly level (`|dy| < 1.0`).
    #[inline]
    pub fn is_level(&self) -> bool {
        (self.from.y - self.to.y).abs() < 1.0
    }

    /// Unsigned fraction of the horizontal span between `from.x` and `x`.
    #[inline]
    pub fn part(&self, x: f32) -> f32 {
        ((x - self.from.x) / (self.to.x - self.from.x)).abs()
    }

    /// Returns `true` when a body at `feet` moving with `vel` over `dt` crosses
    /// the cable from above and should attach.
    pub fn catches(&self, feet: Vec2, vel: Vec2, dt: f32) -> bool {
        const REACH: f32 = 6.0;
        const AHEAD: f32 = 1.2;

        let (from, to) = (self.from, self.to);
        let is_between = feet.x >= from.x.min(to.x) && feet.x <= from.x.max(to.x);
        let above = |at: Vec2| at.y - (from.y.lerp(to.y, self.part(at.x).min(1.0)) - HANGS);
        let height = above(feet);
        let falls_past = above(feet + vel * dt * AHEAD) < 0.0;
        is_between && height > 0.0 && (falls_past || (vel.y < 0.0 && height < REACH))
    }

    /// Returns `[left_end, bend_point, right_end]` for rendering a 2-segment bent
    /// cable around an optional rider `hand` position (or straight if `None`).
    pub fn bend_points(&self, hand: Option<Vec2>) -> [Vec2; 3] {
        let (left, right) = if self.from.x < self.to.x {
            (self.from, self.to)
        } else {
            (self.to, self.from)
        };
        [left, hand.unwrap_or(right), right]
    }
}

/// Evaluates the Y coordinate along a 2-segment bent cable `[left, bend, right]` at `x`.
pub fn cable_y_at(bends: [Vec2; 3], x: f32) -> f32 {
    let [left, bend, right] = bends;
    let (a, b) = if x < bend.x {
        (left, bend)
    } else {
        (bend, right)
    };
    a.y.lerp(b.y, (x - a.x) / (b.x - a.x))
}

/// Impulse returned when a rider detaches from a zipline.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ZiplineDetach {
    pub run: f32,
    pub push: f32,
    pub rise: f32,
}

/// Active rider state on a [`ZiplineCable`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ZiplineRider {
    /// Index of the cable in the level's zipline list.
    pub index: usize,
    pub cable: ZiplineCable,
    /// Distance traveled along the cable from `cable.from`.
    pub progress: f32,
    /// Travel direction along a level cable (`-1.0`, `0.0`, or `+1.0`).
    pub direction: f32,
    /// `true` while sliding along the cable (emits sparks/audio).
    pub is_sliding: bool,
}

impl ZiplineRider {
    /// Attaches a rider facing `facing` at horizontal coordinate `x`.
    pub fn attach(index: usize, cable: ZiplineCable, facing: f32, x: f32) -> Self {
        let is_even = cable.from.y == cable.to.y;
        Self {
            index,
            cable,
            progress: cable.part(x) * cable.length(),
            direction: if is_even { facing } else { cable.way().x }.signum(),
            is_sliding: false,
        }
    }

    /// Returns `true` when `side` pushes back toward the cable's upper end (or
    /// along either direction of a level cable).
    #[inline]
    pub fn is_back(&self, side: f32) -> bool {
        self.cable.is_level() || self.cable.way().x * side < -0.01
    }

    /// Returns `true` while the rider is actively climbing hand-over-hand.
    #[inline]
    pub fn climbs(&self, move_x: f32, fire_held: bool) -> bool {
        let pulls = move_x != 0.0 && self.is_back(move_x);
        !self.is_sliding && pulls && !fire_held
    }

    /// Straight-line cable Y directly above the rider's current `progress`.
    #[inline]
    pub fn height(&self) -> f32 {
        self.cable.from.y + self.cable.way().y * self.progress
    }

    /// Advances the rider along the cable by `dt` seconds and returns the new
    /// feet position, or `None` once the rider reaches an end and should detach.
    pub fn step(&mut self, move_x: f32, fire_held: bool, y: f32, dt: f32) -> Option<Vec2> {
        let cable = self.cable;
        let (is_level, length, way) = (cable.is_level(), cable.length(), cable.way());
        let (left, right) = (move_x < 0.0, move_x > 0.0);
        let rest = if is_level && self.direction < 0.0 {
            self.progress
        } else {
            length - self.progress
        };
        let runs_right = !is_level || self.direction > 0.0;
        let is_over = (runs_right && !left) || (self.direction < 0.0 && !right);
        if (rest < END && is_over) || rest > length {
            return None;
        }
        let side = move_x.signum();
        let turns = !is_level || self.direction * side <= 0.0;
        if (left || right) && turns && self.is_back(side) {
            self.is_sliding = false;
            if !fire_held {
                self.progress += CLIMB_SPEED * dt * side * way.x.signum();
            }
            let is_off = if left {
                self.progress < 8.0
            } else {
                self.progress > (cable.from.x - cable.to.x).abs() - 8.0
            };
            if is_off {
                return None;
            }
            if is_level {
                self.direction = 0.0;
            }
        } else {
            self.is_sliding = self.direction != 0.0;
            let direction = if is_level { self.direction } else { 1.0 };
            self.progress += cable.speed * dt * direction;
        }
        let sag = 0.5 - (0.5 - self.progress / length).abs();
        let at = self.height() - HANGS - sag * SAG;
        let x = cable.from.x + way.x * self.progress;
        Some(Vec2::new(x, y.lerp(at, (20.0 * dt).min(1.0))))
    }

    /// Computes the launch velocity impulse on detach, or `None` when pulling
    /// backward off a sloped non-telephone cable.
    pub fn detach_impulse(&self, facing: f32, move_x: f32, move_y: f32) -> Option<ZiplineDetach> {
        let speed = self.cable.speed;
        let way = self.cable.way();
        let mut run = way.x * speed * 0.33;
        let mut push = way.x * speed * 0.66;
        let mut rise = way.y * speed;
        if self.cable.is_telephone {
            if move_y >= 0.0 {
                let is_steered = move_x != 0.0 || way.y.abs() < 0.03;
                let side = if is_steered { facing } else { way.x.signum() };
                (run, push, rise) = (run.abs() * side, 5.0 * side, 280.0);
            }
        } else if way.y.abs() < 0.01 {
            push *= self.direction;
        } else if move_x * self.direction < 0.0 {
            return None;
        }
        Some(ZiplineDetach { run, push, rise })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sloped_cable_catches_falling_rider_slides_and_detaches_at_end() {
        let cable = ZiplineCable {
            from: Vec2::new(0.0, 200.0),
            to: Vec2::new(200.0, 100.0),
            speed: 180.0,
            is_telephone: false,
        };
        assert!(!cable.is_level());
        // Midpoint cable height is 150; feet hang at 150 - 16 = 134.
        assert!(cable.catches(Vec2::new(100.0, 136.0), Vec2::new(0.0, -40.0), 1.0 / 60.0));
        assert!(!cable.catches(Vec2::new(100.0, 130.0), Vec2::new(0.0, -40.0), 1.0 / 60.0));

        let mut rider = ZiplineRider::attach(0, cable, 1.0, 40.0);
        let mut y = 160.0;
        let mut steps = 0;
        while let Some(pos) = rider.step(0.0, false, y, 1.0 / 60.0) {
            assert!(rider.is_sliding);
            y = pos.y;
            steps += 1;
            assert!(steps < 300);
        }
        assert!(steps > 10);
        let impulse = rider.detach_impulse(1.0, 0.0, 0.0).expect("detach impulse");
        assert!(impulse.run > 0.0 && impulse.push > 0.0);
    }

    #[test]
    fn bent_cable_interpolates_y_across_both_halves() {
        let cable = ZiplineCable {
            from: Vec2::new(0.0, 100.0),
            to: Vec2::new(100.0, 100.0),
            speed: 120.0,
            is_telephone: true,
        };
        let bends = cable.bend_points(Some(Vec2::new(50.0, 80.0)));
        assert_eq!(cable_y_at(bends, 25.0), 90.0);
        assert_eq!(cable_y_at(bends, 75.0), 90.0);
    }
}
