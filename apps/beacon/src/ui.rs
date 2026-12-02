//! The notification-area icon and its menu (laid out like Beacon for Mac's menu bar menu),
//! and the windows: Settings, pairing, welcome and the window picker (see web.rs).
//!
//! All of it runs on one UI thread with a single-threaded COM apartment, which WebView2
//! needs. Other threads reach it by posting messages to the tray window (`notify`).

use crate::settings::{self, DefaultTarget};
use crate::store::DpapiStore;
use crate::web::{self, Page};
use beacon_host_core::Host;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex, OnceLock};
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{
    RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_DWORD, RRF_RT_REG_SZ,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_NOREPEAT};
use windows::Win32::UI::Shell::{ShellExecuteW, Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW};
use windows::Win32::UI::WindowsAndMessaging::*;

const WM_TRAY: u32 = WM_APP + 1;
/// Something changed on another thread: refresh the tray tip and open windows.
const WM_REFRESH: u32 = WM_APP + 2;
const WM_PAIRING: u32 = WM_APP + 3;
const WM_PAIRING_DONE: u32 = WM_APP + 4;
const WM_FEEDBACK_DONE: u32 = WM_APP + 5;
const WM_OPEN_WELCOME: u32 = WM_APP + 6;
/// Another copy of Beacon was started: it asks this one to open Settings (wparam: tab).
pub const WM_OPEN_SETTINGS: u32 = WM_APP + 7;
/// Another thread queued messages for a page (`post_page`, `close_page`).
const WM_PAGE_OPS: u32 = WM_APP + 8;

const ID_STOP: usize = 10;
const ID_PICKER: usize = 11;
const ID_PAIR: usize = 12;
const ID_PREFERENCES: usize = 13;
const ID_UPDATES: usize = 14;
const ID_QUIT: usize = 15;
const ID_CONNECT: usize = 16;
const ID_DISPLAY_BASE: usize = 100;
const ID_UNPAIR_BASE: usize = 200;
const HOTKEY_ID: i32 = 1;

/// What the windows and the menu can ask the app to do.
pub struct UiActions {
    pub select_display: Box<dyn Fn(String) + Send + Sync>,
    pub forget_device: Box<dyn Fn(String) + Send + Sync>,
    /// Stream one window (Some) or the whole screen (None), as if a phone asked.
    pub select_window: Box<dyn Fn(Option<u32>) + Send + Sync>,
    /// Ends every session.
    pub stop_streaming: Box<dyn Fn() + Send + Sync>,
    /// The phone controls or the controller settings changed: tell connected phones.
    pub controls_changed: Box<dyn Fn() + Send + Sync>,
    pub controller_changed: Box<dyn Fn() + Send + Sync>,
    /// The quality being streamed now, as a preset id.
    pub current_preset: Box<dyn Fn() -> String + Send + Sync>,
}

/// A signed-in client.
#[derive(Clone)]
pub struct Session {
    pub id: u64,
    pub device_id: String,
    pub name: String,
}

struct Ui {
    tray: Mutex<isize>,
    host: Arc<Host>,
    store: Arc<DpapiStore>,
    actions: UiActions,
    sessions: Mutex<Vec<Session>>,
    /// The code being shown, with the device asking.
    code: Mutex<Option<(String, String)>>,
    feedback_ok: Mutex<bool>,
    driver_installed: Mutex<bool>,
    /// Settings window size before the macro editor grew it.
    settings_rect: Mutex<Option<(i32, i32, i32, i32)>>,
}

static UI: OnceLock<Ui> = OnceLock::new();

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn hwnd(v: isize) -> HWND {
    HWND(v as *mut _)
}

fn post_to_tray(msg: u32) {
    if let Some(ui) = UI.get() {
        unsafe {
            let _ = PostMessageW(Some(hwnd(*ui.tray.lock().unwrap())), msg, WPARAM(0), LPARAM(0));
        }
    }
}

// ---- Called from other threads ----

enum PageOp {
    Post(Page, Value, bool),
    Close(Page),
}

static PAGE_OPS: Mutex<Vec<PageOp>> = Mutex::new(Vec::new());

/// Sends a message to a page from any thread; `open` opens the window first if it is closed.
pub fn post_page(page: Page, msg: Value, open: bool) {
    if UI.get().is_some() {
        PAGE_OPS.lock().unwrap().push(PageOp::Post(page, msg, open));
        post_to_tray(WM_PAGE_OPS);
    }
}

/// Closes a page's window from any thread.
pub fn close_page(page: Page) {
    if UI.get().is_some() {
        PAGE_OPS.lock().unwrap().push(PageOp::Close(page));
        post_to_tray(WM_PAGE_OPS);
    }
}

