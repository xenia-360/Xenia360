//! Read Linux gamepads without taking exclusive access from Xenia.

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::{Duration, Instant};

use evdev::{AbsInfo, AbsoluteAxisCode, Device, EventSummary, KeyCode, SynchronizationCode};

use super::Shutdown;
use super::input::{
    BTN_A, BTN_B, BTN_BACK, BTN_DPAD_DOWN, BTN_DPAD_LEFT, BTN_DPAD_RIGHT, BTN_DPAD_UP,
    BTN_LEFT_SHOULDER, BTN_RIGHT_SHOULDER, BTN_RIGHT_THUMB, BTN_START, BTN_X, BTN_Y, ControllerEvent,
    ControllerProcessor, RawSample,
};

const POLL_INTERVAL: Duration = Duration::from_millis(8);
const DISCOVERY_INTERVAL: Duration = Duration::from_secs(1);
const PAD_COUNT: usize = 4;

pub(super) fn start(tx: Sender<ControllerEvent>, combo: Arc<AtomicU16>) -> Shutdown {
    let stopped = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&stopped);
    std::thread::Builder::new()
        .name("xenia360-evdev".into())
        .spawn(move || {
            let mut pads: [Option<Gamepad>; PAD_COUNT] = std::array::from_fn(|_| None);
            let start = Instant::now();
            let mut next_scan = start;

            while !flag.load(Ordering::Relaxed) {
                let now = Instant::now();
                if now >= next_scan {
                    discover(&mut pads);
                    next_scan = now + DISCOVERY_INTERVAL;
                }

                let now_ms = now.duration_since(start).as_millis() as u64;
                let mask = combo.load(Ordering::Relaxed);
                for (slot, pad) in pads.iter_mut().enumerate() {
                    let Some(gamepad) = pad else { continue };
                    let slot = slot as u32;
                    gamepad.processor.set_combo(mask);
                    if gamepad.poll(&tx, slot, now_ms).is_err() {
                        if tx.send(ControllerEvent::Disconnected(slot)).is_err() {
                            return;
                        }
                        *pad = None;
                    }
                }

                let delay = if pads.iter().any(Option::is_some) {
                    POLL_INTERVAL
                } else {
                    DISCOVERY_INTERVAL
                };
                std::thread::sleep(delay);
            }
        })
        .expect("failed to spawn evdev thread");
    Shutdown(stopped)
}

fn discover(pads: &mut [Option<Gamepad>; PAD_COUNT]) {
    let Ok(entries) = fs::read_dir("/dev/input") else {
        return;
    };
    for entry in entries.flatten() {
        let Some(slot) = pads.iter().position(Option::is_none) else {
            break;
        };
        if !entry.file_name().as_encoded_bytes().starts_with(b"event") {
            continue;
        }
        let path = entry.path();
        if pads.iter().flatten().any(|pad| pad.path == path) {
            continue;
        }
        if let Ok(Some(gamepad)) = Gamepad::open(path) {
            eprintln!(
                "xenia360: controller connected: {}",
                gamepad.device.name().unwrap_or("Gamepad")
            );
            pads[slot] = Some(gamepad);
        }
    }
}

struct Gamepad {
    path: PathBuf,
    device: Device,
    processor: ControllerProcessor,
    input: GamepadInput,
}

impl Gamepad {
    fn open(path: PathBuf) -> io::Result<Option<Self>> {
        let device = Device::from_fd(File::open(&path)?.into())?;
        if !device.supported_keys().is_some_and(|keys| {
            keys.contains(KeyCode::BTN_SOUTH) && keys.contains(KeyCode::BTN_EAST)
        }) {
            return Ok(None);
        }

        device.set_nonblocking(true)?;
        let mut input = GamepadInput {
            // The xpad driver uses the Xbox letter codes for X and Y.
            // Standard Linux gamepads use positions (west and north).
            xbox_letter_codes: uses_xpad_driver(&path),
            ..GamepadInput::default()
        };
        for (axis, info) in device.get_absinfo()? {
            match axis {
                AbsoluteAxisCode::ABS_X => input.x_range = Some(info),
                AbsoluteAxisCode::ABS_Y => input.y_range = Some(info),
                _ => {}
            }
        }

        Ok(Some(Self {
            path,
            device,
            processor: ControllerProcessor::new(),
            input,
        }))
    }

    fn poll(&mut self, tx: &Sender<ControllerEvent>, slot: u32, now_ms: u64) -> io::Result<()> {
        let Self {
            device,
            processor,
            input,
            ..
        } = self;
        let mut dispatch = |sample| {
            for event in processor.poll(slot, &sample, now_ms) {
                let _ = tx.send(event);
            }
        };
        match device.fetch_events() {
            Ok(events) => {
                for event in events {
                    match event.destructure() {
                        EventSummary::Key(_, key, value) => input.set_key(key, value != 0),
                        EventSummary::AbsoluteAxis(_, axis, value) => input.set_axis(axis, value),
                        EventSummary::Synchronization(_, SynchronizationCode::SYN_REPORT, _) => {
                            // Dispatch each report so a tap within one poll is preserved.
                            dispatch(input.sample());
                        }
                        _ => {}
                    }
                }
            }
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => {}
            Err(e) => return Err(e),
        }
        // A held direction still needs repeat ticks when the gamepad sends no reports.
        dispatch(input.sample());
        Ok(())
    }
}

