//! USB HID Keyboard/Keypad usages (page 0x07) to Windows keys and back (BEAM-155).
//!
//! A Beacon viewer sends physical keys as HID usages (`media_key.keyEvent`). The host side
//! plays them with SendInput as set-1 scan codes, so the key lands where it sits on the host's
//! own keyboard layout, like every remote desktop does. The viewer side reads the scan code of
//! each key from its low-level keyboard hook and looks the usage up here.
//!
//! Pure data: no Windows calls, so the tests run on any machine.

/// One key: HID usage, Windows virtual key, set-1 scan code, and whether the scan code has the
/// E0 prefix (SendInput's KEYEVENTF_EXTENDEDKEY, the hook's LLKHF_EXTENDED).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Key {
    pub usage: u16,
    pub vk: u16,
    pub scan: u16,
    pub extended: bool,
}

const fn k(usage: u16, vk: u16, scan: u16, extended: bool) -> Key {
    Key { usage, vk, scan, extended }
}

// Virtual keys used below (winuser.h).
const VK_BACK: u16 = 0x08;
const VK_TAB: u16 = 0x09;
const VK_RETURN: u16 = 0x0D;
const VK_PAUSE: u16 = 0x13;
const VK_CAPITAL: u16 = 0x14;
const VK_KANA: u16 = 0x15;
const VK_CONVERT: u16 = 0x1C;
const VK_NONCONVERT: u16 = 0x1D;
const VK_ESCAPE: u16 = 0x1B;
const VK_SPACE: u16 = 0x20;
const VK_PRIOR: u16 = 0x21;
const VK_NEXT: u16 = 0x22;
const VK_END: u16 = 0x23;
const VK_HOME: u16 = 0x24;
const VK_LEFT: u16 = 0x25;
const VK_UP: u16 = 0x26;
const VK_RIGHT: u16 = 0x27;
const VK_DOWN: u16 = 0x28;
const VK_SNAPSHOT: u16 = 0x2C;
const VK_INSERT: u16 = 0x2D;
const VK_DELETE: u16 = 0x2E;
const VK_LWIN: u16 = 0x5B;
const VK_RWIN: u16 = 0x5C;
const VK_APPS: u16 = 0x5D;
const VK_NUMPAD0: u16 = 0x60;
const VK_MULTIPLY: u16 = 0x6A;
const VK_ADD: u16 = 0x6B;
const VK_SUBTRACT: u16 = 0x6D;
const VK_DECIMAL: u16 = 0x6E;
const VK_DIVIDE: u16 = 0x6F;
const VK_F1: u16 = 0x70;
const VK_F13: u16 = 0x7C;
const VK_NUMLOCK: u16 = 0x90;
const VK_SCROLL: u16 = 0x91;
const VK_LSHIFT: u16 = 0xA0;
const VK_RSHIFT: u16 = 0xA1;
const VK_LCONTROL: u16 = 0xA2;
const VK_RCONTROL: u16 = 0xA3;
const VK_LMENU: u16 = 0xA4;
const VK_RMENU: u16 = 0xA5;
const VK_VOLUME_MUTE: u16 = 0xAD;
const VK_VOLUME_DOWN: u16 = 0xAE;
const VK_VOLUME_UP: u16 = 0xAF;
const VK_OEM_1: u16 = 0xBA;
const VK_OEM_PLUS: u16 = 0xBB;
const VK_OEM_COMMA: u16 = 0xBC;
const VK_OEM_MINUS: u16 = 0xBD;
const VK_OEM_PERIOD: u16 = 0xBE;
const VK_OEM_2: u16 = 0xBF;
const VK_OEM_3: u16 = 0xC0;
const VK_ABNT_C1: u16 = 0xC1;
const VK_OEM_4: u16 = 0xDB;
const VK_OEM_5: u16 = 0xDC;
const VK_OEM_6: u16 = 0xDD;
const VK_OEM_7: u16 = 0xDE;
const VK_OEM_102: u16 = 0xE2;

