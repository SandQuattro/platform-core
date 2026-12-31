//! Rebindable keyboard bindings, normalized gamepad sampling with stick deadzones,
//! and 1–4 player local input slot assignment.

use std::collections::BTreeMap;

use bevy::prelude::*;

use crate::json::JsonValue;

/// Maximum local player slots supported by [`LocalInputSlots`].
pub const MAX_LOCAL_PLAYERS: usize = 4;

/// Default analog left-stick deadzone.
pub const STICK_DEADZONE: f32 = 0.28;

/// Supported bindable keyboard keys: `(KeyCode, storage_name, display_label)`.
pub const BINDABLE_KEYS: &[(KeyCode, &str, &str)] = &[
    (KeyCode::ArrowLeft, "ArrowLeft", "LEFT"),
    (KeyCode::ArrowRight, "ArrowRight", "RIGHT"),
    (KeyCode::ArrowUp, "ArrowUp", "UP"),
    (KeyCode::ArrowDown, "ArrowDown", "DOWN"),
    (KeyCode::Space, "Space", "SPACE"),
    (KeyCode::KeyA, "KeyA", "A"),
    (KeyCode::KeyB, "KeyB", "B"),
    (KeyCode::KeyC, "KeyC", "C"),
    (KeyCode::KeyD, "KeyD", "D"),
    (KeyCode::KeyE, "KeyE", "E"),
    (KeyCode::KeyF, "KeyF", "F"),
    (KeyCode::KeyG, "KeyG", "G"),
    (KeyCode::KeyH, "KeyH", "H"),
    (KeyCode::KeyI, "KeyI", "I"),
    (KeyCode::KeyJ, "KeyJ", "J"),
    (KeyCode::KeyK, "KeyK", "K"),
    (KeyCode::KeyL, "KeyL", "L"),
    (KeyCode::KeyM, "KeyM", "M"),
    (KeyCode::KeyN, "KeyN", "N"),
    (KeyCode::KeyO, "KeyO", "O"),
    (KeyCode::KeyP, "KeyP", "P"),
    (KeyCode::KeyQ, "KeyQ", "Q"),
    (KeyCode::KeyR, "KeyR", "R"),
    (KeyCode::KeyS, "KeyS", "S"),
    (KeyCode::KeyT, "KeyT", "T"),
    (KeyCode::KeyU, "KeyU", "U"),
    (KeyCode::KeyV, "KeyV", "V"),
    (KeyCode::KeyW, "KeyW", "W"),
    (KeyCode::KeyX, "KeyX", "X"),
    (KeyCode::KeyY, "KeyY", "Y"),
    (KeyCode::KeyZ, "KeyZ", "Z"),
    (KeyCode::Digit0, "Digit0", "0"),
    (KeyCode::Digit1, "Digit1", "1"),
    (KeyCode::Digit2, "Digit2", "2"),
    (KeyCode::Digit3, "Digit3", "3"),
    (KeyCode::Digit4, "Digit4", "4"),
    (KeyCode::Digit5, "Digit5", "5"),
    (KeyCode::Digit6, "Digit6", "6"),
    (KeyCode::Digit7, "Digit7", "7"),
    (KeyCode::Digit8, "Digit8", "8"),
    (KeyCode::Digit9, "Digit9", "9"),
    (KeyCode::ShiftLeft, "ShiftLeft", "L-SHIFT"),
    (KeyCode::ShiftRight, "ShiftRight", "R-SHIFT"),
    (KeyCode::ControlLeft, "ControlLeft", "L-CTRL"),
    (KeyCode::ControlRight, "ControlRight", "R-CTRL"),
    (KeyCode::AltLeft, "AltLeft", "L-ALT"),
    (KeyCode::AltRight, "AltRight", "R-ALT"),
    (KeyCode::Enter, "Enter", "ENTER"),
    (KeyCode::Backspace, "Backspace", "BKSP"),
    (KeyCode::Comma, "Comma", ","),
    (KeyCode::Period, "Period", "."),
    (KeyCode::Slash, "Slash", "/"),
    (KeyCode::Semicolon, "Semicolon", ";"),
    (KeyCode::Quote, "Quote", "'"),
    (KeyCode::BracketLeft, "BracketLeft", "["),
    (KeyCode::BracketRight, "BracketRight", "]"),
    (KeyCode::Minus, "Minus", "-"),
    (KeyCode::Equal, "Equal", "="),
    (KeyCode::Backslash, "Backslash", "\\"),
    (KeyCode::Backquote, "Backquote", "`"),
    (KeyCode::Numpad0, "Numpad0", "NUM0"),
    (KeyCode::Numpad1, "Numpad1", "NUM1"),
    (KeyCode::Numpad2, "Numpad2", "NUM2"),
    (KeyCode::Numpad3, "Numpad3", "NUM3"),
    (KeyCode::Numpad4, "Numpad4", "NUM4"),
    (KeyCode::Numpad5, "Numpad5", "NUM5"),
    (KeyCode::Numpad6, "Numpad6", "NUM6"),
    (KeyCode::Numpad7, "Numpad7", "NUM7"),
    (KeyCode::Numpad8, "Numpad8", "NUM8"),
    (KeyCode::Numpad9, "Numpad9", "NUM9"),
];