fn run_page_ops() {
    let ops = std::mem::take(&mut *PAGE_OPS.lock().unwrap());
    for op in ops {
        match op {
            PageOp::Post(page, msg, open) => {
                // Opens it, or brings it to the front (the pairing code needs typing there).
                if open {
                    web::open(page);
                }
                if web::is_open(page) {
                    web::post(page, &msg);
                }
            }
            PageOp::Close(page) => web::close(page),
        }
    }
}

pub fn show_code(device_name: &str, code: &str) {
    if let Some(ui) = UI.get() {
        *ui.code.lock().unwrap() = Some((device_name.to_string(), code.to_string()));
        post_to_tray(WM_PAIRING);
    }
}

pub fn hide_code() {
    if let Some(ui) = UI.get() {
        if ui.code.lock().unwrap().take().is_some() {
            post_to_tray(WM_PAIRING_DONE);
        }
    }
}

/// Something another thread knows changed (purchases): refresh the tray tip and Settings.
pub fn refresh() {
    post_to_tray(WM_REFRESH);
}

pub fn session_started(s: Session) {
    if let Some(ui) = UI.get() {
        ui.store.touch(&s.device_id);
        ui.sessions.lock().unwrap().push(s);
        post_to_tray(WM_REFRESH);
    }
}

pub fn session_ended(id: u64) {
    if let Some(ui) = UI.get() {
        ui.sessions.lock().unwrap().retain(|s| s.id != id);
        post_to_tray(WM_REFRESH);
    }
}

// ---- Windows registry bits ----

pub fn dark_mode() -> bool {
    let mut value = 1u32;
    let mut size = 4u32;
    let ok = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut value as *mut u32 as *mut _),
            Some(&mut size),
        )
    };
    ok.is_ok() && value == 0
}

const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");

fn starts_with_windows() -> bool {
    if crate::package::is_packaged() {
        return crate::package::startup_state().0;
    }
    let mut size = 0u32;
    unsafe { RegGetValueW(HKEY_CURRENT_USER, RUN_KEY, w!("Beacon"), RRF_RT_REG_SZ, None, None, Some(&mut size)).is_ok() }
}

fn set_start_with_windows(on: bool) {
    if crate::package::is_packaged() {
        crate::package::set_starts_at_login(on);
        return;
    }
    unsafe {
        if on {
            let exe = std::env::current_exe().map(|p| format!("\"{}\"", p.display())).unwrap_or_default();
            let data = wide(&exe);
            let _ = RegSetKeyValueW(HKEY_CURRENT_USER, RUN_KEY, w!("Beacon"), REG_SZ.0, Some(data.as_ptr() as *const _), (data.len() * 2) as u32);
        } else {
            let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, w!("Beacon"));
        }
    }
}

pub fn open_url(url: &str) {
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return;
    }
    unsafe {
        ShellExecuteW(None, w!("open"), &HSTRING::from(url), None, None, SW_SHOWNORMAL);
    }
}

// ---- Hotkey ----

fn register_hotkey() {
    let Some(ui) = UI.get() else { return };
    let window = hwnd(*ui.tray.lock().unwrap());
    let s = settings::get();
    unsafe {
        let _ = UnregisterHotKey(Some(window), HOTKEY_ID);
        if s.hotkey_enabled
            && RegisterHotKey(Some(window), HOTKEY_ID, HOT_KEY_MODIFIERS(s.hotkey.mods as u32) | MOD_NOREPEAT, s.hotkey.vk as u32).is_err()
        {
            log::warn!("{} is taken by another app; the hotkey is off", settings::chord_text(s.hotkey));
        }
    }
}

// ---- The menu ----

fn add(menu: HMENU, flags: MENU_ITEM_FLAGS, id: usize, text: &str) {
    let t = wide(text);
    unsafe {
        let _ = AppendMenuW(menu, flags, id, PCWSTR(t.as_ptr()));
    }
}

fn separator(menu: HMENU) {
    unsafe {
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
    }
}

fn display_label(index: usize, m: &crate::capture::Monitor) -> String {
    format!("Display {}{}", index + 1, if m.primary { " (Main)" } else { "" })
}

