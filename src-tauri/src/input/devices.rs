//! Pure evdev device state and key/button ownership routing.
//!
//! The input worker owns one [`DeviceState`] per opened `/dev/input/event*`
//! node. Global "is pressed" decisions are the union of the per-device sets,
//! so a key, mouse button or gamepad button held by more than one device only
//! produces one global press edge and stays pressed until every owner has
//! released it. Removing a device only drops that device's sets.
//!
//! Nothing in this module performs I/O or touches Tauri, so device ownership
//! and SYN_DROPPED framing can be unit tested without real input devices.

use std::collections::{BTreeMap, BTreeSet};

use super::evdev::{
    RawEvent, ABS_BRAKE, ABS_GAS, ABS_HAT0X, ABS_HAT0Y, ABS_RZ, ABS_X, ABS_Y, ABS_Z, EV_ABS,
    EV_REL, EV_SYN, REL_X, REL_Y, SYN_DROPPED, SYN_REPORT,
};

pub(crate) type DeviceId = u64;

pub(crate) const BTN_LEFT: u16 = 272;
pub(crate) const BTN_RIGHT: u16 = 273;
pub(crate) const BTN_MIDDLE: u16 = 274;

/// Linux exposes controller buttons as EV_KEY codes above the keyboard range.
/// Include joystick, gamepad, and "trigger happy" mappings used by older pads.
pub(crate) fn is_gamepad_button(code: u16) -> bool {
    matches!(code, 0x120..=0x12b | 0x130..=0x13f | 0x220..=0x223 | 0x2c0..=0x2e7)
}

/// Mouse buttons use the `BTN_LEFT/RIGHT/MIDDLE` EV_KEY codes.
pub(crate) fn is_mouse_button(code: u16) -> bool {
    matches!(code, BTN_LEFT..=BTN_MIDDLE)
}

pub(crate) fn mouse_button_name(code: u16) -> Option<&'static str> {
    match code {
        BTN_LEFT => Some("left"),
        BTN_RIGHT => Some("right"),
        BTN_MIDDLE => Some("middle"),
        _ => None,
    }
}

pub(crate) fn hat_axis(code: u16) -> Option<usize> {
    match code {
        ABS_HAT0X => Some(0),
        ABS_HAT0Y => Some(1),
        _ => None,
    }
}

/// Controller triggers are exposed as buttons on some drivers and as analog
/// axes (`ABS_Z` / `ABS_RZ`, occasionally `ABS_GAS` / `ABS_BRAKE`) on most
/// Linux drivers. The official backend reports them as gamepad buttons.
pub(crate) fn trigger_axis(code: u16) -> Option<usize> {
    match code {
        ABS_Z | ABS_GAS => Some(0),
        ABS_RZ | ABS_BRAKE => Some(1),
        _ => None,
    }
}

/// Up, down, left, right. Keeping four independent flags matters for diagonal
/// D-pad input: the official backend emits one press per direction transition.
pub(crate) fn hat_directions(x: i32, y: i32) -> [bool; 4] {
    [y < 0, y > 0, x < 0, x > 0]
}

pub(crate) fn trigger_pressed(value: i32, range: (i32, i32)) -> bool {
    let (minimum, maximum) = range;
    maximum > minimum && value > minimum + (maximum - minimum) / 2
}

/// Returns `Some(true)` for a press and `Some(false)` for a release.
/// evdev value 2 is auto-repeat and must never be reported as a release.
pub(crate) fn key_edge(value: i32) -> Option<bool> {
    match value {
        1 => Some(true),
        0 => Some(false),
        _ => None,
    }
}

/// Whether this evdev event counts as physical pointer motion for the hover
/// re-entry proof. This mirrors the original worker: relative REL_X/REL_Y and
/// absolute ABS_X/ABS_Y (touchscreens, tablets, and gamepad sticks) both bump
/// the motion epoch.
pub(crate) fn is_pointer_motion(event: RawEvent) -> bool {
    (event.type_ == EV_REL && matches!(event.code, REL_X | REL_Y))
        || (event.type_ == EV_ABS && matches!(event.code, ABS_X | ABS_Y))
}

