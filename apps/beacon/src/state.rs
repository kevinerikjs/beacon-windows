//! What is being streamed right now: the whole primary monitor or one window, and an
//! optional viewport lock (a crop, normalised to the source). Read by the encoder thread
//! (to crop) and by input (to map taps back to the screen).

use std::sync::Mutex;

#[derive(Clone, Copy, Default)]
pub struct CaptureState {
    /// Window id (see windows_list) in window mode.
    pub window: Option<u32>,
    /// Viewport lock: x, y, width, height in 0...1 of the source.
    pub crop: Option<[f64; 4]>,
}

pub static STATE: Mutex<CaptureState> = Mutex::new(CaptureState { window: None, crop: None });

/// The chosen display's device name, remembered in %APPDATA%\Beacon\display.txt.
static DISPLAY: Mutex<Option<String>> = Mutex::new(None);

fn display_file() -> std::path::PathBuf {
    crate::logging::data_dir().join("display.txt")
}

pub fn display_name() -> Option<String> {
    let mut d = DISPLAY.lock().unwrap();
    if d.is_none() {
        *d = std::fs::read_to_string(display_file()).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    }
    d.clone()
}

pub fn set_display_name(name: &str) {
    *DISPLAY.lock().unwrap() = Some(name.to_string());
    let _ = std::fs::write(display_file(), name);
}

pub fn get() -> CaptureState {
    *STATE.lock().unwrap()
}

pub fn set_window(window: Option<u32>) {
    let mut s = STATE.lock().unwrap();
    s.window = window;
    s.crop = None; // a lock belongs to the frame it was drawn on
}

pub fn set_crop(crop: Option<[f64; 4]>) {
    STATE.lock().unwrap().crop = crop.map(|[x, y, w, h]| {
        let w = w.clamp(0.05, 1.0);
        let h = h.clamp(0.05, 1.0);
        [x.clamp(0.0, 1.0 - w), y.clamp(0.0, 1.0 - h), w, h]
    });
}

/// The source rectangle in screen pixels: the window's bounds or the primary monitor.
pub fn source_rect() -> (i32, i32, i32, i32) {
    let s = get();
    s.window.and_then(crate::windows_list::bounds).unwrap_or_else(crate::capture::primary_monitor_rect)
}
