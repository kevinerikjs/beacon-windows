//! beacon-dev: the real host engine with synthetic frames (a moving bar over a gradient)
//! encoded by openh264. For interop tests against the Swift client on any OS; not shipped.
//!
//!   beacon-dev [--port 7979] [--native 3440x1440] [--harness]
//!
//! `--harness` pre-pairs the Phoros latency harness client (device `harness-client` with the
//! harness secret), so `HARNESS_ENCRYPT=1 harness-client …` signs in without a code.
//! Pairing codes for other clients are printed.

use beacon_host_core::phoros_wire::message::ControlMessage;
use beacon_host_core::phoros_wire::packet::{AudioCodec, ControllerReport, VideoCodec};
use beacon_host_core::phoros_wire::pairing::HostCapabilities;
use beacon_host_core::{Host, HostDelegate, PairingStore, SessionId, SessionInfo};
use openh264::encoder::{Encoder, EncoderConfig};
use openh264::formats::YUVBuffer;
use openh264::OpenH264API;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const HARNESS_SECRET: &str = "5e1f2a9c4d7b3e6a8f0c1d2e3b4a5968778695a4b3c2d1e0f1e2d3c4b5a69788";

#[derive(Default)]
struct MemStore(Mutex<HashMap<String, [u8; 32]>>);
impl PairingStore for MemStore {
    fn secret(&self, id: &str) -> Option<[u8; 32]> {
        self.0.lock().unwrap().get(id).copied()
    }
    fn store(&self, id: &str, name: &str, secret: [u8; 32]) {
        println!("paired {name} ({id})");
        self.0.lock().unwrap().insert(id.into(), secret);
    }
}

struct Dev {
    preset: Mutex<String>,
    native: (u32, u32),
    restart: AtomicBool,
    keyframe: AtomicBool,
    host: Mutex<Option<Arc<Host>>>,
}

impl Dev {
    /// Frame size for a preset on a display of `native` size: fixed presets keep 16:9,
    /// native takes the display's own size (what Beacon for Mac does since BEAM-149).
    fn size_for(&self, preset: &str) -> (u32, u32) {
        let (w, h) = match preset {
            "360p30" => (640, 360),
            "480p30" => (854, 480),
            "720p30" | "720p60" => (1280, 720),
            "1440p30" | "1440p60" => (2560, 1440),
            "2160p30" | "2160p60" => (3840, 2160),
            "native30" | "native60" => self.native,
            _ => (1920, 1080),
        };
        (w / 16 * 16, h / 16 * 16)
    }
}

impl HostDelegate for Dev {
    fn show_code(&self, name: &str, code: &str) {
        println!("pairing code for {name}: {code}");
    }
    fn hide_code(&self) {}
    fn session_started(&self, s: SessionId, info: &SessionInfo) {
        println!("session {s} signed in: {} {:?} {:?}", info.device_id, info.video_codec, info.audio_codec);
        if std::env::args().any(|a| a == "--audio") {
            if let Some(h) = self.host.lock().unwrap().as_ref() {
                h.send_control(Some(s), &ControlMessage::audio_format_changed(48000.0, 2));
            }
        }
    }
    fn session_ended(&self, s: SessionId) {
        println!("session {s} ended");
    }
    fn control(&self, s: SessionId, m: &ControlMessage) {
        if m.kind == "quality_request" {
            if let Some(p) = m.field("preset").and_then(|v| v.as_str()) {
                println!("session {s} asks for {p}");
                *self.preset.lock().unwrap() = p.to_string();
                self.restart.store(true, Ordering::SeqCst);
                if let Some(h) = self.host.lock().unwrap().as_ref() {
                    h.send_control(None, &ControlMessage::quality_changed(p));
                }
            }
        }
    }
    fn controller(&self, _s: SessionId, _a: bool, _r: &ControllerReport) {}
    fn keyframe_needed(&self) {
        self.keyframe.store(true, Ordering::SeqCst);
    }
}

