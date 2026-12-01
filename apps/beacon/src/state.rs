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
