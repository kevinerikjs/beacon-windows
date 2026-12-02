//! Encoder thread: takes the latest captured frame at the preset's frame rate, scales it into
//! the preset's size (keeping the screen's shape, no letterbox), converts BGRA to I420 and
//! encodes H.264. Parameter sets go out as `.parameterSets`, the rest as video.
//!
//! The encoder is Media Foundation (`mf.rs`): hardware when the PC has one, else Windows'
//! own software H.264 encoder. openh264 is only a fallback for test builds
//! (`--features openh264`): built from source it is not covered by Cisco's patent licence.

use crate::capture::{Frame, Latest};
use crate::mf::MfEncoder;
use beacon_host_core::phoros_wire::packet::VideoCodec;
use beacon_host_core::Host;
#[cfg(feature = "openh264")]
use openh264::encoder::{Encoder, EncoderConfig, FrameRate};
#[cfg(feature = "openh264")]
use openh264::formats::YUVBuffer;
#[cfg(feature = "openh264")]
use openh264::OpenH264API;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub struct VideoControl {
    pub preset: Mutex<String>,
    pub restart: AtomicBool,
    pub keyframe: AtomicBool,
    pub running: AtomicBool,
    /// bitrate_cap_request in bits per second; 0 means none.
    pub bitrate_cap: std::sync::atomic::AtomicU64,
    /// Smoothed quality_feedback (0...1) for the "auto" ladder.
    pub feedback: Mutex<Option<f64>>,
}

impl VideoControl {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            preset: Mutex::new("1080p30".into()),
            restart: AtomicBool::new(true),
            keyframe: AtomicBool::new(true),
            running: AtomicBool::new(true),
            bitrate_cap: Default::default(),
            feedback: Mutex::new(None),
        })
    }

    /// A client's quality_feedback.
    pub fn report_quality(&self, q: f64) {
        let mut f = self.feedback.lock().unwrap();
        *f = Some(match *f {
            Some(prev) => prev * 0.7 + q.clamp(0.0, 1.0) * 0.3,
            None => q.clamp(0.0, 1.0),
        });
    }
}

/// "auto": 360p to 1080p60, like Beacon for Mac's ladder. Steps down after 2 s of poor
/// playback feedback, up after 6 s of good.
struct Ladder {
    tier: usize,
    since: Instant,
}

const LADDER: [&str; 6] = ["360p30", "480p30", "720p30", "720p60", "1080p30", "1080p60"];

impl Ladder {
    fn new() -> Self {
        Self { tier: 2, since: Instant::now() }
    }

    /// The tier after this feedback; changes at most every 2 s.
    fn step(&mut self, feedback: Option<f64>) -> &'static str {
        if let Some(q) = feedback {
            let held = self.since.elapsed();
            if q < 0.6 && held > Duration::from_secs(2) && self.tier > 0 {
                self.tier -= 1;
                self.since = Instant::now();
            } else if q > 0.9 && held > Duration::from_secs(6) && self.tier + 1 < LADDER.len() {
                self.tier += 1;
                self.since = Instant::now();
            }
        }
        LADDER[self.tier]
    }
}

/// (long edge, fps) for a preset; long edge 0 means the screen's own size.
fn preset_target(preset: &str) -> (usize, f64) {
    match preset {
        "360p30" => (640, 30.0),
        "480p30" => (854, 30.0),
        "720p30" => (1280, 30.0),
        "720p60" => (1280, 60.0),
        "1080p60" => (1920, 60.0),
        "1440p30" => (2560, 30.0),
        "1440p60" => (2560, 60.0),
        "2160p30" => (3840, 30.0),
        "2160p60" => (3840, 60.0),
        "native30" => (0, 30.0),
        "native60" => (0, 60.0),
        _ => (1920, 30.0), // 1080p30 and auto
    }
}

/// Beam Anywhere: a stream capped at 5 Mbps or less (relay throttle, or v1 through the relay)
/// uses 720p-class settings rather than squeezing a bigger picture into the cap.
fn relay_preset(preset: &str, relay_cap: u64) -> String {
    let (edge, fps) = preset_target(preset);
    if relay_cap == 0 || relay_cap > 5_000_000 || (edge != 0 && edge <= 1280) {
        return preset.to_string();
    }
    if fps > 30.0 { "720p60".into() } else { "720p30".into() }
}

/// Output size for a source of `sw` x `sh`: long edge capped by the preset and the source,
/// the screen's aspect kept, both sides even multiples of 16 (encoders prefer them).
pub fn frame_size(sw: usize, sh: usize, preset: &str) -> (usize, usize) {
    let (target, _) = preset_target(preset);
    let long = sw.max(sh);
    let cap = if target == 0 { long } else { target.min(long) };
    let scale = cap as f64 / long as f64;
    let snap = |v: f64| ((v / 16.0).round() as usize * 16).max(64);
    (snap(sw as f64 * scale), snap(sh as f64 * scale))
}

