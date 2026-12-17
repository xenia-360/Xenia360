//! Platform-independent controller input processing: turns raw XInput-style
//! samples into discrete UI events with dead zones and directional auto-repeat.
//!
//! The Windows and Linux backends share the same button and stick processing.
#![cfg_attr(not(any(windows, target_os = "linux")), allow(dead_code))]

/// Discrete controller events consumed by the dashboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControllerEvent {
    /// D-pad / left stick navigation (with auto-repeat while held).
    Up,
    Down,
    Left,
    Right,
    /// A button — select / launch.
    A,
    /// B button — back.
    B,
    /// X button — game details.
    X,
    /// Y button — search.
    Y,
    /// LB — left shoulder (section back).
    LeftShoulder,
    /// RB — right shoulder (section forward).
    RightShoulder,
    /// Start (Menu) — play the selected game.
    Start,
    /// Right stick click (R3) — switch the library view.
    RightStick,
    /// Keyboard V shortcut for the library view.
    ViewShortcut,
    Back,
    /// The configured exit combo is held down (fires once per hold period).
    /// Used during gameplay to gracefully close Xenia.
    Combo,
    /// A controller connected (slot went from absent to present).
    Connected(u32),
    /// A controller disconnected.
    Disconnected(u32),
}

/// One raw polling sample of a controller slot.
#[derive(Debug, Clone, Copy, Default)]
pub struct RawSample {
    /// XINPUT_GAMEPAD wButtons bitfield.
    pub buttons: u16,
    /// Left stick X (-32768..32767).
    pub stick_x: i16,
    /// Left stick Y (-32768..32767, negative = up).
    pub stick_y: i16,
    /// False when the controller is unavailable.
    pub connected: bool,
}

// --- XInput button bits (values verified against windows crate
// Win32::UI::Input::XboxController constants) -------------------------------
pub(super) const BTN_DPAD_UP: u16 = 0x0001;
pub(super) const BTN_DPAD_DOWN: u16 = 0x0002;
pub(super) const BTN_DPAD_LEFT: u16 = 0x0004;
pub(super) const BTN_DPAD_RIGHT: u16 = 0x0008;
pub(super) const BTN_START: u16 = 0x0010;
pub(super) const BTN_BACK: u16 = 0x0020;
pub(super) const BTN_RIGHT_THUMB: u16 = 0x0080;
pub(super) const BTN_LEFT_SHOULDER: u16 = 0x0100;
pub(super) const BTN_RIGHT_SHOULDER: u16 = 0x0200;
pub(super) const BTN_A: u16 = 0x1000;
pub(super) const BTN_B: u16 = 0x2000;
pub(super) const BTN_X: u16 = 0x4000;
pub(super) const BTN_Y: u16 = 0x8000;

/// Left stick dead zone — XINPUT_GAMEPAD_LEFT_THUMB_DEADZONE is 7849.
pub const STICK_DEADZONE: i16 = 7849;
/// Hysteresis band below the dead zone for releasing a stick direction.
const STICK_RELEASE: i16 = STICK_DEADZONE - 2000;

/// Parse a controller-combo spec like "LB+RB+X" into an XInput button mask.
/// Returns `None` for empty specs or unknown tokens. Tokens are
/// case-insensitive; `+` separates the buttons that must be held together.
pub fn combo_mask(spec: &str) -> Option<u16> {
    let mut mask = 0u16;
    let mut count = 0;
    for part in spec.split('+') {
        let bit = match part.trim().to_uppercase().as_str() {
            "A" => BTN_A,
            "B" => BTN_B,
            "X" => BTN_X,
            "Y" => BTN_Y,
            "LB" => BTN_LEFT_SHOULDER,
            "RB" => BTN_RIGHT_SHOULDER,
            "UP" => BTN_DPAD_UP,
            "DOWN" => BTN_DPAD_DOWN,
            "LEFT" => BTN_DPAD_LEFT,
            "RIGHT" => BTN_DPAD_RIGHT,
            "START" => BTN_START,
            "BACK" => BTN_BACK,
            _ => return None,
        };
        mask |= bit;
        count += 1;
    }
    if count == 0 {
        None
    } else {
        Some(mask)
    }
}

