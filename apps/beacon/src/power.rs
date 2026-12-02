//! Wakes a sleeping display when a paired phone signs in and keeps it on while anyone is
//! streaming. With the display off, Windows stops composing the desktop and capture has
//! nothing to send, so the phone would sit on a black picture until someone touched the PC.

use std::collections::BTreeSet;
use std::sync::Mutex;

use windows::core::PWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Power::{
    PowerClearRequest, PowerCreateRequest, PowerRequestDisplayRequired, PowerRequestSystemRequired,
    PowerSetRequest, SetThreadExecutionState, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED,
};
use windows::Win32::System::Threading::{POWER_REQUEST_CONTEXT_SIMPLE_STRING, REASON_CONTEXT, REASON_CONTEXT_0};
use windows::Win32::UI::Input::KeyboardAndMouse::{SendInput, INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_MOVE, MOUSEINPUT};

struct State {
    sessions: BTreeSet<u64>,
    request: Option<isize>,
}

static STATE: Mutex<State> = Mutex::new(State { sessions: BTreeSet::new(), request: None });

/// A phone signed in: wake the display and keep it on until the last phone leaves.
pub fn session_started(id: u64) {
    wake_display();
    let mut s = STATE.lock().unwrap();
    s.sessions.insert(id);
    if s.request.is_none() {
        s.request = keep_awake();
    }
}

pub fn session_ended(id: u64) {
    let mut s = STATE.lock().unwrap();
    s.sessions.remove(&id);
    if s.sessions.is_empty() {
        if let Some(h) = s.request.take() {
            let h = HANDLE(h as *mut _);
            unsafe {
                let _ = PowerClearRequest(h, PowerRequestDisplayRequired);
                let _ = PowerClearRequest(h, PowerRequestSystemRequired);
                let _ = CloseHandle(h);
            }
        }
    }
}

/// Turns a display that idled off back on. Resetting the idle timer alone does not light a
/// display that is already off on every PC, so this also nudges the pointer one pixel and
/// back, which Windows treats as the user coming back.
fn wake_display() {
    unsafe {
        SetThreadExecutionState(ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED);
        let nudge = |dx: i32| INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 { mi: MOUSEINPUT { dx, dy: 0, mouseData: 0, dwFlags: MOUSEEVENTF_MOVE, time: 0, dwExtraInfo: 0 } },
        };
        let sent = SendInput(&[nudge(1), nudge(-1)], std::mem::size_of::<INPUT>() as i32);
        if sent != 2 {
            log::warn!("display wake: SendInput sent {sent} of 2 (lock screen or an elevated window)");
        }
    }
    log::info!("display wake requested for a signed-in phone");
}

fn keep_awake() -> Option<isize> {
    let mut reason: Vec<u16> = "Beam is streaming this screen".encode_utf16().chain(Some(0)).collect();
    let context = REASON_CONTEXT {
        Version: 0, // POWER_REQUEST_CONTEXT_VERSION
        Flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING,
        Reason: REASON_CONTEXT_0 { SimpleReasonString: PWSTR(reason.as_mut_ptr()) },
    };
    unsafe {
        match PowerCreateRequest(&context) {
            Ok(h) => {
                let _ = PowerSetRequest(h, PowerRequestDisplayRequired);
                let _ = PowerSetRequest(h, PowerRequestSystemRequired);
                Some(h.0 as isize)
            }
            Err(e) => {
                log::warn!("could not keep the display on while streaming: {e}");
                None
            }
        }
    }
}
