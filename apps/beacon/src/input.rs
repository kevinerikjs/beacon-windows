//! Plays Beam's input back with SendInput: taps, drags and scrolling at normalised points on
//! the streamed screen, typed text, single keystrokes with modifiers, special keys and media
//! keys. Beam sends macOS modifier masks: ⌘ becomes Ctrl, ⌥ Alt, ⌃ the Windows key.

use beacon_host_core::phoros_wire::message::ControlMessage;
use serde_json::Value;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN};

// Carbon modifier bits, as Beam sends them.
const CMD: u64 = 0x100;
const SHIFT: u64 = 0x200;
const OPTION: u64 = 0x800;
const CONTROL: u64 = 0x1000;

fn send(inputs: &[INPUT]) {
    if !inputs.is_empty() {
        let sent = unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) };
        if sent as usize != inputs.len() {
            // Blocked by UIPI (an elevated window has focus) or the secure desktop (UAC, lock screen).
            log::warn!("SendInput sent {sent} of {} events: {}", inputs.len(), windows::core::Error::from_win32());
        }
    }
}

fn mouse(flags: MOUSE_EVENT_FLAGS, dx: i32, dy: i32, data: i32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 { mi: MOUSEINPUT { dx, dy, mouseData: data as u32, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
    }
}

fn key(vk: VIRTUAL_KEY, up: bool) -> INPUT {
    let mut flags = KEYBD_EVENT_FLAGS(0);
    if up {
        flags |= KEYEVENTF_KEYUP;
    }
    // Arrows, the navigation block, the Windows keys and right Ctrl/Alt are extended keys;
    // without the flag some apps read the arrows as the number pad.
    if matches!(vk.0, 0x21..=0x2E | 0x5B | 0x5C | 0x5D | 0x6F | 0x90 | 0xA3 | 0xA5) {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    let scan = unsafe { MapVirtualKeyW(vk.0 as u32, MAPVK_VK_TO_VSC) } as u16;
    INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: 0 } } }
}

fn unicode(unit: u16, up: bool) -> INPUT {
    let mut flags = KEYEVENTF_UNICODE;
    if up {
        flags |= KEYEVENTF_KEYUP;
    }
    INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VIRTUAL_KEY(0), wScan: unit, dwFlags: flags, time: 0, dwExtraInfo: 0 } } }
}

fn tap(vk: VIRTUAL_KEY) {
    send(&[key(vk, false), key(vk, true)]);
}

fn type_text(text: &str) {
    let mut v = vec![];
    for unit in text.encode_utf16() {
        if unit == '\n' as u16 {
            v.push(key(VK_RETURN, false));
            v.push(key(VK_RETURN, true));
        } else {
            v.push(unicode(unit, false));
            v.push(unicode(unit, true));
        }
    }
    send(&v);
}

/// A tap on one of the active layout's buttons. Keyboard, click and modifier buttons work
/// on the phone and never arrive here.
fn run_button(button: &crate::controls::Button, typed: Option<&str>) {
    use crate::controls::Action;
    match &button.action {
        Action::Text { send_return, .. } => {
            if let Some(t) = typed {
                type_text(t);
                if *send_return {
                    tap(VK_RETURN);
                }
            }
        }
        Action::Key { vk, mods } => chord(&chord_modifiers(*mods), VIRTUAL_KEY(*vk)),
        Action::Media { kind } => {
            if let Some(vk) = media_vk(kind) {
                tap(vk);
            }
        }
        Action::Macro { id } => {
            if let Some(m) = crate::controls::macro_by_id(id) {
                play_macro(m);
            }
        }
        _ => {}
    }
}

/// settings::MOD_* bits to the keys to hold.
fn chord_modifiers(mods: u8) -> Vec<VIRTUAL_KEY> {
    use crate::settings::{MOD_ALT, MOD_CTRL, MOD_SHIFT, MOD_WIN};
    let mut v = vec![];
    if mods & MOD_CTRL != 0 {
        v.push(VK_CONTROL);
    }
    if mods & MOD_WIN != 0 {
        v.push(VK_LWIN);
    }
    if mods & MOD_ALT != 0 {
        v.push(VK_MENU);
    }
    if mods & MOD_SHIFT != 0 {
        v.push(VK_SHIFT);
    }
    v
}

pub fn media_vk(name: &str) -> Option<VIRTUAL_KEY> {
    Some(match name {
        "play_pause" => VK_MEDIA_PLAY_PAUSE,
        "next" => VK_MEDIA_NEXT_TRACK,
        "previous" => VK_MEDIA_PREV_TRACK,
        "volume_up" => VK_VOLUME_UP,
        "volume_down" => VK_VOLUME_DOWN,
        "mute" => VK_VOLUME_MUTE,
        _ => return None,
    })
}

