//! Beacon's preferences, in %APPDATA%\Beacon\settings.json. The Settings window edits them;
//! everything else reads them through `get()`. Same choices as Beacon for Mac's Settings,
//! with Windows names (Launch at login is the Run key, the hotkey is a Win32 hotkey).

use serde::{Deserialize, Serialize};
use std::sync::Mutex;

/// A key with modifiers. `mods` uses the MOD_* bits of RegisterHotKey:
/// Alt 1, Ctrl 2, Shift 4, Win 8.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Chord {
    pub vk: u16,
    pub mods: u8,
}

pub const MOD_ALT: u8 = 1;
pub const MOD_CTRL: u8 = 2;
pub const MOD_SHIFT: u8 = 4;
pub const MOD_WIN: u8 = 8;

/// Where a new stream starts: whatever was captured last, the whole display, or a window
/// found again by its app and title.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "camelCase")]
pub enum DefaultTarget {
    Last,
    Display,
    Window { app: String, title: String },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Settings {
    pub hotkey_enabled: bool,
    pub hotkey: Chord,
    pub controller_enabled: bool,
    /// "xbox360" or "ds4": what games on this PC see.
    pub controller_type: String,
    pub default_target: DefaultTarget,
    /// The window captured last, for `DefaultTarget::Last`.
    pub last_window: Option<(String, String)>,
    /// The quality a stream starts at until the phone asks for another.
    pub preferred_preset: String,
    pub onboarding_done: bool,
    /// Beam Anywhere (BEAM-154): Beacon's own switch, on by default.
    pub anywhere_allowed: bool,
    /// Set once a paired device said it uses Beam Anywhere. Beacon registers with the relay
    /// only after that.
    pub anywhere_enabled_by_device: bool,
    /// This PC's Beam Anywhere id (32 hex chars), made once.
    pub anywhere_host_id: String,
    /// The viewer's quality, kept from one session to the next like Beacon for Mac's.
    pub viewer_preset: String,
    /// The viewer sends shortcuts with the Windows key to the other computer (on), or leaves
    /// them to this PC (off). Beacon for Mac's "Send Keyboard Shortcuts".
    pub viewer_send_shortcuts: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            hotkey_enabled: true,
            hotkey: Chord { vk: b'B' as u16, mods: MOD_CTRL | MOD_ALT | MOD_SHIFT },
            controller_enabled: true,
            controller_type: "xbox360".into(),
            default_target: DefaultTarget::Display,
            last_window: None,
            preferred_preset: "auto".into(),
            onboarding_done: false,
            anywhere_allowed: true,
            anywhere_enabled_by_device: false,
            anywhere_host_id: String::new(),
            viewer_preset: "auto".into(),
            viewer_send_shortcuts: true,
        }
    }
}

static SETTINGS: Mutex<Option<Settings>> = Mutex::new(None);

fn path() -> std::path::PathBuf {
    crate::logging::data_dir().join("settings.json")
}

pub fn get() -> Settings {
    let mut s = SETTINGS.lock().unwrap();
    if s.is_none() {
        *s = Some(
            std::fs::read(path())
                .ok()
                .and_then(|b| serde_json::from_slice(crate::logging::strip_bom(&b)).ok())
                .unwrap_or_default(),
        );
    }
    s.clone().unwrap()
}

/// Changes the settings and saves them.
pub fn update(f: impl FnOnce(&mut Settings)) -> Settings {
    let mut current = get();
    f(&mut current);
    if let Ok(bytes) = serde_json::to_vec_pretty(&current) {
        let tmp = path().with_extension("tmp");
        if std::fs::write(&tmp, bytes).is_ok() {
            let _ = std::fs::rename(&tmp, path());
        }
    }
    *SETTINGS.lock().unwrap() = Some(current.clone());
    current
}

/// The quality presets, as Beam names them.
pub const PRESETS: [(&str, &str, u32, u32, f64); 13] = [
    ("auto", "Auto", 1920, 30, 6.0),
    ("360p30", "360p · 30 fps", 640, 30, 1.5),
    ("480p30", "480p · 30 fps", 854, 30, 2.5),
    ("720p30", "720p · 30 fps", 1280, 30, 4.0),
    ("720p60", "720p · 60 fps", 1280, 60, 6.0),
    ("1080p30", "1080p · 30 fps", 1920, 30, 6.0),
    ("1080p60", "1080p · 60 fps", 1920, 60, 10.0),
    ("1440p30", "1440p · 30 fps", 2560, 30, 16.0),
    ("1440p60", "1440p · 60 fps", 2560, 60, 24.0),
    ("2160p30", "4K · 30 fps", 3840, 30, 28.0),
    ("2160p60", "4K · 60 fps", 3840, 60, 42.0),
    ("native30", "Native · 30 fps", 0, 30, 40.0),
    ("native60", "Native · 60 fps", 0, 60, 60.0),
];

pub fn preset_name(id: &str) -> String {
    PRESETS.iter().find(|p| p.0 == id).map(|p| p.1.to_string()).unwrap_or_else(|| id.to_string())
}

/// Ctrl+Alt+Shift+B style text for a chord.
pub fn chord_text(c: Chord) -> String {
    let mut parts: Vec<String> = vec![];
    if c.mods & MOD_CTRL != 0 {
        parts.push("Ctrl".into());
    }
    if c.mods & MOD_WIN != 0 {
        parts.push("Win".into());
    }
    if c.mods & MOD_ALT != 0 {
        parts.push("Alt".into());
    }
    if c.mods & MOD_SHIFT != 0 {
        parts.push("Shift".into());
    }
    parts.push(crate::keys::key_name(c.vk));
    parts.join("+")
}
