//! Beacon for Windows. See README.md. Windows only; on other systems it prints a note.

#[cfg(windows)]
mod app;
#[cfg(windows)]
mod audio;
#[cfg(windows)]
mod capture;
#[cfg(windows)]
mod discovery;
#[cfg(windows)]
mod input;
#[cfg(windows)]
mod logging;
#[cfg(windows)]
mod store;
#[cfg(windows)]
mod video;

#[cfg(windows)]
fn main() {
    app::run();
}

#[cfg(not(windows))]
fn main() {
    eprintln!("Beacon for Windows runs on Windows. For tests elsewhere use beacon-dev.");
}