/// `EVIOCGKEY(len)` bitmap bit for an evdev key/button code.
pub(crate) fn bitmap_key_down(bitmap: &[u8], code: u16) -> bool {
    let index = usize::from(code);
    bitmap
        .get(index / 8)
        .is_some_and(|byte| byte & (1 << (index % 8)) != 0)
}

/// Step returned by [`FrameBuffer::push`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FrameStep {
    /// Event was consumed (buffered, discarded, or a SYN marker).
    Collecting,
    /// A complete frame ended with `SYN_REPORT`; drain it with
    /// [`FrameBuffer::take_frame`] and apply its events.
    Ready,
    /// The dropped-event run ended with `SYN_REPORT`; re-read device state
    /// before applying subsequent frames.
    Resync,
}

/// Per-device EV_SYN frame assembly and `SYN_DROPPED` recovery.
///
/// Linux evdev reports a dropped queue by inserting `SYN_DROPPED` and telling
/// clients to ignore every event through the next `SYN_REPORT`, then re-sync
/// state. Buffering complete frames here keeps events from a damaged frame
/// from ever reaching pointer epochs or key/button ownership.
#[derive(Debug, Default)]
pub(crate) struct FrameBuffer {
    dropped: bool,
    pending: Vec<RawEvent>,
}

impl FrameBuffer {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn push(&mut self, event: RawEvent) -> FrameStep {
        if event.type_ == EV_SYN {
            match event.code {
                SYN_DROPPED => {
                    // The partial frame in progress is unreliable as well.
                    self.pending.clear();
                    self.dropped = true;
                }
                SYN_REPORT => {
                    if self.dropped {
                        self.dropped = false;
                        self.pending.clear();
                        return FrameStep::Resync;
                    }
                    return FrameStep::Ready;
                }
                _ => {}
            }
            return FrameStep::Collecting;
        }
        if self.dropped {
            // Damaged frame data after SYN_DROPPED: discard without applying.
            return FrameStep::Collecting;
        }
        self.pending.push(event);
        FrameStep::Collecting
    }

    pub(crate) fn take_frame(&mut self) -> Vec<RawEvent> {
        std::mem::take(&mut self.pending)
    }

    /// Test/diagnostic view of whether a dropped-event run is in progress.
    #[cfg(test)]
    pub(crate) fn is_dropping(&self) -> bool {
        self.dropped
    }
}