/// Every usage Beacon plays. Letters and digits are filled in by [`lookup`].
const TABLE: &[Key] = &[
    k(0x28, VK_RETURN, 0x1C, false),
    k(0x29, VK_ESCAPE, 0x01, false),
    k(0x2A, VK_BACK, 0x0E, false),
    k(0x2B, VK_TAB, 0x0F, false),
    k(0x2C, VK_SPACE, 0x39, false),
    k(0x2D, VK_OEM_MINUS, 0x0C, false),
    k(0x2E, VK_OEM_PLUS, 0x0D, false),
    k(0x2F, VK_OEM_4, 0x1A, false),
    k(0x30, VK_OEM_6, 0x1B, false),
    k(0x31, VK_OEM_5, 0x2B, false),
    // Non-US # (the ISO key left of Return) shares the backslash key's scan code.
    k(0x32, VK_OEM_5, 0x2B, false),
    k(0x33, VK_OEM_1, 0x27, false),
    k(0x34, VK_OEM_7, 0x28, false),
    k(0x35, VK_OEM_3, 0x29, false),
    k(0x36, VK_OEM_COMMA, 0x33, false),
    k(0x37, VK_OEM_PERIOD, 0x34, false),
    k(0x38, VK_OEM_2, 0x35, false),
    k(0x39, VK_CAPITAL, 0x3A, false),
    k(0x3A, VK_F1, 0x3B, false),
    k(0x3B, VK_F1 + 1, 0x3C, false),
    k(0x3C, VK_F1 + 2, 0x3D, false),
    k(0x3D, VK_F1 + 3, 0x3E, false),
    k(0x3E, VK_F1 + 4, 0x3F, false),
    k(0x3F, VK_F1 + 5, 0x40, false),
    k(0x40, VK_F1 + 6, 0x41, false),
    k(0x41, VK_F1 + 7, 0x42, false),
    k(0x42, VK_F1 + 8, 0x43, false),
    k(0x43, VK_F1 + 9, 0x44, false),
    k(0x44, VK_F1 + 10, 0x57, false),
    k(0x45, VK_F1 + 11, 0x58, false),
    k(0x46, VK_SNAPSHOT, 0x37, true),
    k(0x47, VK_SCROLL, 0x46, false),
    // Pause is E1 1D 45 on the wire, which SendInput can't express: it goes by virtual key.
    k(0x48, VK_PAUSE, 0x45, false),
    k(0x49, VK_INSERT, 0x52, true),
    k(0x4A, VK_HOME, 0x47, true),
    k(0x4B, VK_PRIOR, 0x49, true),
    k(0x4C, VK_DELETE, 0x53, true),
    k(0x4D, VK_END, 0x4F, true),
    k(0x4E, VK_NEXT, 0x51, true),
    k(0x4F, VK_RIGHT, 0x4D, true),
    k(0x50, VK_LEFT, 0x4B, true),
    k(0x51, VK_DOWN, 0x50, true),
    k(0x52, VK_UP, 0x48, true),
    // Num Lock goes by virtual key too (Windows swaps its scan code with Pause's).
    k(0x53, VK_NUMLOCK, 0x45, true),
    k(0x54, VK_DIVIDE, 0x35, true),
    k(0x55, VK_MULTIPLY, 0x37, false),
    k(0x56, VK_SUBTRACT, 0x4A, false),
    k(0x57, VK_ADD, 0x4E, false),
    k(0x58, VK_RETURN, 0x1C, true),
    k(0x59, VK_NUMPAD0 + 1, 0x4F, false),
    k(0x5A, VK_NUMPAD0 + 2, 0x50, false),
    k(0x5B, VK_NUMPAD0 + 3, 0x51, false),
    k(0x5C, VK_NUMPAD0 + 4, 0x4B, false),
    k(0x5D, VK_NUMPAD0 + 5, 0x4C, false),
    k(0x5E, VK_NUMPAD0 + 6, 0x4D, false),
    k(0x5F, VK_NUMPAD0 + 7, 0x47, false),
    k(0x60, VK_NUMPAD0 + 8, 0x48, false),
    k(0x61, VK_NUMPAD0 + 9, 0x49, false),
    k(0x62, VK_NUMPAD0, 0x52, false),
    k(0x63, VK_DECIMAL, 0x53, false),
    k(0x64, VK_OEM_102, 0x56, false),
    k(0x65, VK_APPS, 0x5D, true),
    k(0x68, VK_F13, 0x64, false),
    k(0x69, VK_F13 + 1, 0x65, false),
    k(0x6A, VK_F13 + 2, 0x66, false),
    k(0x6B, VK_F13 + 3, 0x67, false),
    k(0x6C, VK_F13 + 4, 0x68, false),
    k(0x6D, VK_F13 + 5, 0x69, false),
    k(0x6E, VK_F13 + 6, 0x6A, false),
    k(0x6F, VK_F13 + 7, 0x6B, false),
    k(0x70, VK_F13 + 8, 0x6C, false),
    k(0x71, VK_F13 + 9, 0x6D, false),
    k(0x72, VK_F13 + 10, 0x6E, false),
    k(0x73, VK_F13 + 11, 0x76, false),
    k(0x7F, VK_VOLUME_MUTE, 0x20, true),
    k(0x80, VK_VOLUME_UP, 0x30, true),
    k(0x81, VK_VOLUME_DOWN, 0x2E, true),
    // International keys of Japanese and Brazilian keyboards.
    k(0x87, VK_ABNT_C1, 0x73, false),
    k(0x88, VK_KANA, 0x70, false),
    k(0x89, VK_OEM_5, 0x7D, false),
    k(0x8A, VK_CONVERT, 0x79, false),
    k(0x8B, VK_NONCONVERT, 0x7B, false),
    k(0xE0, VK_LCONTROL, 0x1D, false),
    k(0xE1, VK_LSHIFT, 0x2A, false),
    k(0xE2, VK_LMENU, 0x38, false),
    k(0xE3, VK_LWIN, 0x5B, true),
    k(0xE4, VK_RCONTROL, 0x1D, true),
    k(0xE5, VK_RSHIFT, 0x36, false),
    k(0xE6, VK_RMENU, 0x38, true),
    k(0xE7, VK_RWIN, 0x5C, true),
];