/// Time a direction must be held before auto-repeat starts (ms).
const REPEAT_DELAY_MS: u64 = 400;
/// Interval between auto-repeat events while held (ms).
const REPEAT_RATE_MS: u64 = 90;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HeldDir {
    None,
    Up,
    Down,
    Left,
    Right,
}

/// Stateful converter for one controller's samples.
#[derive(Debug)]
pub struct ControllerProcessor {
    prev_buttons: u16,
    prev_connected: bool,
    held_dir: HeldDir,
    /// Millis when the current held direction started (0 = not held).
    held_since_ms: u64,
    /// Millis of the last repeat event for the held direction.
    last_repeat_ms: u64,
    now_ms: u64,
    /// Exit-combo button mask (0 = disabled); all bits held → [`ControllerEvent::Combo`].
    combo_mask: u16,
    /// Guards against repeat-firing while the combo stays held.
    combo_fired: bool,
    /// Latched stick direction for dead-zone hysteresis: once a stick
    /// direction is active it is held until the axis magnitude drops below
    /// [`STICK_RELEASE`] (or the perpendicular axis passes the entry
    /// dead zone), preventing flicker when the stick rests near the edge.
    stick_latched: Option<HeldDir>,
}

impl Default for ControllerProcessor {
    fn default() -> Self {
        Self::new()
    }
}

impl ControllerProcessor {
    pub fn new() -> Self {
        Self {
            prev_buttons: 0,
            prev_connected: false,
            held_dir: HeldDir::None,
            held_since_ms: 0,
            last_repeat_ms: 0,
            now_ms: 0,
            combo_mask: 0,
            combo_fired: false,
            stick_latched: None,
        }
    }

    /// Set (or clear, with 0) the exit-combo button mask. Changing the mask
    /// re-arms the combo so a held combination can fire again immediately.
    #[cfg(any(windows, target_os = "linux", test))]
    pub fn set_combo(&mut self, mask: u16) {
        if self.combo_mask != mask {
            self.combo_mask = mask;
            self.combo_fired = false;
        }
    }

    /// Process one sample. `slot` is the controller index (0..3).
    /// `now_ms` is a monotonic millisecond clock (injectable for tests).
    pub fn poll(&mut self, slot: u32, sample: &RawSample, now_ms: u64) -> Vec<ControllerEvent> {
        self.now_ms = now_ms;
        let mut events = Vec::new();
        // Connect / disconnect edges.
        if sample.connected && !self.prev_connected {
            events.push(ControllerEvent::Connected(slot));
        } else if !sample.connected && self.prev_connected {
            events.push(ControllerEvent::Disconnected(slot));
        }
        self.prev_connected = sample.connected;

        if !sample.connected {
            // Reset held state so a reconnect doesn't fire stale repeats.
            self.prev_buttons = 0;
            self.held_dir = HeldDir::None;
            self.held_since_ms = 0;
            self.stick_latched = None;
            self.combo_fired = false;
            return events;
        }

        let pressed = sample.buttons & !self.prev_buttons; // rising edges

        // Face buttons + shoulders + start/back: rising edge only.
        if pressed & BTN_A != 0 {
            events.push(ControllerEvent::A);
        }
        if pressed & BTN_B != 0 {
            events.push(ControllerEvent::B);
        }
        if pressed & BTN_X != 0 {
            events.push(ControllerEvent::X);
        }
        if pressed & BTN_Y != 0 {
            events.push(ControllerEvent::Y);
        }
        if pressed & BTN_LEFT_SHOULDER != 0 {
            events.push(ControllerEvent::LeftShoulder);
        }
        if pressed & BTN_RIGHT_SHOULDER != 0 {
            events.push(ControllerEvent::RightShoulder);
        }
        if pressed & BTN_START != 0 {
            events.push(ControllerEvent::Start);
        }
        if pressed & BTN_BACK != 0 {
            events.push(ControllerEvent::Back);
        }
        if pressed & BTN_RIGHT_THUMB != 0 {
            events.push(ControllerEvent::RightStick);
        }

        // Exit combo: all bits of the mask currently held → fire once.
        // Re-arms as soon as any button is released.
        if self.combo_mask != 0 {
            let all_held = sample.buttons & self.combo_mask == self.combo_mask;
            if all_held && !self.combo_fired {
                events.push(ControllerEvent::Combo);
                self.combo_fired = true;
            } else if !all_held {
                self.combo_fired = false;
            }
        }

        // Directions: d-pad edges + stick with dead zone and auto-repeat.
        let dir_now = self.direction(sample);
        if dir_now != self.held_dir {
            self.held_dir = dir_now;
            self.held_since_ms = now_ms;
            self.last_repeat_ms = now_ms;
            if let Some(ev) = dir_event(dir_now) {
                events.push(ev);
            }
        } else if dir_now != HeldDir::None {
            // Held: auto-repeat after REPEAT_DELAY, then every REPEAT_RATE.
            let held_long_enough = now_ms.saturating_sub(self.held_since_ms) >= REPEAT_DELAY_MS;
            let due = now_ms.saturating_sub(self.last_repeat_ms) >= REPEAT_RATE_MS;
            if held_long_enough && due {
                self.last_repeat_ms = now_ms;
                if let Some(ev) = dir_event(dir_now) {
                    events.push(ev);
                }
            }
        }

        self.prev_buttons = sample.buttons;
        events
    }