/// Plays a recorded macro on its own thread, with its recorded pauses (each capped at 10 s).
pub fn play_macro(m: crate::controls::Macro) {
    std::thread::spawn(move || {
        let mut held: Vec<u16> = vec![];
        for step in &m.steps {
            if step.delay_ms > 0 {
                std::thread::sleep(std::time::Duration::from_millis(step.delay_ms.min(10_000) as u64));
            }
            if step.down {
                held.push(step.vk);
            } else {
                held.retain(|k| *k != step.vk);
            }
            send(&[key(VIRTUAL_KEY(step.vk), !step.down)]);
        }
        // Never leave a key down.
        let ups: Vec<INPUT> = held.iter().map(|vk| key(VIRTUAL_KEY(*vk), true)).collect();
        send(&ups);
    });
}

fn modifier_keys(mask: u64) -> Vec<VIRTUAL_KEY> {
    let mut v = vec![];
    if mask & CMD != 0 {
        v.push(VK_CONTROL);
    }
    if mask & CONTROL != 0 {
        v.push(VK_LWIN);
    }
    if mask & SHIFT != 0 {
        v.push(VK_SHIFT);
    }
    if mask & OPTION != 0 {
        v.push(VK_MENU);
    }
    v
}

fn chord(mods: &[VIRTUAL_KEY], vk: VIRTUAL_KEY) {
    let mut v: Vec<INPUT> = mods.iter().map(|m| key(*m, false)).collect();
    v.push(key(vk, false));
    v.push(key(vk, true));
    v.extend(mods.iter().rev().map(|m| key(*m, true)));
    send(&v);
}

/// Modifier keys pressed and released with no other key, like a lone tap on a keyboard.
fn press_alone(mods: &[VIRTUAL_KEY]) {
    let mut v: Vec<INPUT> = mods.iter().map(|m| key(*m, false)).collect();
    v.extend(mods.iter().rev().map(|m| key(*m, true)));
    log::info!("Lone modifier press: {:?}", mods.iter().map(|m| format!("{:#04x}", m.0)).collect::<Vec<_>>());
    send(&v);
}

fn special_key(name: &str) -> Option<VIRTUAL_KEY> {
    Some(match name {
        "escape" => VK_ESCAPE,
        "tab" => VK_TAB,
        "leftArrow" => VK_LEFT,
        "rightArrow" => VK_RIGHT,
        "upArrow" => VK_UP,
        "downArrow" => VK_DOWN,
        "home" => VK_HOME,
        "end" => VK_END,
        "pageUp" => VK_PRIOR,
        "pageDown" => VK_NEXT,
        "forwardDelete" => VK_DELETE,
        f if f.starts_with('f') => {
            let n: u16 = f[1..].parse().ok()?;
            if !(1..=12).contains(&n) {
                return None;
            }
            VIRTUAL_KEY(VK_F1.0 + n - 1)
        }
        _ => return None,
    })
}

/// Normalised point on the frame the phone shows to SendInput's absolute virtual-desktop
/// coordinates (0…65535): undoes the viewport lock, then the window or monitor position.
fn absolute(nx: f64, ny: f64) -> (i32, i32) {
    let st = crate::state::get();
    let (mut sx, mut sy) = (nx.clamp(0.0, 1.0), ny.clamp(0.0, 1.0));
    if let Some([cx, cy, cw, ch]) = st.crop {
        sx = cx + sx * cw;
        sy = cy + sy * ch;
    }
    let (left, top, w, h) = crate::state::source_rect();
    let px = left as f64 + sx * (w - 1).max(0) as f64;
    let py = top as f64 + sy * (h - 1).max(0) as f64;
    let (vx, vy, vw, vh) = unsafe {
        (GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_YVIRTUALSCREEN), GetSystemMetrics(SM_CXVIRTUALSCREEN), GetSystemMetrics(SM_CYVIRTUALSCREEN))
    };
    (((px - vx as f64) * 65535.0 / (vw - 1).max(1) as f64) as i32, ((py - vy as f64) * 65535.0 / (vh - 1).max(1) as f64) as i32)
}

/// In window mode a click must land on the streamed window, not whatever covers it.
fn raise_streamed_window() {
    if let Some(id) = crate::state::get().window {
        crate::windows_list::raise(id);
    }
}

fn move_to(nx: f64, ny: f64) -> INPUT {
    let (x, y) = absolute(nx, ny);
    mouse(MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK, x, y, 0)
}