fn show_menu(window: HWND) {
    let Some(ui) = UI.get() else { return };
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        // Status
        let sessions = ui.sessions.lock().unwrap().clone();
        let devices = ui.store.device_list();
        let paired: Vec<_> = devices.iter().filter(|d| d.id != "harness-client").collect();
        if !sessions.is_empty() {
            let names: Vec<&str> = sessions.iter().map(|s| s.name.as_str()).collect();
            add(menu, MF_STRING | MF_DISABLED, 0, &format!("\u{25CF}  Streaming to {}", if names.len() > 2 { format!("{} devices", names.len()) } else { names.join(" and ") }));
            let preset = settings::preset_name(&(ui.actions.current_preset)());
            let mode = if crate::state::get().window.is_some() { "  \u{00B7}  Window mode" } else { "" };
            add(menu, MF_STRING | MF_DISABLED, 0, &format!("      {preset}{mode}"));
            add(menu, MF_STRING, ID_STOP, "Stop Streaming");
        } else if paired.is_empty() {
            add(menu, MF_STRING | MF_DISABLED, 0, "No devices paired");
        } else {
            add(menu, MF_STRING | MF_DISABLED, 0, "\u{25CF}  Ready, waiting for Beam");
        }
        separator(menu);

        // Streaming display
        let monitors = crate::capture::monitors();
        let chosen = crate::capture::selected_monitor().map(|m| m.name);
        if monitors.is_empty() {
            add(menu, MF_STRING | MF_DISABLED, 0, "No displays found");
        } else {
            add(menu, MF_STRING | MF_DISABLED, 0, "Streaming Display");
            for (i, m) in monitors.iter().enumerate() {
                let check = if Some(&m.name) == chosen.as_ref() { MF_CHECKED } else { MF_UNCHECKED };
                add(menu, MF_STRING | check, ID_DISPLAY_BASE + i, &display_label(i, m));
            }
        }
        separator(menu);

        // Stream mode
        add(menu, MF_STRING | MF_DISABLED, 0, "Stream Mode");
        add(menu, MF_STRING, ID_PICKER, "Beam a Specific Window\u{2026}");
        separator(menu);

        // Paired devices
        add(menu, MF_STRING | MF_DISABLED, 0, "Paired Devices");
        for (i, d) in paired.iter().enumerate() {
            if let Ok(sub) = CreatePopupMenu() {
                add(sub, MF_STRING, ID_UNPAIR_BASE + i, &format!("Unpair {}", d.name));
                add(menu, MF_POPUP, sub.0 as usize, &d.name);
            }
        }
        add(menu, MF_STRING, ID_PAIR, if paired.is_empty() { "Pair New Device\u{2026}" } else { "Pair Another Device\u{2026}" });
        separator(menu);

        // Beacon as the viewer (BEAM-155), where Beacon for Mac has it.
        add(menu, MF_STRING, ID_CONNECT, "Connect to Another Computer\u{2026}");
        separator(menu);

        add(menu, MF_STRING, ID_PREFERENCES, "Preferences\u{2026}");
        add(menu, MF_STRING, ID_UPDATES, "Check for Updates\u{2026}");
        add(menu, MF_STRING, ID_QUIT, "Quit Beacon");

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(window);
        let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, pt.x, pt.y, Some(0), window, None);
        let _ = DestroyMenu(menu);
        match cmd.0 as usize {
            ID_STOP => (ui.actions.stop_streaming)(),
            ID_PICKER => web::open(Page::Picker),
            ID_CONNECT => crate::viewer::open_connect_window(),
            ID_PAIR => open_pairing(),
            ID_PREFERENCES => web::open(Page::Settings),
            ID_UPDATES => check_for_updates(),
            ID_QUIT => {
                remove_tray_icon(window);
                std::process::exit(0);
            }
            id if (ID_DISPLAY_BASE..ID_DISPLAY_BASE + 50).contains(&id) => {
                if let Some(m) = monitors.get(id - ID_DISPLAY_BASE) {
                    (ui.actions.select_display)(m.name.clone());
                    push_settings_state(false);
                }
            }
            id if (ID_UNPAIR_BASE..ID_UNPAIR_BASE + 100).contains(&id) => {
                if let Some(d) = paired.get(id - ID_UNPAIR_BASE) {
                    (ui.actions.forget_device)(d.id.clone());
                    push_settings_state(false);
                }
            }
            _ => {}
        }
    }
}

fn remove_tray_icon(window: HWND) {
    let mut nid = NOTIFYICONDATAW { cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32, hWnd: window, uID: 1, ..Default::default() };
    unsafe {
        let _ = Shell_NotifyIconW(NIM_DELETE, &mut nid);
    }
}

fn update_tray_tip() {
    let Some(ui) = UI.get() else { return };
    let window = hwnd(*ui.tray.lock().unwrap());
    let sessions = ui.sessions.lock().unwrap().clone();
    let tip = match sessions.as_slice() {
        [] => "Beacon".to_string(),
        [one] => format!("Beacon: streaming to {}", one.name),
        many => format!("Beacon: streaming to {} devices", many.len()),
    };
    // Like Beacon for Mac's menu bar icon: a violet dot while streaming, orange in window mode.
    let icon_id = match (sessions.is_empty(), crate::state::get().window.is_some()) {
        (true, _) => 1,
        (false, false) => 2,
        (false, true) => 3,
    };
    let icon = unsafe {
        let instance = GetModuleHandleW(None).unwrap_or_default();
        LoadIconW(Some(instance.into()), PCWSTR(icon_id as _)).unwrap_or_default()
    };
    let mut nid = NOTIFYICONDATAW { cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32, hWnd: window, uID: 1, uFlags: NIF_TIP | NIF_ICON, hIcon: icon, ..Default::default() };
    for (i, c) in tip.encode_utf16().take(127).enumerate() {
        nid.szTip[i] = c;
    }
    unsafe {
        let _ = Shell_NotifyIconW(NIM_MODIFY, &mut nid);
    }
}

