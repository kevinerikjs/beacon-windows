//! Phone controls: layouts of up to eight buttons and the macro library, like Beacon for
//! Mac's Controls settings. Kept in %APPDATA%\Beacon\phone-controls.json and edited in the
//! Settings window. The phone shows the active layout; button IDs are stable UUIDs.

use beacon_host_core::phoros_wire::message::ControlButton;
use serde::{Deserialize, Serialize};
use std::sync::Mutex;

/// What a button does.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum Action {
    /// A key or shortcut. `mods`: settings::MOD_* bits.
    Key { vk: u16, mods: u8 },
    /// play_pause next previous volume_up volume_down mute
    Media { kind: String },
    Macro { id: String },
    /// Asks for text on the phone, types it, then presses Enter if `send_return`.
    #[serde(rename_all = "camelCase")]
    Text { prompt: String, send_return: bool },
    Keyboard,
    /// "choose" (the phone shows a left/right switch), "left" or "right".
    Click { button: String },
    /// "ctrl", "win", "alt" or "shift": a sticky modifier for the phone's keys.
    Modifier { key: String },
    None,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Button {
    pub id: String,
    pub symbol: String,
    pub label: String,
    #[serde(default)]
    pub prominent: bool,
    pub action: Action,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Layout {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub built_in: bool,
    pub buttons: Vec<Button>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MacroStep {
    pub vk: u16,
    pub down: bool,
    #[serde(default)]
    pub mods: u8,
    /// Wait before this step.
    #[serde(default)]
    pub delay_ms: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Macro {
    pub id: String,
    pub name: String,
    pub steps: Vec<MacroStep>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Store {
    pub layouts: Vec<Layout>,
    pub active_layout_id: String,
    #[serde(default)]
    pub macros: Vec<Macro>,
}

pub const MAX_BUTTONS: usize = 8;

const DEFAULT_ID: &str = "6f1d3c2a-5b0e-4f7a-9c41-0d2b8e6a1f01";
const COMPUTER_USE_ID: &str = "6f1d3c2a-5b0e-4f7a-9c41-0d2b8e6a1f02";

fn b(id: &str, symbol: &str, label: &str, prominent: bool, action: Action) -> Button {
    Button { id: id.into(), symbol: symbol.into(), label: label.into(), prominent, action }
}

/// Beacon for Mac's Default layout.
fn default_layout() -> Layout {
    let key = |vk| Action::Key { vk, mods: 0 };
    let media = |k: &str| Action::Media { kind: k.into() };
    Layout {
        id: DEFAULT_ID.into(),
        name: "Default".into(),
        built_in: true,
        buttons: vec![
            b("d0000000-0000-4000-8000-000000000001", "cursorarrow.click", "Left Click", false, Action::Click { button: "left".into() }),
            b("d0000000-0000-4000-8000-000000000002", "arrow.counterclockwise", "Seek Back", false, key(0x25)),
            b("d0000000-0000-4000-8000-000000000003", "backward.fill", "Previous", false, media("previous")),
            b("d0000000-0000-4000-8000-000000000004", "playpause.fill", "Play/Pause", true, media("play_pause")),
            b("d0000000-0000-4000-8000-000000000005", "forward.fill", "Next", false, media("next")),
            b("d0000000-0000-4000-8000-000000000006", "arrow.clockwise", "Seek Forward", false, key(0x27)),
            b("d0000000-0000-4000-8000-000000000007", "keyboard", "Keyboard", false, Action::Keyboard),
            b("d0000000-0000-4000-8000-000000000008", "cursorarrow.click.2", "Right Click", false, Action::Click { button: "right".into() }),
        ],
    }
}

/// Beacon for Mac's Computer Use layout, with the PC's modifier keys.
fn computer_use_layout() -> Layout {
    let m = |k: &str| Action::Modifier { key: k.into() };
    Layout {
        id: COMPUTER_USE_ID.into(),
        name: "Computer Use".into(),
        built_in: true,
        buttons: vec![
            b("c0000000-0000-4000-8000-000000000001", "cursorarrow.click", "Left Click", false, Action::Click { button: "left".into() }),
            b("c0000000-0000-4000-8000-000000000002", "control", "Ctrl", false, m("ctrl")),
            b("c0000000-0000-4000-8000-000000000003", "squareshape.split.2x2", "Win", false, m("win")),
            b("c0000000-0000-4000-8000-000000000004", "option", "Alt", false, m("alt")),
            b("c0000000-0000-4000-8000-000000000005", "shift", "Shift", false, m("shift")),
            b("c0000000-0000-4000-8000-000000000006", "keyboard", "Keyboard", true, Action::Keyboard),
            b("c0000000-0000-4000-8000-000000000007", "cursorarrow.click.2", "Right Click", false, Action::Click { button: "right".into() }),
        ],
    }
}

fn built_in() -> Vec<Layout> {
    vec![default_layout(), computer_use_layout()]
}

/// A random UUID (version 4).
pub fn new_id() -> String {
    let mut bytes = [0u8; 16];
    if getrandom::fill(&mut bytes).is_err() {
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        bytes = t.to_le_bytes();
    }
    bytes[6] = (bytes[6] & 0x0F) | 0x40;
    bytes[8] = (bytes[8] & 0x3F) | 0x80;
    let h = hex::encode(bytes);
    format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32])
}

fn path() -> std::path::PathBuf {
    crate::logging::data_dir().join("phone-controls.json")
}

static STORE: Mutex<Option<Store>> = Mutex::new(None);

fn load() -> Store {
    let saved: Option<Store> = std::fs::read(path()).ok().and_then(|b| serde_json::from_slice(crate::logging::strip_bom(&b)).ok());
    match saved {
        Some(mut s) if !s.layouts.is_empty() => {
            // Built-in layouts follow the app: refresh them, keep custom ones.
            for fresh in built_in() {
                match s.layouts.iter_mut().find(|l| l.id == fresh.id) {
                    Some(l) => *l = fresh,
                    None => {
                        let at = s.layouts.iter().take_while(|l| l.built_in).count();
                        s.layouts.insert(at, fresh);
                    }
                }
            }
            if !s.layouts.iter().any(|l| l.id == s.active_layout_id) {
                s.active_layout_id = s.layouts[0].id.clone();
            }
            s
        }
        _ => Store { layouts: built_in(), active_layout_id: DEFAULT_ID.into(), macros: vec![] },
    }
}

pub fn get() -> Store {
    let mut s = STORE.lock().unwrap();
    if s.is_none() {
        *s = Some(load());
    }
    s.clone().unwrap()
}

/// Replaces the whole store (the Settings window edits a copy and sends it back), after
/// checking it: built-in layouts can't change, every layout keeps 1 to 8 buttons and at
/// most one large button, and the active layout exists.
pub fn set(mut next: Store) {
    let fresh = built_in();
    next.layouts.retain(|l| !l.built_in || fresh.iter().any(|f| f.id == l.id));
    for (i, f) in fresh.iter().enumerate() {
        match next.layouts.iter_mut().find(|l| l.id == f.id) {
            Some(l) => *l = f.clone(),
            None => next.layouts.insert(i.min(next.layouts.len()), f.clone()),
        }
    }
    for l in next.layouts.iter_mut() {
        l.buttons.truncate(MAX_BUTTONS);
        if l.buttons.is_empty() {
            l.buttons.push(blank_button());
        }
        let mut seen_large = false;
        for btn in l.buttons.iter_mut() {
            if btn.prominent {
                if seen_large {
                    btn.prominent = false;
                }
                seen_large = true;
            }
        }
        if l.name.trim().is_empty() {
            l.name = "Untitled Layout".into();
        }
    }
    if !next.layouts.iter().any(|l| l.id == next.active_layout_id) {
        next.active_layout_id = next.layouts[0].id.clone();
    }
    if let Ok(bytes) = serde_json::to_vec_pretty(&next) {
        let tmp = path().with_extension("tmp");
        if std::fs::write(&tmp, bytes).is_ok() {
            let _ = std::fs::rename(&tmp, path());
        }
    }
    *STORE.lock().unwrap() = Some(next);
}

pub fn blank_button() -> Button {
    Button { id: new_id(), symbol: "square.grid.2x2".into(), label: "Button".into(), prominent: false, action: Action::Key { vk: 0x20, mods: 0 } }
}

pub fn active_layout() -> Layout {
    let s = get();
    s.layouts.iter().find(|l| l.id == s.active_layout_id).cloned().unwrap_or_else(default_layout)
}

/// The bar as the phone gets it.
pub fn wire() -> Vec<ControlButton> {
    active_layout()
        .buttons
        .iter()
        .map(|btn| {
            let (mode, modifier, prompt) = match &btn.action {
                Action::Text { prompt, .. } => ("text", None, Some(prompt.clone()).filter(|p| !p.is_empty())),
                Action::Keyboard => ("keyboard", None, None),
                Action::Click { button } => (
                    match button.as_str() {
                        "left" => "click_left",
                        "right" => "click_right",
                        _ => "click",
                    },
                    None,
                    None,
                ),
                // Beam names modifiers the Mac way; Beacon for Windows reads cmd as Ctrl,
                // ctrl as the Windows key and alt as Alt.
                Action::Modifier { key } => (
                    "modifier",
                    Some(
                        match key.as_str() {
                            "ctrl" => "cmd",
                            "win" => "ctrl",
                            other => other,
                        }
                        .to_string(),
                    ),
                    None,
                ),
                _ => ("tap", None, None),
            };
            ControlButton {
                id: btn.id.clone(),
                symbol: btn.symbol.clone(),
                label: btn.label.clone(),
                prominent: btn.prominent.then_some(true),
                prompts_for_text: matches!(btn.action, Action::Text { .. }).then_some(true),
                text_prompt: prompt,
                mode: Some(mode.to_string()),
                modifier,
            }
        })
        .collect()
}

/// The button a `controlID` names in the active layout.
pub fn button(control_id: &str) -> Option<Button> {
    active_layout().buttons.into_iter().find(|b| b.id == control_id)
}

pub fn macro_by_id(id: &str) -> Option<Macro> {
    get().macros.into_iter().find(|m| m.id == id)
}
