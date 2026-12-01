//! Key names and the key recorder behind Settings' shortcut fields and the macro editor.
//!
//! Recording uses a low-level keyboard hook on the UI thread, like Beacon for Mac's event
//! monitors: keys pressed while one of Beacon's windows is in front are swallowed (they must
//! not type into the field), keys pressed in other apps still reach them. Keys Beacon itself
//! sends (macro playback, the phone) are ignored.

use crate::settings::{Chord, MOD_ALT, MOD_CTRL, MOD_SHIFT, MOD_WIN};
use std::cell::RefCell;
use std::time::Instant;
use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// Display name of a virtual key: "A", "F5", "Left", "Page Up", "Ctrl".
pub fn key_name(vk: u16) -> String {
    let fixed = match vk {
        0x08 => "Backspace",
        0x09 => "Tab",
        0x0D => "Enter",
        0x13 => "Pause",
        0x14 => "Caps Lock",
        0x1B => "Esc",
        0x20 => "Space",
        0x21 => "Page Up",
        0x22 => "Page Down",
        0x23 => "End",
        0x24 => "Home",
        0x25 => "Left",
        0x26 => "Up",
        0x27 => "Right",
        0x28 => "Down",
        0x2C => "Print Screen",
        0x2D => "Insert",
        0x2E => "Delete",
        0x5B | 0x5C => "Win",
        0x5D => "Menu",
        0x10 | 0xA0 | 0xA1 => "Shift",
        0x11 | 0xA2 | 0xA3 => "Ctrl",
        0x12 | 0xA4 | 0xA5 => "Alt",
        0xAD => "Mute",
        0xAE => "Volume Down",
        0xAF => "Volume Up",
        0xB0 => "Next Track",
        0xB1 => "Previous Track",
        0xB3 => "Play/Pause",
        0x60..=0x69 => return format!("Num {}", vk - 0x60),
        0x70..=0x87 => return format!("F{}", vk - 0x6F),
        _ => "",
    };
    if !fixed.is_empty() {
        return fixed.to_string();
    }
    unsafe {
        let ch = MapVirtualKeyW(vk as u32, MAPVK_VK_TO_CHAR) & 0xFFFF;
        if ch != 0 {
            if let Some(c) = char::from_u32(ch) {
                return c.to_uppercase().to_string();
            }
        }
        let scan = MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC);
        let mut buf = [0u16; 64];
        let n = GetKeyNameTextW((scan << 16) as i32, &mut buf);
        if n > 0 {
            return String::from_utf16_lossy(&buf[..n as usize]);
        }
    }
    format!("Key {vk}")
}

fn modifier_bit(vk: u16) -> u8 {
    match vk {
        0x10 | 0xA0 | 0xA1 => MOD_SHIFT,
        0x11 | 0xA2 | 0xA3 => MOD_CTRL,
        0x12 | 0xA4 | 0xA5 => MOD_ALT,
        0x5B | 0x5C => MOD_WIN,
        _ => 0,
    }
}

pub fn is_modifier(vk: u16) -> bool {
    modifier_bit(vk) != 0
}

/// One recorded key event.
#[derive(Clone, Copy, Debug)]
pub struct KeyEvent {
    pub vk: u16,
    pub down: bool,
    pub mods: u8,
    pub delay_ms: u32,
}

pub enum Recording {
    /// The next key with its modifiers. `needs_modifier`: a bare key is ignored (hotkeys).
    Chord { needs_modifier: bool, done: Box<dyn FnMut(Option<Chord>)> },
    /// Every key down and up until Esc or `stop()`.
    Macro { event: Box<dyn FnMut(KeyEvent)>, stopped: Box<dyn FnMut()> },
}

struct Recorder {
    hook: HHOOK,
    mode: Recording,
    held: Vec<u16>,
    last: Option<Instant>,
}

thread_local! {
    static RECORDER: RefCell<Option<Recorder>> = const { RefCell::new(None) };
}

fn current_mods(held: &[u16]) -> u8 {
    held.iter().fold(0, |m, vk| m | modifier_bit(*vk))
}

fn ours_in_front() -> bool {
    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut pid));
        pid == GetCurrentProcessId()
    }
}

unsafe extern "system" fn hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code != HC_ACTION as i32 {
        return CallNextHookEx(None, code, wparam, lparam);
    }
    let info = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
    if info.flags.0 & LLKHF_INJECTED.0 != 0 {
        return CallNextHookEx(None, code, wparam, lparam);
    }
    let vk = info.vkCode as u16;
    let down = matches!(wparam.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
    let mut swallow = ours_in_front();
    let mut finished = false;
    RECORDER.with(|r| {
        let mut slot = r.borrow_mut();
        let Some(rec) = slot.as_mut() else { return };
        let repeat = down && rec.held.contains(&vk);
        if down && !repeat {
            rec.held.push(vk);
        } else if !down {
            rec.held.retain(|k| *k != vk);
        }
        let mods = current_mods(&rec.held);
        match &mut rec.mode {
            Recording::Chord { needs_modifier, done } => {
                swallow = true;
                if down && vk == 0x1B {
                    done(None);
                    finished = true;
                } else if down && !is_modifier(vk) && (!*needs_modifier || mods & (MOD_CTRL | MOD_ALT | MOD_WIN) != 0) {
                    done(Some(Chord { vk, mods }));
                    finished = true;
                }
            }
            Recording::Macro { event, stopped } => {
                if down && vk == 0x1B {
                    swallow = true;
                    stopped();
                    finished = true;
                } else if !repeat {
                    let now = Instant::now();
                    let delay_ms = rec.last.map_or(0, |t| now.duration_since(t).as_millis().min(u32::MAX as u128) as u32);
                    rec.last = Some(now);
                    event(KeyEvent { vk, down, mods, delay_ms });
                }
            }
        }
    });
    if finished {
        stop();
    }
    if swallow {
        LRESULT(1)
    } else {
        CallNextHookEx(None, code, wparam, lparam)
    }
}

/// Starts recording (replacing one in progress). Call on the UI thread.
pub fn start(mode: Recording) {
    stop();
    unsafe {
        let module = windows::Win32::System::LibraryLoader::GetModuleHandleW(None).ok();
        match SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook_proc), module.map(|m| m.into()), 0) {
            Ok(hook) => RECORDER.with(|r| *r.borrow_mut() = Some(Recorder { hook, mode, held: vec![], last: None })),
            Err(e) => log::warn!("keyboard hook failed: {e}"),
        }
    }
}

/// Stops recording. Safe to call when nothing is recording.
pub fn stop() {
    let rec = RECORDER.with(|r| r.borrow_mut().take());
    if let Some(rec) = rec {
        unsafe {
            let _ = UnhookWindowsHookEx(rec.hook);
        }
    }
}
