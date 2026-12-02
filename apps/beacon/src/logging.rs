//! A small logger: %APPDATA%\Beacon\beacon.log and stderr.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;

/// `%APPDATA%\Beacon`, or the package's LocalState folder in the Microsoft Store build
/// (package.rs): Windows would quietly move a packaged app's AppData writes to a private
/// copy that File Explorer can't open from "Log Files".
pub fn data_dir() -> PathBuf {
    let dir = crate::package::local_state().unwrap_or_else(|| {
        std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(".")).join("Beacon")
    });
    let _ = std::fs::create_dir_all(&dir);
    dir
}

struct Logger(Mutex<Option<File>>);

impl log::Log for Logger {
    fn enabled(&self, m: &log::Metadata) -> bool {
        m.level() <= log::Level::Info
    }
    fn log(&self, r: &log::Record) {
        if !self.enabled(r.metadata()) {
            return;
        }
        let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0);
        let line = format!("{secs:.3} {} {}: {}\n", r.level(), r.target(), r.args());
        eprint!("{line}");
        if let Some(f) = self.0.lock().unwrap().as_mut() {
            let _ = f.write_all(line.as_bytes());
        }
    }
    fn flush(&self) {}
}

pub fn init() {
    init_file("beacon.log");
}

/// Logs to another file in %APPDATA%\Beacon (the `--view` test hook uses viewer.log).
pub fn init_file(name: &str) {
    let file = OpenOptions::new().create(true).append(true).open(data_dir().join(name)).ok();
    let logger = Box::leak(Box::new(Logger(Mutex::new(file))));
    let _ = log::set_logger(logger);
    log::set_max_level(log::LevelFilter::Info);
}

/// Notepad and PowerShell 5 can save UTF-8 with a byte order mark, which serde_json rejects.
pub fn strip_bom(bytes: &[u8]) -> &[u8] {
    bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes)
}