/// Scan codes of A to Z (usages 0x04..0x1D), in alphabetical order.
const LETTER_SCANS: [u16; 26] = [
    0x1E, 0x30, 0x2E, 0x20, 0x12, 0x21, 0x22, 0x23, 0x17, 0x24, 0x25, 0x26, 0x32, 0x31, 0x18, 0x19, 0x10, 0x13, 0x1F, 0x14, 0x16, 0x2F, 0x11,
    0x2D, 0x15, 0x2C,
];

/// The Windows key for a HID usage, or None for a usage Beacon does not play.
pub fn lookup(usage: u32) -> Option<Key> {
    let u = u16::try_from(usage).ok()?;
    match u {
        0x04..=0x1D => {
            let i = u - 0x04;
            Some(k(u, b'A' as u16 + i, LETTER_SCANS[i as usize], false))
        }
        // 1..9 then 0, scan codes 0x02..0x0B.
        0x1E..=0x27 => {
            let i = u - 0x1E;
            let vk = if i == 9 { b'0' as u16 } else { b'1' as u16 + i };
            Some(k(u, vk, 0x02 + i, false))
        }
        _ => TABLE.iter().find(|e| e.usage == u).copied(),
    }
}

/// True for the keys SendInput must post by virtual key rather than by scan code.
pub fn by_virtual_key(key: &Key) -> bool {
    matches!(key.vk, VK_PAUSE | VK_NUMLOCK)
}

/// The HID usage of a key the low-level keyboard hook saw. The scan code decides (it is the
/// physical key, whatever the layout); Pause and Num Lock go by virtual key, and so does an
/// injected key with no scan code. Windows' fake Shift presses around the navigation keys
/// (scan 0x2A or 0x36 with the E0 prefix) match nothing and are dropped.
pub fn usage_for(vk: u16, scan: u16, extended: bool) -> Option<u16> {
    match vk {
        VK_PAUSE => return Some(0x48),
        VK_NUMLOCK => return Some(0x53),
        _ => {}
    }
    if scan == 0 {
        return usage_for_vk(vk);
    }
    for u in 0x04u16..=0x27 {
        let key = lookup(u as u32)?;
        if key.scan == scan && !extended {
            return Some(u);
        }
    }
    // Usages that share a scan code (backslash and Non-US #) resolve to the first one.
    TABLE.iter().find(|e| e.scan == scan && e.extended == extended && !by_virtual_key(e)).map(|e| e.usage)
}

/// By virtual key only, for injected keys that carry no scan code.
pub fn usage_for_vk(vk: u16) -> Option<u16> {
    // Generic modifiers mean the left one.
    let vk = match vk {
        0x10 => VK_LSHIFT,
        0x11 => VK_LCONTROL,
        0x12 => VK_LMENU,
        v => v,
    };
    for u in 0x04u16..=0x27 {
        if lookup(u as u32).map(|k| k.vk) == Some(vk) {
            return Some(u);
        }
    }
    TABLE.iter().find(|e| e.vk == vk).map(|e| e.usage)
}