/// Splits Annex B into NAL units (start code included).
fn nal_units(annex_b: &[u8]) -> Vec<&[u8]> {
    let mut starts = vec![];
    let mut i = 0;
    while i + 3 <= annex_b.len() {
        if annex_b[i] == 0 && annex_b[i + 1] == 0 && annex_b[i + 2] == 1 {
            let s = if i > 0 && annex_b[i - 1] == 0 { i - 1 } else { i };
            starts.push(s);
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

struct StderrLog;
impl log::Log for StderrLog {
    fn enabled(&self, m: &log::Metadata) -> bool { m.level() <= log::Level::Info }
    fn log(&self, r: &log::Record) { if self.enabled(r.metadata()) { eprintln!("{} {}: {}", r.level(), r.target(), r.args()); } }
    fn flush(&self) {}
}

fn main() {
    let _ = log::set_logger(&StderrLog);
    log::set_max_level(log::LevelFilter::Info);
    let args: Vec<String> = std::env::args().collect();
    let arg = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    let port: u16 = arg("--port").and_then(|p| p.parse().ok()).unwrap_or(7979);
    let native = arg("--native")
        .and_then(|s| s.split_once('x').and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?))))
        .unwrap_or((3440u32, 1440u32));

    let store = Arc::new(MemStore::default());
    if args.iter().any(|a| a == "--harness") {
        let secret: [u8; 32] = hex::decode(HARNESS_SECRET).unwrap().try_into().unwrap();
        store.store("harness-client", "harness", secret);
    }
    let dev = Arc::new(Dev {
        preset: Mutex::new("1080p30".into()),
        native,
        restart: AtomicBool::new(true),
        keyframe: AtomicBool::new(true),
        host: Mutex::new(None),
    });
    let caps = HostCapabilities {
        device_name: Some("beacon-dev".into()),
        video_codecs: vec![VideoCodec::H264],
        audio_codecs: vec![AudioCodec::PcmF32le],
        maximum_video_dimension: Some(native.0.max(native.1)),
        ..Default::default()
    };
    let host = Host::new(caps, store, dev.clone());
    *dev.host.lock().unwrap() = Some(host.clone());
    if args.iter().any(|a| a == "--audio") {
        // A 440 Hz tone as Float32 PCM, 10 ms chunks, like Beacon for Windows sends.
        let h = host.clone();
        std::thread::spawn(move || {
            let (mut seq, mut phase) = (0u32, 0f32);
            loop {
                std::thread::sleep(Duration::from_millis(10));
                if h.signed_in_count() == 0 {
                    continue;
                }
                let mut bytes = Vec::with_capacity(480 * 8);
                for _ in 0..480 {
                    let v = (phase * std::f32::consts::TAU).sin() * 0.2;
                    phase = (phase + 440.0 / 48000.0) % 1.0;
                    bytes.extend_from_slice(&v.to_le_bytes());
                    bytes.extend_from_slice(&v.to_le_bytes());
                }
                h.broadcast_audio(AudioCodec::PcmF32le, seq, h.now_micros(), &bytes);
                seq = seq.wrapping_add(1);
            }
        });
    }
    let addr = host.listen(format!("0.0.0.0:{port}").parse().unwrap()).expect("listen");
    println!("beacon-dev listening on {addr}, native {}x{}", native.0, native.1);

    let mut encoder: Option<Encoder> = None;
    let (mut w, mut h) = (0u32, 0u32);
    let mut frame_number: u32 = 0;
    let mut last_ps: Vec<u8> = vec![];
    let period = Duration::from_millis(33);
    let mut next = Instant::now();
    loop {
        next += period;
        if let Some(wait) = next.checked_duration_since(Instant::now()) {
            std::thread::sleep(wait);
        }
        if host.signed_in_count() == 0 {
            continue;
        }
        if dev.restart.swap(false, Ordering::SeqCst) || encoder.is_none() {
            (w, h) = dev.size_for(&dev.preset.lock().unwrap());
            let config = EncoderConfig::new().max_frame_rate(openh264::encoder::FrameRate::from_hz(30.0));
            encoder = Some(Encoder::with_api_config(OpenH264API::from_source(), config).expect("encoder"));
            last_ps.clear();
            dev.keyframe.store(true, Ordering::SeqCst);
            println!("encoding {w}x{h}");
        }
        let enc = encoder.as_mut().unwrap();
        if dev.keyframe.swap(false, Ordering::SeqCst) {
            enc.force_intra_frame();
        }
        // Moving bar over a gradient; chroma neutral.
        let (wu, hu) = (w as usize, h as usize);
        let mut yuv = vec![128u8; wu * hu * 3 / 2];
        let bar = (frame_number as usize * 8) % wu;
        for y in 0..hu {
            for x in 0..wu {
                yuv[y * wu + x] = if x.abs_diff(bar) < 24 { 235 } else { (16 + (x * 200 / wu)) as u8 };
            }
        }
        let buffer = YUVBuffer::from_vec(yuv, wu, hu);
        let Ok(bits) = enc.encode(&buffer) else { continue };
        let annex_b = bits.to_vec();
        if annex_b.is_empty() {
            continue;
        }
        let mut ps = vec![];
        let mut frame = vec![];
        let mut keyframe = false;
        for nal in nal_units(&annex_b) {
            match nal_type(nal) {
                7 | 8 => ps.extend_from_slice(nal),
                5 => {
                    keyframe = true;
                    frame.extend_from_slice(nal)
                }
                _ => frame.extend_from_slice(nal),
            }
        }
        if !ps.is_empty() && ps != last_ps {
            host.broadcast_parameter_sets(VideoCodec::H264, &ps);
            last_ps = ps;
        }
        frame_number = frame_number.wrapping_add(1);
        host.broadcast_video(frame_number, host.now_micros(), keyframe, &frame);
    }
}
