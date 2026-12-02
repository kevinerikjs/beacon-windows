//! Capture recovery (BEAM-151), Beacon for Mac's capture watchdog for Windows
//! (`StreamServer.startCaptureWatchdog`, `checkCaptureHealth`, `restartCapturePipeline`).
//!
//! Beacon for Mac restarts its capture pipeline after 15 s without a frame while clients are
//! connected. That rule can't be copied as is: Windows.Graphics.Capture delivers nothing at all
//! while the screen is still, so 15 s of silence on a still desktop is normal. The client side
//! can't tell either, because the encoder resends the last frame on a still screen (at least
//! every second, a keyframe every 2 s, `video.rs`), so a dead capture shows as a picture frozen
//! on its last frame, never as a silent stream. The watchdog reads the capture's own frame
//! counter, never what the encoder sent, and restarts only on evidence:
//!
//! - no capture running while a session is signed in (it failed to start, or a restart failed),
//! - the Direct3D 11 device was removed (GPU driver reset, TDR, sleep and wake on some drivers),
//! - capture itself failed (the capture item closed, frame errors),
//! - the captured window or display is gone (closed, unplugged, a Remote Desktop switch),
//! - a stall: no frame for 3 s, then a small GDI copy of the same screen area changed and still
//!   no frame came within 2 s. A still screen never changes the GDI copy, so it never restarts.
//!
//! A restart that works gets at least 5 s for its first frame. Until a frame arrives, further
//! restarts come 2, 4, 8, 16, then 30 s apart, so a capture that can't come back yet (the lock
//! screen, a display that is off) isn't restarted in a tight loop.
//!
//! Pure logic, no Windows calls: the tests run on any machine.

use std::time::{Duration, Instant};

/// How often the app checks.
pub const TICK: Duration = Duration::from_secs(1);
/// No frame for this long and the watchdog starts comparing GDI copies of the screen.
pub const PROBE_AFTER: Duration = Duration::from_secs(3);
/// The screen changed and still no frame after this long: the capture is stalled.
pub const CONFIRM: Duration = Duration::from_secs(2);
/// After a restart that worked, the new capture gets this long to deliver its first frame.
pub const SETTLE: Duration = Duration::from_secs(5);
/// The longest wait between restarts that bring no frame.
pub const MAX_BACKOFF: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    NoCapture,
    DeviceLost,
    CaptureFailed,
    TargetGone,
    Stalled,
}

impl Reason {
    pub fn describe(self) -> &'static str {
        match self {
            Reason::NoCapture => "no capture is running while a device is signed in",
            Reason::DeviceLost => "the Direct3D device was lost (GPU driver reset or sleep)",
            Reason::CaptureFailed => "screen capture failed",
            Reason::TargetGone => "the captured window or display is gone",
            Reason::Stalled => "the screen changed but capture delivered no frame",
        }
    }
}

/// The capture as the app sees it at one tick.
#[derive(Clone, Copy, Debug, Default)]
pub struct Snapshot {
    /// Signed-in sessions. With none the watchdog does nothing, like Beacon for Mac's.
    pub sessions: usize,
    /// A capture exists.
    pub running: bool,
    /// The newest frame's sequence number (never reused across captures).
    pub frame_seq: u64,
    /// Since the newest frame, or since the capture started when it has none yet.
    pub frame_age: Duration,
    pub device_lost: bool,
    pub failed: bool,
    pub target_gone: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Healthy,
    Restart(Reason),
    /// Frames are back after restarts; the value is the time since the first of them.
    Resumed(Duration),
}

pub struct Watchdog {
    /// (frame sequence, GDI fingerprint) once frames stopped for `PROBE_AFTER`.
    baseline: Option<(u64, u64)>,
    /// When the fingerprint first differed from the baseline with no new frame.
    moved_at: Option<Instant>,
    /// No restart before this.
    next_attempt: Option<Instant>,
    /// Restarts since the last frame.
    attempts: u32,
    /// When the first of those restarts happened.
    first_attempt: Option<Instant>,
    last_seq: u64,
}