    /// Current direction from d-pad (priority) or left stick.
    ///
    /// The stick uses dead-zone **hysteresis**: entry at
    /// [`STICK_DEADZONE`], release at [`STICK_RELEASE`]. A latched direction
    /// survives while its axis stays inside the release band and the
    /// perpendicular axis stays below the entry zone.
    fn direction(&mut self, sample: &RawSample) -> HeldDir {
        // D-pad: require the button to be currently down (pressed or held).
        // Buttons are discrete — no hysteresis needed; they clear any latch.
        let b = sample.buttons;
        if b & BTN_DPAD_UP != 0 {
            self.stick_latched = None;
            return HeldDir::Up;
        }
        if b & BTN_DPAD_DOWN != 0 {
            self.stick_latched = None;
            return HeldDir::Down;
        }
        if b & BTN_DPAD_LEFT != 0 {
            self.stick_latched = None;
            return HeldDir::Left;
        }
        if b & BTN_DPAD_RIGHT != 0 {
            self.stick_latched = None;
            return HeldDir::Right;
        }

        let enter = STICK_DEADZONE as u16;
        let release = STICK_RELEASE as u16;
        let ax = sample.stick_x.unsigned_abs();
        let ay = sample.stick_y.unsigned_abs();

        // Keep a latched stick direction inside the hysteresis band.
        if let Some(latched) = self.stick_latched {
            let keep = match latched {
                HeldDir::Up => sample.stick_y < 0 && ay >= release && ax < enter,
                HeldDir::Down => sample.stick_y > 0 && ay >= release && ax < enter,
                HeldDir::Left => sample.stick_x < 0 && ax >= release && ay < enter,
                HeldDir::Right => sample.stick_x > 0 && ax >= release && ay < enter,
                HeldDir::None => false,
            };
            if keep {
                return latched;
            }
            self.stick_latched = None;
        }

        // Entry: first axis beyond the dead zone wins (Y before X, matching
        // the d-pad's vertical priority).
        let dir = if ay >= enter {
            if sample.stick_y < 0 {
                HeldDir::Up
            } else {
                HeldDir::Down
            }
        } else if ax >= enter {
            if sample.stick_x < 0 {
                HeldDir::Left
            } else {
                HeldDir::Right
            }
        } else {
            HeldDir::None
        };
        self.stick_latched = (dir != HeldDir::None).then_some(dir);
        dir
    }
}