// ---- Updates ----

fn version_tuple(v: &str) -> Vec<u32> {
    v.split('.').map(|p| p.trim().parse().unwrap_or(0)).collect()
}

/// Asks beamscreen.app for the newest Beacon for Windows and offers it. The Microsoft Store
/// build never downloads an update itself (Store policy): it opens its own page in the Store,
/// which offers the update when there is one.
fn check_for_updates() {
    if let Some(family) = crate::package::family_name() {
        let url = HSTRING::from(format!("ms-windows-store://pdp/?PFN={family}"));
        unsafe {
            ShellExecuteW(None, w!("open"), &url, None, None, SW_SHOWNORMAL);
        }
        return;
    }
    std::thread::spawn(|| {
        let current = env!("CARGO_PKG_VERSION");
        let result = crate::http::request("GET", "/beacon-windows/latest.json", &[("Accept", "application/json")], None);
        let latest = result.ok().filter(|r| r.status == 200).and_then(|r| serde_json::from_slice::<Value>(&r.body).ok());
        unsafe {
            match latest {
                Some(info) => {
                    let version = info.get("version").and_then(|v| v.as_str()).unwrap_or(current).to_string();
                    let url = info.get("url").and_then(|v| v.as_str()).unwrap_or("https://beamscreen.app").to_string();
                    if version_tuple(&version) > version_tuple(current) {
                        let text = HSTRING::from(format!("Beacon {version} is available. You have {current}.\n\nDownload it now?"));
                        if MessageBoxW(None, &text, w!("Beacon"), MB_YESNO | MB_ICONINFORMATION | MB_SETFOREGROUND | MB_TOPMOST) == IDYES {
                            open_url(&url);
                        }
                    } else {
                        let text = HSTRING::from(format!("Beacon {current} is the newest version."));
                        MessageBoxW(None, &text, w!("You're up to date"), MB_OK | MB_ICONINFORMATION | MB_SETFOREGROUND | MB_TOPMOST);
                    }
                }
                None => {
                    MessageBoxW(
                        None,
                        w!("Beacon couldn't check for updates. Check your internet connection and try again."),
                        w!("Beacon"),
                        MB_OK | MB_ICONWARNING | MB_SETFOREGROUND | MB_TOPMOST,
                    );
                }
            }
        }
    });
}

// ---- Pages ----

fn open_pairing() {
    web::open(Page::Pairing);
    push_pairing_state();
}

fn push_pairing_state() {
    let Some(ui) = UI.get() else { return };
    let code = ui.code.lock().unwrap().clone();
    web::post(
        Page::Pairing,
        &json!({
            "type": "pairing",
            "code": code.as_ref().map(|c| c.1.clone()),
            "device": code.as_ref().map(|c| c.0.clone()),
            "computer": crate::discovery::computer_name(),
        }),
    );
}

fn capture_ready() -> bool {
    windows::Graphics::Capture::GraphicsCaptureSession::IsSupported().unwrap_or(false)
}

fn key_names() -> Value {
    let mut map = serde_json::Map::new();
    for vk in 1u16..0xFF {
        map.insert(vk.to_string(), Value::String(crate::keys::key_name(vk)));
    }
    Value::Object(map)
}