fn uses_xpad_driver(path: &Path) -> bool {
    path.file_name()
        .map(|name| {
            Path::new("/sys/class/input")
                .join(name)
                .join("device/device/driver")
        })
        .and_then(|driver| fs::read_link(driver).ok())
        .is_some_and(|driver| driver.ends_with("xpad"))
}

#[derive(Default)]
struct GamepadInput {
    xbox_letter_codes: bool,
    stick_x: i16,
    stick_y: i16,
    x_range: Option<AbsInfo>,
    y_range: Option<AbsInfo>,
    buttons: u16,
    hat_x: u16,
    hat_y: u16,
}

impl GamepadInput {
    fn sample(&self) -> RawSample {
        RawSample {
            buttons: self.buttons | self.hat_x | self.hat_y,
            stick_x: self.stick_x,
            stick_y: self.stick_y,
            connected: true,
        }
    }

    fn set_key(&mut self, key: KeyCode, pressed: bool) {
        let bit = match key {
            KeyCode::BTN_SOUTH => BTN_A,
            KeyCode::BTN_EAST => BTN_B,
            KeyCode::BTN_NORTH if self.xbox_letter_codes => BTN_X,
            KeyCode::BTN_WEST if self.xbox_letter_codes => BTN_Y,
            KeyCode::BTN_WEST => BTN_X,
            KeyCode::BTN_NORTH => BTN_Y,
            KeyCode::BTN_TL => BTN_LEFT_SHOULDER,
            KeyCode::BTN_TR => BTN_RIGHT_SHOULDER,
            KeyCode::BTN_START => BTN_START,
            KeyCode::BTN_SELECT => BTN_BACK,
            KeyCode::BTN_THUMBR => BTN_RIGHT_THUMB,
            KeyCode::BTN_DPAD_UP => BTN_DPAD_UP,
            KeyCode::BTN_DPAD_DOWN => BTN_DPAD_DOWN,
            KeyCode::BTN_DPAD_LEFT => BTN_DPAD_LEFT,
            KeyCode::BTN_DPAD_RIGHT => BTN_DPAD_RIGHT,
            _ => return,
        };
        if pressed {
            self.buttons |= bit;
        } else {
            self.buttons &= !bit;
        }
    }

    fn set_axis(&mut self, axis: AbsoluteAxisCode, value: i32) {
        match axis {
            AbsoluteAxisCode::ABS_X => self.stick_x = normalize(value, self.x_range.as_ref()),
            AbsoluteAxisCode::ABS_Y => self.stick_y = normalize(value, self.y_range.as_ref()),
            AbsoluteAxisCode::ABS_HAT0X => {
                self.hat_x = hat_direction(value, BTN_DPAD_LEFT, BTN_DPAD_RIGHT);
            }
            AbsoluteAxisCode::ABS_HAT0Y => {
                self.hat_y = hat_direction(value, BTN_DPAD_UP, BTN_DPAD_DOWN);
            }
            _ => {}
        }
    }
}

fn hat_direction(value: i32, negative: u16, positive: u16) -> u16 {
    match value.signum() {
        -1 => negative,
        1 => positive,
        _ => 0,
    }
}

fn normalize(value: i32, info: Option<&AbsInfo>) -> i16 {
    let Some(info) = info else { return 0 };
    let min = i64::from(info.minimum());
    let max = i64::from(info.maximum());
    if max <= min {
        return 0;
    }
    let offset = i64::from(value).clamp(min, max) - min;
    (offset * 65_535 / (max - min) + i64::from(i16::MIN)) as i16
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn face_buttons_follow_the_device_mapping() {
        let mut input = GamepadInput::default();
        input.set_key(KeyCode::BTN_NORTH, true);
        assert_eq!(input.sample().buttons, BTN_Y);
        input.set_key(KeyCode::BTN_NORTH, false);

        input.xbox_letter_codes = true;
        input.set_key(KeyCode::BTN_NORTH, true);
        assert_eq!(input.sample().buttons, BTN_X);
    }

    #[test]
    fn right_stick_click_maps_to_right_thumb() {
        let mut input = GamepadInput::default();
        input.set_key(KeyCode::BTN_THUMBR, true);
        assert_eq!(input.sample().buttons, BTN_RIGHT_THUMB);
    }

    #[test]
    fn releasing_hat_does_not_release_dpad_button() {
        let mut input = GamepadInput::default();
        input.set_key(KeyCode::BTN_DPAD_UP, true);
        input.set_axis(AbsoluteAxisCode::ABS_HAT0Y, -1);
        input.set_axis(AbsoluteAxisCode::ABS_HAT0Y, 0);
        assert_eq!(input.sample().buttons, BTN_DPAD_UP);
    }
}