fn dir_event(dir: HeldDir) -> Option<ControllerEvent> {
    match dir {
        HeldDir::None => None,
        HeldDir::Up => Some(ControllerEvent::Up),
        HeldDir::Down => Some(ControllerEvent::Down),
        HeldDir::Left => Some(ControllerEvent::Left),
        HeldDir::Right => Some(ControllerEvent::Right),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(buttons: u16) -> RawSample {
        RawSample {
            buttons,
            connected: true,
            ..Default::default()
        }
    }

    /// A processor that has already seen a connected controller at t=0, so
    /// subsequent assertions don't have to account for the initial
    /// `Connected` edge.
    fn primed() -> ControllerProcessor {
        let mut p = ControllerProcessor::new();
        p.poll(0, &sample(0), 0);
        p
    }

    #[test]
    fn face_buttons_fire_once_per_press() {
        let mut p = primed();
        let ev = p.poll(0, &sample(BTN_A), 16);
        assert_eq!(ev, vec![ControllerEvent::A]);
        // Still held → no repeat.
        let ev = p.poll(0, &sample(BTN_A), 32);
        assert!(ev.is_empty());
        // Release + press again → fires again.
        p.poll(0, &sample(0), 48);
        let ev = p.poll(0, &sample(BTN_A), 64);
        assert_eq!(ev, vec![ControllerEvent::A]);
    }

    #[test]
    fn right_stick_click_and_start_are_separate() {
        let mut p = primed();
        assert_eq!(p.poll(0, &sample(BTN_RIGHT_THUMB), 16), vec![ControllerEvent::RightStick]);
        p.poll(0, &sample(0), 32);
        assert_eq!(p.poll(0, &sample(BTN_START), 48), vec![ControllerEvent::Start]);
    }

    #[test]
    fn shoulders_and_search() {
        let mut p = primed();
        assert_eq!(p.poll(0, &sample(BTN_Y), 16), vec![ControllerEvent::Y]);
        assert_eq!(
            p.poll(0, &sample(BTN_RIGHT_SHOULDER), 32),
            vec![ControllerEvent::RightShoulder]
        );
    }

    #[test]
    fn dpad_repeat_after_delay() {
        let mut p = primed();
        // Initial press.
        assert_eq!(
            p.poll(0, &sample(BTN_DPAD_RIGHT), 16),
            vec![ControllerEvent::Right]
        );
        // Held: nothing until REPEAT_DELAY.
        assert!(p.poll(0, &sample(BTN_DPAD_RIGHT), 100).is_empty());
        // After the delay + rate, repeats begin.
        let ev = p.poll(0, &sample(BTN_DPAD_RIGHT), 16 + REPEAT_DELAY_MS + REPEAT_RATE_MS);
        assert_eq!(ev, vec![ControllerEvent::Right]);
    }

    #[test]
    fn stick_deadzone_and_direction() {
        let mut p = primed();
        // Inside dead zone → no direction.
        let s = RawSample {
            stick_x: 1000,
            stick_y: 500,
            connected: true,
            ..Default::default()
        };
        assert!(p.poll(0, &s, 16).is_empty());
        // Beyond dead zone to the right → Right.
        let s = RawSample {
            stick_x: 20000,
            stick_y: 0,
            connected: true,
            ..Default::default()
        };
        assert_eq!(p.poll(0, &s, 32), vec![ControllerEvent::Right]);
    }

    #[test]
    fn stick_hysteresis_holds_direction_in_band() {
        let mut p = primed();
        // Full right → Right.
        let mut s = RawSample {
            stick_x: 20000,
            connected: true,
            ..Default::default()
        };
        assert_eq!(p.poll(0, &s, 16), vec![ControllerEvent::Right]);
        // Relax into the hysteresis band (STICK_RELEASE ≤ 6500 < dead zone):
        // direction is held, and inside the repeat-delay window nothing fires.
        s.stick_x = 6500;
        assert!(p.poll(0, &s, 100).is_empty());
        // Drop below the release band → direction released (None emits nothing).
        s.stick_x = 5000;
        assert!(p.poll(0, &s, 150).is_empty());
        // Back beyond the entry dead zone → fresh Right (latch was cleared).
        s.stick_x = 20000;
        assert_eq!(p.poll(0, &s, 200), vec![ControllerEvent::Right]);
    }

    #[test]
    fn stick_perpendicular_axis_overrides_latch() {
        let mut p = primed();
        // Full up → Up.
        let mut s = RawSample {
            stick_y: -20000,
            connected: true,
            ..Default::default()
        };
        assert_eq!(p.poll(0, &s, 16), vec![ControllerEvent::Up]);
        // Y relaxes into the band, but X passes the entry zone hard → the
        // latch must not hold: immediate switch to Right.
        s.stick_y = 6500;
        s.stick_x = 20000;
        assert_eq!(p.poll(0, &s, 100), vec![ControllerEvent::Right]);
    }

    #[test]
    fn dpad_clears_stick_latch() {
        let mut p = primed();
        let mut s = RawSample {
            stick_x: 20000,
            connected: true,
            ..Default::default()
        };
        assert_eq!(p.poll(0, &s, 16), vec![ControllerEvent::Right]);
        // D-pad left while the stick sits in the hysteresis band.
        s.stick_x = 6500;
        s.buttons = BTN_DPAD_LEFT;
        let ev = p.poll(0, &s, 32);
        assert!(ev.contains(&ControllerEvent::Left));
        // Stick back to full right: the d-pad cleared the latch, so this is
        // a fresh entry — Right fires even though the stick never dipped
        // below the release band.
        s.buttons = 0;
        s.stick_x = 20000;
        assert!(p.poll(0, &s, 48).contains(&ControllerEvent::Right));
    }

    #[test]
    fn connect_disconnect_edges() {
        let mut p = ControllerProcessor::new();
        let mut off = RawSample {
            connected: false,
            ..Default::default()
        };
        assert!(p.poll(0, &off, 0).is_empty()); // already "disconnected"
        off.connected = true;
        assert_eq!(p.poll(0, &off, 16), vec![ControllerEvent::Connected(0)]);
        off.connected = false;
        assert_eq!(p.poll(0, &off, 32), vec![ControllerEvent::Disconnected(0)]);
    }

    #[test]
    fn disconnect_resets_held_direction() {
        let mut p = ControllerProcessor::new();
        p.poll(0, &sample(BTN_DPAD_LEFT), 0);
        let off = RawSample {
            connected: false,
            ..Default::default()
        };
        p.poll(0, &off, 16);
        // Reconnect with the button still held → prev_buttons was reset, so
        // this is a fresh press again (plus the reconnect notification).
        let ev = p.poll(0, &sample(BTN_DPAD_LEFT), 32);
        assert_eq!(
            ev,
            vec![ControllerEvent::Connected(0), ControllerEvent::Left]
        );
    }

    #[test]
    fn combo_mask_parsing() {
        let mask = combo_mask("LB+RB+X").unwrap();
        assert_eq!(mask, BTN_LEFT_SHOULDER | BTN_RIGHT_SHOULDER | BTN_X);
        // Case-insensitive + whitespace tolerant.
        assert_eq!(combo_mask(" lb + rb + x "), Some(mask));
        // Single button.
        assert_eq!(combo_mask("A"), Some(BTN_A));
        // Empty / unknown tokens rejected.
        assert_eq!(combo_mask(""), None);
        assert_eq!(combo_mask("LB+TURBO"), None);
    }

    #[test]
    fn exit_combo_fires_once_per_hold() {
        let mut p = primed();
        p.set_combo(combo_mask("LB+RB+X").unwrap());
        // Two of three held → shoulder events fire, but no combo yet.
        let ev = p.poll(0, &sample(BTN_LEFT_SHOULDER | BTN_RIGHT_SHOULDER), 16);
        assert!(!ev.contains(&ControllerEvent::Combo));
        // Third button completes the combo → X edge + Combo.
        let ev = p.poll(0, &sample(BTN_LEFT_SHOULDER | BTN_RIGHT_SHOULDER | BTN_X), 32);
        assert_eq!(ev, vec![ControllerEvent::X, ControllerEvent::Combo]);
        // Still held → no repeat.
        assert!(p
            .poll(0, &sample(BTN_LEFT_SHOULDER | BTN_RIGHT_SHOULDER | BTN_X), 48)
            .is_empty());
        // Release one button, re-hold all → fires again (X edge + Combo).
        p.poll(0, &sample(BTN_LEFT_SHOULDER | BTN_RIGHT_SHOULDER), 64);
        let ev = p.poll(0, &sample(BTN_LEFT_SHOULDER | BTN_RIGHT_SHOULDER | BTN_X), 80);
        assert_eq!(ev, vec![ControllerEvent::X, ControllerEvent::Combo]);
    }

    #[test]
    fn no_combo_when_mask_disabled() {
        let mut p = primed();
        // Mask stays 0 → holding any buttons never produces Combo.
        let ev = p.poll(0, &sample(BTN_LEFT_SHOULDER | BTN_RIGHT_SHOULDER | BTN_X), 16);
        assert!(!ev.contains(&ControllerEvent::Combo));
    }
}
