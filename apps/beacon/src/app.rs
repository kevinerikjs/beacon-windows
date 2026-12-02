//! Wires the host engine to capture, encoding, audio, input and discovery.

use crate::capture::{self, primary_monitor_rect, Latest};
use crate::store::DpapiStore;
use crate::{audio, discovery, input, logging, state, ui, video, windows_list};
use beacon_host_core::phoros_wire::message::ControlMessage;
use beacon_host_core::phoros_wire::packet::{AudioCodec, ControllerReport, VideoCodec};
use beacon_host_core::phoros_wire::pairing::HostCapabilities;
use beacon_host_core::phoros_wire::DEFAULT_PORT;
use beacon_host_core::{Host, HostDelegate, SessionId, SessionInfo};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

struct App {
    host: Mutex<Option<Arc<Host>>>,
    video: Arc<video::VideoControl>,
    audio_format: Arc<Mutex<Option<audio::AudioFormat>>>,
    latest: Arc<Latest>,
    capture: Mutex<Option<capture::Capture>>,
    /// The clientKind of each signed-in session, for the cursor rule (BEAM-155).
    client_kinds: Mutex<std::collections::HashMap<SessionId, Option<String>>>,
    /// Whether the picture includes the cursor now (`cursor_in_capture`).
    cursor: std::sync::atomic::AtomicBool,
    me: std::sync::OnceLock<std::sync::Weak<App>>,
    gamepad: crate::gamepad::Gamepad,
}

impl App {
    fn host(&self) -> Option<Arc<Host>> {
        self.host.lock().unwrap().clone()
    }

    /// Streams the full primary monitor (`None`) or one window. Falls back to the monitor
    /// when the window can't be captured.
    fn switch_capture(&self, window: Option<u32>) -> bool {
        if let Some(id) = window {
            if !windows_list::is_window(id) {
                return false;
            }
            windows_list::raise(id); // a minimised window has nothing to capture
        }
        let weak = self.me.get().cloned().unwrap_or_default();
        let on_closed: Box<dyn Fn() + Send + Sync> = Box::new(move || {
            let weak = weak.clone();
            // Not on the capture thread: switching drops the session that is calling us.
            let _ = std::thread::spawn(move || {
                if let Some(app) = weak.upgrade() {
                    log::info!("the streamed window closed, back to the full screen");
                    app.switch_capture(None);
                    app.broadcast_capture_mode(None);
                }
            });
        });
        drop(self.capture.lock().unwrap().take());
        match capture::start(self.latest.clone(), window, on_closed) {
            Ok(c) => {
                c.set_cursor(self.cursor.load(Ordering::SeqCst));
                *self.capture.lock().unwrap() = Some(c);
                state::set_window(window);
                ui::refresh(); // the tray icon shows window mode
                // Remembered for "No default (last used)" in Settings, Display, On Connect.
                let last = window.and_then(|id| windows_list::list().into_iter().find(|w| w.id == id)).map(|w| (w.app, w.title));
                crate::settings::update(|s| s.last_window = last);
                self.video.keyframe.store(true, Ordering::SeqCst);
                true
            }
            Err(e) => {
                log::error!("capture failed to start: {e}");
                if window.is_some() {
                    self.switch_capture(None);
                }
                false
            }
        }
    }

    /// Follows the cursor rule after a session signs in or leaves: out of the picture while
    /// every session is a Beacon viewer (it draws its own), in as soon as Beam is there.
    fn update_cursor(&self) {
        let on = beacon_host_core::cursor_in_capture(self.client_kinds.lock().unwrap().values().map(|k| k.as_deref()));
        if self.cursor.swap(on, Ordering::SeqCst) != on {
            log::info!("{}", if on { "cursor back in the picture" } else { "cursor left out of the picture: only Beacon viewers, which draw their own" });
            if let Some(c) = self.capture.lock().unwrap().as_ref() {
                c.set_cursor(on);
            }
        }
    }