/// Stable storage string for a bindable [`KeyCode`].
pub fn key_to_storage(key: KeyCode) -> Option<&'static str> {
    BINDABLE_KEYS
        .iter()
        .find_map(|&(k, storage, _)| (k == key).then_some(storage))
}

/// Parses a storage string back into a [`KeyCode`].
pub fn key_from_storage(name: &str) -> Option<KeyCode> {
    BINDABLE_KEYS
        .iter()
        .find_map(|&(k, storage, _)| (storage == name).then_some(k))
}

/// Compact uppercase display label for a bindable [`KeyCode`] (e.g. `"L-SHIFT"`).
pub fn key_display_label(key: KeyCode) -> &'static str {
    BINDABLE_KEYS
        .iter()
        .find_map(|&(k, _, label)| (k == key).then_some(label))
        .unwrap_or("?")
}

/// Returns the first bindable key just pressed this frame that is not in `reserved`.
pub fn first_bindable_just_pressed(
    keys: &ButtonInput<KeyCode>,
    reserved: &[KeyCode],
) -> Option<KeyCode> {
    keys.get_just_pressed()
        .copied()
        .find(|&k| !reserved.contains(&k) && key_to_storage(k).is_some())
}

/// Fixed-size array of rebindable primary keys with swap-on-conflict semantics
/// and JSON persistence helpers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyMap<const N: usize> {
    pub keys: [KeyCode; N],
}

impl<const N: usize> KeyMap<N> {
    pub const fn new(keys: [KeyCode; N]) -> Self {
        Self { keys }
    }

    pub fn get(&self, slot: usize) -> KeyCode {
        self.keys[slot]
    }

    /// Rebinds `slot` to `new_key`. If another slot already holds `new_key`,
    /// the two bindings swap cleanly so actions never silently collide.
    pub fn rebind(&mut self, slot: usize, new_key: KeyCode) {
        let prev = self.keys[slot];
        if prev == new_key {
            return;
        }
        for (i, k) in self.keys.iter_mut().enumerate() {
            if i != slot && *k == new_key {
                *k = prev;
            }
        }
        self.keys[slot] = new_key;
    }

    /// Returns `true` if `key` is assigned as the primary key of any slot.
    pub fn is_primary_bound(&self, key: KeyCode) -> bool {
        self.keys.contains(&key)
    }

    /// Returns `true` if `slot` still matches `defaults.keys[slot]`.
    pub fn is_default(&self, defaults: &Self, slot: usize) -> bool {
        self.keys[slot] == defaults.keys[slot]
    }

    /// Returns `true` if `slot`'s primary key is pressed, or (when `slot` is still
    /// at its default) any unclaimed secondary key in `alts` is pressed.
    pub fn pressed_with_alts(
        &self,
        defaults: &Self,
        input: &ButtonInput<KeyCode>,
        slot: usize,
        alts: &[KeyCode],
    ) -> bool {
        input.pressed(self.keys[slot])
            || (self.is_default(defaults, slot)
                && alts
                    .iter()
                    .any(|&k| !self.is_primary_bound(k) && input.pressed(k)))
    }

    /// Returns `true` if `slot`'s primary key was just pressed, or (when `slot` is
    /// still at its default) any unclaimed secondary key in `alts` was just pressed.
    pub fn just_pressed_with_alts(
        &self,
        defaults: &Self,
        input: &ButtonInput<KeyCode>,
        slot: usize,
        alts: &[KeyCode],
    ) -> bool {
        input.just_pressed(self.keys[slot])
            || (self.is_default(defaults, slot)
                && alts
                    .iter()
                    .any(|&k| !self.is_primary_bound(k) && input.just_pressed(k)))
    }

