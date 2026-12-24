//! Reads and, while the remote machine has focus, withholds Mac input using an event tap.

use anyhow::{Context, Result};
use objc2_core_foundation::{
    CFBoolean, CFDictionary, CFMachPort, CFRetained, CFRunLoop, CFString, CFType, CGPoint, kCFRunLoopCommonModes,
};
use objc2_core_graphics::*;
use std::cell::RefCell;
use std::ffi::{CStr, c_char, c_void};
use std::ptr::{NonNull, null_mut};
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use crate::clipboard_macos::Moved;
use crate::config::Config;
use crate::controller::{Controller, Cursor, Input, Rect};
use crate::keymap::BTN_LEFT;
use crate::link::Link;
use crate::proto::NOTCH;

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    static kAXTrustedCheckOptionPrompt: &'static CFString;
    fn AXIsProcessTrustedWithOptions(options: &CFDictionary) -> u8;
}
unsafe extern "C" {
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
}
#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn IsSecureEventInputEnabled() -> u8;
}

/// Trackpad points that make one wheel notch.
const POINTS_PER_NOTCH: f64 = 40.0;

struct Context_ {
    ctl: Controller,
    link: Link,
    clipboard: Option<Sender<Moved>>,
    scroll_speed: f64,
    port: Option<CFRetained<CFMachPort>>,
    displays_checked: Instant,
}

impl Context_ {
    fn sync_clipboard(&self, moved: Moved) {
        if let Some(tx) = &self.clipboard {
            let _ = tx.send(moved);
        }
    }
}

fn displays() -> Vec<Rect> {
    let mut ids = [0u32; 16];
    let mut n = 0u32;
    let err = unsafe { CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut n) };
    if err != CGError::Success {
        return vec![];
    }
    ids[..n as usize]
        .iter()
        .map(|&id| {
            let r = CGDisplayBounds(id);
            Rect { x: r.origin.x, y: r.origin.y, w: r.size.width, h: r.size.height }
        })
        .collect()
}

fn translate(kind: CGEventType, ev: &CGEvent, scroll_speed: f64) -> Option<Input> {
    let int = |f| CGEvent::integer_value_field(Some(ev), f);
    let motion = |dragging| {
        let p = CGEvent::location(Some(ev));
        Input::Move {
            x: p.x,
            y: p.y,
            dx: int(CGEventField::MouseEventDeltaX) as f64,
            dy: int(CGEventField::MouseEventDeltaY) as f64,
            dragging,
        }
    };
    let other = || BTN_LEFT + int(CGEventField::MouseEventButtonNumber).clamp(0, 4) as u16;
    let key = || int(CGEventField::KeyboardEventKeycode) as u16;
    let flags = || CGEvent::flags(Some(ev)).0;
    Some(match kind {
        CGEventType::MouseMoved => motion(false),
        CGEventType::LeftMouseDragged | CGEventType::RightMouseDragged | CGEventType::OtherMouseDragged => motion(true),
        CGEventType::LeftMouseDown => Input::Button { code: BTN_LEFT, down: true },
        CGEventType::LeftMouseUp => Input::Button { code: BTN_LEFT, down: false },
        CGEventType::RightMouseDown => Input::Button { code: BTN_LEFT + 1, down: true },
        CGEventType::RightMouseUp => Input::Button { code: BTN_LEFT + 1, down: false },
        CGEventType::OtherMouseDown => Input::Button { code: other(), down: true },
        CGEventType::OtherMouseUp => Input::Button { code: other(), down: false },
        CGEventType::KeyDown => Input::Key { mac: key(), down: true, flags: flags() },
        CGEventType::KeyUp => Input::Key { mac: key(), down: false, flags: flags() },
        CGEventType::FlagsChanged => Input::Flags { mac: key(), flags: flags() },
        CGEventType::ScrollWheel => {
            let (v, h) = if int(CGEventField::ScrollWheelEventIsContinuous) != 0 {
                let k = NOTCH as f64 / POINTS_PER_NOTCH;
                (
                    int(CGEventField::ScrollWheelEventPointDeltaAxis1) as f64 * k,
                    int(CGEventField::ScrollWheelEventPointDeltaAxis2) as f64 * k,
                )
            } else {
                (
                    int(CGEventField::ScrollWheelEventDeltaAxis1) as f64 * NOTCH as f64,
                    int(CGEventField::ScrollWheelEventDeltaAxis2) as f64 * NOTCH as f64,
                )
            };
            // macOS counts leftward scrolling as positive, Linux rightward.
            Input::Scroll { v: (v * scroll_speed).round() as i32, h: (-h * scroll_speed).round() as i32 }
        }
        _ => return None,
    })
}

