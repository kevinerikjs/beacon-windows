//! Beacon as the viewer (BEAM-155, BEACON-VIEWER.md): from this PC, open a window that shows
//! and controls another computer running Beacon, Mac or Windows.
//!
//! - `net`: the client side of the wire (pairing, sign-in, rtc2, v1 fallback).
//! - `relay`: Beam Anywhere, for a paired computer that can't be reached directly.
//! - `store`: computers this PC can view, with the viewer's own device id (DPAPI).
//! - `decode`, `render`, `sound`: Media Foundation, Direct3D 11, WASAPI.
//! - `window`: the stream window and input capture.
//! - `usage`: the free tier.
//!
//! This file runs the "Connect to Another Computer" window (Bonjour list, paired computers, a
//! typed address, the pairing code) and the `--view` test hook.

pub mod decode;
pub mod net;
pub mod relay;
pub mod render;
pub mod sound;
pub mod store;
pub mod usage;
pub mod window;

use crate::web::Page;
use net::{CodePrompt, Target};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime};
use store::ViewerStore;

/// A Beacon found over Bonjour.
#[derive(Clone, Debug)]
struct Nearby {
    name: String,
    address: String,
}

#[derive(Default)]
struct Ui {
    nearby: BTreeMap<String, Nearby>,
    /// The pairing code the Connect window is asked for goes here.
    code_tx: Option<Sender<Option<String>>>,
    /// A connection is being made or a stream window is open.
    busy: bool,
    /// The open stream window, to bring forward instead of opening a second one.
    stream_hwnd: isize,
}

static UI: Mutex<Option<Ui>> = Mutex::new(None);
static STORE: OnceLock<Arc<ViewerStore>> = OnceLock::new();

fn with_ui<R>(f: impl FnOnce(&mut Ui) -> R) -> R {
    f(UI.lock().unwrap().get_or_insert_with(Ui::default))
}

fn store() -> Arc<ViewerStore> {
    STORE.get_or_init(|| Arc::new(ViewerStore::open())).clone()
}

/// This PC's device id as a viewer (purchases.rs asks for its entitlements with it).
pub fn device_id() -> String {
    store().device_id()
}

/// The name of a paired computer by its Beam Anywhere id, for Settings' purchase list.
pub fn computer_name_for(anywhere_host: &str) -> Option<String> {
    store().name_for_anywhere_host(anywhere_host)
}

// ---- Bonjour ----

/// `My\ PC._beam._tcp.local.` to `My PC`.
fn instance_name(fullname: &str) -> String {
    let raw = fullname.split("._beam._tcp").next().unwrap_or(fullname);
    let mut out = String::new();
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        let digits: String = chars.clone().take(3).collect();
        if digits.len() == 3 && digits.chars().all(|d| d.is_ascii_digit()) {
            if let Ok(v) = digits.parse::<u8>() {
                out.push(v as char);
                for _ in 0..3 {
                    chars.next();
                }
                continue;
            }
        }
        if let Some(n) = chars.next() {
            out.push(n);
        }
    }
    out
}

/// Starts browsing for `_beam._tcp` once; the list updates the Connect window while it's open.
fn start_browsing() {
    static STARTED: OnceLock<()> = OnceLock::new();
    if STARTED.set(()).is_err() {
        return;
    }
    std::thread::Builder::new()
        .name("viewer-browse".into())
        .spawn(|| {
            let Ok(daemon) = mdns_sd::ServiceDaemon::new() else {
                log::warn!("viewer: Bonjour browsing unavailable");
                return;
            };
            let Ok(rx) = daemon.browse("_beam._tcp.local.") else { return };
            let me = crate::discovery::computer_name().to_lowercase();
            let mine: Vec<std::net::Ipv4Addr> = crate::discovery::local_ipv4();
            while let Ok(event) = rx.recv() {
                match event {
                    mdns_sd::ServiceEvent::ServiceResolved(info) => {
                        let name = instance_name(info.get_fullname());
                        let addrs = info.get_addresses_v4();
                        // This PC's own Beacon isn't a computer to connect to.
                        if name.to_lowercase() == me || addrs.iter().any(|a| mine.contains(a)) {
                            continue;
                        }
                        // A LAN address before a Tailscale one.
                        let mut list: Vec<_> = addrs.into_iter().collect();
                        list.sort_by_key(|a| (a.octets()[0] == 100, *a));
                        let Some(ip) = list.first() else { continue };
                        let address = if info.get_port() == beacon_host_core::phoros_wire::DEFAULT_PORT { ip.to_string() } else { format!("{ip}:{}", info.get_port()) };
                        let changed = with_ui(|u| {
                            let entry = Nearby { name: name.clone(), address: address.clone() };
                            let old = u.nearby.insert(info.get_fullname().to_string(), entry);
                            old.map(|o| o.address) != Some(address.clone())
                        });
                        if changed {
                            log::info!("viewer: found {name} at {address}");
                            push_state();
                        }
                    }
                    mdns_sd::ServiceEvent::ServiceRemoved(_, fullname) => {
                        if with_ui(|u| u.nearby.remove(&fullname).is_some()) {
                            push_state();
                        }
                    }
                    _ => {}
                }
            }
            drop(daemon);
        })
        .ok();
}

