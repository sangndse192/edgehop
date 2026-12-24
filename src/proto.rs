//! Messages exchanged inside the encrypted channel. One frame carries one or more messages.

use anyhow::{Result, bail};

pub const VERSION: u16 = 1;
/// Absolute pointer positions are normalised to `0..=ABS_MAX` on both axes.
pub const ABS_MAX: u16 = 65535;
/// Scroll units per wheel notch, matching the kernel's high-resolution wheel events.
pub const NOTCH: i32 = 120;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Msg {
    /// First message in each direction. The agent reports its screen size; the controller sends 0.
    Hello {
        version: u16,
        width: u16,
        height: u16,
    },
    MouseAbs {
        x: u16,
        y: u16,
    },
    Button {
        code: u16,
        down: bool,
    },
    /// Positive `v` scrolls up, positive `h` scrolls right.
    Scroll {
        v: i32,
        h: i32,
    },
    Key {
        code: u16,
        down: bool,
    },
    ReleaseAll,
    Ping(u64),
    Pong(u64),
}

impl Msg {
    pub fn encode(&self, out: &mut Vec<u8>) {
        match *self {
            Msg::Hello { version, width, height } => {
                out.push(0);
                for n in [version, width, height] {
                    out.extend(n.to_be_bytes());
                }
            }
            Msg::MouseAbs { x, y } => {
                out.push(1);
                out.extend(x.to_be_bytes());
                out.extend(y.to_be_bytes());
            }
            Msg::Button { code, down } => {
                out.push(2);
                out.extend(code.to_be_bytes());
                out.push(down as u8);
            }
            Msg::Scroll { v, h } => {
                out.push(3);
                out.extend(v.to_be_bytes());
                out.extend(h.to_be_bytes());
            }
            Msg::Key { code, down } => {
                out.push(4);
                out.extend(code.to_be_bytes());
                out.push(down as u8);
            }
            Msg::ReleaseAll => out.push(5),
            Msg::Ping(t) => {
                out.push(6);
                out.extend(t.to_be_bytes());
            }
            Msg::Pong(t) => {
                out.push(7);
                out.extend(t.to_be_bytes());
            }
        }
    }
}

pub fn encode_all(msgs: &[Msg]) -> Vec<u8> {
    let mut out = Vec::with_capacity(msgs.len() * 9);
    for m in msgs {
        m.encode(&mut out);
    }
    out
}

fn take<const N: usize>(b: &mut &[u8]) -> Result<[u8; N]> {
    match b.split_first_chunk::<N>() {
        Some((head, rest)) => {
            *b = rest;
            Ok(*head)
        }
        None => bail!("truncated message"),
    }
}

fn take_u16(b: &mut &[u8]) -> Result<u16> {
    Ok(u16::from_be_bytes(take(b)?))
}

fn take_bool(b: &mut &[u8]) -> Result<bool> {
    match take::<1>(b)?[0] {
        0 => Ok(false),
        1 => Ok(true),
        n => bail!("invalid boolean {n}"),
    }
}

pub fn decode_all(mut b: &[u8]) -> Result<Vec<Msg>> {
    let mut msgs = Vec::new();
    while !b.is_empty() {
        let tag = take::<1>(&mut b)?[0];
        msgs.push(match tag {
            0 => Msg::Hello { version: take_u16(&mut b)?, width: take_u16(&mut b)?, height: take_u16(&mut b)? },
            1 => Msg::MouseAbs { x: take_u16(&mut b)?, y: take_u16(&mut b)? },
            2 => Msg::Button { code: take_u16(&mut b)?, down: take_bool(&mut b)? },
            3 => Msg::Scroll { v: i32::from_be_bytes(take(&mut b)?), h: i32::from_be_bytes(take(&mut b)?) },
            4 => Msg::Key { code: take_u16(&mut b)?, down: take_bool(&mut b)? },
            5 => Msg::ReleaseAll,
            6 => Msg::Ping(u64::from_be_bytes(take(&mut b)?)),
            7 => Msg::Pong(u64::from_be_bytes(take(&mut b)?)),
            n => bail!("unknown message tag {n}"),
        });
    }
    Ok(msgs)
}

/// Merges runs of pointer moves and scrolls so a stalled network catches up in one step
/// instead of replaying every intermediate position. Order against clicks and keys is kept.
pub fn coalesce(msgs: Vec<Msg>) -> Vec<Msg> {
    let mut out: Vec<Msg> = Vec::with_capacity(msgs.len());
    for m in msgs {
        match (out.last_mut(), m) {
            (Some(last @ Msg::MouseAbs { .. }), Msg::MouseAbs { .. }) => *last = m,
            (Some(Msg::Scroll { v, h }), Msg::Scroll { v: dv, h: dh }) => {
                *v = v.saturating_add(dv);
                *h = h.saturating_add(dh);
            }
            _ => out.push(m),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_every_message() {
        let msgs = vec![
            Msg::Hello { version: 1, width: 1920, height: 1080 },
            Msg::MouseAbs { x: 0, y: ABS_MAX },
            Msg::Button { code: 0x110, down: true },
            Msg::Scroll { v: -120, h: 7 },
            Msg::Key { code: 30, down: false },
            Msg::ReleaseAll,
            Msg::Ping(u64::MAX),
            Msg::Pong(3),
        ];
        assert_eq!(decode_all(&encode_all(&msgs)).unwrap(), msgs);
    }

    #[test]
    fn rejects_malformed_input() {
        assert!(decode_all(&[1, 0]).is_err());
        assert!(decode_all(&[99]).is_err());
        assert!(decode_all(&[4, 0, 30, 2]).is_err());
    }

    #[test]
    fn coalesce_keeps_order_around_clicks() {
        let click = Msg::Button { code: 0x110, down: true };
        let got = coalesce(vec![
            Msg::MouseAbs { x: 1, y: 1 },
            Msg::MouseAbs { x: 2, y: 2 },
            click,
            Msg::MouseAbs { x: 3, y: 3 },
            Msg::Scroll { v: 5, h: 0 },
            Msg::Scroll { v: 6, h: -1 },
        ]);
        assert_eq!(
            got,
            vec![Msg::MouseAbs { x: 2, y: 2 }, click, Msg::MouseAbs { x: 3, y: 3 }, Msg::Scroll { v: 11, h: -1 }]
        );
    }
}