    fn capture_mode(&self) -> ControlMessage {
        match state::get().window {
            Some(id) => {
                let info = windows_list::list().into_iter().find(|w| w.id == id);
                let (title, app) = info.map(|w| (w.title, w.app)).unwrap_or_default();
                ControlMessage::capture_mode_changed(Some((id as u64, &title, &app)))
            }
            None => ControlMessage::capture_mode_changed(None),
        }
    }

    /// Settings, Display, On Connect: where a stream starts when the first device signs in.
    fn apply_default_target(&self) {
        use crate::settings::DefaultTarget;
        let s = crate::settings::get();
        let wanted = match s.default_target {
            DefaultTarget::Display => None,
            DefaultTarget::Window { app, title } => Some((app, title)),
            DefaultTarget::Last => s.last_window.clone(),
        };
        let target = wanted.and_then(|(app, title)| {
            let list = windows_list::list();
            list.iter()
                .find(|w| w.app == app && w.title == title)
                .or_else(|| list.iter().find(|w| w.app == app))
                .map(|w| w.id)
        });
        if target != state::get().window {
            self.switch_capture(target);
        }
    }

    fn broadcast_capture_mode(&self, session: Option<SessionId>) {
        if let Some(h) = self.host() {
            h.send_control(session, &self.capture_mode());
        }
    }
}

impl HostDelegate for App {
    fn show_code(&self, device_name: &str, code: &str) {
        // The pairing window comes with the tray UI; until then the code goes to the log
        // and to pairing-code.txt (read by the test scripts).
        log::info!("pairing requested by {device_name}");
        ui::show_code(device_name, code);
        // Test scripts read the code from here; only test builds write it.
        #[cfg(feature = "dev-harness")]
        let _ = std::fs::write(logging::data_dir().join("pairing-code.txt"), code);
    }

    fn hide_code(&self) {
        ui::hide_code();
        let _ = std::fs::remove_file(logging::data_dir().join("pairing-code.txt"));
    }

    fn session_started(&self, session: SessionId, info: &SessionInfo) {
        log::info!(
            "session {session} signed in from {} ({:?}, {:?}){}",
            info.peer,
            info.video_codec,
            info.audio_codec,
            info.client_kind.as_deref().map(|k| format!(", a {k} viewer")).unwrap_or_default()
        );
        self.client_kinds.lock().unwrap().insert(session, info.client_kind.clone());
        self.update_cursor();
        // A sleeping display gives capture nothing to send: wake it before the first frame.
        crate::power::session_started(session);
        if self.host().map(|h| h.signed_in_count()).unwrap_or(0) <= 1 {
            self.apply_default_target();
        }
        // Share this PC's purchases with the device that just signed in (quietly, BEAM-155).
        crate::purchases::device_signed_in(&info.device_id);
        ui::session_started(ui::Session {
            id: session,
            device_id: info.device_id.clone(),
            name: info.device_name.clone().unwrap_or_else(|| "Beam".into()),
        });
        if let (Some(host), Some(f)) = (self.host(), self.audio_format.lock().unwrap().as_ref()) {
            host.send_control(Some(session), &ControlMessage::audio_format_changed(f.sample_rate as f64, f.channels));
        }
        if let Some(host) = self.host() {
            let preset = self.video.preset.lock().unwrap().clone();
            host.send_control(Some(session), &ControlMessage::quality_changed(&preset));
        }
        self.broadcast_capture_mode(Some(session));
    }

    fn session_ended(&self, session: SessionId) {
        log::info!("session {session} ended");
        if self.client_kinds.lock().unwrap().remove(&session).is_some() {
            self.update_cursor();
        }
        input::release_session(session);
        crate::power::session_ended(session);
        ui::session_ended(session);
    }