// ---- The Connect window ----

fn post(msg: Value) {
    crate::ui::post_page(Page::Viewer, msg, false);
}

fn post_and_open(msg: Value) {
    crate::ui::post_page(Page::Viewer, msg, true);
}

fn state() -> Value {
    let paired = store().list();
    let nearby: Vec<Value> = with_ui(|u| u.nearby.values().cloned().collect::<Vec<_>>())
        .into_iter()
        .map(|n| {
            let is_paired = paired.iter().any(|p| p.name.eq_ignore_ascii_case(&n.name));
            json!({ "name": n.name, "address": n.address, "paired": is_paired })
        })
        .collect();
    let paired: Vec<Value> = paired
        .iter()
        .map(|p| json!({ "name": p.name, "address": p.address, "lastSeen": p.last_seen, "platform": p.platform.clone().unwrap_or_else(|| "mac".into()) }))
        .collect();
    let allowance = usage::allowance();
    json!({
        "type": "state",
        "nearby": nearby,
        "paired": paired,
        "busy": with_ui(|u| u.busy),
        "free": allowance.text(),
        "canStream": allowance.can_stream(),
    })
}

fn push_state() {
    post(state());
}

/// The tray menu's "Connect to Another Computer…".
pub fn open_connect_window() {
    start_browsing();
    let hwnd = with_ui(|u| u.stream_hwnd);
    if hwnd != 0 {
        // A stream is open: bring it forward (one at a time).
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::SetForegroundWindow(windows::Win32::Foundation::HWND(hwnd as *mut _));
        }
        return;
    }
    crate::web::open(Page::Viewer);
}

/// A message from the Connect window (UI thread).
pub fn on_page_message(cmd: &str, msg: &Value) {
    let str_of = |k: &str| msg.get(k).and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    match cmd {
        "loaded" => push_state(),
        "connect" => {
            let name = str_of("name");
            let target = Target { address: str_of("address"), name: (!name.is_empty()).then_some(name) };
            connect_from_ui(target);
        }
        "forget" => {
            store().forget(&str_of("name"));
            push_state();
        }
        "code" => {
            if let Some(tx) = with_ui(|u| u.code_tx.take()) {
                let _ = tx.send(Some(str_of("code")));
            }
        }
        "cancelCode" => cancel_code(),
        "unlock" => crate::ui::open_url(usage::UNLOCK_URL),
        _ => {}
    }
}

/// The Connect window closed: a pending code request is cancelled.
pub fn on_page_closed() {
    cancel_code();
}

fn cancel_code() {
    if let Some(tx) = with_ui(|u| u.code_tx.take()) {
        let _ = tx.send(None);
    }
}

/// Asks the Connect window for the code.
struct UiPrompt;

impl CodePrompt for UiPrompt {
    fn challenge(&self, host: &str) {
        post_and_open(json!({ "type": "status", "busy": true, "text": format!("Pairing with {host}…") }));
    }

    fn relaying(&self, host: &str) {
        post(json!({ "type": "status", "busy": true, "text": format!("Connecting to {host} through Beam Anywhere…") }));
    }

    fn code(&self, host: &str, error: Option<&str>) -> Option<String> {
        let (tx, rx) = channel();
        with_ui(|u| u.code_tx = Some(tx));
        post_and_open(json!({ "type": "askCode", "host": host, "error": error }));
        // Five minutes, like the host's code.
        rx.recv_timeout(Duration::from_secs(300)).ok().flatten()
    }
}

