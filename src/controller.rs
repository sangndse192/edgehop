//! Decides, for each input event on the Mac, whether it stays local or goes to the remote
//! machine. Pure logic with no system calls, so every transition can be tested.

use serde::Deserialize;
use std::collections::HashSet;

use crate::keymap::{self, CAPS_LOCK, SPACE};
use crate::proto::{ABS_MAX, Msg};

/// Side of the Mac's screens on which the remote screen sits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    Left,
    Right,
    Top,
    Bottom,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    fn contains(&self, x: f64, y: f64) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }
}

#[derive(Debug, Clone, Copy)]
pub enum Input {
    Move {
        x: f64,
        y: f64,
        dx: f64,
        dy: f64,
        dragging: bool,
    },
    Button {
        code: u16,
        down: bool,
    },
    Scroll {
        v: i32,
        h: i32,
    },
    Key {
        mac: u16,
        down: bool,
        flags: u64,
    },
    /// A modifier or Caps Lock changed.
    Flags {
        mac: u16,
        flags: u64,
    },
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Cursor {
    /// Detach the Mac cursor from the mouse.
    Freeze,
    /// Reattach it, first moving it to the given point if there is one.
    Release(Option<(f64, f64)>),
}

#[derive(Debug, Default, PartialEq)]
pub struct Outcome {
    /// Hide the event from macOS.
    pub swallow: bool,
    pub send: Vec<Msg>,
    pub cursor: Option<Cursor>,
}

impl Outcome {
    fn swallowed(send: Vec<Msg>) -> Self {
        Outcome { swallow: true, send, cursor: None }
    }
}

struct Remote {
    session: u64,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    keys: HashSet<u16>,
    buttons: HashSet<u16>,
}

pub struct Controller {
    side: Side,
    speed: f64,
    /// Distance the pointer must push against an edge before it crosses.
    resistance: f64,
    pub displays: Vec<Rect>,
    /// Mac display the pointer left from, used to place it on return.
    home: Rect,
    push: f64,
    /// Keys and buttons whose press macOS saw, so it must also see the release.
    local_keys: HashSet<u16>,
    local_buttons: HashSet<u16>,
    remote: Option<Remote>,
}

/// State of the network link, sampled for each event.
#[derive(Debug, Clone, Copy)]
pub struct LinkInfo {
    /// Identifies the current connection; 0 when disconnected.
    pub session: u64,
    pub width: u16,
    pub height: u16,
}

impl Controller {
    pub fn new(side: Side, speed: f64, resistance: f64, displays: Vec<Rect>) -> Self {
        let home = displays.first().copied().unwrap_or(Rect { x: 0.0, y: 0.0, w: 1.0, h: 1.0 });
        Controller {
            side,
            speed,
            resistance,
            displays,
            home,
            push: 0.0,
            local_keys: HashSet::new(),
            local_buttons: HashSet::new(),
            remote: None,
        }
    }

    pub fn is_remote(&self) -> bool {
        self.remote.is_some()
    }

    pub fn handle(&mut self, ev: Input, link: LinkInfo) -> Outcome {
        let mut release = None;
        if self.remote.as_ref().is_some_and(|r| r.session != link.session) {
            // The link dropped or was replaced: hand input back rather than swallow it.
            self.remote = None;
            release = Some(Cursor::Release(None));
        }
        if let Input::Key { mac: SPACE, down, flags } = ev
            && keymap::is_hotkey_flags(flags)
        {
            let mut out = if down { self.toggle(link) } else { Outcome::default() };
            out.swallow = true;
            out.cursor = out.cursor.or(release);
            return out;
        }
        let mut out = if self.remote.is_some() { self.on_remote(ev) } else { self.on_local(ev, link) };
        out.cursor = out.cursor.or(release);
        out
    }

    fn toggle(&mut self, link: LinkInfo) -> Outcome {
        if self.remote.is_some() {
            self.leave(false)
        } else if link.session != 0 {
            self.enter(link, link.width as f64 / 2.0, link.height as f64 / 2.0)
        } else {
            Outcome::default()
        }
    }

    fn enter(&mut self, link: LinkInfo, x: f64, y: f64) -> Outcome {
        let r = Remote {
            session: link.session,
            x,
            y,
            w: link.width.max(1) as f64,
            h: link.height.max(1) as f64,
            keys: HashSet::new(),
            buttons: HashSet::new(),
        };
        let send = vec![Msg::ReleaseAll, r.position()];
        self.remote = Some(r);
        self.push = 0.0;
        Outcome { swallow: true, send, cursor: Some(Cursor::Freeze) }
    }

