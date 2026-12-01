//! The notification-area icon, its menu, and the pairing-code window. Runs the Win32 message
//! loop on the main thread; the host engine reaches it through `show_code` / `hide_code`,
//! which post messages to the tray window.

use crate::logging;
use crate::store::DpapiStore;
use beacon_host_core::Host;
use std::sync::{Arc, Mutex, OnceLock};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreateSolidBrush, DeleteObject, DrawTextW, EndPaint, FillRect, InvalidateRect, SelectObject,
    SetBkMode, SetTextColor, DT_CENTER, DT_SINGLELINE, DT_VCENTER, FW_NORMAL, FW_SEMIBOLD, HGDIOBJ, PAINTSTRUCT, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{
    RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_DWORD, RRF_RT_REG_SZ,
};
use windows::Win32::UI::Shell::{ShellExecuteW, Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW};
use windows::Win32::UI::WindowsAndMessaging::*;

const WM_TRAY: u32 = WM_APP + 1;
const WM_SHOW_CODE: u32 = WM_APP + 2;
const WM_HIDE_CODE: u32 = WM_APP + 3;
const ID_START_WITH_WINDOWS: usize = 10;
const ID_FORGET: usize = 11;
const ID_LOG: usize = 12;
const ID_QUIT: usize = 13;
const ID_EDIT_BUTTONS: usize = 14;
const ID_DISPLAY_BASE: usize = 100;
const ID_DEVICE_BASE: usize = 200;
const ID_WHOLE_SCREEN: usize = 15;
const ID_WINDOW_BASE: usize = 300;
const HOTKEY_ID: i32 = 1;

/// What the menu can ask the app to do.
pub struct UiActions {
    pub select_display: Box<dyn Fn(String) + Send + Sync>,
    pub forget_device: Box<dyn Fn(String) + Send + Sync>,
    /// Stream one window (Some) or the whole screen (None), as if a phone asked.
    pub select_window: Box<dyn Fn(Option<u32>) + Send + Sync>,
}
const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");

struct Ui {
    tray: Mutex<isize>,
    code_window: Mutex<isize>,
    code: Mutex<Option<(String, String)>>,
    host: Arc<Host>,
    store: Arc<DpapiStore>,
    actions: UiActions,
}

static UI: OnceLock<Ui> = OnceLock::new();

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn hwnd(v: isize) -> HWND {
    HWND(v as *mut _)
}

/// Called from any thread when a client starts pairing.
pub fn show_code(device_name: &str, code: &str) {
    if let Some(ui) = UI.get() {
        *ui.code.lock().unwrap() = Some((device_name.to_string(), code.to_string()));
        unsafe {
            let _ = PostMessageW(Some(hwnd(*ui.tray.lock().unwrap())), WM_SHOW_CODE, WPARAM(0), LPARAM(0));
        }
    }
}

pub fn hide_code() {
    if let Some(ui) = UI.get() {
        *ui.code.lock().unwrap() = None;
        unsafe {
            let _ = PostMessageW(Some(hwnd(*ui.tray.lock().unwrap())), WM_HIDE_CODE, WPARAM(0), LPARAM(0));
        }
    }
}