fn connect_from_ui(target: Target) {
    if with_ui(|u| std::mem::replace(&mut u.busy, true)) {
        return;
    }
    // This PC itself: its own input would come straight back (the test hook may, people don't).
    if let Ok(addr) = net::resolve(&target.address) {
        let local = addr.ip().is_loopback() || crate::discovery::local_ipv4().iter().any(|ip| std::net::IpAddr::V4(*ip) == addr.ip());
        if local {
            with_ui(|u| u.busy = false);
            post(json!({ "type": "status", "busy": false, "error": true, "text": "That's this PC. Type the address of another computer." }));
            return;
        }
    }
    let label = target.name.clone().unwrap_or_else(|| target.address.clone());
    post(json!({ "type": "status", "busy": true, "text": format!("Connecting to {label}…") }));
    std::thread::Builder::new()
        .name("beacon-viewer".into())
        .spawn(move || {
            // A purchase made or linked since the last check counts for this session.
            crate::purchases::refresh_before_session();
            if !usage::allowance().can_stream() {
                with_ui(|u| u.busy = false);
                post(json!({ "type": "status", "busy": false, "text": "" }));
                post(json!({ "type": "outOfTime", "text": usage::OUT_OF_TIME }));
                return;
            }
            let session = window::Session::new();
            let preset = crate::settings::get().viewer_preset;
            let result = net::connect(&target, &store(), &UiPrompt, &preset, session.sink());
            match result {
                Ok((conn, info)) => {
                    crate::purchases::signed_in_to_host(info.anywhere_host.as_deref());
                    post(json!({ "type": "connected", "name": info.name }));
                    crate::ui::close_page(Page::Viewer);
                    let (outcome, report) = window::run(session, conn, info.clone(), &preset, None);
                    log::info!(
                        "viewer: session with {} ended ({outcome:?}): {} frames decoded, {} presented, {} s",
                        info.name, report.decoded, report.presents, report.seconds as u64
                    );
                    with_ui(|u| {
                        u.busy = false;
                        u.stream_hwnd = 0;
                    });
                    match outcome {
                        window::Outcome::OutOfTime => post_and_open(json!({ "type": "outOfTime", "text": usage::OUT_OF_TIME })),
                        window::Outcome::Ended(reason) => post_and_open(json!({ "type": "status", "busy": false, "error": true, "text": reason })),
                        _ => push_state(),
                    }
                }
                Err(e) => {
                    with_ui(|u| u.busy = false);
                    if e.is_empty() {
                        post(json!({ "type": "status", "busy": false, "text": "" }));
                    } else {
                        log::info!("viewer: connecting to {label} failed: {e}");
                        post_and_open(json!({ "type": "status", "busy": false, "error": true, "text": e }));
                    }
                    push_state();
                }
            }
        })
        .ok();
}

/// The stream window is open (the Connect window brings it forward instead of a second one).
pub fn set_stream_window(hwnd: isize) {
    with_ui(|u| u.stream_hwnd = hwnd);
}

// ---- The test hook ----

/// Reads the code from a file written after pairing started (by a test script or a host's
/// dev-harness pairing-code.txt).
struct FilePrompt {
    path: std::path::PathBuf,
    since: Mutex<SystemTime>,
}

impl CodePrompt for FilePrompt {
    fn challenge(&self, host: &str) {
        log::info!("viewer test: {host} shows a code; waiting for {}", self.path.display());
    }