    /// Inserts all bound keys into a JSON object map under `json_keys[slot]`.
    pub fn write_to_json(&self, json_keys: [&str; N], map: &mut BTreeMap<String, JsonValue>) {
        for (i, &name) in json_keys.iter().enumerate() {
            if let Some(storage) = key_to_storage(self.keys[i]) {
                map.insert(name.into(), JsonValue::String(storage.into()));
            }
        }
    }

    /// Reads any recognized keys from `json` under `json_keys[slot]`, returning
    /// `true` if at least one binding was present and valid.
    pub fn read_from_json(&mut self, json_keys: [&str; N], json: &JsonValue) -> bool {
        let mut saw_any = false;
        for (i, &name) in json_keys.iter().enumerate() {
            if let Some(key) = json
                .get(name)
                .and_then(JsonValue::as_str)
                .and_then(key_from_storage)
            {
                self.keys[i] = key;
                saw_any = true;
            }
        }
        saw_any
    }
}

/// Combines opposing boolean directions into `-1.0`, `0.0`, or `+1.0` (opposite
/// directions cancel cleanly to `0.0`).
pub fn axis_pair(negative: bool, positive: bool) -> f32 {
    match (negative, positive) {
        (true, false) => -1.0,
        (false, true) => 1.0,
        _ => 0.0,
    }
}

/// Digital held / just-pressed pair for a single button.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ButtonState {
    pub held: bool,
    pub just_pressed: bool,
}

impl ButtonState {
    pub fn merge(&mut self, other: Self) {
        self.held |= other.held;
        self.just_pressed |= other.just_pressed;
    }
}

/// Standardized per-frame snapshot of a single gamepad (stick + D-pad + face/shoulder buttons).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct GamepadSample {
    pub left: bool,
    pub right: bool,
    pub up: bool,
    pub down: bool,
    pub south: ButtonState,
    pub east: ButtonState,
    pub west: ButtonState,
    pub north: ButtonState,
    pub l1: ButtonState,
    pub r1: ButtonState,
    pub l2: ButtonState,
    pub r2: ButtonState,
    pub select: ButtonState,
    pub start: ButtonState,
}

impl GamepadSample {
    /// Merges another gamepad sample into `self` (OR of all buttons/directions).
    pub fn merge(&mut self, other: Self) {
        self.left |= other.left;
        self.right |= other.right;
        self.up |= other.up;
        self.down |= other.down;
        self.south.merge(other.south);
        self.east.merge(other.east);
        self.west.merge(other.west);
        self.north.merge(other.north);
        self.l1.merge(other.l1);
        self.r1.merge(other.r1);
        self.l2.merge(other.l2);
        self.r2.merge(other.r2);
        self.select.merge(other.select);
        self.start.merge(other.start);
    }
}

/// Samples a Bevy [`Gamepad`] using `deadzone` for the left analog stick.
pub fn sample_gamepad(pad: &Gamepad, deadzone: f32) -> GamepadSample {
    let btn = |b: GamepadButton| ButtonState {
        held: pad.pressed(b),
        just_pressed: pad.just_pressed(b),
    };
    let sx = pad.get(GamepadAxis::LeftStickX).unwrap_or(0.0);
    let sy = pad.get(GamepadAxis::LeftStickY).unwrap_or(0.0);
    GamepadSample {
        left: sx < -deadzone || pad.pressed(GamepadButton::DPadLeft),
        right: sx > deadzone || pad.pressed(GamepadButton::DPadRight),
        up: sy > deadzone || pad.pressed(GamepadButton::DPadUp),
        down: sy < -deadzone || pad.pressed(GamepadButton::DPadDown),
        south: btn(GamepadButton::South),
        east: btn(GamepadButton::East),
        west: btn(GamepadButton::West),
        north: btn(GamepadButton::North),
        l1: btn(GamepadButton::LeftTrigger),
        r1: btn(GamepadButton::RightTrigger),
        l2: btn(GamepadButton::LeftTrigger2),
        r2: btn(GamepadButton::RightTrigger2),
        select: btn(GamepadButton::Select),
        start: btn(GamepadButton::Start),
    }
}

/// Input device assigned to a local player slot (`0..MAX_LOCAL_PLAYERS`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputDevice {
    /// Keyboard bindings + mouse + any connected gamepad (classic single-player mode).
    KeyboardAndAnyGamepad,
    /// Shared keyboard scheme index (`0` = P1 keys, `1` = P2 split-keyboard keys, etc.).
    Keyboard(u8),
    /// Dedicated connected gamepad entity.
    Gamepad(Entity),
}

