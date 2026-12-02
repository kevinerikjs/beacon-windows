//! The viewer's free tier (BEACON-VIEWER.md): 30 minutes of streaming a day, plus Beam's
//! first-stream trial (3 days unlimited from the first stream). Counted locally in
//! %APPDATA%\Beacon\viewer-usage.dat, sealed with DPAPI so it can't be edited by hand. The
//! only way around the count is `viewer_entitlement::is_unlocked()`.

use serde::{Deserialize, Serialize};
use std::sync::Mutex;

pub const DAILY_FREE_SECONDS: u64 = 30 * 60;
pub const TRIAL_SECONDS: u64 = 3 * 24 * 3600;
/// What the person reads when today's free time is gone.
pub const OUT_OF_TIME: &str = "Free streaming for today is used up. Beam Unlimited removes the limit.";
pub const UNLOCK_URL: &str = "https://beamscreen.app/buy";

#[derive(Serialize, Deserialize, Default, Clone)]
struct Usage {
    /// Unix seconds of the first stream ever (starts the trial).
    first_stream: Option<u64>,
    /// Local date the count is for, YYYY-MM-DD.
    day: String,
    seconds: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Allowance {
    /// Unlocked (`viewer_entitlement`): no limit.
    Unlocked,
    /// In the first-stream trial until this Unix time.
    Trial { until: u64 },
    /// Free tier: seconds left today.
    Free { left: u64 },
}

impl Allowance {
    pub fn can_stream(&self) -> bool {
        !matches!(self, Allowance::Free { left: 0 })
    }

    /// One line for the Connect window.
    pub fn text(&self) -> String {
        match self {
            Allowance::Unlocked => "Unlimited streaming".into(),
            Allowance::Trial { until } => {
                let days = until.saturating_sub(now()).div_ceil(24 * 3600);
                format!("Free trial: unlimited streaming for {days} more day{}", if days == 1 { "" } else { "s" })
            }
            Allowance::Free { left: 0 } => "Free streaming for today is used up".into(),
            Allowance::Free { left } => {
                let m = left.div_ceil(60);
                format!("Free: {m} minute{} of streaming left today", if m == 1 { "" } else { "s" })
            }
        }
    }
}

static STATE: Mutex<Option<Usage>> = Mutex::new(None);

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn today() -> String {
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    format!("{:04}-{:02}-{:02}", t.wYear, t.wMonth, t.wDay)
}

fn path() -> std::path::PathBuf {
    crate::logging::data_dir().join("viewer-usage.dat")
}

fn daily_limit() -> u64 {
    // Test builds can shorten the day to see the limit work.
    #[cfg(feature = "dev-harness")]
    if let Some(s) = std::env::var("BEACON_VIEWER_FREE_SECS").ok().and_then(|v| v.parse().ok()) {
        return s;
    }
    DAILY_FREE_SECONDS
}

fn load() -> Usage {
    match std::fs::read(path()) {
        Err(_) => Usage::default(),
        Ok(bytes) => match crate::store::unprotect(&bytes).and_then(|p| serde_json::from_slice::<Usage>(&p).ok()) {
            Some(u) => u,
            // Unreadable (edited, or copied from another account): the trial is over.
            None => Usage { first_stream: Some(0), day: today(), seconds: 0 },
        },
    }
}

fn save(u: &Usage) {
    if let Some(sealed) = serde_json::to_vec(u).ok().and_then(|j| crate::store::protect(&j)) {
        let tmp = path().with_extension("tmp");
        if std::fs::write(&tmp, sealed).is_ok() {
            let _ = std::fs::rename(&tmp, path());
        }
    }
}

fn with<R>(f: impl FnOnce(&mut Usage) -> R) -> R {
    let mut g = STATE.lock().unwrap();
    let u = g.get_or_insert_with(load);
    let day = today();
    if u.day != day {
        u.day = day;
        u.seconds = 0;
    }
    f(u)
}

pub fn allowance() -> Allowance {
    if crate::viewer_entitlement::is_unlocked() {
        return Allowance::Unlocked;
    }
    with(|u| {
        #[cfg(feature = "dev-harness")]
        let trial = std::env::var_os("BEACON_VIEWER_NO_TRIAL").is_none();
        #[cfg(not(feature = "dev-harness"))]
        let trial = true;
        match u.first_stream {
            Some(first) if trial && now() < first + TRIAL_SECONDS => Allowance::Trial { until: first + TRIAL_SECONDS },
            None if trial => Allowance::Trial { until: now() + TRIAL_SECONDS },
            _ => Allowance::Free { left: daily_limit().saturating_sub(u.seconds) },
        }
    })
}

/// A stream started: the trial starts with the first one.
pub fn stream_started() {
    with(|u| {
        if u.first_stream.is_none() {
            u.first_stream = Some(now());
            save(u);
            log::info!("viewer: first stream, the 3-day trial starts now");
        }
    });
}

/// Counts streamed seconds. Returns the allowance after them. Saved every 30 s and by `flush`.
pub fn add(seconds: u64) -> Allowance {
    with(|u| {
        u.seconds += seconds;
        if u.seconds % 30 < seconds {
            save(u);
        }
    });
    allowance()
}

pub fn flush() {
    with(|u| save(u));
}