    fn code(&self, _host: &str, error: Option<&str>) -> Option<String> {
        if let Some(e) = error {
            log::warn!("viewer test: code refused: {e}");
            return None;
        }
        let since = *self.since.lock().unwrap() - Duration::from_secs(2);
        for _ in 0..240 {
            if let Ok(meta) = std::fs::metadata(&self.path) {
                if meta.modified().map(|m| m >= since).unwrap_or(true) {
                    let text = std::fs::read_to_string(&self.path).unwrap_or_default();
                    let code: String = text.chars().filter(|c| c.is_ascii_digit()).collect();
                    if code.len() == 6 {
                        return Some(code);
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        None
    }
}

fn arg(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned()
}

/// `beacon.exe --view <host[:port]> [--code-file <path>] [--seconds N] [--result <json>]
/// [--preset P] [--name N] [--no-rtc] [--anywhere]`: connects, pairs if needed (reading the code
/// from the file), streams for N seconds in a real window, and writes what it measured. For
/// unattended tests. `--anywhere` skips the address and goes through Beam Anywhere (the computer
/// named by `--name`, or the paired one at that address, must be paired already).
pub fn run_test(args: &[String]) {
    let address = arg(args, "--view").unwrap_or_default();
    let seconds: u64 = arg(args, "--seconds").and_then(|s| s.parse().ok()).unwrap_or(15);
    let result_path = arg(args, "--result");
    let preset = arg(args, "--preset").unwrap_or_else(|| "auto".into());
    let code_file = arg(args, "--code-file").map(std::path::PathBuf::from).unwrap_or_else(|| crate::logging::data_dir().join("viewer-code.txt"));
    let mut target = Target { address: address.clone(), name: arg(args, "--name") };
    if args.iter().any(|a| a == "--anywhere") {
        // No address: the relay is the only way. Find the computer by its address first.
        if target.name.is_none() {
            target.name = store().find(None, &address).map(|(name, _)| name);
        }
        target.address = String::new();
    }
    // --no-rtc: ignore the rtc2 offer, media stays on the TCP connection (v1).
    if args.iter().any(|a| a == "--no-rtc") {
        std::env::set_var("BEACON_VIEWER_NO_RTC", "1");
    }
    let prompt = FilePrompt { path: code_file, since: Mutex::new(SystemTime::now()) };
    log::info!("viewer test: {address} for {seconds} s at {preset}");
    let started = std::time::Instant::now();
    let session = window::Session::new();
    crate::purchases::refresh_before_session();
    let mut out = json!({ "address": address, "allowance": usage::allowance().text() });
    if !usage::allowance().can_stream() {
        out["outcome"] = json!("out_of_time");
        out["error"] = json!(usage::OUT_OF_TIME);
    } else {
        match net::connect(&target, &store(), &prompt, &preset, session.sink()) {
            Err(e) => {
                out["outcome"] = json!("failed");
                out["error"] = json!(if e.is_empty() { "pairing cancelled (no code)".to_string() } else { e });
            }
            Ok((conn, info)) => {
                crate::purchases::signed_in_to_host(info.anywhere_host.as_deref());
                let stats = conn.stats.clone();
                out["connectMs"] = json!(started.elapsed().as_millis() as u64);
                out["host"] = json!({
                    "name": info.name,
                    "platform": info.platform.clone().unwrap_or_else(|| "mac".into()),
                    "videoCodec": info.video_codec,
                    "audioCodec": info.audio_codec,
                    "supportsPointer": info.supports_pointer,
                    "supportsDesktopInput": info.supports_desktop_input,
                    "inputNeedsPermission": info.input_needs_permission,
                    "maximumVideoDimension": info.maximum_video_dimension,
                });
                out["pairedNow"] = json!(info.paired_now);
                out["relayed"] = json!(info.relayed);
                let (outcome, r) = window::run(session, conn, info, &preset, Some(window::TestRun { seconds }));
                use std::sync::atomic::Ordering::Relaxed;
                out["outcome"] = json!(match outcome {
                    window::Outcome::TestDone => "done".to_string(),
                    window::Outcome::Closed => "closed".to_string(),
                    window::Outcome::OutOfTime => "out_of_time".to_string(),
                    window::Outcome::Ended(reason) => format!("ended: {reason}"),
                });
                out["seconds"] = json!((r.seconds * 10.0).round() / 10.0);
                out["video"] = json!({
                    "framesTcp": stats.frames_tcp.load(Relaxed),
                    "framesRtc": stats.frames_rtc.load(Relaxed),
                    "keyframes": stats.keyframes.load(Relaxed),
                    "framesLost": stats.frames_lost.load(Relaxed),
                    "parameterSets": stats.parameter_sets.load(Relaxed),
                    "kilobytes": stats.video_bytes.load(Relaxed) / 1024,
                    "decoded": r.decoded,
                    "decodeErrors": r.decode_errors,
                    "decoder": r.decoder,
                    "decoderGpu": r.decoder_hardware,
                    "picture": format!("{}x{}", r.picture.0, r.picture.1),
                    "presents": r.presents,
                    "rendererGpu": r.renderer_hardware,
                    "fps": ((r.decoded as f64 / r.seconds.max(0.1)) * 10.0).round() / 10.0,
                });
                out["audio"] = json!({ "chunks": stats.audio_chunks.load(Relaxed), "framesPlayed": r.audio_frames_played, "framesDropped": r.audio_frames_dropped });
                out["rtc2"] = json!({
                    "offered": stats.rtc_offered.load(Relaxed),
                    "connected": stats.rtc_connected.load(Relaxed),
                    "fellBack": stats.rtc_fell_back.load(Relaxed),
                    "acksFailed": stats.acks_failed.load(Relaxed),
                    "path": r.rtc_path.map(|(a, b)| format!("{a} -> {b}")),
                });
                out["keysSent"] = json!(r.keys_sent);
                out["preset"] = json!(r.preset);
            }
        }
    }
    let text = serde_json::to_string_pretty(&out).unwrap_or_default();
    log::info!("viewer test result: {}", out);
    match result_path {
        Some(p) => {
            let _ = std::fs::write(p, text);
        }
        None => println!("{text}"),
    }
}