fn settings_state(controls_changed: bool) -> Value {
    let Some(ui) = UI.get() else { return Value::Null };
    let s = settings::get();
    let monitors = crate::capture::monitors();
    let chosen = crate::capture::selected_monitor();
    let native_edge = chosen.as_ref().map(|m| m.rect.2.max(m.rect.3)).unwrap_or(1920);
    let connected: Vec<String> = ui.sessions.lock().unwrap().iter().map(|s| s.device_id.clone()).collect();
    let devices: Vec<Value> = ui
        .store
        .device_list()
        .into_iter()
        .filter(|d| d.id != "harness-client")
        .map(|d| json!({ "id": d.id, "name": d.name, "lastSeen": d.last_seen, "connected": connected.contains(&d.id) }))
        .collect();
    let mut seen = std::collections::HashSet::new();
    let windows: Vec<Value> = crate::windows_list::list()
        .into_iter()
        .filter(|w| !w.title.is_empty() && seen.insert((w.app.clone(), w.title.clone())))
        .map(|w| json!({ "app": w.app, "title": w.title }))
        .collect();
    let login = if crate::package::is_packaged() { crate::package::startup_state() } else { (starts_with_windows(), false) };
    let presets: Vec<Value> = settings::PRESETS.iter().map(|p| json!({ "id": p.0, "name": p.1, "width": p.2, "fps": p.3, "mbps": p.4 })).collect();
    json!({
        "type": "state",
        "version": format!("Version {}", env!("CARGO_PKG_VERSION")),
        "launchAtLogin": login.0,
        // Task Manager's Startup apps turned it off: only the person can turn it back on there.
        "launchAtLoginBlocked": login.1,
        "hotkeyEnabled": s.hotkey_enabled,
        "hotkeyText": settings::chord_text(s.hotkey),
        "captureReady": capture_ready(),
        "driverInstalled": *ui.driver_installed.lock().unwrap(),
        "controllerEnabled": s.controller_enabled,
        "controllerType": s.controller_type,
        "displays": monitors.iter().enumerate().map(|(i, m)| json!({
            "index": i,
            "label": format!("{}  \u{00B7}  {}\u{00D7}{}", display_label(i, m), m.rect.2, m.rect.3),
            "selected": chosen.as_ref().map(|c| c.name == m.name).unwrap_or(m.primary),
        })).collect::<Vec<_>>(),
        "defaultTarget": s.default_target,
        "windows": windows,
        "preferredPreset": s.preferred_preset,
        "presets": presets,
        "nativeEdge": native_edge,
        "devices": devices,
        "tailscale": crate::discovery::tailscale_addresses(),
        "anywhereAllowed": s.anywhere_allowed,
        "anywhereEnabled": s.anywhere_enabled_by_device,
        "anywhereRegistered": crate::anywhere::is_registered(),
        "purchase": crate::purchases::settings_json(&|kind: &str, id: &str| {
            if kind == "host" {
                crate::viewer::computer_name_for(id)
            } else {
                ui.store.device_list().into_iter().find(|d| d.id == id).map(|d| d.name)
            }
        }),
        "controls": crate::controls::get(),
        "controlsChanged": controls_changed,
        "keyNames": key_names(),
    })
}

fn push_settings_state(controls_changed: bool) {
    if web::is_open(Page::Settings) {
        web::post(Page::Settings, &settings_state(controls_changed));
    }
}

fn push_windows() {
    let list: Vec<Value> = crate::windows_list::list().into_iter().map(|w| json!({ "id": w.id, "title": w.title, "app": w.app })).collect();
    web::post(Page::Picker, &json!({ "type": "windows", "windows": list, "current": crate::state::get().window }));
}

fn page_hwnd(title: &str) -> HWND {
    unsafe { FindWindowW(w!("BeaconWebWindow"), &HSTRING::from(title)).unwrap_or_default() }
}

/// The macro editor needs a bigger window than Settings; grow it while it is open.
fn resize_settings(msg: &Value) {
    let Some(ui) = UI.get() else { return };
    let h = page_hwnd("Beacon Settings");
    if h.is_invalid() {
        return;
    }
    unsafe {
        let mut rc = windows::Win32::Foundation::RECT::default();
        let _ = GetWindowRect(h, &mut rc);
        if msg.get("restore").and_then(|v| v.as_bool()) == Some(true) {
            if let Some((x, y, w, hh)) = ui.settings_rect.lock().unwrap().take() {
                let _ = SetWindowPos(h, None, x, y, w, hh, SWP_NOZORDER);
            }
            return;
        }
        let scale = windows::Win32::UI::HiDpi::GetDpiForWindow(h) as f64 / 96.0;
        let want_w = (msg.get("width").and_then(|v| v.as_f64()).unwrap_or(800.0) * scale) as i32;
        let want_h = (msg.get("height").and_then(|v| v.as_f64()).unwrap_or(760.0) * scale) as i32;
        let (w0, h0) = (rc.right - rc.left, rc.bottom - rc.top);
        if w0 >= want_w && h0 >= want_h {
            return;
        }
        ui.settings_rect.lock().unwrap().get_or_insert((rc.left, rc.top, w0, h0));
        let (nw, nh) = (w0.max(want_w), h0.max(want_h));
        let x = rc.left - (nw - w0) / 2;
        let y = rc.top.min(rc.bottom - nh).max(0);
        let _ = SetWindowPos(h, None, x.max(0), y, nw, nh, SWP_NOZORDER);
    }
}

