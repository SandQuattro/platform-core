//! Client-Side Prediction and Server Reconciliation primitives (`Hero.IsMine`).
//!
//! Clients record every locally simulated input with a monotonic `seq: u32` in
//! [`InputHistory`]. When an authoritative Host snapshot arrives carrying
//! `last_input_seq`, all acknowledged inputs `<= last_input_seq` are discarded
//! and the remaining unacknowledged inputs are replayed deterministically on
//! top of the Host's authoritative state; any residual discrepancy is absorbed
//! smoothly via a decaying visual offset rather than a jarring snap.

use bevy::math::Vec2;

/// One timestamped local input tick retained until acknowledged by the Host.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct InputRecord<I> {
    pub seq: u32,
    pub dt: f32,
    pub input: I,
}

/// Bounded FIFO buffer of unacknowledged client inputs for Server Reconciliation.
#[derive(Debug, Clone)]
pub struct InputHistory<I> {
    next_seq: u32,
    max_entries: usize,
    records: Vec<InputRecord<I>>,
}

impl<I> Default for InputHistory<I> {
    fn default() -> Self {
        Self::new(128)
    }
}

impl<I> InputHistory<I> {
    pub fn new(max_entries: usize) -> Self {
        Self {
            next_seq: 1,
            max_entries: max_entries.max(8),
            records: Vec::new(),
        }
    }

    pub fn clear(&mut self) {
        self.records.clear();
    }

    pub fn len(&self) -> usize {
        self.records.len()
    }

    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    pub fn last_seq(&self) -> u32 {
        self.next_seq.saturating_sub(1)
    }

    /// Appends a local input tick and returns its assigned monotonic `seq`.
    pub fn push(&mut self, dt: f32, input: I) -> u32 {
        let seq = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1).max(1);
        self.records.push(InputRecord { seq, dt, input });
        if self.records.len() > self.max_entries {
            let drain = self.records.len() - self.max_entries;
            self.records.drain(0..drain);
        }
        seq
    }

    /// Discards all inputs with sequence `<= acked_seq` already simulated by Host.
    pub fn ack(&mut self, acked_seq: u32) {
        if acked_seq == 0 {
            return;
        }
        self.records
            .retain(|r| r.seq.wrapping_sub(acked_seq) < 0x8000_0000 && r.seq != acked_seq);
    }

    /// Returns remaining unacknowledged inputs in chronological order for replay.
    pub fn unacked(&self) -> &[InputRecord<I>] {
        &self.records
    }
}

/// Computes the reconciled logical position and smooth visual correction offset
/// after replaying unacknowledged inputs from the Host's authoritative state.
///
/// - Error `<= deadzone`: keeps `reconciled` with no new visual offset.
/// - Error in `(deadzone, snap_dist]`: snaps logical position to `reconciled`
///   and stores `(predicted + current_offset) - reconciled` as a visual offset
///   to decay smoothly over the next few frames (zero visible stutter).
/// - Error `> snap_dist`: hard-snaps (e.g. respawn, teleport, knockback) with
///   zero residual offset.
pub fn reconcile_position(
    predicted: Vec2,
    reconciled: Vec2,
    current_offset: Vec2,
    deadzone: f32,
    snap_dist: f32,
) -> (Vec2, Vec2) {
    let visual_before = predicted + current_offset;
    let err = (visual_before - reconciled).length();
    if err <= deadzone {
        (reconciled, current_offset)
    } else if err <= snap_dist {
        (reconciled, visual_before - reconciled)
    } else {
        (reconciled, Vec2::ZERO)
    }
}

/// Exponentially decays a visual reconciliation offset toward `Vec2::ZERO`.
pub fn decay_visual_offset(offset: Vec2, dt: f32, rate: f32) -> Vec2 {
    if offset.length_squared() < 0.04 {
        return Vec2::ZERO;
    }
    let keep = (-rate.max(0.0) * dt.clamp(0.0, 0.1)).exp();
    let next = offset * keep;
    if next.length_squared() < 0.04 {
        Vec2::ZERO
    } else {
        next
    }
}
