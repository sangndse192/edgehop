//! macOS virtual key codes to Linux evdev key codes, matched by physical position.
//!
//! Both Control and left Command act as Ctrl, so Cmd+C copies in apps and Ctrl+C still
//! interrupts in a terminal. Right Command is the Super key.

pub const CAPS_LOCK: u16 = 0x39;
pub const SPACE: u16 = 0x31;
pub const LEFT_CMD: u16 = 0x37;
pub const LEFT_CTRL: u16 = 0x3B;

/// Highest key code this program ever sends.
pub const MAX_KEY: u16 = 190;
pub const BTN_LEFT: u16 = 0x110;
/// Left, right, middle, side and extra buttons are consecutive.
pub const BUTTON_COUNT: u16 = 5;

#[rustfmt::skip]
const MAP: &[(u16, u16)] = &[
    // Letters
    (0x00, 30), (0x0B, 48), (0x08, 46), (0x02, 32), (0x0E, 18), (0x03, 33), (0x05, 34), (0x04, 35),
    (0x22, 23), (0x26, 36), (0x28, 37), (0x25, 38), (0x2E, 50), (0x2D, 49), (0x1F, 24), (0x23, 25),
    (0x0C, 16), (0x0F, 19), (0x01, 31), (0x11, 20), (0x20, 22), (0x09, 47), (0x0D, 17), (0x07, 45),
    (0x10, 21), (0x06, 44),
    // Digits 1 to 0
    (0x12, 2), (0x13, 3), (0x14, 4), (0x15, 5), (0x17, 6), (0x16, 7), (0x1A, 8), (0x1C, 9),
    (0x19, 10), (0x1D, 11),
    // Punctuation: - = [ ] \ ; ' ` , . / and the extra ISO key
    (0x1B, 12), (0x18, 13), (0x21, 26), (0x1E, 27), (0x2A, 43), (0x29, 39), (0x27, 40), (0x32, 41),
    (0x2B, 51), (0x2F, 52), (0x2C, 53), (0x0A, 86),
    // Return, Tab, Space, Backspace, Escape, Caps Lock
    (0x24, 28), (0x30, 15), (SPACE, 57), (0x33, 14), (0x35, 1), (CAPS_LOCK, 58),
    // Modifiers: Command, Shift, Option, Control
    (LEFT_CMD, 29), (0x36, 125), (0x38, 42), (0x3C, 54), (0x3A, 56), (0x3D, 100), (LEFT_CTRL, 29), (0x3E, 97),
    // F1 to F20
    (0x7A, 59), (0x78, 60), (0x63, 61), (0x76, 62), (0x60, 63), (0x61, 64), (0x62, 65), (0x64, 66),
    (0x65, 67), (0x6D, 68), (0x67, 87), (0x6F, 88), (0x69, 183), (0x6B, 184), (0x71, 185), (0x6A, 186),
    (0x40, 187), (0x4F, 188), (0x50, 189), (0x5A, 190),
    // Help (Insert), Home, Page Up, Forward Delete, End, Page Down, arrows
    (0x72, 110), (0x73, 102), (0x74, 104), (0x75, 111), (0x77, 107), (0x79, 109),
    (0x7B, 105), (0x7C, 106), (0x7D, 108), (0x7E, 103),
    // Keypad: 0 to 9, then . * + / Enter - = Clear (Num Lock)
    (0x52, 82), (0x53, 79), (0x54, 80), (0x55, 81), (0x56, 75), (0x57, 76), (0x58, 77), (0x59, 71),
    (0x5B, 72), (0x5C, 73), (0x41, 83), (0x43, 55), (0x45, 78), (0x4B, 98), (0x4C, 96), (0x4E, 74),
    (0x51, 117), (0x47, 69),
];

pub fn to_linux(mac: u16) -> Option<u16> {
    MAP.iter().find(|(m, _)| *m == mac).map(|(_, l)| *l)
}

/// For a modifier key: its own device flag, every device flag of its kind, and the generic flag.
fn modifier_masks(mac: u16) -> Option<(u64, u64, u64)> {
    Some(match mac {
        0x3B => (0x0001, 0x2001, 1 << 18),
        0x3E => (0x2000, 0x2001, 1 << 18),
        0x38 => (0x0002, 0x0006, 1 << 17),
        0x3C => (0x0004, 0x0006, 1 << 17),
        0x37 => (0x0008, 0x0018, 1 << 20),
        0x36 => (0x0010, 0x0018, 1 << 20),
        0x3A => (0x0020, 0x0060, 1 << 19),
        0x3D => (0x0040, 0x0060, 1 << 19),
        _ => return None,
    })
}

/// Whether a modifier is down after a flags-changed event. macOS reports only the new flag set,
/// and synthetic events may omit the left/right bits, in which case the previous state decides.
pub fn modifier_down(mac: u16, flags: u64, was_down: bool) -> Option<bool> {
    let (own, kind, generic) = modifier_masks(mac)?;
    Some(if flags & generic == 0 {
        false
    } else if flags & kind != 0 {
        flags & own != 0
    } else {
        !was_down
    })
}

/// Control, Option and Command all held.
pub fn is_hotkey_flags(flags: u64) -> bool {
    let want = (1 << 18) | (1 << 19) | (1 << 20);
    flags & want == want
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn table_has_no_accidental_duplicates() {
        let mut mac = HashMap::new();
        let mut linux: HashMap<u16, Vec<u16>> = HashMap::new();
        for &(m, l) in MAP {
            assert!(mac.insert(m, l).is_none(), "mac code {m:#x} listed twice");
            assert!((1..=MAX_KEY).contains(&l));
            linux.entry(l).or_default().push(m);
        }
        linux.retain(|_, m| m.len() > 1);
        assert_eq!(linux.into_iter().collect::<Vec<_>>(), vec![(29, vec![LEFT_CMD, LEFT_CTRL])]);
    }

    #[test]
    fn modifier_state_uses_side_bits_then_history() {
        // Left and right shift held, then right released.
        assert_eq!(modifier_down(0x3C, (1 << 17) | 0x2, true), Some(false));
        assert_eq!(modifier_down(0x38, (1 << 17) | 0x2, false), Some(true));
        // No side bits: toggles from history.
        assert_eq!(modifier_down(0x38, 1 << 17, false), Some(true));
        assert_eq!(modifier_down(0x38, 0, true), Some(false));
        assert_eq!(modifier_down(0x00, 0, false), None);
    }
}