    fn leave(&mut self, warp: bool) -> Outcome {
        let Some(r) = self.remote.take() else { return Outcome::default() };
        self.push = 0.0;
        // Land a few points inside so the next small movement does not cross straight back.
        const INSET: f64 = 4.0;
        let d = self.home;
        let (fx, fy) = (r.x / r.w, r.y / r.h);
        let point = match self.side {
            Side::Right => (d.x + d.w - INSET, d.y + fy * (d.h - 1.0)),
            Side::Left => (d.x + INSET, d.y + fy * (d.h - 1.0)),
            Side::Top => (d.x + fx * (d.w - 1.0), d.y + INSET),
            Side::Bottom => (d.x + fx * (d.w - 1.0), d.y + d.h - INSET),
        };
        Outcome { swallow: true, send: vec![Msg::ReleaseAll], cursor: Some(Cursor::Release(warp.then_some(point))) }
    }

    /// Movement toward the remote screen; negative means away from it.
    fn toward(&self, dx: f64, dy: f64) -> f64 {
        match self.side {
            Side::Right => dx,
            Side::Left => -dx,
            Side::Top => -dy,
            Side::Bottom => dy,
        }
    }

    /// The display under the pointer, if the pointer touches its edge on the remote side and no
    /// other display continues past that edge.
    fn at_outer_edge(&self, x: f64, y: f64) -> Option<Rect> {
        let d = *self.displays.iter().find(|d| d.contains(x, y))?;
        let (touching, beyond) = match self.side {
            Side::Right => (x >= d.x + d.w - 1.0, (d.x + d.w + 1.0, y)),
            Side::Left => (x < d.x + 1.0, (d.x - 1.0, y)),
            Side::Top => (y < d.y + 1.0, (x, d.y - 1.0)),
            Side::Bottom => (y >= d.y + d.h - 1.0, (x, d.y + d.h + 1.0)),
        };
        (touching && !self.displays.iter().any(|o| o.contains(beyond.0, beyond.1))).then_some(d)
    }

    fn on_local(&mut self, ev: Input, link: LinkInfo) -> Outcome {
        match ev {
            Input::Move { x, y, dx, dy, dragging } => {
                let edge = self.at_outer_edge(x, y).filter(|_| {
                    link.session != 0 && !dragging && self.local_buttons.is_empty() && self.toward(dx, dy) > 0.0
                });
                let Some(d) = edge else {
                    self.push = 0.0;
                    return Outcome::default();
                };
                self.push += self.toward(dx, dy);
                if self.push < self.resistance {
                    return Outcome::default();
                }
                self.home = d;
                let (w, h) = (link.width as f64, link.height as f64);
                let (rx, ry) = ((x - d.x) / d.w * w, (y - d.y) / d.h * h);
                match self.side {
                    Side::Right => self.enter(link, 0.0, ry),
                    Side::Left => self.enter(link, w - 1.0, ry),
                    Side::Top => self.enter(link, rx, h - 1.0),
                    Side::Bottom => self.enter(link, rx, 0.0),
                }
            }
            Input::Button { code, down } => {
                set(&mut self.local_buttons, code, down);
                Outcome::default()
            }
            Input::Key { mac, down, .. } => {
                set(&mut self.local_keys, mac, down);
                Outcome::default()
            }
            Input::Flags { mac, flags } => {
                if let Some(down) = keymap::modifier_down(mac, flags, self.local_keys.contains(&mac)) {
                    set(&mut self.local_keys, mac, down);
                }
                Outcome::default()
            }
            Input::Scroll { .. } => Outcome::default(),
        }
    }