fn on_page_message(page: Page, msg: Value) {
    let Some(ui) = UI.get() else { return };
    let cmd = msg.get("cmd").and_then(|c| c.as_str()).unwrap_or("");
    let str_of = |k: &str| msg.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
    match (page, cmd) {
        (_, "openUrl") => open_url(&str_of("url")),
        (_, "close") => web::close(page),
        #[cfg(feature = "dev-harness")]
        (_, "devLog") => log::info!("dev-eval {:?}: {}", page, msg),

        (Page::Settings, "loaded") => {
            web::post(Page::Settings, &settings_state(true));
            crate::purchases::refresh(std::time::Duration::from_secs(30));
        }
        (Page::Settings, "activateLicence") => {
            let key = str_of("key");
            std::thread::spawn(move || {
                let result = crate::purchases::activate(&key);
                post_page(Page::Settings, json!({ "type": "licenceResult", "ok": result.is_ok(), "error": result.err() }), false);
                refresh();
            });
        }
        (Page::Settings, "removeLink") => {
            let targets: Vec<Value> = msg.get("targets").and_then(|v| v.as_array()).cloned().unwrap_or_default();
            std::thread::spawn(move || {
                let result = crate::purchases::remove(&targets);
                post_page(Page::Settings, json!({ "type": "linkRemoved", "ok": result.is_ok(), "error": result.err() }), false);
                refresh();
            });
        }
        (Page::Settings, "set") => {
            let value = msg.get("value").cloned().unwrap_or(Value::Null);
            match str_of("key").as_str() {
                "launchAtLogin" => set_start_with_windows(value.as_bool().unwrap_or(false)),
                "anywhereAllowed" => {
                    settings::update(|s| s.anywhere_allowed = value.as_bool().unwrap_or(true));
                    crate::anywhere::refresh();
                }
                "hotkeyEnabled" => {
                    settings::update(|s| s.hotkey_enabled = value.as_bool().unwrap_or(true));
                    register_hotkey();
                }
                "controllerEnabled" => {
                    settings::update(|s| s.controller_enabled = value.as_bool().unwrap_or(true));
                    (ui.actions.controller_changed)();
                }
                "controllerType" => {
                    settings::update(|s| s.controller_type = value.as_str().unwrap_or("xbox360").to_string());
                    (ui.actions.controller_changed)();
                }
                "display" => {
                    let i = value.as_u64().unwrap_or(0) as usize;
                    if let Some(m) = crate::capture::monitors().get(i) {
                        (ui.actions.select_display)(m.name.clone());
                    }
                }
                "defaultTarget" => {
                    if let Ok(t) = serde_json::from_value::<DefaultTarget>(value) {
                        settings::update(|s| s.default_target = t);
                    }
                }
                "preferredPreset" => {
                    settings::update(|s| s.preferred_preset = value.as_str().unwrap_or("auto").to_string());
                }
                _ => {}
            }
            push_settings_state(false);
        }
        (Page::Settings, "recordHotkey") => {
            if let Some(ui) = UI.get() {
                let window = hwnd(*ui.tray.lock().unwrap());
                // The current hotkey must not fire while choosing a new one.
                unsafe {
                    let _ = UnregisterHotKey(Some(window), HOTKEY_ID);
                }
            }
            crate::keys::start(crate::keys::Recording::Chord {
                needs_modifier: true,
                done: Box::new(|chord| {
                    if let Some(c) = chord {
                        settings::update(|s| s.hotkey = c);
                    }
                    register_hotkey();
                    web::post(Page::Settings, &json!({ "type": "hotkey", "text": settings::chord_text(settings::get().hotkey) }));
                }),
            });
        }
        (Page::Settings, "recordKey") => crate::keys::start(crate::keys::Recording::Chord {
            needs_modifier: false,
            done: Box::new(|chord| {
                let (vk, mods) = chord.map(|c| (c.vk, c.mods)).unwrap_or((0, 0));
                web::post(Page::Settings, &json!({ "type": "keyRecorded", "vk": vk, "mods": mods }));
            }),
        }),
        (Page::Settings, "cancelRecording") => {
            crate::keys::stop();
            register_hotkey();
        }
        (Page::Settings, "macroRecord") => {
            if msg.get("on").and_then(|v| v.as_bool()) == Some(true) {
                crate::keys::start(crate::keys::Recording::Macro {
                    event: Box::new(|e| {
                        web::post(Page::Settings, &json!({ "type": "macroEvent", "vk": e.vk, "down": e.down, "mods": e.mods, "delayMs": e.delay_ms }));
                    }),
                    stopped: Box::new(|| web::post(Page::Settings, &json!({ "type": "macroStopped" }))),
                });
            } else {
                crate::keys::stop();
            }
        }
        (Page::Settings, "saveControls") => {
            if let Some(store) = msg.get("store").cloned().and_then(|v| serde_json::from_value::<crate::controls::Store>(v).ok()) {
                crate::controls::set(store);
                (ui.actions.controls_changed)();
            }
        }
        (Page::Settings, "unpair") => {
            (ui.actions.forget_device)(str_of("id"));
            push_settings_state(false);
        }
        (Page::Settings, "openLogs") => unsafe {
            ShellExecuteW(None, w!("open"), &HSTRING::from(crate::logging::data_dir().as_os_str()), None, None, SW_SHOWNORMAL);
        },
        (Page::Settings, "resize") => resize_settings(&msg),
        (Page::Settings, "feedback") => {
            let message = str_of("message");
            let email = str_of("email");
            std::thread::spawn(move || {
                let mut body = json!({ "message": message, "source": "windows" });
                if !email.is_empty() {
                    body["email"] = Value::String(email);
                }
                let mut headers = vec![("Content-Type", "application/json")];
                let secret = option_env!("BEAM_FEEDBACK_SECRET").unwrap_or("");
                if !secret.is_empty() {
                    headers.push(("X-Beam-Secret", secret));
                }
                let ok = crate::http::request("POST", "/api/feedback", &headers, Some(body.to_string().as_bytes())).map(|r| r.status == 200).unwrap_or(false);
                if let Some(ui) = UI.get() {
                    *ui.feedback_ok.lock().unwrap() = ok;
                }
                post_to_tray(WM_FEEDBACK_DONE);
            });
        }

        (Page::Pairing, "loaded") => push_pairing_state(),

        (Page::Welcome, "loaded") => web::post(
            Page::Welcome,
            &json!({
                "type": "welcome",
                "captureReady": capture_ready(),
                "driverInstalled": *ui.driver_installed.lock().unwrap(),
                "computer": crate::discovery::computer_name(),
                // The Store package brings its firewall rules (AppxManifest.xml): no prompt.
                "firewallNote": !crate::package::is_packaged(),
            }),
        ),
        (Page::Welcome, "pairNow") => {
            settings::update(|s| s.onboarding_done = true);
            web::close(Page::Welcome);
            open_pairing();
        }
        (Page::Welcome, "skip") => {
            settings::update(|s| s.onboarding_done = true);
            web::close(Page::Welcome);
        }

        (Page::Viewer, cmd) => crate::viewer::on_page_message(cmd, &msg),

        (Page::Picker, "loaded") | (Page::Picker, "listWindows") => push_windows(),
        (Page::Picker, "selectWindow") => {
            let id = msg.get("id").and_then(|v| v.as_u64()).map(|v| v as u32);
            (ui.actions.select_window)(id);
            web::close(Page::Picker);
        }
        _ => {}
    }
}

