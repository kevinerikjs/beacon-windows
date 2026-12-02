//! The window list Beam shows in its window picker: visible, titled, top-level app windows,
//! not cloaked (other virtual desktops, suspended UWP), not tool windows, not Beacon's own.
//! Window ids are the HWND's low 32 bits; Windows handles fit in 32 bits.

use windows::core::BOOL;
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::System::Threading::{GetCurrentProcessId, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION};
use windows::Win32::UI::WindowsAndMessaging::*;

pub struct WindowInfo {
    pub id: u32,
    pub title: String,
    pub app: String,
}

pub fn hwnd_from_id(id: u32) -> HWND {
    // Handles are sign-extended 32-bit values.
    HWND(id as i32 as isize as *mut _)
}

pub fn id_of(hwnd: HWND) -> u32 {
    hwnd.0 as isize as u32
}

pub fn is_window(id: u32) -> bool {
    unsafe { IsWindow(Some(hwnd_from_id(id))).as_bool() }
}

pub fn title_of(hwnd: HWND) -> String {
    let mut buf = [0u16; 512];
    let n = unsafe { GetWindowTextW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

fn app_of(hwnd: HWND) -> String {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    let Ok(process) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }) else { return String::new() };
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    let ok = unsafe { QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, windows::core::PWSTR(buf.as_mut_ptr()), &mut len) };
    unsafe {
        let _ = CloseHandle(process);
    }
    if ok.is_err() {
        return String::new();
    }
    let path = String::from_utf16_lossy(&buf[..len as usize]);
    file_description(&path).unwrap_or_else(|| std::path::Path::new(&path).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default())
}

/// The name an app gives itself ("Notepad", "Google Chrome"), from its version resource.
fn file_description(path: &str) -> Option<String> {
    use windows::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};
    let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let size = GetFileVersionInfoSizeW(windows::core::PCWSTR(wide.as_ptr()), None);
        if size == 0 {
            return None;
        }
        let mut data = vec![0u8; size as usize];
        GetFileVersionInfoW(windows::core::PCWSTR(wide.as_ptr()), None, size, data.as_mut_ptr() as *mut _).ok()?;
        // The first language and code page the file lists.
        let mut ptr = std::ptr::null_mut();
        let mut len = 0u32;
        if !VerQueryValueW(data.as_ptr() as *const _, windows::core::w!("\\VarFileInfo\\Translation"), &mut ptr, &mut len).as_bool() || len < 4 {
            return None;
        }
        let lang = *(ptr as *const u16);
        let cp = *(ptr as *const u16).add(1);
        for key in ["FileDescription", "ProductName"] {
            let query: Vec<u16> = format!("\\StringFileInfo\\{lang:04x}{cp:04x}\\{key}").encode_utf16().chain(std::iter::once(0)).collect();
            let mut p = std::ptr::null_mut();
            let mut l = 0u32;
            if VerQueryValueW(data.as_ptr() as *const _, windows::core::PCWSTR(query.as_ptr()), &mut p, &mut l).as_bool() && l > 1 {
                let text = String::from_utf16_lossy(std::slice::from_raw_parts(p as *const u16, l as usize - 1)).trim().to_string();
                if !text.is_empty() {
                    return Some(text);
                }
            }
        }
        None
    }
}

fn pid_of(hwnd: HWND) -> u32 {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    pid
}

fn is_cloaked(hwnd: HWND) -> bool {
    let mut cloaked = 0u32;
    unsafe { DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut cloaked as *mut u32 as *mut _, 4).is_ok() && cloaked != 0 }
}

/// The window's visible bounds in screen pixels (without the invisible resize border),
/// which is what Windows.Graphics.Capture delivers.
pub fn bounds(id: u32) -> Option<(i32, i32, i32, i32)> {
    let mut r = RECT::default();
    let hwnd = hwnd_from_id(id);
    unsafe {
        if DwmGetWindowAttribute(hwnd, DWMWA_EXTENDED_FRAME_BOUNDS, &mut r as *mut RECT as *mut _, std::mem::size_of::<RECT>() as u32).is_err() {
            GetWindowRect(hwnd, &mut r).ok()?;
        }
    }
    (r.right > r.left && r.bottom > r.top).then(|| (r.left, r.top, r.right - r.left, r.bottom - r.top))
}

/// The window's bounds when what GDI sees there is the window itself: visible, not minimised
/// or cloaked, and on top at five points across it. Otherwise None, because a GDI copy of
/// that area would show other windows changing (the capture watchdog's stall check).
pub fn unobstructed_bounds(id: u32) -> Option<(i32, i32, i32, i32)> {
    let hwnd = hwnd_from_id(id);
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() || is_cloaked(hwnd) {
            return None;
        }
    }
    let (x, y, w, h) = bounds(id)?;
    let at = |fx: i32, fy: i32| windows::Win32::Foundation::POINT { x: x + w * fx / 10, y: y + h * fy / 10 };
    for p in [at(5, 5), at(2, 2), at(8, 2), at(2, 8), at(8, 8)] {
        let top = unsafe { GetAncestor(WindowFromPoint(p), GA_ROOT) };
        if top != hwnd {
            return None;
        }
    }
    Some((x, y, w, h))
}

unsafe extern "system" fn collect(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let out = &mut *(lparam.0 as *mut Vec<WindowInfo>);
    if !IsWindowVisible(hwnd).as_bool() {
        return true.into();
    }
    let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
    if ex & WS_EX_TOOLWINDOW.0 != 0 {
        return true.into();
    }
    if GetWindow(hwnd, GW_OWNER).map_or(false, |o| !o.is_invalid()) {
        return true.into();
    }
    if is_cloaked(hwnd) || pid_of(hwnd) == GetCurrentProcessId() {
        return true.into();
    }
    let title = title_of(hwnd);
    if title.trim().is_empty() || title == "Program Manager" {
        return true.into();
    }
    out.push(WindowInfo { id: id_of(hwnd), title, app: app_of(hwnd) });
    true.into()
}

pub fn list() -> Vec<WindowInfo> {
    let mut out: Vec<WindowInfo> = vec![];
    unsafe {
        let _ = EnumWindows(Some(collect), LPARAM(&mut out as *mut _ as isize));
    }
    out.sort_by(|a, b| a.app.to_lowercase().cmp(&b.app.to_lowercase()).then(a.title.cmp(&b.title)));
    out
}

/// Brings a window forward (restoring it when minimised), so clicks land on it.
pub fn raise(id: u32) {
    let hwnd = hwnd_from_id(id);
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        if GetForegroundWindow() != hwnd {
            let _ = SetForegroundWindow(hwnd);
        }
    }
}