/// Tracks up to [`MAX_LOCAL_PLAYERS`] local player input slots for 1–4 player co-op.
#[derive(Resource, Debug, Clone, PartialEq, Eq)]
pub struct LocalInputSlots {
    pub devices: [Option<InputDevice>; MAX_LOCAL_PLAYERS],
}

impl Default for LocalInputSlots {
    fn default() -> Self {
        Self::single_player()
    }
}

impl LocalInputSlots {
    /// Slot 0 listens to keyboard + mouse + any gamepad; slots 1..3 are empty.
    pub fn single_player() -> Self {
        Self {
            devices: [Some(InputDevice::KeyboardAndAnyGamepad), None, None, None],
        }
    }

    /// Returns the slot index currently assigned to `pad`, if any.
    pub fn slot_for_gamepad(&self, pad: Entity) -> Option<usize> {
        self.devices
            .iter()
            .position(|d| *d == Some(InputDevice::Gamepad(pad)))
    }

    /// Returns the slot index currently assigned to keyboard `scheme`, if any.
    pub fn slot_for_keyboard(&self, scheme: u8) -> Option<usize> {
        self.devices.iter().position(|d| {
            *d == Some(InputDevice::Keyboard(scheme))
                || (scheme == 0 && *d == Some(InputDevice::KeyboardAndAnyGamepad))
        })
    }

    /// Returns the input device currently assigned to `slot`.
    pub fn device_for(&self, slot: usize) -> Option<InputDevice> {
        self.devices.get(slot).copied().flatten()
    }

    /// Assigns split-keyboard `scheme` (e.g. `1` for P2 WASD) to the first open
    /// slot, converting slot 0 from [`InputDevice::KeyboardAndAnyGamepad`] to
    /// [`InputDevice::Keyboard(0)`] so P1 and P2 keyboards do not overlap.
    pub fn join_keyboard(&mut self, scheme: u8) -> Option<usize> {
        if let Some(existing) = self.slot_for_keyboard(scheme) {
            return Some(existing);
        }
        if self.devices[0] == Some(InputDevice::KeyboardAndAnyGamepad) {
            self.devices[0] = Some(InputDevice::Keyboard(0));
        }
        let open = self.devices.iter().position(Option::is_none)?;
        self.devices[open] = Some(InputDevice::Keyboard(scheme));
        Some(open)
    }

    /// Assigns `pad` to the first open slot (converting slot 0 from
    /// [`InputDevice::KeyboardAndAnyGamepad`] to [`InputDevice::Keyboard(0)`] once
    /// a second player joins on a gamepad). Returns the assigned slot index.
    pub fn join_gamepad(&mut self, pad: Entity) -> Option<usize> {
        if let Some(existing) = self.slot_for_gamepad(pad) {
            return Some(existing);
        }
        if self.devices[0] == Some(InputDevice::KeyboardAndAnyGamepad) {
            self.devices[0] = Some(InputDevice::Keyboard(0));
        }
        let open = self.devices.iter().position(Option::is_none)?;
        self.devices[open] = Some(InputDevice::Gamepad(pad));
        Some(open)
    }

    /// Clears `slot` (cannot remove slot 0 if it is the sole active slot). When
    /// only slot 0 remains on `Keyboard(0)`, restores `KeyboardAndAnyGamepad`.
    pub fn leave_slot(&mut self, slot: usize) -> bool {
        if slot == 0 || slot >= MAX_LOCAL_PLAYERS || self.devices[slot].is_none() {
            return false;
        }
        self.devices[slot] = None;
        if self.active_count() == 1 && self.devices[0] == Some(InputDevice::Keyboard(0)) {
            self.devices[0] = Some(InputDevice::KeyboardAndAnyGamepad);
        }
        true
    }

    /// Removes a disconnected gamepad from its slot.
    pub fn remove_gamepad(&mut self, pad: Entity) {
        if let Some(slot) = self.slot_for_gamepad(pad) {
            self.devices[slot] = None;
            if self.active_count() == 1 && self.devices[0] == Some(InputDevice::Keyboard(0)) {
                self.devices[0] = Some(InputDevice::KeyboardAndAnyGamepad);
            }
        }
    }

    /// Number of active local player slots.
    pub fn active_count(&self) -> usize {
        self.devices.iter().filter(|d| d.is_some()).count()
    }
}