/// Current analog gamepad axes read back with `EVIOCGABS` after `SYN_DROPPED`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct AbsSnapshot {
    pub(crate) hat: [Option<i32>; 2],
    pub(crate) triggers: [Option<i32>; 2],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KeyEventEffect {
    None,
    KeyPress { code: u16 },
    KeyRelease { code: u16 },
    GamepadPress,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MouseButtonChange {
    Ignored,
    Press {
        button: &'static str,
    },
    Release {
        button: &'static str,
        main_target: bool,
    },
}

/// Semantics of releasing everything a removed device owned.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct DeviceRemoval {
    /// Keyboard keys whose last remaining owner was the removed device.
    pub(crate) released_keys: Vec<u16>,
    /// Mouse buttons whose last remaining owner was the removed device,
    /// paired with the main-target flag stored at press time.
    pub(crate) released_mouse_buttons: Vec<(&'static str, bool)>,
    /// Gamepad buttons whose last remaining owner was the removed device.
    pub(crate) released_gamepad_buttons: Vec<u16>,
}

#[derive(Debug)]
struct DeviceState {
    keys: BTreeSet<u16>,
    mouse_buttons: BTreeSet<u16>,
    gamepad_buttons: BTreeSet<u16>,
    hat: [i32; 2],
    hat_directions: [bool; 4],
    triggers: [bool; 2],
    trigger_ranges: [[i32; 2]; 2],
}

impl DeviceState {
    fn new(trigger_ranges: [[i32; 2]; 2]) -> Self {
        Self {
            keys: BTreeSet::new(),
            mouse_buttons: BTreeSet::new(),
            gamepad_buttons: BTreeSet::new(),
            hat: [0, 0],
            hat_directions: [false; 4],
            triggers: [false; 2],
            trigger_ranges,
        }
    }
}

/// Per-device ownership plus the global union used for deduplicated events.
#[derive(Debug, Default)]
pub(crate) struct InputRouter {
    next_id: DeviceId,
    devices: BTreeMap<DeviceId, DeviceState>,
    pressed_keys: BTreeSet<u16>,
    /// Global mouse button -> main_target captured on the announcing press.
    pressed_buttons: BTreeMap<&'static str, bool>,
    pressed_gamepad_buttons: BTreeSet<u16>,
}

impl InputRouter {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn add_device(&mut self, trigger_ranges: [[i32; 2]; 2]) -> DeviceId {
        self.next_id += 1;
        let id = self.next_id;
        self.devices.insert(id, DeviceState::new(trigger_ranges));
        id
    }

    /// Clear one device's state and drop any global press it was the last
    /// owner of. Other connected devices keep their own held state.
    pub(crate) fn remove_device(&mut self, id: DeviceId) -> DeviceRemoval {
        let Some(device) = self.devices.remove(&id) else {
            return DeviceRemoval::default();
        };
        let mut removal = DeviceRemoval::default();
        for code in device.keys {
            if !self
                .devices
                .values()
                .any(|other| other.keys.contains(&code))
                && self.pressed_keys.remove(&code)
            {
                removal.released_keys.push(code);
            }
        }
        for code in device.mouse_buttons {
            let Some(button) = mouse_button_name(code) else {
                continue;
            };
            if !self
                .devices
                .values()
                .any(|other| other.mouse_buttons.contains(&code))
            {
                if let Some(main_target) = self.pressed_buttons.remove(button) {
                    removal.released_mouse_buttons.push((button, main_target));
                }
            }
        }
        for code in device.gamepad_buttons {
            if !self
                .devices
                .values()
                .any(|other| other.gamepad_buttons.contains(&code))
                && self.pressed_gamepad_buttons.remove(&code)
            {
                removal.released_gamepad_buttons.push(code);
            }
        }
        removal
    }

    /// Keyboard (`code < 256`) or gamepad EV_KEY event.
    pub(crate) fn key_event(&mut self, id: DeviceId, code: u16, value: i32) -> KeyEventEffect {
        let Some(down) = key_edge(value) else {
            return KeyEventEffect::None;
        };
        if is_gamepad_button(code) {
            return self.gamepad_key_event(id, code, down);
        }
        if code >= 256 {
            return KeyEventEffect::None;
        }
        let Some(device) = self.devices.get_mut(&id) else {
            return KeyEventEffect::None;
        };
        if down {
            if !device.keys.insert(code) {
                return KeyEventEffect::None;
            }
            if self.pressed_keys.insert(code) {
                KeyEventEffect::KeyPress { code }
            } else {
                KeyEventEffect::None
            }
        } else {
            if !device.keys.remove(&code) {
                return KeyEventEffect::None;
            }
            if self
                .devices
                .values()
                .any(|other| other.keys.contains(&code))
            {
                return KeyEventEffect::None;
            }
            self.pressed_keys.remove(&code);
            KeyEventEffect::KeyRelease { code }
        }
    }

    fn gamepad_key_event(&mut self, id: DeviceId, code: u16, down: bool) -> KeyEventEffect {
        let Some(device) = self.devices.get_mut(&id) else {
            return KeyEventEffect::None;
        };
        if down {
            if !device.gamepad_buttons.insert(code) {
                return KeyEventEffect::None;
            }
            if self.pressed_gamepad_buttons.insert(code) {
                KeyEventEffect::GamepadPress
            } else {
                KeyEventEffect::None
            }
        } else {
            if !device.gamepad_buttons.remove(&code) {
                return KeyEventEffect::None;
            }
            if self
                .devices
                .values()
                .any(|other| other.gamepad_buttons.contains(&code))
            {
                return KeyEventEffect::None;
            }
            self.pressed_gamepad_buttons.remove(&code);
            KeyEventEffect::None
        }
    }

    /// Mouse button EV_KEY event. The global press is only pending until the
    /// integration layer samples the pointer and calls [`Self::commit_mouse_press`]
    /// (or [`Self::cancel_mouse_press`] when sampling is unavailable).
    pub(crate) fn mouse_button_event(
        &mut self,
        id: DeviceId,
        code: u16,
        value: i32,
    ) -> MouseButtonChange {
        let Some(button) = mouse_button_name(code) else {
            return MouseButtonChange::Ignored;
        };
        let Some(down) = key_edge(value) else {
            return MouseButtonChange::Ignored;
        };
        let Some(device) = self.devices.get_mut(&id) else {
            return MouseButtonChange::Ignored;
        };
        if down {
            if !device.mouse_buttons.insert(code) {
                return MouseButtonChange::Ignored;
            }
            if self.pressed_buttons.contains_key(button) {
                // Another device already announced the global press. Keep
                // this device's ownership so its later release cannot clear
                // the button while the first device still holds it.
                return MouseButtonChange::Ignored;
            }
            MouseButtonChange::Press { button }
        } else {
            if !device.mouse_buttons.remove(&code) {
                return MouseButtonChange::Ignored;
            }
            if self
                .devices
                .values()
                .any(|other| other.mouse_buttons.contains(&code))
            {
                return MouseButtonChange::Ignored;
            }
            let main_target = self.pressed_buttons.remove(button).unwrap_or(false);
            MouseButtonChange::Release {
                button,
                main_target,
            }
        }
    }

    pub(crate) fn commit_mouse_press(&mut self, button: &'static str, main_target: bool) {
        self.pressed_buttons.insert(button, main_target);
    }

    pub(crate) fn cancel_mouse_press(&mut self, id: DeviceId, code: u16) {
        if let Some(device) = self.devices.get_mut(&id) {
            device.mouse_buttons.remove(&code);
        }
    }

    /// Gamepad hat/trigger ABS event. Returns the number of rising
    /// `gamepad-button-press` emissions (diagonal D-pad moves can add two).
    pub(crate) fn abs_event(&mut self, id: DeviceId, code: u16, value: i32) -> usize {
        let Some(device) = self.devices.get_mut(&id) else {
            return 0;
        };
        if let Some(axis) = hat_axis(code) {
            device.hat[axis] = value;
            let directions = hat_directions(device.hat[0], device.hat[1]);
            let presses = directions
                .iter()
                .zip(device.hat_directions.iter())
                .filter(|(new, old)| **new && !**old)
                .count();
            device.hat_directions = directions;
            return presses;
        }
        if let Some(trigger) = trigger_axis(code) {
            let range = (
                device.trigger_ranges[trigger][0],
                device.trigger_ranges[trigger][1],
            );
            let pressed = trigger_pressed(value, range);
            let emitted = pressed && !device.triggers[trigger];
            device.triggers[trigger] = pressed;
            return usize::from(emitted);
        }
        0
    }

    /// Codes tracked as down by this device that `EVIOCGKEY` reports up.
    /// Only tracked-but-disappeared presses are returned: a key/button that
    /// is down in the kernel bitmap but was never announced by this device is
    /// deliberately not synthesized as a press, avoiding spurious clicks from
    /// keys held before monitoring began or during a dropped frame.
    pub(crate) fn resync_releases(&self, id: DeviceId, key_bitmap: &[u8]) -> Vec<u16> {
        let Some(device) = self.devices.get(&id) else {
            return Vec::new();
        };
        let mut releases = BTreeSet::new();
        for &code in device
            .keys
            .iter()
            .chain(device.mouse_buttons.iter())
            .chain(device.gamepad_buttons.iter())
        {
            if !bitmap_key_down(key_bitmap, code) {
                releases.insert(code);
            }
        }
        releases.into_iter().collect()
    }

    /// Refresh analog gamepad state from `EVIOCGABS` after `SYN_DROPPED`
    /// without emitting synthetic presses. Adopting a held axis silently
    /// avoids double-counting while still clearing stale release state.
    pub(crate) fn resync_abs(&mut self, id: DeviceId, snapshot: AbsSnapshot) {
        let Some(device) = self.devices.get_mut(&id) else {
            return;
        };
        if let Some(x) = snapshot.hat[0] {
            device.hat[0] = x;
        }
        if let Some(y) = snapshot.hat[1] {
            device.hat[1] = y;
        }
        device.hat_directions = hat_directions(device.hat[0], device.hat[1]);
        for (trigger, value) in snapshot.triggers.into_iter().enumerate() {
            if let Some(value) = value {
                let range = (
                    device.trigger_ranges[trigger][0],
                    device.trigger_ranges[trigger][1],
                );
                device.triggers[trigger] = trigger_pressed(value, range);
            }
        }
    }

    pub(crate) fn pressed_keys(&self) -> &BTreeSet<u16> {
        &self.pressed_keys
    }

    #[cfg(test)]
    pub(crate) fn is_key_pressed(&self, code: u16) -> bool {
        self.pressed_keys.contains(&code)
    }

    #[cfg(test)]
    pub(crate) fn is_gamepad_button_pressed(&self, code: u16) -> bool {
        self.pressed_gamepad_buttons.contains(&code)
    }

    #[cfg(test)]
    pub(crate) fn mouse_button_main_target(&self, button: &str) -> Option<bool> {
        self.pressed_buttons.get(button).copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::evdev::EV_KEY;

    const NO_AXES: [[i32; 2]; 2] = [[0, 255], [0, 255]];

    fn key_event(type_: u16, code: u16, value: i32) -> RawEvent {
        RawEvent { type_, code, value }
    }

    fn key_press_bitmap(codes: &[u16]) -> Vec<u8> {
        let mut bitmap = vec![0u8; super::super::evdev::KEY_BITMAP_BYTES];
        for &code in codes {
            let index = usize::from(code);
            bitmap[index / 8] |= 1 << (index % 8);
        }
        bitmap
    }

    #[test]
    fn disconnect_clears_only_the_removed_devices_ownership() {
        let mut router = InputRouter::new();
        let first = router.add_device(NO_AXES);
        let second = router.add_device(NO_AXES);
        assert_eq!(
            router.key_event(first, 30, 1),
            KeyEventEffect::KeyPress { code: 30 }
        );
        assert_eq!(router.key_event(second, 30, 1), KeyEventEffect::None);
        assert_eq!(
            router.key_event(second, 31, 1),
            KeyEventEffect::KeyPress { code: 31 }
        );

        let removal = router.remove_device(first);
        assert!(removal.released_keys.is_empty());
        // The second device still owns both keys.
        assert!(router.is_key_pressed(30));
        assert!(router.is_key_pressed(31));
        // A removed device id is inert.
        assert_eq!(router.key_event(first, 30, 0), KeyEventEffect::None);

        let removal = router.remove_device(second);
        assert_eq!(removal.released_keys, vec![30, 31]);
        assert!(!router.is_key_pressed(30));
        assert!(!router.is_key_pressed(31));
    }

    #[test]
    fn multi_device_same_key_stays_pressed_until_all_release() {
        let mut router = InputRouter::new();
        let first = router.add_device(NO_AXES);
        let second = router.add_device(NO_AXES);
        assert_eq!(
            router.key_event(first, 42, 1),
            KeyEventEffect::KeyPress { code: 42 }
        );
        assert_eq!(router.key_event(first, 42, 2), KeyEventEffect::None);
        assert_eq!(router.key_event(second, 42, 1), KeyEventEffect::None);
        // Releasing one source keeps the global press.
        assert_eq!(router.key_event(first, 42, 0), KeyEventEffect::None);
        assert!(router.is_key_pressed(42));
        assert!(router.pressed_keys().contains(&42));
        // The last source releases the key exactly once.
        assert_eq!(
            router.key_event(second, 42, 0),
            KeyEventEffect::KeyRelease { code: 42 }
        );
        assert_eq!(router.key_event(second, 42, 0), KeyEventEffect::None);
        assert!(!router.is_key_pressed(42));
    }

    #[test]
    fn multi_device_gamepad_button_is_deduplicated_and_released_by_last_owner() {
        let mut router = InputRouter::new();
        let first = router.add_device(NO_AXES);
        let second = router.add_device(NO_AXES);
        let button = 0x130;
        assert_eq!(
            router.key_event(first, button, 1),
            KeyEventEffect::GamepadPress
        );
        assert_eq!(router.key_event(second, button, 1), KeyEventEffect::None);
        assert_eq!(router.key_event(first, button, 0), KeyEventEffect::None);
        assert!(router.is_gamepad_button_pressed(button));
        assert_eq!(router.key_event(second, button, 0), KeyEventEffect::None);
        assert!(!router.is_gamepad_button_pressed(button));
        assert_eq!(
            router.key_event(second, button, 1),
            KeyEventEffect::GamepadPress
        );
    }

    #[test]
    fn multi_device_mouse_button_keeps_press_and_release_semantics() {
        let mut router = InputRouter::new();
        let first = router.add_device(NO_AXES);
        let second = router.add_device(NO_AXES);
        assert_eq!(
            router.mouse_button_event(first, BTN_LEFT, 1),
            MouseButtonChange::Press { button: "left" }
        );
        router.commit_mouse_press("left", true);
        assert_eq!(
            router.mouse_button_event(second, BTN_LEFT, 1),
            MouseButtonChange::Ignored
        );
        assert_eq!(
            router.mouse_button_event(first, BTN_LEFT, 0),
            MouseButtonChange::Ignored
        );
        assert_eq!(router.mouse_button_main_target("left"), Some(true));
        assert_eq!(
            router.mouse_button_event(second, BTN_LEFT, 0),
            MouseButtonChange::Release {
                button: "left",
                main_target: true
            }
        );
        assert_eq!(router.mouse_button_main_target("left"), None);
        // Auto-repeat never releases a held mouse button.
        assert_eq!(
            router.mouse_button_event(first, BTN_LEFT, 1),
            MouseButtonChange::Press { button: "left" }
        );
        router.commit_mouse_press("left", false);
        assert_eq!(
            router.mouse_button_event(first, BTN_LEFT, 2),
            MouseButtonChange::Ignored
        );
        assert_eq!(router.mouse_button_main_target("left"), Some(false));
    }

    #[test]
    fn cancelled_mouse_press_drops_that_devices_hold() {
        let mut router = InputRouter::new();
        let first = router.add_device(NO_AXES);
        assert_eq!(
            router.mouse_button_event(first, BTN_LEFT, 1),
            MouseButtonChange::Press { button: "left" }
        );
        router.cancel_mouse_press(first, BTN_LEFT);
        assert_eq!(router.mouse_button_main_target("left"), None);
        assert_eq!(
            router.mouse_button_event(first, BTN_LEFT, 0),
            MouseButtonChange::Ignored
        );
    }

    #[test]
    fn removing_a_mouse_device_reports_only_buttons_it_last_owned() {
        let mut router = InputRouter::new();
        let first = router.add_device(NO_AXES);
        let second = router.add_device(NO_AXES);
        assert_eq!(
            router.mouse_button_event(first, BTN_RIGHT, 1),
            MouseButtonChange::Press { button: "right" }
        );
        router.commit_mouse_press("right", false);
        assert_eq!(
            router.mouse_button_event(second, BTN_RIGHT, 1),
            MouseButtonChange::Ignored
        );
        let removal = router.remove_device(first);
        assert!(removal.released_mouse_buttons.is_empty());
        assert_eq!(router.mouse_button_main_target("right"), Some(false));
        let removal = router.remove_device(second);
        assert_eq!(removal.released_mouse_buttons, vec![("right", false)]);
        assert_eq!(router.mouse_button_main_target("right"), None);
    }

    #[test]
    fn replugged_device_gets_fresh_state_and_repeat_owner_is_not_leaked() {
        let mut router = InputRouter::new();
        let removed = router.add_device(NO_AXES);
        assert_eq!(
            router.key_event(removed, 30, 1),
            KeyEventEffect::KeyPress { code: 30 }
        );
        let removal = router.remove_device(removed);
        assert_eq!(removal.released_keys, vec![30]);

        let replugged = router.add_device(NO_AXES);
        assert_ne!(replugged, removed);
        assert_eq!(
            router.key_event(replugged, 30, 1),
            KeyEventEffect::KeyPress { code: 30 }
        );
        // The old id cannot release the new device's key.
        assert_eq!(router.key_event(removed, 30, 0), KeyEventEffect::None);
        assert!(router.is_key_pressed(30));
    }

    #[test]
    fn removed_gamepad_device_reports_owned_buttons() {
        let mut router = InputRouter::new();
        let first = router.add_device(NO_AXES);
        let second = router.add_device(NO_AXES);
        assert_eq!(
            router.key_event(first, 0x130, 1),
            KeyEventEffect::GamepadPress
        );
        assert_eq!(router.key_event(second, 0x130, 1), KeyEventEffect::None);
        assert!(router
            .remove_device(first)
            .released_gamepad_buttons
            .is_empty());
        assert_eq!(
            router.remove_device(second).released_gamepad_buttons,
            vec![0x130]
        );
        assert!(!router.is_gamepad_button_pressed(0x130));
    }

    #[test]
    fn syn_dropped_discards_the_whole_damaged_frame_and_requests_resync() {
        let mut frame = FrameBuffer::new();
        assert_eq!(frame.push(key_event(EV_KEY, 30, 1)), FrameStep::Collecting);
        // SYN_DROPPED also discards the incomplete partial frame.
        assert_eq!(
            frame.push(key_event(EV_SYN, SYN_DROPPED, 0)),
            FrameStep::Collecting
        );
        assert!(frame.is_dropping());
        assert_eq!(frame.push(key_event(EV_KEY, 30, 1)), FrameStep::Collecting);
        assert_eq!(
            frame.push(key_event(EV_REL, REL_X, 5)),
            FrameStep::Collecting
        );
        assert_eq!(
            frame.push(key_event(EV_ABS, ABS_Y, 100)),
            FrameStep::Collecting
        );
        assert_eq!(
            frame.push(key_event(EV_SYN, SYN_REPORT, 0)),
            FrameStep::Resync
        );
        assert!(!frame.is_dropping());
        assert!(frame.take_frame().is_empty());
    }

    #[test]
    fn complete_frame_is_delivered_only_after_syn_report() {
        let mut frame = FrameBuffer::new();
        assert_eq!(frame.push(key_event(EV_KEY, 30, 1)), FrameStep::Collecting);
        assert_eq!(
            frame.push(key_event(EV_SYN, SYN_REPORT, 0)),
            FrameStep::Ready
        );
        let events = frame.take_frame();
        assert_eq!(events, vec![key_event(EV_KEY, 30, 1)]);
        assert_eq!(frame.push(key_event(EV_KEY, 30, 0)), FrameStep::Collecting);
        assert_eq!(
            frame.push(key_event(EV_SYN, SYN_REPORT, 0)),
            FrameStep::Ready
        );
        assert_eq!(frame.take_frame(), vec![key_event(EV_KEY, 30, 0)]);
    }

    #[test]
    fn syn_dropped_resync_releases_disappeared_keys_without_emitting_new_presses() {
        let mut router = InputRouter::new();
        let device = router.add_device(NO_AXES);
        assert_eq!(
            router.key_event(device, 30, 1),
            KeyEventEffect::KeyPress { code: 30 }
        );
        // Bitmap reports key 30 up and an untracked key 31 down.
        let releases = router.resync_releases(device, &key_press_bitmap(&[31]));
        assert_eq!(releases, vec![30]);
        assert_eq!(
            router.key_event(device, 30, 0),
            KeyEventEffect::KeyRelease { code: 30 }
        );
        // The untracked down key is never synthesized as a press.
        assert!(!router.is_key_pressed(31));
        assert_eq!(
            router.key_event(device, 31, 1),
            KeyEventEffect::KeyPress { code: 31 }
        );
    }

    #[test]
    fn syn_dropped_resync_clears_stuck_mouse_and_gamepad_buttons() {
        let mut router = InputRouter::new();
        let device = router.add_device(NO_AXES);
        assert_eq!(
            router.mouse_button_event(device, BTN_LEFT, 1),
            MouseButtonChange::Press { button: "left" }
        );
        router.commit_mouse_press("left", true);
        assert_eq!(
            router.key_event(device, 0x130, 1),
            KeyEventEffect::GamepadPress
        );

        let releases = router.resync_releases(device, &key_press_bitmap(&[]));
        assert_eq!(releases, vec![BTN_LEFT, 0x130]);
        assert_eq!(
            router.mouse_button_event(device, BTN_LEFT, 0),
            MouseButtonChange::Release {
                button: "left",
                main_target: true
            }
        );
        assert_eq!(router.key_event(device, 0x130, 0), KeyEventEffect::None);
        assert!(!router.is_gamepad_button_pressed(0x130));
        assert_eq!(
            router.key_event(device, 0x130, 1),
            KeyEventEffect::GamepadPress
        );
    }

    #[test]
    fn syn_dropped_resync_keeps_buttons_still_down() {
        let mut router = InputRouter::new();
        let device = router.add_device(NO_AXES);
        assert_eq!(
            router.key_event(device, 30, 1),
            KeyEventEffect::KeyPress { code: 30 }
        );
        assert!(router
            .resync_releases(device, &key_press_bitmap(&[30]))
            .is_empty());
        assert!(router.is_key_pressed(30));
    }

    #[test]
    fn resync_abs_clears_stale_trigger_and_adopts_current_axes_without_presses() {
        let mut router = InputRouter::new();
        let device = router.add_device([[0, 255], [0, 255]]);
        // Trigger 0 pressed before the drop.
        assert_eq!(router.abs_event(device, ABS_Z, 255), 1);
        router.resync_abs(
            device,
            AbsSnapshot {
                hat: [Some(0), Some(0)],
                triggers: [Some(0), None],
            },
        );
        // Stale trigger was cleared, so a fresh press produces an edge again.
        assert_eq!(router.abs_event(device, ABS_Z, 255), 1);
        // A held hat read during resync is adopted silently; only a later
        // direction change produces a press edge.
        router.resync_abs(
            device,
            AbsSnapshot {
                hat: [Some(-1), Some(0)],
                triggers: [None, None],
            },
        );
        assert_eq!(router.abs_event(device, ABS_HAT0X, -1), 0);
        assert_eq!(router.abs_event(device, ABS_HAT0X, 0), 0);
        assert_eq!(router.abs_event(device, ABS_HAT0Y, -1), 1);
    }

    #[test]
    fn pointer_motion_classification_matches_legacy_epoch_rules() {
        assert!(is_pointer_motion(key_event(EV_REL, REL_X, 1)));
        assert!(is_pointer_motion(key_event(EV_REL, REL_Y, 1)));
        assert!(is_pointer_motion(key_event(EV_ABS, ABS_X, 10)));
        assert!(is_pointer_motion(key_event(EV_ABS, ABS_Y, 10)));
        assert!(!is_pointer_motion(key_event(EV_ABS, ABS_Z, 10)));
        assert!(!is_pointer_motion(key_event(EV_ABS, ABS_HAT0X, 1)));
        assert!(!is_pointer_motion(key_event(EV_KEY, 30, 1)));
        assert!(!is_pointer_motion(key_event(EV_SYN, SYN_REPORT, 0)));
    }
}