unsafe extern "C-unwind" fn on_event(
    _: CGEventTapProxy,
    kind: CGEventType,
    ev: NonNull<CGEvent>,
    user: *mut c_void,
) -> *mut CGEvent {
    let pass = ev.as_ptr();
    let cell = unsafe { &*(user as *const RefCell<Context_>) };
    let Ok(mut cx) = cell.try_borrow_mut() else { return pass };
    if kind == CGEventType::TapDisabledByTimeout || kind == CGEventType::TapDisabledByUserInput {
        if let Some(port) = &cx.port {
            CGEvent::tap_enable(port, true);
        }
        return pass;
    }
    let Some(input) = translate(kind, unsafe { ev.as_ref() }, cx.scroll_speed) else { return pass };
    if !cx.ctl.is_remote() && cx.displays_checked.elapsed() > Duration::from_secs(2) {
        cx.ctl.displays = displays();
        cx.displays_checked = Instant::now();
    }
    let info = cx.link.info();
    let out = cx.ctl.handle(input, info);
    cx.link.send(out.send);
    match out.cursor {
        Some(Cursor::Freeze) => {
            CGAssociateMouseAndMouseCursorPosition(false);
            cx.sync_clipboard(Moved::ToRemote);
            eprintln!("input -> remote");
            if unsafe { IsSecureEventInputEnabled() } != 0 {
                eprintln!(
                    "warning: a Mac password field has the keyboard; keys will stay on the Mac until it is closed"
                );
            }
        }
        Some(Cursor::Release(to)) => {
            if let Some((x, y)) = to {
                CGWarpMouseCursorPosition(CGPoint { x, y });
            }
            CGAssociateMouseAndMouseCursorPosition(true);
            cx.sync_clipboard(Moved::ToMac);
            eprintln!("input -> mac");
        }
        None => {}
    }
    if out.swallow { null_mut() } else { pass }
}

/// Looks up a CFString constant that exists only on newer macOS versions.
fn optional_constant(name: &CStr) -> Option<&'static CFString> {
    const RTLD_DEFAULT: *mut c_void = -2isize as *mut c_void;
    unsafe { (dlsym(RTLD_DEFAULT, name.as_ptr()) as *const Option<&'static CFString>).as_ref().copied().flatten() }
}

/// Whether macOS lets this process read and withhold input for every app.
fn trusted(prompt: bool) -> bool {
    let mut keys = vec![unsafe { kAXTrustedCheckOptionPrompt }];
    let mut values: Vec<&CFType> = vec![CFBoolean::new(prompt)];
    // Since macOS 27.3 access can be limited to chosen apps, and the plain check passes even then.
    if let (Some(target), Some(all)) = (
        optional_constant(c"kAXTrustedCheckOptionTargetBundleIdentifier"),
        optional_constant(c"kAXTrustedCheckTargetAllApplications"),
    ) {
        keys.push(target);
        values.push(all);
    }
    unsafe { AXIsProcessTrustedWithOptions(CFDictionary::from_slices(&keys, &values).as_opaque()) != 0 }
}

/// Asks for permission to control all apps once if it is missing, then blocks until the user grants it.
pub fn wait_for_permission() {
    if trusted(true) {
        return;
    }
    eprintln!(
        "waiting for permission to control this Mac. In System Settings > Privacy & Security, open System & App \
         Protection Override (Accessibility before macOS 27.3) and allow Edgehop, or your terminal if you started \
         edgehop there, to control the entire Mac and all apps"
    );
    while !trusted(false) {
        std::thread::sleep(Duration::from_secs(2));
    }
    eprintln!("permission granted");
}

/// Runs the event loop on the current thread until the process exits. `clipboard` is told each
/// time input changes machines.
pub fn run(cfg: &Config, link: Link, clipboard: Option<Sender<Moved>>) -> Result<()> {
    let ctl = Controller::new(cfg.side, cfg.pointer_speed, cfg.edge_resistance, displays());
    // Lives for the rest of the process because the tap keeps a pointer to it.
    let cx: &'static RefCell<Context_> = Box::leak(Box::new(RefCell::new(Context_ {
        ctl,
        link,
        clipboard,
        scroll_speed: cfg.scroll_speed,
        port: None,
        displays_checked: Instant::now(),
    })));
    let mask = [
        CGEventType::MouseMoved,
        CGEventType::LeftMouseDragged,
        CGEventType::RightMouseDragged,
        CGEventType::OtherMouseDragged,
        CGEventType::LeftMouseDown,
        CGEventType::LeftMouseUp,
        CGEventType::RightMouseDown,
        CGEventType::RightMouseUp,
        CGEventType::OtherMouseDown,
        CGEventType::OtherMouseUp,
        CGEventType::KeyDown,
        CGEventType::KeyUp,
        CGEventType::FlagsChanged,
        CGEventType::ScrollWheel,
    ]
    .iter()
    .fold(0u64, |m, t| m | 1 << t.0);
    let port = unsafe {
        CGEvent::tap_create(
            CGEventTapLocation::HIDEventTap,
            CGEventTapPlacement::HeadInsertEventTap,
            CGEventTapOptions::Default,
            mask,
            Some(on_event),
            cx as *const _ as *mut c_void,
        )
    }
    .context("macOS refused the event tap")?;
    let source = CFMachPort::new_run_loop_source(None, Some(&port), 0).context("creating run loop source")?;
    CFRunLoop::current().context("no run loop")?.add_source(Some(&source), unsafe { kCFRunLoopCommonModes });
    CGEvent::tap_enable(&port, true);
    cx.borrow_mut().port = Some(port);
    CFRunLoop::run();
    Ok(())
}