impl Default for Watchdog {
    fn default() -> Self {
        Self::new()
    }
}

impl Watchdog {
    pub fn new() -> Self {
        Self { baseline: None, moved_at: None, next_attempt: None, attempts: 0, first_attempt: None, last_seq: 0 }
    }

    pub fn attempts(&self) -> u32 {
        self.attempts
    }

    /// One tick. `probe` returns a fingerprint of a small GDI copy of the captured screen area,
    /// or None when it can't be read or wouldn't prove anything (an occluded or minimised
    /// window). It runs only once frames have stopped for `PROBE_AFTER`.
    pub fn check(&mut self, now: Instant, s: &Snapshot, probe: impl FnOnce() -> Option<u64>) -> Verdict {
        if s.sessions == 0 {
            *self = Self::new();
            return Verdict::Healthy;
        }
        if s.running && s.frame_seq != self.last_seq {
            self.last_seq = s.frame_seq;
            self.baseline = None;
            self.moved_at = None;
            if self.attempts > 0 && !s.device_lost && !s.failed && !s.target_gone {
                let since = self.first_attempt.map(|t| now.saturating_duration_since(t)).unwrap_or_default();
                self.attempts = 0;
                self.first_attempt = None;
                self.next_attempt = None;
                return Verdict::Resumed(since);
            }
        }
        if self.next_attempt.is_some_and(|t| now < t) {
            return Verdict::Healthy;
        }
        let reason = if !s.running {
            Reason::NoCapture
        } else if s.device_lost {
            Reason::DeviceLost
        } else if s.failed {
            Reason::CaptureFailed
        } else if s.target_gone {
            Reason::TargetGone
        } else if self.stalled(now, s, probe) {
            Reason::Stalled
        } else {
            return Verdict::Healthy;
        };
        Verdict::Restart(reason)
    }

    fn stalled(&mut self, now: Instant, s: &Snapshot, probe: impl FnOnce() -> Option<u64>) -> bool {
        if s.frame_age < PROBE_AFTER {
            self.baseline = None;
            self.moved_at = None;
            return false;
        }
        // Can't tell this time: keep what was seen so far.
        let Some(print) = probe() else { return false };
        match self.baseline {
            Some((seq, base)) if seq == s.frame_seq => {
                if print != base || self.moved_at.is_some() {
                    let at = *self.moved_at.get_or_insert(now);
                    now.saturating_duration_since(at) >= CONFIRM
                } else {
                    false
                }
            }
            _ => {
                self.baseline = Some((s.frame_seq, print));
                self.moved_at = None;
                false
            }
        }
    }

    /// The app restarted capture (`ok`) or tried to and failed.
    pub fn restarted(&mut self, now: Instant, ok: bool) {
        self.attempts += 1;
        self.first_attempt.get_or_insert(now);
        self.baseline = None;
        self.moved_at = None;
        let backoff = Duration::from_secs(1u64 << self.attempts.min(5)).min(MAX_BACKOFF);
        self.next_attempt = Some(now + if ok { backoff.max(SETTLE) } else { backoff });
    }
}

/// Direct3D/DXGI errors that mean the device is gone and every object made on it with it:
/// DXGI_ERROR_DEVICE_REMOVED, _HUNG, _RESET and _DRIVER_INTERNAL_ERROR.
pub fn is_device_lost(hresult: i32) -> bool {
    matches!(hresult as u32, 0x887A_0005 | 0x887A_0006 | 0x887A_0007 | 0x887A_0020)
}

/// Frame errors in a row that count as a failed capture (one-off errors happen, for example
/// a frame that was already gone).
pub const ERRORS_IN_ROW: u32 = 10;