#[cfg(feature = "dev-harness")]
const DEV_EVAL_TIMER: usize = 77;

/// Test builds only: `%APPDATA%\Beacon\dev-eval.json` = `{"page": "settings", "open": bool,
/// "js": "..."}` runs that JavaScript in the page, then the file is deleted. A page reports back
/// with `beacon.send("devLog", {...})`, which lands in beacon.log.
#[cfg(feature = "dev-harness")]
fn dev_eval() {
    let path = crate::logging::data_dir().join("dev-eval.json");
    let Ok(bytes) = std::fs::read(&path) else { return };
    let _ = std::fs::remove_file(&path);
    let Ok(v) = serde_json::from_slice::<Value>(crate::logging::strip_bom(&bytes)) else {
        log::warn!("dev-eval: not JSON");
        return;
    };
    let page = match v.get("page").and_then(|p| p.as_str()).unwrap_or("settings") {
        "viewer" => Page::Viewer,
        "pairing" => Page::Pairing,
        "picker" => Page::Picker,
        "welcome" => Page::Welcome,
        _ => Page::Settings,
    };
    if v.get("open").and_then(|o| o.as_bool()).unwrap_or(false) {
        web::open(page);
    }
    if let Some(js) = v.get("js").and_then(|j| j.as_str()) {
        web::eval(page, js);
    }
}

fn on_page_closed(page: Page) {
    match page {
        Page::Settings => {
            crate::keys::stop();
            register_hotkey();
            if let Some(ui) = UI.get() {
                ui.settings_rect.lock().unwrap().take();
            }
        }
        Page::Welcome => {
            settings::update(|s| s.onboarding_done = true);
        }
        Page::Viewer => crate::viewer::on_page_closed(),
        _ => {}
    }
}