/// The viewport-locked part of a frame (x, y, width, height in 0...1), as its own frame.
fn crop(frame: &Frame, c: [f64; 4]) -> Frame {
    let (fw, fh) = (frame.width, frame.height);
    let x0 = ((c[0] * fw as f64) as usize).min(fw.saturating_sub(16));
    let y0 = ((c[1] * fh as f64) as usize).min(fh.saturating_sub(16));
    let w = ((c[2] * fw as f64) as usize).clamp(16, fw - x0);
    let h = ((c[3] * fh as f64) as usize).clamp(16, fh - y0);
    let mut out = vec![0u8; w * h * 4];
    for row in 0..h {
        let src = ((y0 + row) * fw + x0) * 4;
        out[row * w * 4..(row + 1) * w * 4].copy_from_slice(&frame.bgra[src..src + w * 4]);
    }
    Frame { width: w, height: h, bgra: std::sync::Arc::new(out), sequence: frame.sequence }
}

/// BGRA (any size) to I420 at `dw` x `dh`, nearest-neighbour scaling.
fn bgra_to_i420(f: &Frame, dw: usize, dh: usize) -> Vec<u8> {
    let (sw, sh) = (f.width, f.height);
    let src = &f.bgra;
    let mut out = vec![0u8; dw * dh * 3 / 2];
    let (y_plane, uv) = out.split_at_mut(dw * dh);
    let (u_plane, v_plane) = uv.split_at_mut(dw * dh / 4);
    let xs: Vec<usize> = (0..dw).map(|x| x * sw / dw).collect();
    for y in 0..dh {
        let sy = y * sh / dh;
        let row = &src[sy * sw * 4..(sy + 1) * sw * 4];
        for x in 0..dw {
            let p = &row[xs[x] * 4..xs[x] * 4 + 3];
            let (b, g, r) = (p[0] as i32, p[1] as i32, p[2] as i32);
            y_plane[y * dw + x] = (((66 * r + 129 * g + 25 * b + 128) >> 8) + 16).clamp(0, 255) as u8;
            if y % 2 == 0 && x % 2 == 0 {
                let i = (y / 2) * (dw / 2) + x / 2;
                u_plane[i] = (((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128).clamp(0, 255) as u8;
                v_plane[i] = (((112 * r - 94 * g - 18 * b + 128) >> 8) + 128).clamp(0, 255) as u8;
            }
        }
    }
    out
}

/// BGRA (any size) to NV12 at `dw` x `dh`: the I420 planes with U and V interleaved.
fn bgra_to_nv12(f: &Frame, dw: usize, dh: usize) -> Vec<u8> {
    let i420 = bgra_to_i420(f, dw, dh);
    let (y, rest) = i420.split_at(dw * dh);
    let (u, v) = rest.split_at(dw * dh / 4);
    let mut out = Vec::with_capacity(i420.len());
    out.extend_from_slice(y);
    for i in 0..u.len() {
        out.push(u[i]);
        out.push(v[i]);
    }
    out
}

/// Bits per second for a frame size and rate, close to Beacon for Mac's presets.
fn bitrate(w: usize, h: usize, fps: f64) -> u32 {
    let pixels_per_sec = (w * h) as f64 * fps;
    // ~0.1 bit per pixel at 30 fps 1080p (6 Mbps), capped for 4K60.
    ((pixels_per_sec * 0.1).clamp(2_000_000.0, 40_000_000.0)) as u32
}

enum Engine {
    Mf(MfEncoder),
    #[cfg(feature = "openh264")]
    OpenH264(Encoder),
}

fn start_engine(w: usize, h: usize, fps: f64, cap: u64, hevc: bool) -> Option<Engine> {
    let mut rate = bitrate(w, h, fps);
    if cap > 0 {
        rate = rate.min(cap.max(250_000) as u32);
    }
    match MfEncoder::new(w as u32, h as u32, fps as u32, rate, hevc) {
        Ok(e) => {
            log::info!("encoder: {} ({})", e.name, if e.hardware { "hardware" } else { "software" });
            return Some(Engine::Mf(e));
        }
        Err(e) => log::error!("Media Foundation H.264 encoder unavailable: {e}"),
    }
    #[cfg(feature = "openh264")]
    {
        let config = EncoderConfig::new().max_frame_rate(FrameRate::from_hz(fps as f32));
        if let Ok(e) = Encoder::with_api_config(OpenH264API::from_source(), config) {
            log::warn!("encoder: openh264 (test builds only)");
            return Some(Engine::OpenH264(e));
        }
    }
    None
}

fn nal_units(annex_b: &[u8]) -> Vec<&[u8]> {
    let mut starts = vec![];
    let mut i = 0;
    while i + 3 <= annex_b.len() {
        if annex_b[i] == 0 && annex_b[i + 1] == 0 && annex_b[i + 2] == 1 {
            starts.push(if i > 0 && annex_b[i - 1] == 0 { i - 1 } else { i });
            i += 3;
        } else {
            i += 1;
        }
    }
    starts.iter().enumerate().map(|(k, &s)| &annex_b[s..starts.get(k + 1).copied().unwrap_or(annex_b.len())]).collect()
}

/// HEVC: VPS 32, SPS 33, PPS 34; 16-21 are random-access (keyframe) pictures.
fn hevc_nal_type(nal: &[u8]) -> u8 {
    let off = if nal.len() > 3 && nal[2] == 1 { 3 } else { 4 };
    nal.get(off).map_or(0, |b| (b >> 1) & 0x3F)
}

fn nal_type(nal: &[u8]) -> u8 {
    let off = if nal.len() > 3 && nal[2] == 1 { 3 } else { 4 };
    nal.get(off).map_or(0, |b| b & 0x1F)
}

pub fn run(host: Arc<Host>, latest: Arc<Latest>, control: Arc<VideoControl>) {
    let mut encoder: Option<Engine> = None;
    let (mut size, mut src_size) = ((0usize, 0usize), (0usize, 0usize));
    let mut fps = 30.0;
    let mut last_seq = 0u64;
    let mut last_lock: Option<[f64; 4]> = None;
    let mut ladder = Ladder::new();
    let mut active_preset = String::new();
    let mut active_cap = 0u64;
    let mut active_relay_cap = 0u64;
    let hevc_ok = MfEncoder::hevc_available();
    let mut codec = VideoCodec::H264;
    let mut last_ps: Vec<u8> = vec![];
    let mut frame_number = 0u32;
    let mut last_sent = Instant::now() - Duration::from_secs(10);
    let mut last_key = Instant::now() - Duration::from_secs(10);
    let mut next = Instant::now();
    while control.running.load(Ordering::Relaxed) {
        next += Duration::from_secs_f64(1.0 / fps);
        match next.checked_duration_since(Instant::now()) {
            Some(wait) => std::thread::sleep(wait),
            None => next = Instant::now(),
        }
        if host.signed_in_count() == 0 {
            continue;
        }
        let Some(frame) = latest.frame.lock().unwrap().clone() else { continue };
        let lock = crate::state::get().crop;
        let frame = match lock {
            Some(c) => crop(&frame, c),
            None => frame,
        };
        if lock != last_lock {
            last_lock = lock;
            control.keyframe.store(true, Ordering::SeqCst);
        }
        let chosen = control.preset.lock().unwrap().clone();
        let preset = if chosen == "auto" { ladder.step(*control.feedback.lock().unwrap()).to_string() } else { chosen.clone() };
        // One encoder feeds every client, so a Beam Anywhere session on a relayed path (or on
        // v1 through the relay) caps the stream for as long as it is relayed.
        let relay_cap = host.relay_bitrate_cap();
        if relay_cap != active_relay_cap {
            if relay_cap == 0 {
                log::info!("Beam Anywhere relay cap lifted");
            } else {
                log::info!("Beam Anywhere relay cap {} kbps", relay_cap / 1000);
            }
            active_relay_cap = relay_cap;
        }
        let preset = relay_preset(&preset, relay_cap);
        let cap = beacon_host_core::min_cap(control.bitrate_cap.load(Ordering::Relaxed), relay_cap);
        let wanted_codec = if hevc_ok { host.shared_video_codec() } else { VideoCodec::H264 };
        if wanted_codec != codec {
            log::info!("video codec -> {}", wanted_codec.wire_name());
            codec = wanted_codec;
            control.restart.store(true, Ordering::SeqCst);
        }
        // Restart only when what the encoder does changes: a cap at or above the preset's own
        // bitrate (8 Mbps over a 6 Mbps stream) changes nothing, and each restart costs a keyframe.
        let natural = {
            let (w, h) = frame_size(frame.width, frame.height, &preset);
            bitrate(w, h, preset_target(&preset).1) as u64
        };
        let cap = if cap >= natural { 0 } else { cap };
        if preset != active_preset || cap != active_cap {
            if chosen == "auto" && !active_preset.is_empty() && preset != active_preset {
                log::info!("auto quality: {active_preset} -> {preset}");
            }
            active_preset = preset.clone();
            active_cap = cap;
            control.restart.store(true, Ordering::SeqCst);
        }
        if control.restart.swap(false, Ordering::SeqCst) || encoder.is_none() || src_size != (frame.width, frame.height) {
            src_size = (frame.width, frame.height);
            size = frame_size(frame.width, frame.height, &preset);
            fps = preset_target(&preset).1;
            drop(encoder.take()); // the old session ends before the new one starts
            encoder = start_engine(size.0, size.1, fps, cap, codec == VideoCodec::Hevc);
            if encoder.is_none() && codec == VideoCodec::Hevc {
                codec = VideoCodec::H264;
                encoder = start_engine(size.0, size.1, fps, cap, false);
            }
            if encoder.is_none() {
                continue;
            }
            last_ps.clear();
            control.keyframe.store(true, Ordering::SeqCst);
            let kbps = if cap > 0 { bitrate(size.0, size.1, fps).min(cap.max(250_000) as u32) / 1000 } else { bitrate(size.0, size.1, fps) / 1000 };
            log::info!("encoding {}x{} at {fps} fps, {kbps} kbps, from a {}x{} screen ({preset})", size.0, size.1, frame.width, frame.height);
        }
        // A keyframe at least every 2 s, like Beacon for Mac: if one is ever lost (a transport
        // switch, a burst of encoder restarts), the picture recovers within 2 s even on a static
        // screen, where the 1 s resends below are deltas with nothing to build on.
        let want_key = control.keyframe.swap(false, Ordering::SeqCst) || last_key.elapsed() >= Duration::from_secs(2);
        // A static screen sends nothing new; resend now and then so a client's picture
        // survives a lost frame, and always when a keyframe is needed. A resend is not a
        // captured frame: the capture watchdog (`capture_watchdog.rs`) reads capture's own
        // counter, so these resends never hide a dead capture from it.
        if frame.sequence == last_seq && !want_key && last_sent.elapsed() < Duration::from_secs(1) {
            continue;
        }
        last_seq = frame.sequence;
        let annex_b: Vec<u8> = match encoder.as_mut().unwrap() {
            Engine::Mf(e) => match e.encode(&bgra_to_nv12(&frame, size.0, size.1), want_key) {
                Ok(units) => units.concat(),
                Err(err) => {
                    log::error!("encode failed: {err}; restarting the encoder");
                    control.restart.store(true, Ordering::SeqCst);
                    continue;
                }
            },
            #[cfg(feature = "openh264")]
            Engine::OpenH264(e) => {
                if want_key {
                    e.force_intra_frame();
                }
                let yuv = YUVBuffer::from_vec(bgra_to_i420(&frame, size.0, size.1), size.0, size.1);
                match e.encode(&yuv) {
                    Ok(bits) => bits.to_vec(),
                    Err(_) => continue,
                }
            }
        };
        if annex_b.is_empty() {
            continue;
        }
        let (mut ps, mut body, mut key) = (vec![], vec![], false);
        for nal in nal_units(&annex_b) {
            let (is_ps, is_key) = if codec == VideoCodec::Hevc {
                let t = hevc_nal_type(nal);
                ((32..=34).contains(&t), (16..=21).contains(&t))
            } else {
                let t = nal_type(nal);
                (t == 7 || t == 8, t == 5)
            };
            if is_ps {
                ps.extend_from_slice(nal);
            } else {
                key |= is_key;
                body.extend_from_slice(nal);
            }
        }
        if !ps.is_empty() && ps != last_ps {
            host.broadcast_parameter_sets(codec, &ps);
            last_ps = ps;
        }
        frame_number = frame_number.wrapping_add(1);
        host.broadcast_video(frame_number, host.now_micros(), key, &body);
        last_sent = Instant::now();
        if key {
            last_key = last_sent;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{frame_size, relay_preset};

    #[test]
    fn a_relay_cap_of_5_mbps_or_less_picks_720p() {
        assert_eq!(relay_preset("1080p60", 0), "1080p60");
        assert_eq!(relay_preset("1080p60", 5_000_000), "720p60");
        assert_eq!(relay_preset("native30", 3_000_000), "720p30");
        assert_eq!(relay_preset("480p30", 3_000_000), "480p30");
        assert_eq!(relay_preset("1440p60", 8_000_000), "1440p60");
    }

    #[test]
    fn sizes_keep_the_screen_shape() {
        assert_eq!(frame_size(3440, 1440, "native60"), (3440, 1440));
        assert_eq!(frame_size(3440, 1440, "1080p60"), (1920, 800));
        assert_eq!(frame_size(1024, 768, "1080p30"), (1024, 768));
        assert_eq!(frame_size(2560, 1600, "720p30"), (1280, 800));
    }
}