/// Per-frame game-specific input snapshots for up to [`MAX_LOCAL_PLAYERS`] slots.
#[derive(Resource, Debug, Clone, PartialEq)]
pub struct CoopInputs<T> {
    pub slots: [T; MAX_LOCAL_PLAYERS],
}

impl<T: Default> Default for CoopInputs<T> {
    fn default() -> Self {
        Self {
            slots: std::array::from_fn(|_| T::default()),
        }
    }
}

impl<T> CoopInputs<T> {
    #[inline]
    pub fn get(&self, slot: u8) -> &T {
        &self.slots[(slot as usize).min(MAX_LOCAL_PLAYERS - 1)]
    }

    #[inline]
    pub fn get_mut(&mut self, slot: u8) -> &mut T {
        &mut self.slots[(slot as usize).min(MAX_LOCAL_PLAYERS - 1)]
    }

    #[inline]
    pub fn primary(&self) -> &T {
        &self.slots[0]
    }

    #[inline]
    pub fn primary_mut(&mut self) -> &mut T {
        &mut self.slots[0]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json::parse_json;

    #[test]
    fn key_map_swaps_on_conflict_and_round_trips_json() {
        let defaults = KeyMap::new([KeyCode::ArrowLeft, KeyCode::KeyZ, KeyCode::KeyX]);
        let mut kb = defaults;
        kb.rebind(1, KeyCode::KeyX);
        assert_eq!(kb.get(1), KeyCode::KeyX);
        assert_eq!(kb.get(2), KeyCode::KeyZ);

        let names = ["left", "fire", "special"];
        let mut obj = BTreeMap::new();
        kb.write_to_json(names, &mut obj);
        let text = JsonValue::Object(obj).to_string();
        let parsed = parse_json(&text).unwrap();

        let mut loaded = defaults;
        assert!(loaded.read_from_json(names, &parsed));
        assert_eq!(loaded, kb);
    }

    #[test]
    fn key_map_secondary_alts_respect_claimed_keys() {
        let defaults = KeyMap::new([KeyCode::KeyZ, KeyCode::KeyV]);
        let mut kb = defaults;
        kb.rebind(0, KeyCode::KeyF);

        let mut keys = ButtonInput::<KeyCode>::default();
        keys.press(KeyCode::KeyF);
        assert!(kb.pressed_with_alts(&defaults, &keys, 0, &[KeyCode::KeyJ]));
        assert!(
            !kb.pressed_with_alts(&defaults, &keys, 1, &[KeyCode::KeyF]),
            "KeyF claimed by slot 0 must not trigger slot 1 alt"
        );
    }

    #[test]
    fn gamepad_sampling_and_local_coop_slot_assignment() {
        let mut pad = Gamepad::default();
        pad.digital_mut().press(GamepadButton::South);
        pad.digital_mut().press(GamepadButton::DPadRight);
        let sample = sample_gamepad(&pad, STICK_DEADZONE);
        assert!(sample.right && !sample.left);
        assert!(sample.south.held && sample.south.just_pressed);
        assert_eq!(axis_pair(sample.left, sample.right), 1.0);

        let mut slots = LocalInputSlots::single_player();
        assert_eq!(slots.active_count(), 1);
        let p2 = Entity::from_bits(10);
        let p3 = Entity::from_bits(20);
        assert_eq!(slots.join_gamepad(p2), Some(1));
        assert_eq!(slots.devices[0], Some(InputDevice::Keyboard(0)));
        assert_eq!(slots.join_gamepad(p2), Some(1));
        assert_eq!(slots.join_gamepad(p3), Some(2));
        assert_eq!(slots.active_count(), 3);
        slots.remove_gamepad(p2);
        assert_eq!(slots.slot_for_gamepad(p2), None);
        assert_eq!(slots.active_count(), 2);
        assert!(slots.leave_slot(2));
        assert_eq!(slots.active_count(), 1);
        assert_eq!(slots.devices[0], Some(InputDevice::KeyboardAndAnyGamepad));

        assert_eq!(slots.join_keyboard(1), Some(1));
        assert_eq!(slots.device_for(0), Some(InputDevice::Keyboard(0)));
        assert_eq!(slots.device_for(1), Some(InputDevice::Keyboard(1)));
        assert_eq!(slots.slot_for_keyboard(1), Some(1));

        let mut coop = CoopInputs::<u32>::default();
        *coop.get_mut(1) = 42;
        assert_eq!(*coop.primary(), 0);
        assert_eq!(*coop.get(1), 42);
    }
}
