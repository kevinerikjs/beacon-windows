//! Encoder thread: takes the latest captured frame at the preset's frame rate, scales it into
//! the preset's size (keeping the screen's shape, no letterbox), converts BGRA to I420 and
//! encodes H.264. Parameter sets go out as `.parameterSets`, the rest as video.
//!
//! The encoder is openh264 for now: it runs everywhere, including VMs with no GPU encoder.
//! The Media Foundation hardware encoder replaces it for release (openh264 built from source
//! is not covered by Cisco's H.264 patent licence).

use crate::capture::{Frame, Latest};
use beacon_host_core::phoros_wire::packet::VideoCodec;
use beacon_host_core::Host;
use openh264::encoder::{Encoder, EncoderConfig, FrameRate};
use openh264::formats::YUVBuffer;
use openh264::OpenH264API;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub struct VideoControl {
    pub preset: Mutex<String>,
    pub restart: AtomicBool,
    pub keyframe: AtomicBool,
    pub running: AtomicBool,
}

impl VideoControl {
    pub fn new() -> Arc<Self> {
        Arc::new(Self { preset: Mutex::new("1080p30".into()), restart: AtomicBool::new(true), keyframe: AtomicBool::new(true), running: AtomicBool::new(true) })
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

fn nal_type(nal: &[u8]) -> u8 {
    let off = if nal.len() > 3 && nal[2] == 1 { 3 } else { 4 };
    nal.get(off).map_or(0, |b| b & 0x1F)
}

pub fn run(host: Arc<Host>, latest: Arc<Latest>, control: Arc<VideoControl>) {
    let mut encoder: Option<Encoder> = None;
    let (mut size, mut src_size) = ((0usize, 0usize), (0usize, 0usize));
    let mut fps = 30.0;
    let mut last_seq = 0u64;
    let mut last_ps: Vec<u8> = vec![];
    let mut frame_number = 0u32;
    let mut last_sent = Instant::now() - Duration::from_secs(10);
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
        let preset = control.preset.lock().unwrap().clone();
        if control.restart.swap(false, Ordering::SeqCst) || encoder.is_none() || src_size != (frame.width, frame.height) {
            src_size = (frame.width, frame.height);
            size = frame_size(frame.width, frame.height, &preset);
            fps = preset_target(&preset).1;
            let config = EncoderConfig::new().max_frame_rate(FrameRate::from_hz(fps as f32));
            match Encoder::with_api_config(OpenH264API::from_source(), config) {
                Ok(e) => encoder = Some(e),
                Err(e) => {
                    log::error!("encoder start failed: {e}");
                    continue;
                }
            }
            last_ps.clear();
            control.keyframe.store(true, Ordering::SeqCst);
            log::info!("encoding {}x{} at {fps} fps from a {}x{} screen ({preset})", size.0, size.1, frame.width, frame.height);
        }
        let want_key = control.keyframe.swap(false, Ordering::SeqCst);
        // A static screen sends nothing new; resend now and then so a client's picture
        // survives a lost frame, and always when a keyframe is needed.
        if frame.sequence == last_seq && !want_key && last_sent.elapsed() < Duration::from_secs(1) {
            continue;
        }
        last_seq = frame.sequence;
        let enc = encoder.as_mut().unwrap();
        if want_key {
            enc.force_intra_frame();
        }
        let yuv = YUVBuffer::from_vec(bgra_to_i420(&frame, size.0, size.1), size.0, size.1);
        let Ok(bits) = enc.encode(&yuv) else { continue };
        let annex_b = bits.to_vec();
        if annex_b.is_empty() {
            continue;
        }
        let (mut ps, mut body, mut key) = (vec![], vec![], false);
        for nal in nal_units(&annex_b) {
            match nal_type(nal) {
                7 | 8 => ps.extend_from_slice(nal),
                5 => {
                    key = true;
                    body.extend_from_slice(nal)
                }
                _ => body.extend_from_slice(nal),
            }
        }
        if !ps.is_empty() && ps != last_ps {
            host.broadcast_parameter_sets(VideoCodec::H264, &ps);
            last_ps = ps;
        }
        frame_number = frame_number.wrapping_add(1);
        host.broadcast_video(frame_number, host.now_micros(), key, &body);
        last_sent = Instant::now();
    }
}

#[cfg(test)]
mod tests {
    use super::frame_size;

    #[test]
    fn sizes_keep_the_screen_shape() {
        assert_eq!(frame_size(3440, 1440, "native60"), (3440, 1440));
        assert_eq!(frame_size(3440, 1440, "1080p60"), (1920, 800));
        assert_eq!(frame_size(1024, 768, "1080p30"), (1024, 768));
        assert_eq!(frame_size(2560, 1600, "720p30"), (1280, 800));
    }
}
