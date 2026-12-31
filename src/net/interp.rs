//! Timestamped state interpolation buffer (matching `NetworkObject.RunSync`)
//! and per-peer ping / timeout tracking.

use bevy::math::Vec2;

/// Value that can be linearly interpolated between two network snapshots.
pub trait NetLerp: Clone {
    fn net_lerp(&self, other: &Self, t: f32) -> Self;
}

impl NetLerp for f32 {
    fn net_lerp(&self, other: &Self, t: f32) -> Self {
        *self + (*other - *self) * t
    }
}

impl NetLerp for Vec2 {
    fn net_lerp(&self, other: &Self, t: f32) -> Self {
        self.lerp(*other, t)
    }
}

/// Sliding snapshot buffer that renders remote entities smoothly at
/// `now - interp_delay` seconds (`NetworkObject.RunSync` / `DiscardElapsedSerializedStates`).
#[derive(Debug, Clone)]
pub struct InterpBuffer<T> {
    samples: Vec<(f64, T)>,
    interp_delay: f64,
    max_samples: usize,
}

impl<T> Default for InterpBuffer<T> {
    fn default() -> Self {
        Self::new(0.08)
    }
}

impl<T> InterpBuffer<T> {
    pub fn new(interp_delay_secs: f64) -> Self {
        Self {
            samples: Vec::new(),
            interp_delay: interp_delay_secs.max(0.0),
            max_samples: 32,
        }
    }

    pub fn clear(&mut self) {
        self.samples.clear();
    }

    pub fn len(&self) -> usize {
        self.samples.len()
    }

    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    /// Inserts a snapshot sorted by timestamp, ignoring duplicates/out-of-order stale entries.
    pub fn push(&mut self, timestamp: f64, value: T) {
        if let Some((last_t, _)) = self.samples.last()
            && timestamp <= *last_t
        {
            return;
        }
        self.samples.push((timestamp, value));
        if self.samples.len() > self.max_samples {
            let drain = self.samples.len() - self.max_samples;
            self.samples.drain(0..drain);
        }
    }

    /// Returns the newest uninterpolated sample if available.
    pub fn latest(&self) -> Option<&T> {
        self.samples.last().map(|(_, v)| v)
    }

    /// Evaluates the interpolated value at `now - interp_delay` and prunes
    /// elapsed snapshots older than the active interpolation pair.
    pub fn sample(&mut self, now: f64) -> Option<T>
    where
        T: NetLerp,
    {
        if self.samples.is_empty() {
            return None;
        }
        let target = now - self.interp_delay;
        // Drop samples strictly older than the bracket containing `target`.
        let mut drop_before = 0usize;
        for (i, (ts, _)) in self.samples.iter().enumerate() {
            if *ts >= target {
                drop_before = i.saturating_sub(1);
                break;
            }
            drop_before = i;
        }
        if drop_before > 0 {
            self.samples.drain(0..drop_before);
        }
        if self.samples.len() == 1 {
            return Some(self.samples[0].1.clone());
        }
        let (t0, ref v0) = self.samples[0];
        let (t1, ref v1) = self.samples[1];
        let dt = (t1 - t0).max(1e-6);
        let alpha = ((target - t0) / dt).clamp(0.0, 1.0) as f32;
        Some(v0.net_lerp(v1, alpha))
    }
}

/// Exponential moving average RTT tracker + heartbeat timeout detector.
#[derive(Debug, Clone, Copy)]
pub struct PingTracker {
    pub rtt_ms: f32,
    pub last_heard: f64,
    pub last_ping_sent: f64,
}

impl Default for PingTracker {
    fn default() -> Self {
        Self {
            rtt_ms: 0.0,
            last_heard: 0.0,
            last_ping_sent: -10.0,
        }
    }
}

impl PingTracker {
    pub fn new(now: f64) -> Self {
        Self {
            rtt_ms: 0.0,
            last_heard: now,
            last_ping_sent: now,
        }
    }

    pub fn record_heard(&mut self, now: f64) {
        self.last_heard = now;
    }

    pub fn record_pong(&mut self, sent_at: f64, now: f64) {
        self.last_heard = now;
        let sample = ((now - sent_at).max(0.0) * 1000.0) as f32;
        self.rtt_ms = if self.rtt_ms <= 0.01 {
            sample
        } else {
            self.rtt_ms * 0.75 + sample * 0.25
        };
    }

    pub fn is_timed_out(&self, now: f64, timeout_secs: f64) -> bool {
        now - self.last_heard > timeout_secs
    }
}