unsafe extern "system" fn tray_proc(window: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_HOTKEY if wparam.0 as i32 == HOTKEY_ID => {
            // Like Beacon for Mac: in window mode back to the whole screen, otherwise the
            // window picker to choose a window to beam.
            if let Some(ui) = UI.get() {
                if crate::state::get().window.is_some() {
                    (ui.actions.select_window)(None);
                } else {
                    web::open(Page::Picker);
                }
            }
            LRESULT(0)
        }
        WM_TRAY => {
            let event = (lparam.0 & 0xFFFF) as u32;
            if event == WM_RBUTTONUP || event == WM_CONTEXTMENU || event == WM_LBUTTONUP {
                show_menu(window);
            }
            LRESULT(0)
        }
        WM_REFRESH => {
            update_tray_tip();
            push_settings_state(false);
            LRESULT(0)
        }
        WM_PAIRING => {
            open_pairing();
            LRESULT(0)
        }
        WM_PAIRING_DONE => {
            // Paired or given up: the window has done its job.
            web::close(Page::Pairing);
            push_settings_state(false);
            LRESULT(0)
        }
        WM_FEEDBACK_DONE => {
            let ok = UI.get().map(|u| *u.feedback_ok.lock().unwrap()).unwrap_or(false);
            web::post(Page::Settings, &json!({ "type": "feedbackResult", "ok": ok }));
            LRESULT(0)
        }
        WM_PAGE_OPS => {
            run_page_ops();
            LRESULT(0)
        }
        WM_OPEN_WELCOME => {
            web::open(Page::Welcome);
            LRESULT(0)
        }
        WM_OPEN_SETTINGS => {
            if wparam.0 == 9 {
                web::open(Page::Picker);
            } else if wparam.0 == 10 {
                crate::viewer::open_connect_window();
            } else {
                web::open(Page::Settings);
                let tab = ["general", "controls", "display", "devices"].get(wparam.0).copied().unwrap_or("general");
                web::post(Page::Settings, &json!({ "type": "tab", "tab": tab }));
            }
            LRESULT(0)
        }
        #[cfg(feature = "dev-harness")]
        WM_TIMER if wparam.0 == DEV_EVAL_TIMER => {
            dev_eval();
            LRESULT(0)
        }
        WM_SETTINGCHANGE => {
            web::theme_changed();
            DefWindowProcW(window, msg, wparam, lparam)
        }
        _ => DefWindowProcW(window, msg, wparam, lparam),
    }
}

/// Starts the UI thread: tray icon, hotkey and windows. Returns once the tray exists.
pub fn start(host: Arc<Host>, store: Arc<DpapiStore>, actions: UiActions) {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("beacon-ui".into())
        .spawn(move || unsafe {
            // WebView2 wants a single-threaded apartment on its thread.
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
            let instance = GetModuleHandleW(None).unwrap_or_default();
            let icon = LoadIconW(Some(instance.into()), PCWSTR(1 as _)).or_else(|_| LoadIconW(None, IDI_APPLICATION)).unwrap_or_default();
            let tray_class = WNDCLASSW { lpfnWndProc: Some(tray_proc), hInstance: instance.into(), lpszClassName: w!("BeaconTray"), ..Default::default() };
            RegisterClassW(&tray_class);
            web::register_class();
            let window = CreateWindowExW(Default::default(), w!("BeaconTray"), w!("Beacon"), WINDOW_STYLE(0), 0, 0, 0, 0, None, None, Some(instance.into()), None)
                .expect("tray window");
            let driver = crate::gamepad::available();
            let _ = UI.set(Ui {
                tray: Mutex::new(window.0 as isize),
                host,
                store,
                actions,
                sessions: Mutex::new(vec![]),
                code: Mutex::new(None),
                feedback_ok: Mutex::new(false),
                driver_installed: Mutex::new(driver),
                settings_rect: Mutex::new(None),
            });
            web::set_handlers(on_page_message, on_page_closed);

            let mut nid = NOTIFYICONDATAW {
                cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: window,
                uID: 1,
                uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
                uCallbackMessage: WM_TRAY,
                hIcon: icon,
                ..Default::default()
            };
            for (i, c) in "Beacon".encode_utf16().enumerate() {
                nid.szTip[i] = c;
            }
            if !Shell_NotifyIconW(NIM_ADD, &mut nid).as_bool() {
                log::warn!("could not add the notification-area icon");
            }
            register_hotkey();
            #[cfg(feature = "dev-harness")]
            SetTimer(Some(window), DEV_EVAL_TIMER, 500, None);
            let _ = tx.send(());
            if !settings::get().onboarding_done {
                let _ = PostMessageW(Some(window), WM_OPEN_WELCOME, WPARAM(0), LPARAM(0));
            }
            // A code requested before the loop started.
            if UI.get().map_or(false, |u| u.code.lock().unwrap().is_some()) {
                let _ = PostMessageW(Some(window), WM_PAIRING, WPARAM(0), LPARAM(0));
            }
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            std::process::exit(0);
        })
        .expect("UI thread");
    let _ = rx.recv();
}

/// Whether a host is set up (for code that runs before the UI).
#[allow(dead_code)]
pub fn host() -> Option<Arc<Host>> {
    UI.get().map(|u| u.host.clone())
}
