//! Beacon as a Microsoft Store app (MSIX, `packaging/`). The same beacon.exe runs packaged and
//! unpackaged; this module tells which, and does what differs:
//!
//! - Data lives in the package's own LocalState folder, a real folder that File Explorer can
//!   open ("Log Files"), and that Windows removes with the app.
//! - Launch at login is the package's StartupTask (`BeaconStartup` in AppxManifest.xml). The
//!   Run key doesn't work for a packaged app: its registry writes go to a private copy.
//! - Updates come from the Store, so Beacon never downloads one itself.

use std::path::PathBuf;
use std::sync::OnceLock;
use windows::core::PWSTR;
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::Storage::Packaging::Appx::GetCurrentPackageFamilyName;

/// The StartupTask's TaskId in AppxManifest.xml.
const STARTUP_TASK: &str = "BeaconStartup";

/// This package's family name, or None when Beacon runs without a package.
pub fn family_name() -> Option<&'static str> {
    static NAME: OnceLock<Option<String>> = OnceLock::new();
    NAME.get_or_init(|| unsafe {
        let mut len = 0u32;
        let _ = GetCurrentPackageFamilyName(&mut len, None);
        if len == 0 {
            return None; // APPMODEL_ERROR_NO_PACKAGE
        }
        let mut buf = vec![0u16; len as usize];
        if GetCurrentPackageFamilyName(&mut len, Some(PWSTR(buf.as_mut_ptr()))) != ERROR_SUCCESS {
            return None;
        }
        Some(String::from_utf16_lossy(&buf[..len.saturating_sub(1) as usize]))
    })
    .as_deref()
}

pub fn is_packaged() -> bool {
    family_name().is_some()
}

/// `%LOCALAPPDATA%\Packages\<family>\LocalState` when packaged.
pub fn local_state() -> Option<PathBuf> {
    let family = family_name()?;
    let base = std::env::var_os("LOCALAPPDATA")?;
    Some(PathBuf::from(base).join("Packages").join(family).join("LocalState"))
}

/// Runs a WinRT call on a thread of its own (an MTA), away from the UI thread's apartment.
fn off_ui<T: Send + 'static>(f: impl FnOnce() -> windows::core::Result<T> + Send + 'static) -> Option<T> {
    match std::thread::spawn(f).join() {
        Ok(Ok(v)) => Some(v),
        Ok(Err(e)) => {
            log::warn!("startup task: {e}");
            None
        }
        Err(_) => None,
    }
}

fn startup_task() -> windows::core::Result<windows::ApplicationModel::StartupTask> {
    windows::ApplicationModel::StartupTask::GetAsync(&windows::core::HSTRING::from(STARTUP_TASK))?.get()
}

/// The startup task as Settings shows it: (on, held off by Task Manager or policy).
pub fn startup_state() -> (bool, bool) {
    use windows::ApplicationModel::StartupTaskState as S;
    match off_ui(|| startup_task()?.State()) {
        Some(s) => (s == S::Enabled || s == S::EnabledByPolicy, s == S::DisabledByUser || s == S::DisabledByPolicy),
        None => (false, false),
    }
}

/// Turns the startup task on or off. Off in Task Manager's Startup apps stays off: only the
/// person can turn it back on there (StartupTaskState::DisabledByUser).
pub fn set_starts_at_login(on: bool) {
    use windows::ApplicationModel::StartupTaskState as S;
    let state = off_ui(move || {
        let task = startup_task()?;
        if on {
            task.RequestEnableAsync()?.get()
        } else {
            task.Disable()?;
            task.State()
        }
    });
    match state {
        Some(S::DisabledByUser) => log::warn!("launch at login is turned off in Task Manager's Startup apps; Beacon can't turn it on"),
        Some(S::DisabledByPolicy) => log::warn!("launch at login is turned off by policy"),
        Some(s) => log::info!("launch at login: {}", if s == S::Enabled || s == S::EnabledByPolicy { "on" } else { "off" }),
        None => {}
    }
}
