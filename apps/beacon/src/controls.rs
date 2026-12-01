//! The phone's button bar. Kept in %APPDATA%\Beacon\phone-buttons.json, written with
//! Beacon for Mac's Default layout the first time; edit it from the tray ("Edit phone
//! buttons…") and the phone picks it up on its next connection. Up to eight buttons.
//!
//! A button is one of:
//!   {"label","symbol","keys":"ctrl+shift+t"}        a key or shortcut (tap)
//!   {"label","symbol","media":"play_pause"}          play_pause next previous volume_up volume_down mute
//!   {"label","symbol","text":true,"prompt":"Say…"}   asks for text, types it, presses Enter
//!   {"label","symbol","steps":[{"keys":"home"},{"wait_ms":50},{"text":"hi"}]}   a macro
//!   {"label","symbol","mode":"keyboard"}             the live keyboard
//!   {"label","symbol","mode":"click_left"|"click_right"|"click"}   click modes
//!   {"label","symbol","modifier":"ctrl"|"alt"|"shift"|"win"}       a sticky modifier
//! "prominent": true draws the button larger. Symbols are SF Symbols names (the phone draws them).

use beacon_host_core::phoros_wire::message::ControlButton;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Mutex;
use windows::Win32::UI::Input::KeyboardAndMouse::*;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Step {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keys: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_ms: Option<u64>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Button {
    pub label: String,
    pub symbol: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub prominent: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keys: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub text: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<Step>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modifier: Option<String>,
}

#[derive(Default, Serialize, Deserialize)]
struct File {
    buttons: Vec<Button>,
}

fn b(label: &str, symbol: &str) -> Button {
    Button { label: label.into(), symbol: symbol.into(), ..Default::default() }
}

/// Beacon for Mac's Default layout.
pub fn default_buttons() -> Vec<Button> {
    vec![
        Button { mode: Some("click_left".into()), ..b("Left Click", "cursorarrow.click") },
        Button { keys: Some("left".into()), ..b("Seek Back", "arrow.counterclockwise") },
        Button { media: Some("previous".into()), ..b("Previous", "backward.fill") },
        Button { media: Some("play_pause".into()), prominent: true, ..b("Play/Pause", "playpause.fill") },
        Button { media: Some("next".into()), ..b("Next", "forward.fill") },
        Button { keys: Some("right".into()), ..b("Seek Forward", "arrow.clockwise") },
        Button { mode: Some("keyboard".into()), ..b("Keyboard", "keyboard") },
        Button { mode: Some("click_right".into()), ..b("Right Click", "cursorarrow.click.2") },
    ]
}

pub fn path() -> PathBuf {
    crate::logging::data_dir().join("phone-buttons.json")
}

static BUTTONS: Mutex<Vec<Button>> = Mutex::new(Vec::new());

/// Reads phone-buttons.json (writing the default the first time). Returns whether it changed.
pub fn load() -> bool {
    let p = path();
    let buttons = match std::fs::read(&p).ok().and_then(|bytes| serde_json::from_slice::<File>(crate::logging::strip_bom(&bytes)).ok()) {
        Some(f) if !f.buttons.is_empty() => f.buttons.into_iter().take(8).collect(),
        Some(_) => default_buttons(),
        None => {
            if !p.exists() {
                let file = File { buttons: default_buttons() };
                let _ = std::fs::write(&p, serde_json::to_vec_pretty(&file).unwrap_or_default());
            } else {
                log::warn!("phone-buttons.json could not be read; using the default buttons");
            }
            default_buttons()
        }
    };
    let mut current = BUTTONS.lock().unwrap();
    let changed = serde_json::to_string(&*current).ok() != serde_json::to_string(&buttons).ok();
    *current = buttons;
    changed
}

/// The bar as the phone gets it. IDs are the button's position.
pub fn wire() -> Vec<ControlButton> {
    BUTTONS
        .lock()
        .unwrap()
        .iter()
        .enumerate()
        .map(|(i, btn)| {
            let mode = if btn.text {
                "text".to_string()
            } else if btn.modifier.is_some() {
                "modifier".to_string()
            } else {
                btn.mode.clone().unwrap_or_else(|| "tap".into())
            };
            // Beam names modifiers the Mac way; Beacon for Windows maps cmd to Ctrl,
            // ctrl to the Windows key and alt to Alt.
            let modifier = btn.modifier.as_deref().map(|m| match m {
                "ctrl" => "cmd",
                "win" => "ctrl",
                other => other,
            }.to_string());
            ControlButton {
                id: format!("win.{i}"),
                symbol: btn.symbol.clone(),
                label: btn.label.clone(),
                prominent: btn.prominent.then_some(true),
                prompts_for_text: btn.text.then_some(true),
                text_prompt: btn.prompt.clone(),
                mode: Some(mode),
                modifier,
            }
        })
        .collect()
}

/// Parses "ctrl+shift+t", "win+d", "alt+f4", "f5", "left", "enter", "a".
pub fn parse_chord(s: &str) -> Option<(Vec<VIRTUAL_KEY>, VIRTUAL_KEY)> {
    let parts: Vec<String> = s.split('+').map(|p| p.trim().to_lowercase()).filter(|p| !p.is_empty()).collect();
    let (last, mods) = parts.split_last()?;
    let mut modifiers = vec![];
    for m in mods {
        modifiers.push(match m.as_str() {
            "ctrl" | "control" | "cmd" => VK_CONTROL,
            "alt" | "option" => VK_MENU,
            "shift" => VK_SHIFT,
            "win" | "windows" | "super" => VK_LWIN,
            _ => return None,
        });
    }
    let key = match last.as_str() {
        "left" => VK_LEFT,
        "right" => VK_RIGHT,
        "up" => VK_UP,
        "down" => VK_DOWN,
        "enter" | "return" => VK_RETURN,
        "esc" | "escape" => VK_ESCAPE,
        "tab" => VK_TAB,
        "space" => VK_SPACE,
        "backspace" => VK_BACK,
        "delete" | "del" => VK_DELETE,
        "home" => VK_HOME,
        "end" => VK_END,
        "pageup" => VK_PRIOR,
        "pagedown" => VK_NEXT,
        f if f.len() >= 2 && f.starts_with('f') && f[1..].chars().all(|c| c.is_ascii_digit()) => {
            let n: u16 = f[1..].parse().ok()?;
            if !(1..=24).contains(&n) {
                return None;
            }
            VIRTUAL_KEY(VK_F1.0 + n - 1)
        }
        one if one.chars().count() == 1 => {
            let scan = unsafe { VkKeyScanW(one.chars().next()? as u16) };
            if scan == -1 {
                return None;
            }
            VIRTUAL_KEY((scan & 0xFF) as u16)
        }
        _ => return None,
    };
    Some((modifiers, key))
}

pub fn media_key(name: &str) -> Option<VIRTUAL_KEY> {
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

/// The button a `controlID` names, if it is one of ours.
pub fn button(control_id: &str) -> Option<Button> {
    let i: usize = control_id.strip_prefix("win.")?.parse().ok()?;
    BUTTONS.lock().unwrap().get(i).cloned()
}