    fn control(&self, session: SessionId, m: &ControlMessage) {
        match m.kind.as_str() {
            // A paired device uses Beam Anywhere: stay registered with the relay (BEAM-154).
            "anywhere_enable" => {
                if m.field("enabled").and_then(|v| v.as_bool()).unwrap_or(false) {
                    crate::anywhere::device_enabled();
                }
            }
            "quality_request" => {
                if let Some(p) = m.field("preset").and_then(|v| v.as_str()) {
                    log::info!("session {session} asks for {p}");
                    *self.video.preset.lock().unwrap() = p.to_string();
                    self.video.restart.store(true, Ordering::SeqCst);
                    if let Some(h) = self.host() {
                        h.send_control(None, &ControlMessage::quality_changed(p));
                    }
                }
            }
            "media_key" => input::media_key(session, m),
            "window_list_request" => {
                let list: Vec<(u64, String, String)> = windows_list::list().into_iter().map(|w| (w.id as u64, w.title, w.app)).collect();
                if let Some(h) = self.host() {
                    h.send_control(Some(session), &ControlMessage::window_list(&list));
                }
            }
            "window_select_request" => {
                let id = m.field("windowID").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
                let target = (id != 0).then_some(id);
                log::info!("session {session} selects {}", if id == 0 { "the full screen".to_string() } else { format!("window {id:#x}") });
                if !self.switch_capture(target) && target.is_some() {
                    log::warn!("window {id:#x} could not be captured");
                }
                self.broadcast_capture_mode(None);
            }
            "viewport_lock_request" => {
                let locked = m.field("locked").and_then(|v| v.as_bool()).unwrap_or(false);
                let f = |k: &str, d: f64| m.field(k).and_then(|v| v.as_f64()).unwrap_or(d);
                state::set_crop(locked.then(|| [f("x", 0.0), f("y", 0.0), f("width", 1.0), f("height", 1.0)]));
                self.video.keyframe.store(true, Ordering::SeqCst);
            }
            "video_resume" | "stream_request" => self.video.keyframe.store(true, Ordering::SeqCst),
            // Pausing is the client's choice; the encoder keeps running for other clients.
            "audio_enable_request" | "video_pause" => {}
            "quality_feedback" => {
                if let Some(q) = m.field("quality").and_then(|v| v.as_f64()) {
                    self.video.report_quality(q);
                }
            }
            "bitrate_cap_request" => {
                let cap = m.field("bitsPerSecond").and_then(|v| v.as_u64()).unwrap_or(0);
                log::info!("session {session}: bitrate cap {}", if cap == 0 { "lifted".to_string() } else { format!("{} kbps", cap / 1000) });
                self.video.bitrate_cap.store(cap, Ordering::SeqCst);
            }
            other => log::info!("session {session}: {other} (not handled yet)"),
        }
    }

    fn controller(&self, _s: SessionId, attached: bool, r: &ControllerReport) {
        if !crate::settings::get().controller_enabled {
            return;
        }
        self.gamepad.report(attached, r);
    }

    fn keyframe_needed(&self) {
        self.video.keyframe.store(true, Ordering::SeqCst);
    }
}

/// `--settings[=general|controls|display|devices]`, `--picker` and `--connect` (the viewer's
/// Connect window): what a second launch asks
/// the running Beacon to open.
fn open_request() -> usize {
    for a in std::env::args() {
        match a.as_str() {
            "--settings" | "--settings=general" => return 0,
            "--settings=controls" => return 1,
            "--settings=display" => return 2,
            "--settings=devices" => return 3,
            "--picker" => return 9,
            "--connect" => return 10,
            _ => {}
        }
    }
    0
}