fn buttons(button: &str) -> (MOUSE_EVENT_FLAGS, MOUSE_EVENT_FLAGS) {
    if button == "right" {
        (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP)
    } else {
        (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP)
    }
}

fn num(v: &Value, k: &str) -> Option<f64> {
    v.get(k).and_then(Value::as_f64)
}

/// Handles one `media_key` message.
pub fn media_key(msg: &ControlMessage) {
    let Some(p) = msg.payload.as_ref() else { return };
    // Beam tags clicks, pointer events and live keyboard keys with the ID of the click or
    // keyboard button that is on, so those payloads come first; a bare `controlID` (with
    // `text` for a prompt button) is a tap on one of our phone buttons.
    let is_input = ["click", "pointer", "keystroke", "specialKey"].iter().any(|k| p.get(*k).is_some());
    if !is_input {
        if let Some(id) = p.get("controlID").and_then(Value::as_str) {
            // An ID we don't know (another host's layout, a test tool) is ignored.
            if let Some(button) = crate::controls::button(id) {
                run_button(&button, p.get("text").and_then(Value::as_str));
            }
            return;
        }
    }
    if let Some(click) = p.get("click") {
        let (x, y) = (num(click, "x").unwrap_or(0.5), num(click, "y").unwrap_or(0.5));
        let (down, up) = buttons(click.get("button").and_then(Value::as_str).unwrap_or("left"));
        // count 2 or 3 is the 2nd or 3rd click of a series: Windows counts the series itself.
        raise_streamed_window();
        send(&[move_to(x, y), mouse(down, 0, 0, 0), mouse(up, 0, 0, 0)]);
        return;
    }
    if let Some(ptr) = p.get("pointer") {
        let (x, y) = (num(ptr, "x").unwrap_or(0.5), num(ptr, "y").unwrap_or(0.5));
        let (down, up) = buttons(ptr.get("button").and_then(Value::as_str).unwrap_or("left"));
        match ptr.get("phase").and_then(Value::as_str).unwrap_or("") {
            "down" => {
                raise_streamed_window();
                send(&[move_to(x, y), mouse(down, 0, 0, 0)])
            }
            "move" => send(&[move_to(x, y)]),
            "up" => send(&[move_to(x, y), mouse(up, 0, 0, 0)]),
            "scroll" => {
                // Points to wheel units: a notch (120) is about 40 points of content.
                let dy = num(ptr, "dy").unwrap_or(0.0);
                let dx = num(ptr, "dx").unwrap_or(0.0);
                let mut v = vec![move_to(x, y)];
                if dy != 0.0 {
                    v.push(mouse(MOUSEEVENTF_WHEEL, 0, 0, (dy * 3.0) as i32));
                }
                if dx != 0.0 {
                    v.push(mouse(MOUSEEVENTF_HWHEEL, 0, 0, (-dx * 3.0) as i32));
                }
                send(&v);
            }
            _ => {}
        }
        return;
    }
    let mods = modifier_keys(p.get("keystrokeModifiers").and_then(Value::as_u64).unwrap_or(0));
    if let Some(name) = p.get("specialKey").and_then(Value::as_str) {
        if let Some(vk) = special_key(name) {
            chord(&mods, vk);
        }
        return;
    }
    if let Some(text) = p.get("text").and_then(Value::as_str) {
        type_text(text);
        tap(VK_RETURN);
        return;
    }
    if let Some(ks) = p.get("keystroke").and_then(Value::as_str) {
        match ks {
            "\n" => chord(&mods, VK_RETURN),
            "\u{8}" => chord(&mods, VK_BACK),
            // A modifier tapped on and off on the phone with nothing between (BEAM-151): the
            // modifiers go down and up on their own, so the Windows key alone opens Start.
            "" if !mods.is_empty() => press_alone(&mods),
            s if !mods.is_empty() && s.chars().count() == 1 => {
                // A shortcut like ⌘C: press the real key so applications see Ctrl+C.
                let ch = s.chars().next().unwrap();
                let scan = unsafe { VkKeyScanW(ch as u16) };
                if scan != -1 {
                    chord(&mods, VIRTUAL_KEY((scan & 0xFF) as u16));
                }
            }
            s => type_text(s),
        }
        return;
    }
    match p.get("key").and_then(Value::as_str).unwrap_or("") {
        "play_pause" => tap(VK_MEDIA_PLAY_PAUSE),
        "next" => tap(VK_MEDIA_NEXT_TRACK),
        "previous" => tap(VK_MEDIA_PREV_TRACK),
        "seek_forward" => tap(VK_RIGHT),
        "seek_backward" => tap(VK_LEFT),
        _ => {}
    }
}
