//! Beacon for Windows. See README.md. Windows only; on other systems it prints a note.

// No console window in release builds: Beacon lives in the notification area.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

#[cfg(windows)]
mod aac;
#[cfg(windows)]
mod anywhere;
#[cfg(windows)]
mod app;
#[cfg(windows)]
mod audio;
#[cfg(windows)]
mod capture;
// Capture recovery's decisions: pure logic, tested on any OS.
#[cfg_attr(not(windows), allow(dead_code))]
mod capture_watchdog;
#[cfg(windows)]
mod controls;
#[cfg(windows)]
mod discovery;
#[cfg(windows)]
mod gamepad;
// HID usages to Windows keys: pure data, tested on any OS.
#[allow(dead_code)]
mod hid;
#[cfg(windows)]
mod http;
#[cfg(windows)]
mod keys;
#[cfg(windows)]
mod input;
#[cfg(windows)]
mod logging;
#[cfg(windows)]
mod mf;
#[cfg(windows)]
mod package;
#[cfg(windows)]
mod power;
#[cfg(windows)]
mod purchases;
#[cfg(windows)]
mod settings;
#[cfg(windows)]
mod state;
#[cfg(windows)]
mod store;
#[cfg(windows)]
mod thumbs;
#[cfg(windows)]
mod ui;
#[cfg(windows)]
mod video;
#[cfg(windows)]
mod viewer;
#[cfg(windows)]
mod viewer_entitlement;
#[cfg(windows)]
mod web;
#[cfg(windows)]
mod windows_list;

#[cfg(windows)]
fn main() {
    app::run();
}

#[cfg(not(windows))]
fn main() {
    eprintln!("Beacon for Windows runs on Windows. For tests elsewhere use beacon-dev.");
}