    fn on_remote(&mut self, ev: Input) -> Outcome {
        let toward = match ev {
            Input::Move { dx, dy, .. } => self.toward(dx, dy),
            _ => 0.0,
        };
        let side = self.side;
        let r = self.remote.as_mut().expect("called only while remote");
        match ev {
            Input::Move { dx, dy, .. } => {
                r.x = (r.x + dx * self.speed).clamp(0.0, r.w - 1.0);
                r.y = (r.y + dy * self.speed).clamp(0.0, r.h - 1.0);
                let at_entry = match side {
                    Side::Right => r.x <= 0.0,
                    Side::Left => r.x >= r.w - 1.0,
                    Side::Top => r.y >= r.h - 1.0,
                    Side::Bottom => r.y <= 0.0,
                };
                if at_entry && toward < 0.0 && r.buttons.is_empty() {
                    self.push -= toward;
                    if self.push >= self.resistance {
                        return self.leave(true);
                    }
                } else {
                    self.push = 0.0;
                }
                Outcome::swallowed(vec![self.remote.as_ref().unwrap().position()])
            }
            Input::Button { code, down } => {
                if !down && self.local_buttons.remove(&code) {
                    return Outcome::default();
                }
                let changed = set(&mut r.buttons, code, down);
                Outcome::swallowed(if changed { vec![Msg::Button { code, down }] } else { vec![] })
            }
            Input::Scroll { v, h } => Outcome::swallowed(vec![Msg::Scroll { v, h }]),
            Input::Key { mac, down, .. } => {
                if !down && self.local_keys.remove(&mac) {
                    return Outcome::default();
                }
                Outcome::swallowed(r.key(mac, down))
            }
            Input::Flags { mac: CAPS_LOCK, .. } => {
                // macOS reports one event per toggle, not a press and a release.
                let mut send = r.key(CAPS_LOCK, true);
                send.extend(r.key(CAPS_LOCK, false));
                Outcome::swallowed(send)
            }
            Input::Flags { mac, flags } => {
                if self.local_keys.contains(&mac) {
                    if keymap::modifier_down(mac, flags, true) == Some(false) {
                        self.local_keys.remove(&mac);
                    }
                    return Outcome::default();
                }
                match keymap::modifier_down(mac, flags, r.keys.contains(&mac)) {
                    Some(down) => Outcome::swallowed(r.key(mac, down)),
                    None => Outcome::swallowed(vec![]),
                }
            }
        }
    }
}

impl Remote {
    fn position(&self) -> Msg {
        let scale = |v: f64, max: f64| (v / (max - 1.0).max(1.0) * ABS_MAX as f64).round() as u16;
        Msg::MouseAbs { x: scale(self.x, self.w), y: scale(self.y, self.h) }
    }

