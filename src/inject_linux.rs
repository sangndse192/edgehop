//! Virtual keyboard and pointer created through the kernel's uinput interface, so input works
//! under Wayland, X11, the lock screen and the login screen alike.

use anyhow::{Context, Result};
use evdev::uinput::VirtualDevice;
use evdev::{
    AbsInfo, AbsoluteAxisCode, AttributeSet, EventType, InputEvent, KeyCode, RelativeAxisCode, UinputAbsSetup,
};

use crate::agent::Sink;
use crate::keymap::{BTN_LEFT, BUTTON_COUNT, MAX_KEY};
use crate::proto::{ABS_MAX, Msg, NOTCH};

pub struct UinputSink {
    keyboard: VirtualDevice,
    pointer: VirtualDevice,
    /// Scroll left over after whole wheel notches, vertical then horizontal.
    rest: [i32; 2],
}

impl UinputSink {
    pub fn new() -> Result<Self> {
        let keys: AttributeSet<KeyCode> = (1..=MAX_KEY).map(KeyCode::new).collect();
        let keyboard = VirtualDevice::builder()
            .context("opening /dev/uinput")?
            .name("edgehop keyboard")
            .with_keys(&keys)?
            .build()?;

        let buttons: AttributeSet<KeyCode> = (BTN_LEFT..BTN_LEFT + BUTTON_COUNT).map(KeyCode::new).collect();
        let wheels: AttributeSet<RelativeAxisCode> = [
            RelativeAxisCode::REL_WHEEL,
            RelativeAxisCode::REL_HWHEEL,
            RelativeAxisCode::REL_WHEEL_HI_RES,
            RelativeAxisCode::REL_HWHEEL_HI_RES,
        ]
        .into_iter()
        .collect();
        let axis = |code| UinputAbsSetup::new(code, AbsInfo::new(0, 0, ABS_MAX as i32, 0, 0, 0));
        let pointer = VirtualDevice::builder()?
            .name("edgehop pointer")
            .with_keys(&buttons)?
            .with_relative_axes(&wheels)?
            .with_absolute_axis(&axis(AbsoluteAxisCode::ABS_X))?
            .with_absolute_axis(&axis(AbsoluteAxisCode::ABS_Y))?
            .build()?;
        Ok(UinputSink { keyboard, pointer, rest: [0; 2] })
    }
}

impl Sink for UinputSink {
    fn emit(&mut self, msg: &Msg) -> Result<()> {
        let rel = |code: RelativeAxisCode, v| InputEvent::new(EventType::RELATIVE.0, code.0, v);
        match *msg {
            Msg::Key { code, down } => self.keyboard.emit(&[InputEvent::new(EventType::KEY.0, code, down as i32)])?,
            Msg::Button { code, down } => self.pointer.emit(&[InputEvent::new(EventType::KEY.0, code, down as i32)])?,
            Msg::MouseAbs { x, y } => self.pointer.emit(&[
                InputEvent::new(EventType::ABSOLUTE.0, AbsoluteAxisCode::ABS_X.0, x as i32),
                InputEvent::new(EventType::ABSOLUTE.0, AbsoluteAxisCode::ABS_Y.0, y as i32),
            ])?,
            Msg::Scroll { v, h } => {
                let mut events = Vec::new();
                for (i, delta, fine, coarse) in [
                    (0, v, RelativeAxisCode::REL_WHEEL_HI_RES, RelativeAxisCode::REL_WHEEL),
                    (1, h, RelativeAxisCode::REL_HWHEEL_HI_RES, RelativeAxisCode::REL_HWHEEL),
                ] {
                    if delta == 0 {
                        continue;
                    }
                    events.push(rel(fine, delta));
                    let total = self.rest[i].saturating_add(delta);
                    self.rest[i] = total % NOTCH;
                    if total / NOTCH != 0 {
                        events.push(rel(coarse, total / NOTCH));
                    }
                }
                if !events.is_empty() {
                    self.pointer.emit(&events)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
}

/// Resolution of the first connected monitor, or 1920x1080 when none reports one.
pub fn screen_size() -> (u16, u16) {
    detect().unwrap_or((1920, 1080))
}

fn detect() -> Option<(u16, u16)> {
    let mut outputs: Vec<_> = std::fs::read_dir("/sys/class/drm").ok()?.flatten().map(|e| e.path()).collect();
    outputs.sort();
    outputs.iter().find_map(|p| {
        let status = std::fs::read_to_string(p.join("status")).ok()?;
        if status.trim() != "connected" {
            return None;
        }
        let modes = std::fs::read_to_string(p.join("modes")).ok()?;
        let (w, h) = modes.lines().next()?.split_once('x')?;
        Some((w.parse().ok()?, h.trim_end_matches('i').parse().ok()?))
    })
}