pub fn run() {
    // `--view <host>`: the viewer's test hook, a process of its own beside the running Beacon.
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--view") {
        logging::init_file("viewer.log");
        unsafe {
            let _ = windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        }
        crate::viewer::run_test(&args);
        return;
    }
    // One Beacon per Windows account: starting it again opens Settings in the running one.
    unsafe {
        use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
        let _mutex = windows::Win32::System::Threading::CreateMutexW(None, false, windows::core::w!("Local\\BeaconForWindows"));
        if GetLastError() == ERROR_ALREADY_EXISTS {
            use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, PostMessageW};
            if let Ok(tray) = FindWindowW(windows::core::w!("BeaconTray"), windows::core::PCWSTR::null()) {
                // This launch is what the person just did, so it may hand the front to Beacon.
                let _ = windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(windows::Win32::UI::WindowsAndMessaging::ASFW_ANY);
                let _ = PostMessageW(Some(tray), ui::WM_OPEN_SETTINGS, windows::Win32::Foundation::WPARAM(open_request()), windows::Win32::Foundation::LPARAM(0));
            }
            return;
        }
        std::mem::forget(_mutex);
    }
    logging::init();
    unsafe {
        let _ = windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = windows::Win32::System::WinRT::RoInitialize(windows::Win32::System::WinRT::RO_INIT_MULTITHREADED);
    }
    if std::env::args().any(|a| a == "--forget-all") {
        DpapiStore::open(logging::data_dir().join("paired-devices.json")).forget_all();
        log::info!("forgot every paired device");
        return;
    }
    let store = Arc::new(DpapiStore::open(logging::data_dir().join("paired-devices.json")));
    #[cfg(feature = "dev-harness")]
    {
        use beacon_host_core::PairingStore;
        let secret: [u8; 32] = hex::decode("5e1f2a9c4d7b3e6a8f0c1d2e3b4a5968778695a4b3c2d1e0f1e2d3c4b5a69788").unwrap().try_into().unwrap();
        store.store("harness-client", "latency harness", secret);
        log::warn!("TEST BUILD: the latency harness client is pre-paired");
    }
    log::info!("Beacon for Windows {} starting, {} paired device(s)", env!("CARGO_PKG_VERSION"), store.count());

    let (_, _, w, h) = primary_monitor_rect();
    let caps = HostCapabilities {
        device_name: Some(discovery::computer_name()),
        remote_hosts: discovery::tailscale_addresses(),
        host_platform: Some("windows".into()),
        anywhere_host: Some(crate::anywhere::host_id()),
        supports_pointer: true,
        // keyEvent, hover and the middle button from a Beacon viewer (BEAM-155).
        supports_desktop_input: true,
        supports_window_selection: true,
        // Only with ViGEmBus installed (it needs x64 Windows).
        supports_controller_input: crate::gamepad::available() && crate::settings::get().controller_enabled,
        supports_audio_toggle: true,
        controls: crate::controls::wire(),
        maximum_video_dimension: Some(w.max(h) as u32),
        // HEVC first when a hardware HEVC encoder exists, like Beacon for Mac.
        video_codecs: if crate::mf::MfEncoder::hevc_available() { vec![VideoCodec::Hevc, VideoCodec::H264] } else { vec![VideoCodec::H264] },
        // AAC first when Windows' encoder works here (Beam asks for it first), PCM otherwise.
        audio_codecs: if crate::aac::AacEncoder::new(48000, 128).is_ok() { vec![AudioCodec::AacLc, AudioCodec::PcmF32le] } else { vec![AudioCodec::PcmF32le] },
        ..Default::default()
    };
    let latest = Arc::new(Latest::default());
    let app = Arc::new(App {
        host: Mutex::new(None),
        video: video::VideoControl::new(),
        audio_format: Arc::new(Mutex::new(None)),
        latest: latest.clone(),
        capture: Mutex::new(None),
        client_kinds: Mutex::new(std::collections::HashMap::new()),
        cursor: std::sync::atomic::AtomicBool::new(true),
        me: std::sync::OnceLock::new(),
        gamepad: crate::gamepad::Gamepad::new(),
    });
    let _ = app.me.set(Arc::downgrade(&app));
    let host = Host::new(caps, store.clone(), app.clone());
    // A stream starts at the preferred quality until the phone asks for another.
    *app.video.preset.lock().unwrap() = crate::settings::get().preferred_preset;
    // UDP media (rtc2) on by default; BEACON_NO_UDP=1 keeps everything on TCP.
    host.offer_rtc.store(std::env::var_os("BEACON_NO_UDP").is_none(), std::sync::atomic::Ordering::Relaxed);
    *app.host.lock().unwrap() = Some(host.clone());

    if !app.switch_capture(None) {
        log::error!("screen capture failed to start (is Beacon running in the signed-in desktop session?)");
    }
    match host.listen(format!("0.0.0.0:{DEFAULT_PORT}").parse().unwrap()) {
        Ok(addr) => log::info!("listening on {addr}"),
        Err(e) => {
            log::error!("cannot listen on port {DEFAULT_PORT}: {e}");
            return;
        }
    }
    let _mdns = discovery::advertise(DEFAULT_PORT);
    // Relayed sessions report what TURN carried on the relay registration (BEAM-154).
    host.set_usage_reporter(Arc::new(|session: &str, bytes: u64| crate::anywhere::report_usage(session, bytes)));
    crate::anywhere::start(host.clone());
    // What this PC holds: Beam Unlimited from the web or a paired device (BEAM-155).
    crate::purchases::start();

    let running = Arc::new(AtomicBool::new(true));
    if std::env::var_os("BEACON_NO_AUDIO").is_none() {
        let (host, running, fmt) = (host.clone(), running.clone(), app.audio_format.clone());
        std::thread::Builder::new().name("beacon-audio".into()).spawn(move || audio::run(host, running, fmt)).ok();
    }
    {
        let (host, latest, control) = (host.clone(), latest.clone(), app.video.clone());
        std::thread::Builder::new().name("beacon-video".into()).spawn(move || video::run(host, latest, control)).ok();
    }
    // Keep capture and Bonjour alive for the life of the process.
    let _keep = _mdns;
    let actions = {
        let (app_d, host_d) = (app.clone(), host.clone());
        let (store_f, host_f) = (store.clone(), host.clone());
        let host_s = host.clone();
        let host_c = host.clone();
        let (host_g, app_g) = (host.clone(), app.clone());
        let app_p = app.clone();
        ui::UiActions {
            stop_streaming: Box::new(move || {
                log::info!("stop streaming from the menu");
                host_s.disconnect_all();
            }),
            controls_changed: Box::new(move || {
                // Like Beacon for Mac: a phone gets the bar when it signs in.
                host_c.set_capabilities(|c| c.controls = crate::controls::wire());
            }),
            controller_changed: Box::new(move || {
                let on = crate::gamepad::available() && crate::settings::get().controller_enabled;
                host_g.set_capabilities(|c| c.supports_controller_input = on);
                app_g.gamepad.unplug();
            }),
            current_preset: Box::new(move || app_p.video.preset.lock().unwrap().clone()),
            select_display: Box::new(move |name| {
                log::info!("streaming display {name}");
                state::set_display_name(&name);
                if state::get().window.is_none() {
                    app_d.switch_capture(None);
                }
                let (_, _, w, h) = crate::capture::primary_monitor_rect();
                host_d.set_capabilities(|c| c.maximum_video_dimension = Some(w.max(h) as u32));
            }),
            select_window: {
                let app_w = app.clone();
                Box::new(move |window: Option<u32>| {
                    if app_w.switch_capture(window) || window.is_none() {
                        app_w.broadcast_capture_mode(None);
                    }
                })
            },
            forget_device: Box::new(move |id| {
                store_f.forget(&id);
                host_f.unpair(&id);
                log::info!("forgot a paired device");
            }),
        }
    };
    ui::start(host, store, actions);
    loop {
        std::thread::park();
    }
}