    /// Messages for a key change. Auto-repeat is dropped because Linux repeats held keys itself,
    /// and when two Mac keys share a Linux key it stays down until both are up.
    fn key(&mut self, mac: u16, down: bool) -> Vec<Msg> {
        let Some(code) = keymap::to_linux(mac) else { return vec![] };
        if !set(&mut self.keys, mac, down) {
            return vec![];
        }
        let shared = self.keys.iter().any(|&k| k != mac && keymap::to_linux(k) == Some(code));
        if shared { vec![] } else { vec![Msg::Key { code, down }] }
    }
}

/// Adds or removes `v`, returning whether the set changed.
fn set(s: &mut HashSet<u16>, v: u16, present: bool) -> bool {
    if present { s.insert(v) } else { s.remove(&v) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keymap::{BTN_LEFT, LEFT_CMD, LEFT_CTRL};

    const UP: LinkInfo = LinkInfo { session: 1, width: 1920, height: 1080 };
    const DOWN: LinkInfo = LinkInfo { session: 0, width: 0, height: 0 };
    const HOT: u64 = (1 << 18) | (1 << 19) | (1 << 20);
    const MAC: Rect = Rect { x: 0.0, y: 0.0, w: 1500.0, h: 1000.0 };

    fn ctl(side: Side) -> Controller {
        Controller::new(side, 1.0, 40.0, vec![MAC])
    }
    fn mv(x: f64, y: f64, dx: f64, dy: f64) -> Input {
        Input::Move { x, y, dx, dy, dragging: false }
    }
    fn key(mac: u16, down: bool) -> Input {
        Input::Key { mac, down, flags: 0 }
    }
    fn hotkey() -> Input {
        Input::Key { mac: SPACE, down: true, flags: HOT }
    }

    #[test]
    fn crosses_only_after_enough_push_and_returns_at_same_height() {
        let mut c = ctl(Side::Right);
        assert!(!c.handle(mv(1499.5, 500.0, 30.0, 0.0), UP).swallow);
        let out = c.handle(mv(1499.5, 500.0, 30.0, 0.0), UP);
        assert_eq!(out.cursor, Some(Cursor::Freeze));
        assert_eq!(out.send[0], Msg::ReleaseAll);
        assert!(matches!(out.send[1], Msg::MouseAbs { x: 0, y } if (32700..32850).contains(&y)));

        assert!(c.handle(mv(0.0, 0.0, 100.0, 0.0), UP).swallow);
        c.handle(mv(0.0, 0.0, -100.0, 0.0), UP);
        assert!(!c.is_remote(), "a fast push back crosses at once");
        let mut c = ctl(Side::Right);
        c.handle(mv(1499.5, 500.0, 50.0, 0.0), UP);
        assert!(c.is_remote());
        let out = c.handle(mv(0.0, 0.0, -50.0, 0.0), UP);
        let Some(Cursor::Release(Some((x, y)))) = out.cursor else { panic!("{out:?}") };
        assert_eq!(x, 1496.0);
        assert!((y - 500.0).abs() < 2.0);
        assert_eq!(out.send, vec![Msg::ReleaseAll]);
    }

    #[test]
    fn every_side_crosses_and_returns() {
        for (side, x, y, dx, dy) in [
            (Side::Right, 1499.0, 500.0, 50.0, 0.0),
            (Side::Left, 0.0, 500.0, -50.0, 0.0),
            (Side::Top, 700.0, 0.0, 0.0, -50.0),
            (Side::Bottom, 700.0, 999.0, 0.0, 50.0),
        ] {
            let mut c = ctl(side);
            c.handle(mv(x, y, dx, dy), UP);
            assert!(c.is_remote(), "{side:?} did not cross");
            c.handle(mv(x, y, -dx, -dy), UP);
            assert!(!c.is_remote(), "{side:?} did not return");
        }
    }

    #[test]
    fn stays_local_when_dragging_disconnected_or_display_continues() {
        let mut c = ctl(Side::Right);
        c.handle(mv(1499.5, 5.0, 500.0, 0.0), DOWN);
        assert!(!c.is_remote());
        c.handle(Input::Move { x: 1499.5, y: 5.0, dx: 500.0, dy: 0.0, dragging: true }, UP);
        assert!(!c.is_remote());
        c.displays.push(Rect { x: 1500.0, y: 0.0, w: 1000.0, h: 600.0 });
        c.handle(mv(1499.5, 5.0, 500.0, 0.0), UP);
        assert!(!c.is_remote(), "second display is there");
        c.handle(mv(1499.5, 800.0, 500.0, 0.0), UP);
        assert!(c.is_remote(), "nothing beside the lower part");
    }

    #[test]
    fn drag_on_remote_does_not_return() {
        let mut c = ctl(Side::Right);
        c.handle(mv(1499.5, 5.0, 50.0, 0.0), UP);
        c.handle(Input::Button { code: BTN_LEFT, down: true }, UP);
        c.handle(mv(0.0, 0.0, -500.0, 0.0), UP);
        assert!(c.is_remote());
        c.handle(Input::Button { code: BTN_LEFT, down: false }, UP);
        c.handle(mv(0.0, 0.0, -500.0, 0.0), UP);
        assert!(!c.is_remote());
    }

    #[test]
    fn lost_link_gives_input_back_immediately() {
        let mut c = ctl(Side::Right);
        c.handle(hotkey(), UP);
        assert!(c.is_remote());
        let out = c.handle(key(0, true), DOWN);
        assert!(!out.swallow && out.send.is_empty());
        assert_eq!(out.cursor, Some(Cursor::Release(None)));
        // A reconnect between two events counts as a lost link too.
        c.handle(hotkey(), UP);
        assert!(!c.handle(key(0, true), LinkInfo { session: 2, ..UP }).swallow);
    }

    #[test]
    fn hotkey_toggles_and_never_reaches_either_machine() {
        let mut c = ctl(Side::Right);
        let out = c.handle(hotkey(), DOWN);
        assert!(out.swallow && !c.is_remote());
        assert!(c.handle(hotkey(), UP).swallow && c.is_remote());
        let out = c.handle(hotkey(), UP);
        assert_eq!(out.send, vec![Msg::ReleaseAll]);
        assert!(!c.is_remote());
    }

    #[test]
    fn release_of_locally_pressed_keys_reaches_macos() {
        let mut c = ctl(Side::Right);
        c.handle(key(5, true), UP);
        c.handle(Input::Flags { mac: LEFT_CTRL, flags: (1 << 18) | 1 }, UP);
        c.handle(hotkey(), UP);
        assert!(!c.handle(key(5, false), UP).swallow);
        assert!(!c.handle(Input::Flags { mac: LEFT_CTRL, flags: 0 }, UP).swallow);
        assert!(c.handle(key(5, true), UP).swallow, "a new press belongs to the remote");
    }

    #[test]
    fn auto_repeat_and_shared_ctrl() {
        let mut c = ctl(Side::Right);
        c.handle(hotkey(), UP);
        assert_eq!(c.handle(key(0, true), UP).send, vec![Msg::Key { code: 30, down: true }]);
        assert_eq!(c.handle(key(0, true), UP).send, vec![]);
        let (cmd, ctrl) = ((1 << 20) | 0x8, (1 << 18) | 0x1);
        let flags = |mac, flags| Input::Flags { mac, flags };
        assert_eq!(c.handle(flags(LEFT_CMD, cmd), UP).send, vec![Msg::Key { code: 29, down: true }]);
        assert_eq!(c.handle(flags(LEFT_CTRL, cmd | ctrl), UP).send, vec![]);
        assert_eq!(c.handle(flags(LEFT_CMD, ctrl), UP).send, vec![]);
        assert_eq!(c.handle(flags(LEFT_CTRL, 0), UP).send, vec![Msg::Key { code: 29, down: false }]);
    }
}