fn dark_mode() -> bool {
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

fn starts_with_windows() -> bool {
    let mut size = 0u32;
    unsafe { RegGetValueW(HKEY_CURRENT_USER, RUN_KEY, w!("Beacon"), RRF_RT_REG_SZ, None, None, Some(&mut size)).is_ok() }
}

fn set_start_with_windows(on: bool) {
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

fn show_menu(window: HWND) {
    let Some(ui) = UI.get() else { return };
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let n = ui.host.signed_in_count();
        let status = match n {
            0 => "Beacon: waiting for Beam".to_string(),
            1 => "Beacon: streaming to 1 device".to_string(),
            n => format!("Beacon: streaming to {n} devices"),
        };
        let status_w = wide(&status);
        let _ = AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, PCWSTR(status_w.as_ptr()));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let check = if starts_with_windows() { MF_CHECKED } else { MF_UNCHECKED };
        let _ = AppendMenuW(menu, MF_STRING | check, ID_START_WITH_WINDOWS, w!("Start with Windows"));
        // Stream: the whole screen or one window, chosen here like Beacon for Mac's menu.
        let windows = crate::windows_list::list();
        let current = crate::state::get().window;
        if let Ok(sub) = CreatePopupMenu() {
            let check = if current.is_none() { MF_CHECKED } else { MF_UNCHECKED };
            let _ = AppendMenuW(sub, MF_STRING | check, ID_WHOLE_SCREEN, w!("Whole screen"));
            let _ = AppendMenuW(sub, MF_SEPARATOR, 0, PCWSTR::null());
            for (i, win) in windows.iter().take(20).enumerate() {
                let title: String = win.title.chars().take(48).collect();
                let label = wide(&if win.app.is_empty() { title } else { format!("{} \u{00B7} {}", win.app, title) });
                let check = if current == Some(win.id) { MF_CHECKED } else { MF_UNCHECKED };
                let _ = AppendMenuW(sub, MF_STRING | check, ID_WINDOW_BASE + i, PCWSTR(label.as_ptr()));
            }
            let _ = AppendMenuW(menu, MF_POPUP, sub.0 as usize, w!("Stream (Ctrl+Alt+Shift+B: front window)"));
        }
        // Display: which screen to stream.
        let monitors = crate::capture::monitors();
        let chosen = crate::capture::selected_monitor().map(|m| m.name);
        if let Ok(sub) = CreatePopupMenu() {
            for (i, m) in monitors.iter().enumerate() {
                let label = wide(&format!("{} ({}x{}){}", m.name.trim_start_matches("\\\\.\\"), m.rect.2, m.rect.3, if m.primary { ", main" } else { "" }));
                let check = if Some(&m.name) == chosen.as_ref() { MF_CHECKED } else { MF_UNCHECKED };
                let _ = AppendMenuW(sub, MF_STRING | check, ID_DISPLAY_BASE + i, PCWSTR(label.as_ptr()));
            }
            let _ = AppendMenuW(menu, MF_POPUP, sub.0 as usize, w!("Display"));
        }
        // Paired devices, each one forgettable.
        let devices = ui.store.devices();
        if let Ok(sub) = CreatePopupMenu() {
            for (i, (_, name)) in devices.iter().enumerate() {
                let label = wide(&format!("Forget {name}…"));
                let _ = AppendMenuW(sub, MF_STRING, ID_DEVICE_BASE + i, PCWSTR(label.as_ptr()));
            }
            if !devices.is_empty() {
                let _ = AppendMenuW(sub, MF_SEPARATOR, 0, PCWSTR::null());
            }
            let forget_flags = if devices.is_empty() { MF_STRING | MF_GRAYED } else { MF_STRING };
            let _ = AppendMenuW(sub, forget_flags, ID_FORGET, w!("Forget all…"));
            let flags = if devices.is_empty() { MF_POPUP | MF_GRAYED } else { MF_POPUP };
            let _ = AppendMenuW(menu, flags, sub.0 as usize, w!("Paired devices"));
        }
        let _ = AppendMenuW(menu, MF_STRING, ID_EDIT_BUTTONS, w!("Edit phone buttons…"));
        let _ = AppendMenuW(menu, MF_STRING, ID_LOG, w!("Open log"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, ID_QUIT, w!("Quit"));
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(window);
        let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, pt.x, pt.y, Some(0), window, None);
        let _ = DestroyMenu(menu);
        match cmd.0 as usize {
            ID_START_WITH_WINDOWS => set_start_with_windows(!starts_with_windows()),
            ID_FORGET => {
                let answer = MessageBoxW(
                    Some(window),
                    w!("Forget every paired iPhone, iPad and Apple TV? They will need a new code to connect."),
                    w!("Beacon"),
                    MB_YESNO | MB_ICONWARNING,
                );
                if answer == IDYES {
                    for (device_id, _) in ui.store.devices() {
                        (ui.actions.forget_device)(device_id);
                    }
                    log::info!("forgot every paired device from the menu");
                }
            }
            ID_WHOLE_SCREEN => (ui.actions.select_window)(None),
            id if (ID_WINDOW_BASE..ID_WINDOW_BASE + 20).contains(&id) => {
                if let Some(win) = windows.get(id - ID_WINDOW_BASE) {
                    (ui.actions.select_window)(Some(win.id));
                }
            }
            ID_EDIT_BUTTONS => {
                crate::controls::load(); // writes the file the first time
                let path = wide(&crate::controls::path().display().to_string());
                ShellExecuteW(None, w!("open"), w!("notepad.exe"), PCWSTR(path.as_ptr()), None, SW_SHOWNORMAL);
            }
            id if (ID_DISPLAY_BASE..ID_DISPLAY_BASE + 50).contains(&id) => {
                if let Some(m) = monitors.get(id - ID_DISPLAY_BASE) {
                    (ui.actions.select_display)(m.name.clone());
                }
            }
            id if (ID_DEVICE_BASE..ID_DEVICE_BASE + 100).contains(&id) => {
                if let Some((device_id, name)) = devices.get(id - ID_DEVICE_BASE) {
                    let text = wide(&format!("Forget {name}? It will need a new code to connect."));
                    if MessageBoxW(Some(window), PCWSTR(text.as_ptr()), w!("Beacon"), MB_YESNO | MB_ICONWARNING) == IDYES {
                        (ui.actions.forget_device)(device_id.clone());
                    }
                }
            }
            ID_LOG => {
                let path = wide(&logging::data_dir().join("beacon.log").display().to_string());
                ShellExecuteW(None, w!("open"), PCWSTR(path.as_ptr()), None, None, SW_SHOWNORMAL);
            }
            ID_QUIT => {
                remove_tray_icon(window);
                std::process::exit(0);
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

fn open_code_window() {
    let Some(ui) = UI.get() else { return };
    let existing = *ui.code_window.lock().unwrap();
    if existing != 0 {
        unsafe {
            let _ = InvalidateRect(Some(hwnd(existing)), None, true);
        }
        return;
    }
    unsafe {
        let instance = GetModuleHandleW(None).unwrap_or_default();
        let (w, h) = (420, 240);
        let x = (GetSystemMetrics(SM_CXSCREEN) - w) / 2;
        let y = (GetSystemMetrics(SM_CYSCREEN) - h) / 2;
        if let Ok(win) = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            w!("BeaconCode"),
            w!("Pair with Beam"),
            WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE,
            x,
            y,
            w,
            h,
            None,
            None,
            Some(instance.into()),
            None,
        ) {
            *ui.code_window.lock().unwrap() = win.0 as isize;
            let _ = SetForegroundWindow(win);
        }
    }
}

fn close_code_window() {
    let Some(ui) = UI.get() else { return };
    let mut slot = ui.code_window.lock().unwrap();
    if *slot != 0 {
        unsafe {
            let _ = DestroyWindow(hwnd(*slot));
        }
        *slot = 0;
    }
}

fn paint_code(window: HWND) {
    let Some(ui) = UI.get() else { return };
    let (name, code) = ui.code.lock().unwrap().clone().unwrap_or_default();
    let dark = dark_mode();
    let (bg, fg, dim) = if dark { (0x00202020u32, 0x00FFFFFFu32, 0x00B0B0B0u32) } else { (0x00F3F3F3, 0x001A1A1A, 0x00606060) };
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let dc = BeginPaint(window, &mut ps);
        let mut rect = RECT::default();
        let _ = GetClientRect(window, &mut rect);
        let brush = CreateSolidBrush(COLORREF(bg));
        FillRect(dc, &rect, brush);
        let _ = DeleteObject(HGDIOBJ(brush.0));
        SetBkMode(dc, TRANSPARENT);

        let small = CreateFontW(20, 0, 0, 0, FW_NORMAL.0 as i32, 0, 0, 0, Default::default(), Default::default(), Default::default(), Default::default(), Default::default(), w!("Segoe UI"));
        let big = CreateFontW(64, 0, 0, 0, FW_SEMIBOLD.0 as i32, 0, 0, 0, Default::default(), Default::default(), Default::default(), Default::default(), Default::default(), w!("Segoe UI"));

        let old = SelectObject(dc, HGDIOBJ(small.0));
        SetTextColor(dc, COLORREF(dim));
        let mut top = RECT { left: 16, top: 20, right: rect.right - 16, bottom: 60 };
        let mut line = wide(&format!("Type this code on {name}"));
        let len = line.len() - 1;
        DrawTextW(dc, &mut line[..len], &mut top, DT_CENTER | DT_SINGLELINE | DT_VCENTER);

        SelectObject(dc, HGDIOBJ(big.0));
        SetTextColor(dc, COLORREF(fg));
        let spaced: String = if code.len() == 6 { format!("{} {}", &code[..3], &code[3..]) } else { code.clone() };
        let mut digits = wide(&spaced);
        let len = digits.len() - 1;
        let mut mid = RECT { left: 0, top: 60, right: rect.right, bottom: rect.bottom - 30 };
        DrawTextW(dc, &mut digits[..len], &mut mid, DT_CENTER | DT_SINGLELINE | DT_VCENTER);

        SelectObject(dc, old);
        let _ = DeleteObject(HGDIOBJ(small.0));
        let _ = DeleteObject(HGDIOBJ(big.0));
        let _ = EndPaint(window, &ps);
    }
}

unsafe extern "system" fn tray_proc(window: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_HOTKEY if wparam.0 as i32 == HOTKEY_ID => {
            // Toggle: stream the front window, or back to the whole screen.
            if let Some(ui) = UI.get() {
                let front = crate::windows_list::id_of(GetForegroundWindow());
                let target = if crate::state::get().window == Some(front) { None } else { Some(front) };
                (ui.actions.select_window)(target);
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
        WM_SHOW_CODE => {
            open_code_window();
            LRESULT(0)
        }
        WM_HIDE_CODE => {
            close_code_window();
            LRESULT(0)
        }
        _ => DefWindowProcW(window, msg, wparam, lparam),
    }
}

unsafe extern "system" fn code_proc(window: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => {
            paint_code(window);
            LRESULT(0)
        }
        WM_CLOSE => {
            // Closing the window only hides it; pairing continues until the client gives up.
            if let Some(ui) = UI.get() {
                *ui.code_window.lock().unwrap() = 0;
            }
            let _ = DestroyWindow(window);
            LRESULT(0)
        }
        _ => DefWindowProcW(window, msg, wparam, lparam),
    }
}

/// Creates the tray icon and runs the message loop. Does not return.
pub fn run(host: Arc<Host>, store: Arc<DpapiStore>, actions: UiActions) -> ! {
    unsafe {
        let instance = GetModuleHandleW(None).unwrap_or_default();
        let icon = LoadIconW(Some(instance.into()), PCWSTR(1 as _)).or_else(|_| LoadIconW(None, IDI_APPLICATION)).unwrap_or_default();
        let cursor = LoadCursorW(None, IDC_ARROW).unwrap_or_default();
        let tray_class = WNDCLASSW { lpfnWndProc: Some(tray_proc), hInstance: instance.into(), lpszClassName: w!("BeaconTray"), ..Default::default() };
        let code_class = WNDCLASSW { lpfnWndProc: Some(code_proc), hInstance: instance.into(), lpszClassName: w!("BeaconCode"), hCursor: cursor, hIcon: icon, ..Default::default() };
        RegisterClassW(&tray_class);
        RegisterClassW(&code_class);
        let window = CreateWindowExW(Default::default(), w!("BeaconTray"), w!("Beacon"), WINDOW_STYLE(0), 0, 0, 0, 0, None, None, Some(instance.into()), None)
            .expect("tray window");
        let _ = UI.set(Ui { tray: Mutex::new(window.0 as isize), code_window: Mutex::new(0), code: Mutex::new(None), host, store, actions });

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
        // The Mac's global hotkey has a Windows twin: Ctrl+Alt+Shift+B.
        if windows::Win32::UI::Input::KeyboardAndMouse::RegisterHotKey(
            Some(window),
            HOTKEY_ID,
            windows::Win32::UI::Input::KeyboardAndMouse::MOD_CONTROL | windows::Win32::UI::Input::KeyboardAndMouse::MOD_ALT | windows::Win32::UI::Input::KeyboardAndMouse::MOD_SHIFT | windows::Win32::UI::Input::KeyboardAndMouse::MOD_NOREPEAT,
            'B' as u32,
        )
        .is_err()
        {
            log::warn!("Ctrl+Alt+Shift+B is taken by another app; the hotkey is off");
        }
        if !Shell_NotifyIconW(NIM_ADD, &mut nid).as_bool() {
            log::warn!("could not add the notification-area icon");
        }
        // A code that was requested before the loop started.
        if UI.get().map_or(false, |u| u.code.lock().unwrap().is_some()) {
            open_code_window();
        }
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    std::process::exit(0)
}