/// HID usages of the modifier keys, 0xE0..0xE7.
pub fn is_modifier(usage: u16) -> bool {
    (0xE0..=0xE7).contains(&usage)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_digits_and_the_contract_examples() {
        assert_eq!(lookup(0x04), Some(k(0x04, b'A' as u16, 0x1E, false)));
        assert_eq!(lookup(0x1D), Some(k(0x1D, b'Z' as u16, 0x2C, false)));
        assert_eq!(lookup(0x1E).map(|k| (k.vk, k.scan)), Some((b'1' as u16, 0x02)));
        assert_eq!(lookup(0x27).map(|k| (k.vk, k.scan)), Some((b'0' as u16, 0x0B)));
        assert_eq!(lookup(0x28).map(|k| k.vk), Some(VK_RETURN));
        // 0xE0..0xE7: left Ctrl, Shift, Alt, GUI, right Ctrl, Shift, Alt, GUI.
        let mods: Vec<u16> = (0xE0..=0xE7).map(|u| lookup(u).unwrap().vk).collect();
        assert_eq!(mods, vec![VK_LCONTROL, VK_LSHIFT, VK_LMENU, VK_LWIN, VK_RCONTROL, VK_RSHIFT, VK_RMENU, VK_RWIN]);
        // A Mac's Command (GUI) is the Windows key.
        assert_eq!(lookup(0xE3).unwrap(), k(0xE3, VK_LWIN, 0x5B, true));
        assert_eq!(lookup(0xE7).unwrap(), k(0xE7, VK_RWIN, 0x5C, true));
    }

    #[test]
    fn extended_keys_carry_the_e0_flag() {
        for u in [0x46, 0x49, 0x4A, 0x4B, 0x4C, 0x4D, 0x4E, 0x4F, 0x50, 0x51, 0x52, 0x54, 0x58, 0x65, 0xE3, 0xE4, 0xE6, 0xE7] {
            assert!(lookup(u).unwrap().extended, "usage {u:#x}");
        }
        for u in [0x04, 0x28, 0x2C, 0x39, 0x3A, 0x59, 0x62, 0xE0, 0xE1, 0xE2, 0xE5] {
            assert!(!lookup(u).unwrap().extended, "usage {u:#x}");
        }
        // Keypad Enter and Return differ only by the flag.
        assert_eq!((lookup(0x58).unwrap().scan, lookup(0x28).unwrap().scan), (0x1C, 0x1C));
    }

    #[test]
    fn function_keys_and_unknown_usages() {
        let f: Vec<u16> = (0x3A..=0x45).map(|u| lookup(u).unwrap().vk).collect();
        assert_eq!(f, (VK_F1..VK_F1 + 12).collect::<Vec<_>>());
        assert_eq!(lookup(0x44).unwrap().scan, 0x57); // F11
        assert_eq!(lookup(0x73).unwrap().vk, VK_F13 + 11); // F24
        assert_eq!(lookup(0x00), None);
        assert_eq!(lookup(0x66), None); // Power
        assert_eq!(lookup(0x1_0004), None);
    }

    #[test]
    fn every_usage_round_trips_through_the_hook_lookup() {
        for u in 0u32..=0xFF {
            let Some(key) = lookup(u) else { continue };
            let back = usage_for(key.vk, key.scan, key.extended).unwrap();
            // Non-US # shares backslash's key.
            let expected = if u == 0x32 { 0x31 } else if u == 0x89 { 0x89 } else { u as u16 };
            assert_eq!(back, expected, "usage {u:#x}");
        }
    }

    #[test]
    fn the_hook_lookup_drops_fake_shifts_and_reads_injected_keys() {
        assert_eq!(usage_for(VK_LSHIFT, 0x2A, true), None);
        assert_eq!(usage_for(VK_RSHIFT, 0x36, true), None);
        assert_eq!(usage_for(b'Q' as u16, 0x10, false), Some(0x14));
        // AZERTY: the key at Q's position reports VK 'A' but scan 0x10; the scan code wins.
        assert_eq!(usage_for(b'A' as u16, 0x10, false), Some(0x14));
        assert_eq!(usage_for(b'A' as u16, 0, false), Some(0x04));
        assert_eq!(usage_for(0x11, 0, false), Some(0xE0));
        assert_eq!(usage_for(VK_PAUSE, 0x45, false), Some(0x48));
        assert_eq!(usage_for(VK_NUMLOCK, 0x45, true), Some(0x53));
        assert!(is_modifier(0xE3) && !is_modifier(0x28));
    }
}