/// FNV-1a over the GDI copy: equal pictures, equal fingerprints.
pub fn fingerprint(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        h ^= *b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

#[cfg(test)]
mod tests {
    use super::*;

    fn live(seq: u64, age: u64) -> Snapshot {
        Snapshot { sessions: 1, running: true, frame_seq: seq, frame_age: Duration::from_secs(age), ..Default::default() }
    }

    fn secs(t0: Instant, s: u64) -> Instant {
        t0 + Duration::from_secs(s)
    }

    #[test]
    fn nothing_happens_without_sessions() {
        let mut w = Watchdog::new();
        let t0 = Instant::now();
        let s = Snapshot { sessions: 0, running: false, device_lost: true, ..Default::default() };
        assert_eq!(w.check(t0, &s, || panic!("no probe without sessions")), Verdict::Healthy);
    }

    #[test]
    fn a_still_screen_never_restarts() {
        // No frame for a minute, the GDI copy never changes.
        let mut w = Watchdog::new();
        let t0 = Instant::now();
        for t in 0..60 {
            assert_eq!(w.check(secs(t0, t), &live(7, t), || Some(42)), Verdict::Healthy, "at {t} s");
        }
    }

    #[test]
    fn no_probe_while_frames_flow() {
        let mut w = Watchdog::new();
        let t0 = Instant::now();
        for t in 0..20 {
            assert_eq!(w.check(secs(t0, t), &live(t + 1, 0), || panic!("probed while frames flow")), Verdict::Healthy);
        }
    }

    #[test]
    fn a_changed_screen_without_frames_restarts_after_the_confirm_time() {
        let mut w = Watchdog::new();
        let t0 = Instant::now();
        assert_eq!(w.check(secs(t0, 2), &live(5, 2), || Some(1)), Verdict::Healthy);
        assert_eq!(w.check(secs(t0, 3), &live(5, 3), || Some(1)), Verdict::Healthy); // baseline
        assert_eq!(w.check(secs(t0, 4), &live(5, 4), || Some(2)), Verdict::Healthy); // moved
        assert_eq!(w.check(secs(t0, 5), &live(5, 5), || Some(2)), Verdict::Healthy);
        assert_eq!(w.check(secs(t0, 6), &live(5, 6), || Some(2)), Verdict::Restart(Reason::Stalled));
    }

    #[test]
    fn a_frame_after_the_change_means_capture_is_alive() {
        let mut w = Watchdog::new();
        let t0 = Instant::now();
        w.check(secs(t0, 3), &live(5, 3), || Some(1));
        w.check(secs(t0, 4), &live(5, 4), || Some(2));
        // The frame for that change arrives: no restart, and the old evidence is gone.
        assert_eq!(w.check(secs(t0, 5), &live(6, 0), || Some(2)), Verdict::Healthy);
        assert_eq!(w.check(secs(t0, 6), &live(6, 1), || Some(2)), Verdict::Healthy);
        assert_eq!(w.check(secs(t0, 9), &live(6, 4), || Some(2)), Verdict::Healthy); // new baseline
        assert_eq!(w.check(secs(t0, 10), &live(6, 5), || Some(2)), Verdict::Healthy);
    }

    #[test]
    fn a_change_that_reverts_still_counts() {
        // A blinking caret: changed and back, and capture never delivered either.
        let mut w = Watchdog::new();
        let t0 = Instant::now();
        w.check(secs(t0, 3), &live(5, 3), || Some(1));
        w.check(secs(t0, 4), &live(5, 4), || Some(2));
        w.check(secs(t0, 5), &live(5, 5), || Some(1));
        assert_eq!(w.check(secs(t0, 6), &live(5, 6), || Some(1)), Verdict::Restart(Reason::Stalled));
    }

    #[test]
    fn an_unreadable_screen_is_not_evidence() {
        // The lock screen or an occluded window: the probe can't tell.
        let mut w = Watchdog::new();
        let t0 = Instant::now();
        for t in 0..60 {
            assert_eq!(w.check(secs(t0, t), &live(5, t), || None), Verdict::Healthy);
        }
    }

    #[test]
    fn device_loss_failure_and_a_gone_target_restart_at_once() {
        let t0 = Instant::now();
        for (s, reason) in [
            (Snapshot { device_lost: true, ..live(5, 0) }, Reason::DeviceLost),
            (Snapshot { failed: true, ..live(5, 0) }, Reason::CaptureFailed),
            (Snapshot { target_gone: true, ..live(5, 0) }, Reason::TargetGone),
            (Snapshot { running: false, ..live(0, 0) }, Reason::NoCapture),
        ] {
            let mut w = Watchdog::new();
            assert_eq!(w.check(t0, &s, || None), Verdict::Restart(reason));
        }
    }

    #[test]
    fn restarts_back_off_until_a_frame_arrives() {
        let mut w = Watchdog::new();
        let t0 = Instant::now();
        let none = Snapshot { running: false, ..live(0, 0) };
        // Starting keeps failing (the lock screen): 2, 4, 8, 16, 30, 30 s apart.
        let mut t = t0;
        let mut gaps = vec![];
        let mut last = t0;
        while gaps.len() < 6 {
            if let Verdict::Restart(Reason::NoCapture) = w.check(t, &none, || None) {
                if t != t0 {
                    gaps.push((t - last).as_secs());
                }
                last = t;
                w.restarted(t, false);
            }
            t += TICK;
        }
        assert_eq!(gaps, vec![2, 4, 8, 16, 30, 30]);
    }

    #[test]
    fn a_working_restart_gets_time_for_its_first_frame_then_resumes() {
        let mut w = Watchdog::new();
        let t0 = Instant::now();
        assert_eq!(w.check(t0, &Snapshot { device_lost: true, ..live(5, 0) }, || None), Verdict::Restart(Reason::DeviceLost));
        w.restarted(t0, true);
        // The new capture has no frame yet; even a changing screen waits for SETTLE.
        for t in 1..5 {
            assert_eq!(w.check(secs(t0, t), &live(5, t), || Some(t)), Verdict::Healthy);
        }
        assert_eq!(w.check(secs(t0, 5), &live(9, 0), || None), Verdict::Resumed(Duration::from_secs(5)));
        assert_eq!(w.attempts(), 0);
    }

    #[test]
    fn a_restart_that_brings_no_frame_backs_off_further() {
        let mut w = Watchdog::new();
        let t0 = Instant::now();
        w.check(t0, &Snapshot { failed: true, ..live(5, 0) }, || None);
        w.restarted(t0, true);
        assert_eq!(w.attempts(), 1);
        // Still nothing and the screen keeps changing: the next restart comes after SETTLE
        // plus the stall evidence, the one after that waits at least 8 s.
        let mut restarts = vec![];
        for t in 1..40 {
            if let Verdict::Restart(r) = w.check(secs(t0, t), &live(5, t), || Some(t)) {
                restarts.push((t, r));
                w.restarted(secs(t0, t), true);
            }
        }
        assert!(restarts.len() >= 2, "{restarts:?}");
        assert!(restarts.iter().all(|(_, r)| *r == Reason::Stalled));
        assert!(restarts[1].0 - restarts[0].0 >= 8, "{restarts:?}");
    }

    #[test]
    fn device_lost_codes() {
        assert!(is_device_lost(0x887A_0005u32 as i32));
        assert!(is_device_lost(0x887A_0007u32 as i32));
        assert!(!is_device_lost(0x8000_4005u32 as i32)); // E_FAIL
        assert!(!is_device_lost(0));
    }

    #[test]
    fn fingerprints_tell_pictures_apart() {
        assert_eq!(fingerprint(&[1, 2, 3]), fingerprint(&[1, 2, 3]));
        assert_ne!(fingerprint(&[1, 2, 3]), fingerprint(&[1, 2, 4]));
    }
}
