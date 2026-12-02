//! The stream window (BEAM-155): a native Win32 window that shows the other computer and
//! sends it this PC's mouse and keyboard while it has focus.
//!
//! - Video: a decode thread (Media Foundation) hands the newest picture to this thread, which
//!   draws it with Direct3D 11 letterboxed at the host's aspect ratio. Resizable; F11 is
//!   borderless full screen.
//! - Sound: the host's audio through WASAPI, with a mute toggle.
//! - Input: mouse hover, moves, buttons with click counts and the wheel in pixels; keys as
//!   physical keys (`keyEvent`), system keys included (Win, Alt+Tab, Ctrl+Esc) through a
//!   low-level keyboard hook. Ctrl+Alt+Shift lets go of the keyboard and mouse and opens the
//!   menu: quality, mute, full screen, disconnect. A click in the stream takes them back.
//! - The free tier is counted here, a second at a time while frames arrive.

use super::decode::{Decoder, Picture};
use super::net::{Conn, HostInfo, Media, Sink};
use super::render::Renderer;
use super::sound::{Feed, Player};
use super::usage;
use beacon_host_core::phoros_wire::message::{pointer_button, pointer_phase, ControlMessage};
use beacon_host_core::phoros_wire::packet::VideoCodec;
use serde_json::json;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const CLASS: PCWSTR = w!("BeaconViewer");
const WM_FRAME: u32 = WM_APP + 1;
const WM_EVENT: u32 = WM_APP + 2;
const WM_SHOW_MENU: u32 = WM_APP + 3;
const WM_FULLSCREEN: u32 = WM_APP + 4;
const TIMER_TICK: usize = 1;
const TIMER_MOVE: usize = 2;
const TIMER_HINT: usize = 3;
const TIMER_MENU: usize = 4;
/// The test hook closes an ended window after a few seconds (people close it themselves).
const TIMER_ENDED: usize = 5;

// Menu commands. System menu commands need the low four bits clear and stay under 0xF000.
const ID_QUALITY: usize = 0x1000;
const ID_MUTE: usize = 0x2000;
const ID_FULLSCREEN: usize = 0x2010;
const ID_DISCONNECT: usize = 0x2020;
const ID_SHORTCUTS: usize = 0x2030;

/// No picture for this long ends the session (Beacon for Mac's limit). A Beacon host sends a
/// frame at least every 2 s even when nothing changes.
const MEDIA_STALL: Duration = Duration::from_secs(10);

/// Beam's presets the menu offers, as Beacon for Mac's viewer lists them: id, label, longest
/// edge (0: native).
const PRESETS: &[(&str, &str, u32)] = &[
    ("auto", "Auto", 0),
    ("360p30", "360p \u{00B7} 30 fps", 640),
    ("480p30", "480p \u{00B7} 30 fps", 854),
    ("720p30", "720p \u{00B7} 30 fps", 1280),
    ("720p60", "720p \u{00B7} 60 fps", 1280),
    ("1080p30", "1080p \u{00B7} 30 fps", 1920),
    ("1080p60", "1080p \u{00B7} 60 fps", 1920),
    ("1440p30", "1440p \u{00B7} 30 fps", 2560),
    ("1440p60", "1440p \u{00B7} 60 fps", 2560),
    ("2160p30", "4K \u{00B7} 30 fps", 3840),
    ("2160p60", "4K \u{00B7} 60 fps", 3840),
    ("native30", "Native \u{00B7} 30 fps", 0),
    ("native60", "Native \u{00B7} 60 fps", 0),
];

/// How the window closed.
#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    /// The person closed it or chose Disconnect.
    Closed,
    /// The connection ended, with the reason.
    Ended(String),
    /// Today's free streaming ran out.
    OutOfTime,
    /// The test hook's time was up.
    TestDone,
}

/// What a run measured, for the test hook.
#[derive(Default, Debug)]
pub struct Report {
    pub decoded: u64,
    pub decode_errors: u64,
    pub decoder: String,
    pub decoder_hardware: bool,
    pub renderer_hardware: bool,
    pub presents: u64,
    pub picture: (u32, u32),
    pub audio_frames_played: u64,
    pub audio_frames_dropped: u64,
    pub seconds: f64,
    pub preset: String,
    pub rtc_path: Option<(String, String)>,
    pub keys_sent: u64,
}

enum VideoMsg {
    ParameterSets(VideoCodec, Vec<u8>),
    Frame { annex_b: Vec<u8>, keyframe: bool },
    Stop,
}

/// What the network side, the decode thread and the window share.
struct Shared {
    hwnd: AtomicIsize,
    events: Mutex<VecDeque<Media>>,
    video: Mutex<Sender<VideoMsg>>,
    backlog: AtomicUsize,
    latest: Mutex<Option<Picture>>,
    decoded: AtomicU64,
    decode_errors: AtomicU64,
    decoder: Mutex<(String, bool)>,
    /// The decoder wants a keyframe: the window asks the host (rate limited).
    want_keyframe: AtomicBool,
    player: Player,
}

impl Shared {
    fn post(&self, msg: u32) {
        let h = self.hwnd.load(Ordering::SeqCst);
        if h != 0 {
            unsafe {
                let _ = PostMessageW(Some(HWND(h as *mut _)), msg, WPARAM(0), LPARAM(0));
            }
        }
    }
}

/// Made before connecting, so media that arrives before the window exists is kept.
pub struct Session {
    shared: Arc<Shared>,
    video_rx: Option<Receiver<VideoMsg>>,
}

impl Session {
    pub fn new() -> Session {
        let (tx, rx) = channel();
        let shared = Arc::new(Shared {
            hwnd: AtomicIsize::new(0),
            events: Mutex::new(VecDeque::new()),
            video: Mutex::new(tx),
            backlog: AtomicUsize::new(0),
            latest: Mutex::new(None),
            decoded: AtomicU64::new(0),
            decode_errors: AtomicU64::new(0),
            decoder: Mutex::new((String::new(), false)),
            want_keyframe: AtomicBool::new(false),
            player: Player::start(),
        });
        Session { shared, video_rx: Some(rx) }
    }

    /// Where the connection delivers everything.
    pub fn sink(&self) -> Sink {
        let s = self.shared.clone();
        Arc::new(move |m: Media| match m {
            Media::ParameterSets { codec, annex_b } => {
                let _ = s.video.lock().unwrap().send(VideoMsg::ParameterSets(codec, annex_b));
            }
            Media::Frame { annex_b, keyframe, .. } => {
                s.backlog.fetch_add(1, Ordering::SeqCst);
                let _ = s.video.lock().unwrap().send(VideoMsg::Frame { annex_b, keyframe });
            }
            Media::Audio { codec, data } => s.player.feed(Feed::Chunk { codec, data }),
            Media::AudioFormat { rate, channels } => s.player.feed(Feed::Format { rate, channels }),
            other => {
                s.events.lock().unwrap().push_back(other);
                s.post(WM_EVENT);
            }
        })
    }
}

/// Decodes on its own thread and hands the newest picture to the window.
fn decode_loop(rx: Receiver<VideoMsg>, s: Arc<Shared>) {
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
    }
    let mut decoder: Option<Decoder> = None;
    let mut sets: Option<(VideoCodec, Vec<u8>)> = None;
    let mut waiting_for_keyframe = true;
    while let Ok(msg) = rx.recv() {
        match msg {
            VideoMsg::Stop => break,
            VideoMsg::ParameterSets(codec, bytes) => {
                if decoder.as_ref().is_some_and(|d| d.codec != codec) {
                    decoder = None;
                }
                sets = Some((codec, bytes));
            }
            VideoMsg::Frame { annex_b, keyframe } => {
                let backlog = s.backlog.fetch_sub(1, Ordering::SeqCst).saturating_sub(1);
                // Too far behind (a slow decoder): skip to the next keyframe and ask for one.
                if backlog > 45 && !keyframe {
                    if !waiting_for_keyframe {
                        log::warn!("viewer: decoding fell {backlog} frames behind; skipping to a keyframe");
                        s.want_keyframe.store(true, Ordering::SeqCst);
                    }
                    waiting_for_keyframe = true;
                    continue;
                }
                if waiting_for_keyframe && !keyframe {
                    continue;
                }
                // No parameter sets yet (lost while rtc2 came up): a keyframe that carries its
                // own SPS decodes as it is; otherwise ask the host for sets and a keyframe.
                let (codec, ps) = match sets.clone() {
                    Some(v) => v,
                    None if keyframe && has_parameter_sets(&annex_b) => (if decoder.as_ref().is_some_and(|d| d.codec == VideoCodec::Hevc) { VideoCodec::Hevc } else { VideoCodec::H264 }, vec![]),
                    None => {
                        if keyframe {
                            s.want_keyframe.store(true, Ordering::SeqCst);
                        }
                        continue;
                    }
                };
                if decoder.is_none() {
                    match Decoder::new(codec) {
                        Ok(d) => {
                            *s.decoder.lock().unwrap() = (d.name.clone(), d.hardware);
                            decoder = Some(d);
                        }
                        Err(e) => {
                            log::error!("viewer: no {codec:?} decoder: {e}");
                            s.decode_errors.fetch_add(1, Ordering::Relaxed);
                            continue;
                        }
                    }
                }
                waiting_for_keyframe = false;
                let input = if keyframe { [ps.as_slice(), annex_b.as_slice()].concat() } else { annex_b };
                match decoder.as_mut().unwrap().decode(&input) {
                    Ok(pictures) => {
                        if let Some(p) = pictures.into_iter().last() {
                            s.decoded.fetch_add(1, Ordering::Relaxed);
                            *s.latest.lock().unwrap() = Some(p);
                            s.post(WM_FRAME);
                        }
                    }
                    Err(e) => {
                        let n = s.decode_errors.fetch_add(1, Ordering::Relaxed);
                        if n < 5 {
                            log::warn!("viewer: decode error: {e}");
                        }
                        decoder = None;
                        waiting_for_keyframe = true;
                        s.want_keyframe.store(true, Ordering::SeqCst);
                    }
                }
            }
        }
    }
}

/// True when an Annex B access unit carries an H.264 SPS (NAL type 7) in band.
fn has_parameter_sets(annex_b: &[u8]) -> bool {
    annex_b.windows(4).any(|w| w[0] == 0 && w[1] == 0 && w[2] == 1 && w[3] & 0x1F == 7)
}

/// The display's refresh rate (sent as `maximumFrameRate`).
pub fn refresh_rate() -> u32 {
    unsafe {
        let mut dm = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
        if EnumDisplaySettingsW(PCWSTR::null(), ENUM_CURRENT_SETTINGS, &mut dm).as_bool() && dm.dmDisplayFrequency > 1 {
            return dm.dmDisplayFrequency;
        }
    }
    60
}

/// For the test hook: ends the run after `seconds`.
pub struct TestRun {
    pub seconds: u64,
}

struct State {
    hwnd: HWND,
    conn: Arc<Conn>,
    info: HostInfo,
    shared: Arc<Shared>,
    renderer: Option<Renderer>,
    captured: bool,
    /// HID usages this window sent down and hasn't sent up yet.
    keys: Vec<u16>,
    buttons: Vec<&'static str>,
    last_click: Option<(Instant, i32, i32, &'static str, u32)>,
    move_sent: Instant,
    move_pending: Option<(f64, f64)>,
    fullscreen: Option<(WINDOWPLACEMENT, WINDOW_STYLE)>,
    preset: String,
    /// What the host streams now (its quality_changed), for "Auto (720p · 30 fps)".
    streaming_preset: Option<String>,
    /// Shortcuts with the Windows key go to the host (settings: viewer_send_shortcuts).
    send_shortcuts: bool,
    /// Frames received so far (TCP and rtc2) and when that last grew.
    media_seen: u64,
    media_at: Instant,
    muted: bool,
    rtc: bool,
    outcome: Option<Outcome>,
    test: Option<TestRun>,
    started: Instant,
    last_decoded: u64,
    last_lost: u64,
    last_keyframe_ask: Instant,
    keys_sent: u64,
    hint: bool,
    sys_menu_ready: bool,
    /// The connection ended with this reason: the window shows it on black until closed.
    ended: Option<String>,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
    static HOOK: RefCell<HHOOK> = RefCell::new(HHOOK::default());
}

/// Runs `f` on the window's state unless it is already in use (a menu loop inside a
/// handler can call back in); then returns None.
fn with<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    STATE.with(|s| s.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

fn register() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| unsafe {
        let instance = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            lpszClassName: CLASS,
            hIcon: LoadIconW(Some(instance.into()), PCWSTR(1 as _)).unwrap_or_default(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
            ..Default::default()
        };
        RegisterClassW(&wc);
    });
}

/// The title's note when the host drops input until its OS allows it.
fn view_only_note(name: &str) -> String {
    format!("View only. To control it, allow Beacon in Privacy & Security, Accessibility on {name}.")
}

fn title(s: &State) -> String {
    let via = if s.info.relayed { " \u{00B7} Through Beam Anywhere" } else { "" };
    let base = format!("{} \u{00B7} Beacon{via}", s.info.name);
    if s.ended.is_some() {
        format!("{} \u{00B7} Beacon \u{00B7} Disconnected", s.info.name)
    } else if s.info.input_needs_permission {
        // Shown for the whole session: input is still sent in case it's allowed meanwhile.
        format!("{base} \u{00B7} {}", view_only_note(&s.info.name))
    } else if !s.captured {
        format!("{base} \u{00B7} Click the stream to control it")
    } else if s.hint {
        format!("{base} \u{00B7} Ctrl+Alt+Shift for the menu")
    } else {
        base
    }
}

fn set_title(s: &State) {
    unsafe {
        let _ = SetWindowTextW(s.hwnd, &HSTRING::from(title(s)));
    }
}

/// Opens the window and runs it until it closes. Blocks the calling thread (its own message
/// loop and keyboard hook live on it).
pub fn run(mut session: Session, conn: Conn, info: HostInfo, preset: &str, test: Option<TestRun>) -> (Outcome, Report) {
    register();
    let shared = session.shared.clone();
    let decoder_thread = {
        let rx = session.video_rx.take().unwrap();
        let s = shared.clone();
        std::thread::Builder::new().name("viewer-decode".into()).spawn(move || decode_loop(rx, s)).ok()
    };
    let conn = Arc::new(conn);
    let hwnd = unsafe {
        let instance = GetModuleHandleW(None).unwrap_or_default();
        // 16:9 at up to 1280 points wide, inside the work area.
        let mut work = RECT::default();
        let _ = SystemParametersInfoW(SPI_GETWORKAREA, 0, Some(&mut work as *mut _ as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
        let dpi = windows::Win32::UI::HiDpi::GetDpiForSystem().max(96) as f64 / 96.0;
        let ww = (work.right - work.left) as f64;
        let wh = (work.bottom - work.top) as f64;
        let cw = (1280.0 * dpi).min(ww * 0.8).min((wh * 0.8 - 40.0) * 16.0 / 9.0);
        let ch = cw * 9.0 / 16.0;
        let mut rc = RECT { left: 0, top: 0, right: cw as i32, bottom: ch as i32 };
        let _ = AdjustWindowRectEx(&mut rc, WS_OVERLAPPEDWINDOW, false, WINDOW_EX_STYLE(0));
        let (w, h) = (rc.right - rc.left, rc.bottom - rc.top);
        let x = work.left + ((ww as i32 - w) / 2).max(0);
        let y = work.top + ((wh as i32 - h) / 2).max(0);
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            CLASS,
            &HSTRING::from(format!(
                "{} \u{00B7} Beacon{}{}",
                info.name,
                if info.relayed { " \u{00B7} Through Beam Anywhere" } else { "" },
                if info.input_needs_permission { format!(" \u{00B7} {}", view_only_note(&info.name)) } else { String::new() }
            )),
            WS_OVERLAPPEDWINDOW,
            x,
            y,
            w,
            h,
            None,
            None,
            Some(instance.into()),
            None,
        )
    };
    let Ok(hwnd) = hwnd else {
        conn.close();
        let _ = shared.video.lock().unwrap().send(VideoMsg::Stop);
        return (Outcome::Ended("The stream window couldn't open.".into()), Report::default());
    };
    unsafe {
        let dark: windows::core::BOOL = crate::ui::dark_mode().into();
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark as *const _ as *const _, std::mem::size_of::<windows::core::BOOL>() as u32);
    }
    let renderer = match Renderer::new(hwnd) {
        Ok(r) => Some(r),
        Err(e) => {
            log::error!("viewer: Direct3D 11 failed: {e}");
            None
        }
    };
    let state = State {
        hwnd,
        conn: conn.clone(),
        info: info.clone(),
        shared: shared.clone(),
        renderer,
        captured: true,
        keys: vec![],
        buttons: vec![],
        last_click: None,
        move_sent: Instant::now(),
        move_pending: None,
        fullscreen: None,
        preset: preset.to_string(),
        streaming_preset: None,
        send_shortcuts: crate::settings::get().viewer_send_shortcuts,
        media_seen: 0,
        media_at: Instant::now(),
        muted: false,
        rtc: false,
        outcome: None,
        test,
        started: Instant::now(),
        last_decoded: 0,
        last_lost: 0,
        last_keyframe_ask: Instant::now() - Duration::from_secs(5),
        keys_sent: 0,
        hint: true,
        sys_menu_ready: false,
        ended: None,
    };
    STATE.with(|s| *s.borrow_mut() = Some(state));
    shared.hwnd.store(hwnd.0 as isize, Ordering::SeqCst);
    super::set_stream_window(hwnd.0 as isize);
    usage::stream_started();
    unsafe {
        build_system_menu(hwnd);
        with(|s| s.sys_menu_ready = true);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        SetTimer(Some(hwnd), TIMER_TICK, 1000, None);
        SetTimer(Some(hwnd), TIMER_HINT, 6000, None);
        let instance = GetModuleHandleW(None).unwrap_or_default();
        match SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_hook), Some(instance.into()), 0) {
            Ok(h) => HOOK.with(|k| *k.borrow_mut() = h),
            Err(e) => log::warn!("viewer: no keyboard hook ({e}); system keys stay on this PC"),
        }
        // Anything that arrived before the window existed.
        let _ = PostMessageW(Some(hwnd), WM_EVENT, WPARAM(0), LPARAM(0));
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        let hook = HOOK.with(|k| std::mem::take(&mut *k.borrow_mut()));
        if !hook.is_invalid() {
            let _ = UnhookWindowsHookEx(hook);
        }
    }
    shared.hwnd.store(0, Ordering::SeqCst);
    super::set_stream_window(0);
    let state = STATE.with(|s| s.borrow_mut().take()).unwrap();
    let rtc_path = conn.rtc_path().map(|(a, b)| (a.to_string(), b.to_string()));
    conn.close();
    let _ = shared.video.lock().unwrap().send(VideoMsg::Stop);
    if let Some(t) = decoder_thread {
        let _ = t.join();
    }
    shared.player.feed(Feed::Stop);
    usage::flush();
    let (decoder, decoder_hardware) = shared.decoder.lock().unwrap().clone();
    let report = Report {
        decoded: shared.decoded.load(Ordering::Relaxed),
        decode_errors: shared.decode_errors.load(Ordering::Relaxed),
        decoder,
        decoder_hardware,
        renderer_hardware: state.renderer.as_ref().is_some_and(|r| r.hardware),
        presents: state.renderer.as_ref().map_or(0, |r| r.presents),
        picture: state.renderer.as_ref().map_or((0, 0), |r| r.visible),
        audio_frames_played: shared.player.frames_played.load(Ordering::Relaxed),
        audio_frames_dropped: shared.player.frames_dropped.load(Ordering::Relaxed),
        seconds: state.started.elapsed().as_secs_f64(),
        preset: state.preset.clone(),
        rtc_path,
        keys_sent: state.keys_sent,
    };
    (state.outcome.unwrap_or(Outcome::Closed), report)
}

// ---- Menu ----

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn add(menu: HMENU, flags: MENU_ITEM_FLAGS, id: usize, text: &str) {
    let t = wide(text);
    unsafe {
        let _ = AppendMenuW(menu, flags, id, PCWSTR(t.as_ptr()));
    }
}

/// The presets this host can stream (by its display's longest edge).
fn presets_for(max: u32) -> Vec<(usize, &'static str, &'static str)> {
    PRESETS.iter().enumerate().filter(|(_, p)| p.2 == 0 || p.2 <= max.max(1280)).map(|(i, p)| (i, p.0, p.1)).collect()
}

fn fill_menu(menu: HMENU, s: &State, popup: bool) {
    unsafe {
        if popup {
            add(menu, MF_STRING | MF_DISABLED, 0, "Keyboard and mouse released. Click the stream to control it.");
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        }
        if let Ok(q) = CreatePopupMenu() {
            for (i, id, label) in presets_for(s.info.maximum_video_dimension) {
                let check = if s.preset == id { MF_CHECKED } else { MF_UNCHECKED };
                // Auto says what it picked, like Beacon for Mac's quality menu.
                let now = s.streaming_preset.as_deref().filter(|p| id == "auto" && s.preset == "auto" && *p != "auto");
                let text = match now.and_then(|p| PRESETS.iter().find(|x| x.0 == p)) {
                    Some(p) => format!("Auto ({})", p.1),
                    None => label.to_string(),
                };
                add(q, MF_STRING | check, ID_QUALITY + i * 16, &text);
            }
            add(menu, MF_POPUP, q.0 as usize, "Quality");
        }
        if s.info.supports_desktop_input {
            add(menu, MF_STRING | if s.send_shortcuts { MF_CHECKED } else { MF_UNCHECKED }, ID_SHORTCUTS, "Send Keyboard Shortcuts");
        }
        add(menu, MF_STRING | if s.muted { MF_CHECKED } else { MF_UNCHECKED }, ID_MUTE, "Mute Sound");
        add(menu, MF_STRING | if s.fullscreen.is_some() { MF_CHECKED } else { MF_UNCHECKED }, ID_FULLSCREEN, "Full Screen\tF11");
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        add(menu, MF_STRING, ID_DISCONNECT, "Disconnect");
    }
}

/// The title bar's menu (Alt+Space or a click on the icon) has the same items.
fn build_system_menu(hwnd: HWND) {
    unsafe {
        let _ = GetSystemMenu(hwnd, true); // back to the default
        let sys = GetSystemMenu(hwnd, false);
        if sys.is_invalid() {
            return;
        }
        let _ = AppendMenuW(sys, MF_SEPARATOR, 0, PCWSTR::null());
        if let Some(()) = with(|s| fill_menu(sys, s, false)) {}
    }
}

fn show_menu(hwnd: HWND) {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        if with(|s| fill_menu(menu, s, true)).is_none() {
            let _ = DestroyMenu(menu);
            return;
        }
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, pt.x, pt.y, Some(0), hwnd, None);
        let _ = DestroyMenu(menu);
        if cmd.0 != 0 {
            command(hwnd, cmd.0 as usize);
        }
    }
}

fn command(hwnd: HWND, id: usize) {
    match id {
        ID_MUTE => {
            with(|s| {
                s.muted = !s.muted;
                s.shared.player.muted.store(s.muted, Ordering::SeqCst);
                if s.info.supports_audio_toggle {
                    s.conn.send(&ControlMessage::new("audio_enable_request", Some(json!({ "enabled": !s.muted }))));
                }
            });
            build_system_menu(hwnd);
        }
        ID_SHORTCUTS => {
            with(|s| {
                s.send_shortcuts = !s.send_shortcuts;
                let on = s.send_shortcuts;
                crate::settings::update(|x| x.viewer_send_shortcuts = on);
                log::info!("viewer: shortcuts with the Windows key {}", if on { "go to the host" } else { "stay on this PC" });
                if !on {
                    s.release_win();
                }
            });
            build_system_menu(hwnd);
        }
        ID_FULLSCREEN => toggle_fullscreen(hwnd),
        ID_DISCONNECT => unsafe {
            let _ = DestroyWindow(hwnd);
        },
        id if (ID_QUALITY..ID_QUALITY + PRESETS.len() * 16).contains(&id) => {
            let preset = PRESETS[(id - ID_QUALITY) / 16].0;
            with(|s| {
                log::info!("viewer: quality {preset}");
                s.preset = preset.to_string();
                if s.test.is_none() {
                    crate::settings::update(|x| x.viewer_preset = preset.to_string());
                }
                s.conn.send(&ControlMessage::new("quality_request", Some(json!({ "preset": preset }))));
            });
            build_system_menu(hwnd);
        }
        _ => {}
    }
}

fn toggle_fullscreen(hwnd: HWND) {
    let saved = with(|s| s.fullscreen.take()).flatten();
    unsafe {
        match saved {
            Some((placement, style)) => {
                SetWindowLongPtrW(hwnd, GWL_STYLE, style.0 as isize);
                let _ = SetWindowPlacement(hwnd, &placement);
                let _ = SetWindowPos(hwnd, None, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_FRAMECHANGED);
            }
            None => {
                let mut placement = WINDOWPLACEMENT { length: std::mem::size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
                let _ = GetWindowPlacement(hwnd, &mut placement);
                let style = WINDOW_STYLE(GetWindowLongPtrW(hwnd, GWL_STYLE) as u32);
                let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
                let _ = GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut mi);
                with(|s| s.fullscreen = Some((placement, style)));
                SetWindowLongPtrW(hwnd, GWL_STYLE, ((style.0 & !WS_OVERLAPPEDWINDOW.0) | WS_POPUP.0 | WS_VISIBLE.0) as isize);
                let r = mi.rcMonitor;
                let _ = SetWindowPos(hwnd, Some(HWND_TOP), r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOOWNERZORDER | SWP_FRAMECHANGED);
            }
        }
    }
    build_system_menu(hwnd);
}

// ---- Input ----

impl State {
    fn focused(&self) -> bool {
        unsafe { GetForegroundWindow() == self.hwnd }
    }

    /// A client point to the frame (0...1), or None in the black bars.
    fn frame_point(&self, x: i32, y: i32, clamp: bool) -> Option<(f64, f64)> {
        let (rx, ry, rw, rh) = self.renderer.as_ref()?.content_rect();
        let nx = (x as f64 - rx as f64) / rw.max(1.0) as f64;
        let ny = (y as f64 - ry as f64) / rh.max(1.0) as f64;
        if clamp {
            return Some((nx.clamp(0.0, 1.0), ny.clamp(0.0, 1.0)));
        }
        ((0.0..=1.0).contains(&nx) && (0.0..=1.0).contains(&ny)).then_some((nx, ny))
    }

    /// Adds the host's click-mode button to pointer messages, for a host that routes by it.
    fn tagged(&self, mut m: ControlMessage) -> ControlMessage {
        if !self.info.supports_desktop_input {
            if let (Some(id), Some(p)) = (self.info.click_control.as_ref(), m.payload.as_mut()) {
                p["controlID"] = json!(id);
            }
        }
        m
    }

    fn send_move(&mut self, nx: f64, ny: f64) {
        let phase = if !self.buttons.is_empty() {
            pointer_phase::MOVE
        } else if self.info.supports_desktop_input {
            pointer_phase::HOVER
        } else {
            return; // an older host would read a buttonless move as a drag
        };
        let button = self.buttons.last().copied();
        let m = self.tagged(ControlMessage::pointer(phase, nx, ny, button));
        self.conn.send(&m);
        self.move_sent = Instant::now();
        self.move_pending = None;
    }

    fn mouse_move(&mut self, x: i32, y: i32) {
        if !self.captured || !self.info.supports_pointer {
            return;
        }
        let Some((nx, ny)) = self.frame_point(x, y, !self.buttons.is_empty()) else { return };
        // At most one move every 6 ms; the last one is sent by the timer.
        if self.move_sent.elapsed() < Duration::from_millis(6) {
            if self.move_pending.is_none() {
                unsafe {
                    SetTimer(Some(self.hwnd), TIMER_MOVE, 8, None);
                }
            }
            self.move_pending = Some((nx, ny));
            return;
        }
        self.send_move(nx, ny);
    }

    fn button(&mut self, button: &'static str, down: bool, x: i32, y: i32) {
        if button == pointer_button::MIDDLE && !self.info.supports_desktop_input {
            return;
        }
        if down {
            let Some((nx, ny)) = self.frame_point(x, y, false) else { return };
            // Click count: the same button again within the double-click time and distance.
            let now = Instant::now();
            let (dx, dy) = unsafe { (GetSystemMetrics(SM_CXDOUBLECLK), GetSystemMetrics(SM_CYDOUBLECLK)) };
            let limit = Duration::from_millis(unsafe { GetDoubleClickTime() } as u64);
            let count = match self.last_click {
                Some((t, lx, ly, b, c)) if b == button && now - t <= limit && (x - lx).abs() <= dx && (y - ly).abs() <= dy => (c % 3) + 1,
                _ => 1,
            };
            self.last_click = Some((now, x, y, button, count));
            if !self.info.supports_pointer {
                return; // sent as one click on the way up
            }
            self.buttons.push(button);
            let mut m = self.tagged(ControlMessage::pointer(pointer_phase::DOWN, nx, ny, Some(button)));
            // "click.count on down" (BEACON-VIEWER.md): only a host with desktop input reads it
            // next to a pointer.
            if count > 1 && self.info.supports_desktop_input {
                if let Some(p) = m.payload.as_mut() {
                    p["click"] = json!({ "x": nx, "y": ny, "button": button, "count": count });
                }
            }
            self.conn.send(&m);
            unsafe {
                SetCapture(self.hwnd);
            }
        } else {
            let (nx, ny) = self.frame_point(x, y, true).unwrap_or((0.5, 0.5));
            if !self.info.supports_pointer {
                if button != pointer_button::MIDDLE {
                    let count = self.last_click.map_or(1, |c| c.4);
                    let mut click = json!({ "x": nx, "y": ny, "button": button });
                    if count > 1 {
                        click["count"] = json!(count);
                    }
                    let m = self.tagged(ControlMessage::media_key(json!({ "click": click })));
                    self.conn.send(&m);
                }
                return;
            }
            let Some(i) = self.buttons.iter().position(|b| *b == button) else { return };
            self.buttons.remove(i);
            let m = self.tagged(ControlMessage::pointer(pointer_phase::UP, nx, ny, Some(button)));
            self.conn.send(&m);
            if self.buttons.is_empty() {
                unsafe {
                    let _ = ReleaseCapture();
                }
            }
        }
    }

    fn wheel(&mut self, x: i32, y: i32, delta: i32, horizontal: bool) {
        if !self.captured || !self.info.supports_pointer {
            return;
        }
        let Some((nx, ny)) = self.frame_point(x, y, false) else { return };
        // 120 per notch is 40 points of content, the same scale Beacon's host uses.
        let points = delta as f64 / 3.0;
        let (dx, dy) = if horizontal { (-points, 0.0) } else { (0.0, points) };
        let m = self.tagged(ControlMessage::scroll(nx, ny, dx, dy));
        self.conn.send(&m);
    }

    /// Lets go of every key and button the host thinks is down.
    fn release_all(&mut self) {
        for usage in std::mem::take(&mut self.keys).into_iter().rev() {
            self.conn.send(&ControlMessage::key_event(usage as u32, false));
        }
        let (nx, ny) = (0.5, 0.5);
        for b in std::mem::take(&mut self.buttons) {
            let m = self.tagged(ControlMessage::pointer(pointer_phase::UP, nx, ny, Some(b)));
            self.conn.send(&m);
        }
        unsafe {
            let _ = ReleaseCapture();
        }
    }

    /// Send Keyboard Shortcuts went off: a Windows key the host holds goes up there.
    fn release_win(&mut self) {
        for usage in [0xE3u16, 0xE7] {
            if self.keys.contains(&usage) {
                self.keys.retain(|u| *u != usage);
                if self.info.supports_desktop_input {
                    self.conn.send(&ControlMessage::key_event(usage as u32, false));
                }
            }
        }
    }

    fn holding(&self, a: u16, b: u16) -> bool {
        self.keys.contains(&a) || self.keys.contains(&b)
    }

    /// One key from the hook. Returns true when it was taken (not passed to this PC).
    fn key(&mut self, vk: u32, scan: u32, extended: bool, down: bool) -> bool {
        if !self.captured || !self.focused() {
            return false;
        }
        let Some(usage) = crate::hid::usage_for(vk as u16, scan as u16, extended) else { return false };
        // Send Keyboard Shortcuts off: the Windows key, and every key pressed while this PC
        // holds it, stay on this PC (Win+D, Win+Tab, Win+L ...).
        if !self.send_shortcuts && !self.keys.contains(&usage) {
            let local_win = unsafe { (GetAsyncKeyState(VK_LWIN.0 as i32) as u16 & 0x8000) != 0 || (GetAsyncKeyState(VK_RWIN.0 as i32) as u16 & 0x8000) != 0 };
            if usage == 0xE3 || usage == 0xE7 || local_win {
                return false;
            }
        }
        let any_modifier = self.keys.iter().any(|u| crate::hid::is_modifier(*u));
        // F11 alone is this window's full screen switch.
        if usage == 0x44 && !any_modifier {
            if down {
                unsafe {
                    let _ = PostMessageW(Some(self.hwnd), WM_FULLSCREEN, WPARAM(0), LPARAM(0));
                }
            }
            return true;
        }
        if down {
            if !self.keys.contains(&usage) {
                self.keys.push(usage);
            }
        } else if !self.keys.contains(&usage) {
            return true; // went down before the capture: this PC never saw it go up either
        } else {
            self.keys.retain(|u| *u != usage);
        }
        if self.info.supports_desktop_input {
            self.conn.send(&ControlMessage::key_event(usage as u32, down));
            self.keys_sent += 1;
        } else if down && !crate::hid::is_modifier(usage) {
            self.legacy_key(vk, scan, usage);
        }
        // Ctrl+Alt+Shift: give the keyboard and mouse back and open the menu.
        if down && self.holding(0xE0, 0xE4) && self.holding(0xE2, 0xE6) && self.holding(0xE1, 0xE5) {
            self.release_all();
            self.captured = false;
            set_title(self);
            unsafe {
                let _ = PostMessageW(Some(self.hwnd), WM_SHOW_MENU, WPARAM(0), LPARAM(0));
            }
        }
        true
    }

    /// For a host without desktop input: Beam's keystroke and specialKey messages, with the
    /// modifier mask in the host's terms (Carbon bits; Beacon for Windows reads ⌘ as Ctrl).
    fn legacy_key(&mut self, vk: u32, scan: u32, usage: u16) {
        let (ctrl, alt, shift, win) = (self.holding(0xE0, 0xE4), self.holding(0xE2, 0xE6), self.holding(0xE1, 0xE5), self.holding(0xE3, 0xE7));
        let windows_host = self.info.platform.as_deref() == Some("windows");
        let mut mask = 0u32;
        if ctrl {
            mask |= if windows_host { 0x100 } else { 0x1000 };
        }
        if win {
            mask |= if windows_host { 0x1000 } else { 0x100 };
        }
        if alt {
            mask |= 0x800;
        }
        if shift {
            mask |= 0x200;
        }
        let special = match usage {
            0x29 => Some("escape"),
            0x2B => Some("tab"),
            0x4F => Some("rightArrow"),
            0x50 => Some("leftArrow"),
            0x51 => Some("downArrow"),
            0x52 => Some("upArrow"),
            0x4A => Some("home"),
            0x4D => Some("end"),
            0x4B => Some("pageUp"),
            0x4E => Some("pageDown"),
            0x4C => Some("forwardDelete"),
            _ => None,
        };
        let f_key = (0x3A..=0x45).contains(&usage).then(|| format!("f{}", usage - 0x39));
        let mut payload = if let Some(name) = special.map(str::to_string).or(f_key) {
            json!({ "specialKey": name })
        } else if usage == 0x28 || usage == 0x58 {
            json!({ "keystroke": "\n" })
        } else if usage == 0x2A {
            json!({ "keystroke": "\u{8}" })
        } else {
            // The character this key types with Shift only (a chord sends the plain key).
            let mut state = [0u8; 256];
            if shift {
                state[0x10] = 0x80;
            }
            let mut buf = [0u16; 8];
            let n = unsafe { ToUnicodeEx(vk, scan, &state, &mut buf, 4, Some(GetKeyboardLayout(0))) };
            if n <= 0 {
                return;
            }
            json!({ "keystroke": String::from_utf16_lossy(&buf[..n as usize]) })
        };
        if mask != 0 {
            payload["keystrokeModifiers"] = json!(mask);
        }
        if let Some(id) = self.info.keyboard_control.as_ref() {
            payload["controlID"] = json!(id);
        }
        self.conn.send(&ControlMessage::media_key(payload));
        self.keys_sent += 1;
    }

    /// The connection ended: the picture goes black with "Disconnected" and the reason, like
    /// Beacon for Mac, and the keyboard and mouse are this PC's again. The window stays until
    /// the person closes it (the test hook closes it after 6 s).
    fn show_ended(&mut self, reason: String) {
        if self.ended.is_some() {
            return;
        }
        self.release_all();
        self.captured = false;
        self.ended = Some(reason);
        set_title(self);
        self.draw_cover();
        unsafe {
            if self.test.is_some() {
                SetTimer(Some(self.hwnd), TIMER_ENDED, 6000, None);
            }
        }
    }

    /// Closes the window from inside a handler that holds the state (WM_CLOSE comes later).
    fn close(&self) {
        unsafe {
            let _ = PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }

    /// Draws the ended cover at the window's size, through the renderer (the flip swap chain
    /// shows nothing GDI paints on the window itself).
    fn draw_cover(&mut self) {
        let Some(reason) = self.ended.clone() else { return };
        let Some(r) = self.renderer.as_mut() else { return };
        if let Some(p) = unsafe { ended_cover(self.hwnd, &reason) } {
            if let Err(e) = r.set_picture(&p) {
                log::warn!("viewer: the ended cover couldn't be drawn: {e}");
            }
        }
        r.draw();
    }

    fn draw_latest(&mut self) {
        let picture = self.shared.latest.lock().unwrap().take();
        if self.ended.is_some() {
            return; // frames still in the decoder don't replace the cover
        }
        let Some(r) = self.renderer.as_mut() else { return };
        if let Some(p) = picture {
            if let Err(e) = r.set_picture(&p) {
                log::warn!("viewer: picture upload failed: {e}");
            }
        }
        r.draw();
    }

    /// Once a second: the free tier, quality feedback for Auto, keyframe requests, a stalled
    /// stream, the test.
    fn tick(&mut self) {
        if self.ended.is_some() {
            return;
        }
        let media = self.conn.stats.frames_tcp.load(Ordering::Relaxed) + self.conn.stats.frames_rtc.load(Ordering::Relaxed);
        if media != self.media_seen {
            self.media_seen = media;
            self.media_at = Instant::now();
        } else if self.media_at.elapsed() >= MEDIA_STALL {
            let reason = format!("The stream from {} stopped.", self.info.name);
            log::info!("viewer: {reason} (no frame for {} s)", MEDIA_STALL.as_secs());
            self.conn.close();
            if self.outcome.is_none() {
                self.outcome = Some(Outcome::Ended(reason.clone()));
            }
            self.show_ended(reason);
            return;
        }
        let decoded = self.shared.decoded.load(Ordering::Relaxed);
        let streaming = decoded > self.last_decoded;
        let new_frames = decoded - self.last_decoded;
        self.last_decoded = decoded;
        if streaming && !usage::add(1).can_stream() {
            log::info!("viewer: today's free streaming is used up");
            self.outcome = Some(Outcome::OutOfTime);
            self.close();
            return;
        }
        let lost = self.conn.stats.frames_lost.load(Ordering::Relaxed);
        let new_lost = lost - self.last_lost;
        self.last_lost = lost;
        if self.preset == "auto" && streaming {
            let backlog = self.shared.backlog.load(Ordering::Relaxed);
            let q = if backlog > 20 { 0.3 } else if new_lost > 0 { (1.0 - new_lost as f64 * 4.0 / new_frames.max(1) as f64).clamp(0.2, 0.8) } else { 1.0 };
            self.conn.send(&ControlMessage::new("quality_feedback", Some(json!({ "quality": q }))));
        }
        // A broken decode, a skipped backlog or missing parameter sets need a fresh start.
        // `video_resume` makes a Beacon send parameter sets and a keyframe; it is harmless
        // when video wasn't paused.
        if self.shared.want_keyframe.load(Ordering::SeqCst) && self.last_keyframe_ask.elapsed() >= Duration::from_secs(1) {
            self.shared.want_keyframe.store(false, Ordering::SeqCst);
            self.last_keyframe_ask = Instant::now();
            self.conn.send(&ControlMessage::new("video_resume", None));
        }
        if let Some(t) = self.test.as_ref() {
            if self.started.elapsed() >= Duration::from_secs(t.seconds) {
                self.outcome = Some(Outcome::TestDone);
                self.close();
            }
        }
    }

    fn event(&mut self, m: Media) {
        match m {
            Media::Quality(p) => {
                self.streaming_preset = Some(p.clone());
                if self.preset != p && self.preset != "auto" {
                    log::info!("viewer: host streams {p}");
                }
                // The host reports what it streams; Auto stays Auto in the menu.
                if self.preset != "auto" {
                    self.preset = p;
                }
            }
            Media::Rtc(up) => {
                self.rtc = up;
                log::info!("viewer: media on {}", if up { "rtc2" } else { "TCP" });
            }
            Media::Ended(reason) => {
                if self.outcome.is_none() {
                    self.outcome = Some(Outcome::Ended(reason.clone()));
                }
                self.show_ended(reason);
            }
            _ => {}
        }
    }
}

unsafe extern "system" fn keyboard_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let k = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
        // Keys Beacon's host plays on this PC are not the person's.
        if k.dwExtraInfo == crate::input::INJECTED_MARK {
            return CallNextHookEx(None, code, wparam, lparam);
        }
        let msg = wparam.0 as u32;
        let down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
        let extended = k.flags.0 & LLKHF_EXTENDED.0 != 0;
        if with(|s| s.key(k.vkCode, k.scanCode, extended, down)) == Some(true) {
            return LRESULT(1);
        }
    }
    CallNextHookEx(None, code, wparam, lparam)
}

fn point(lparam: LPARAM) -> (i32, i32) {
    ((lparam.0 & 0xFFFF) as i16 as i32, ((lparam.0 >> 16) & 0xFFFF) as i16 as i32)
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_FRAME => {
            with(|s| s.draw_latest());
            LRESULT(0)
        }
        WM_EVENT => {
            loop {
                let next = with(|s| s.shared.events.lock().unwrap().pop_front()).flatten();
                let Some(m) = next else { break };
                with(|s| s.event(m));
            }
            LRESULT(0)
        }
        WM_SHOW_MENU => {
            // Opened once Ctrl, Alt and Shift are up: letting go of Alt would close it.
            let down = |vk: VIRTUAL_KEY| GetAsyncKeyState(vk.0 as i32) < 0;
            if down(VK_CONTROL) || down(VK_MENU) || down(VK_SHIFT) {
                SetTimer(Some(hwnd), TIMER_MENU, 30, None);
            } else {
                show_menu(hwnd);
            }
            LRESULT(0)
        }
        WM_FULLSCREEN => {
            toggle_fullscreen(hwnd);
            LRESULT(0)
        }
        WM_TIMER => {
            match wparam.0 {
                TIMER_TICK => {
                    with(|s| s.tick());
                }
                TIMER_MOVE => {
                    let _ = KillTimer(Some(hwnd), TIMER_MOVE);
                    with(|s| {
                        if let Some((x, y)) = s.move_pending.take() {
                            s.send_move(x, y);
                        }
                    });
                }
                TIMER_MENU => {
                    let _ = KillTimer(Some(hwnd), TIMER_MENU);
                    let _ = PostMessageW(Some(hwnd), WM_SHOW_MENU, WPARAM(0), LPARAM(0));
                }
                TIMER_ENDED => {
                    let _ = KillTimer(Some(hwnd), TIMER_ENDED);
                    let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
                TIMER_HINT => {
                    let _ = KillTimer(Some(hwnd), TIMER_HINT);
                    with(|s| {
                        s.hint = false;
                        set_title(s);
                    });
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_SIZE => {
            let (w, h) = ((lparam.0 & 0xFFFF) as u32, ((lparam.0 >> 16) & 0xFFFF) as u32);
            with(|s| {
                if let Some(r) = s.renderer.as_mut() {
                    r.resize(w, h);
                    if s.ended.is_none() {
                        r.draw();
                    }
                }
                if s.ended.is_some() {
                    s.draw_cover();
                }
            });
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let _ = BeginPaint(hwnd, &mut ps);
            let _ = EndPaint(hwnd, &ps);
            with(|s| {
                if let Some(r) = s.renderer.as_mut() {
                    r.draw();
                }
            });
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_MOUSEACTIVATE => {
            // The click that brings the window forward only activates it.
            if GetForegroundWindow() != hwnd {
                return LRESULT(MA_ACTIVATEANDEAT as isize);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_ACTIVATE => {
            if (wparam.0 & 0xFFFF) as u32 == WA_INACTIVE {
                with(|s| s.release_all());
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONUP | WM_MBUTTONUP | WM_MOUSEWHEEL | WM_MOUSEHWHEEL
            if GetMessageExtraInfo().0 as usize == crate::input::INJECTED_MARK =>
        {
            // The mouse Beacon's host moves on this PC is not the person's.
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let (x, y) = point(lparam);
            with(|s| s.mouse_move(x, y));
            LRESULT(0)
        }
        WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONUP | WM_MBUTTONUP => {
            let (x, y) = point(lparam);
            let button = match msg {
                WM_LBUTTONDOWN | WM_LBUTTONUP => pointer_button::LEFT,
                WM_RBUTTONDOWN | WM_RBUTTONUP => pointer_button::RIGHT,
                _ => pointer_button::MIDDLE,
            };
            let down = matches!(msg, WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN);
            with(|s| {
                if !s.captured {
                    if down && s.ended.is_none() {
                        // Taking the keyboard and mouse back; this click stays here.
                        s.captured = true;
                        set_title(s);
                    }
                    return;
                }
                s.button(button, down, x, y);
            });
            LRESULT(0)
        }
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
            let delta = ((wparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let mut pt = POINT { x: (lparam.0 & 0xFFFF) as i16 as i32, y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32 };
            let _ = ScreenToClient(hwnd, &mut pt);
            with(|s| s.wheel(pt.x, pt.y, delta, msg == WM_MOUSEHWHEEL));
            LRESULT(0)
        }
        WM_KEYDOWN | WM_SYSKEYDOWN if wparam.0 as u16 == VK_F11.0 => {
            // F11 while the keyboard isn't captured.
            toggle_fullscreen(hwnd);
            LRESULT(0)
        }
        WM_SYSCOMMAND => {
            let id = wparam.0 & 0xFFF0;
            // A bare Alt press would park the keyboard in the title bar's menu.
            if id == SC_KEYMENU as usize && lparam.0 == 0 {
                return LRESULT(0);
            }
            if (ID_QUALITY..=ID_DISCONNECT).contains(&id) {
                command(hwnd, id);
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_GETMINMAXINFO => {
            let info = &mut *(lparam.0 as *mut MINMAXINFO);
            info.ptMinTrackSize.x = 320;
            info.ptMinTrackSize.y = 200;
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            with(|s| s.release_all());
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// The ended cover at the window's client size, as a picture for the renderer: black,
/// "Disconnected" in white semibold 22 pt, the reason under it in white at 75% 15 pt, centred
/// as one block (Beacon for Mac's endedText). Drawn with GDI into memory, then turned into
/// BT.709 limited-range NV12 in grey levels (no chroma).
unsafe fn ended_cover(hwnd: HWND, reason: &str) -> Option<Picture> {
    let mut client = RECT::default();
    let _ = GetClientRect(hwnd, &mut client);
    let (w, h) = (((client.right - client.left).max(2) as u32 + 1) & !1, ((client.bottom - client.top).max(2) as u32 + 1) & !1);
    let dpi = windows::Win32::UI::HiDpi::GetDpiForWindow(hwnd).max(96) as i32;
    let dc = CreateCompatibleDC(None);
    if dc.is_invalid() {
        return None;
    }
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w as i32,
            biHeight: -(h as i32), // top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
    let Ok(bitmap) = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) else {
        let _ = DeleteDC(dc);
        return None;
    };
    let old = SelectObject(dc, bitmap.into());
    let rc = RECT { left: 0, top: 0, right: w as i32, bottom: h as i32 };
    paint_cover(dc, rc, dpi, reason);
    let _ = GdiFlush();
    // Grey level (the mean of the ClearType channels), to limited range: 0 is 16, 255 is 235.
    let px = std::slice::from_raw_parts(bits as *const u8, (w * h * 4) as usize);
    let (wu, hu) = (w as usize, h as usize);
    let mut data = vec![128u8; wu * hu + wu * hu / 2];
    for (p, x) in px.as_chunks::<4>().0.iter().zip(data.iter_mut()) {
        let grey = (p[0] as u32 + p[1] as u32 + p[2] as u32) / 3;
        *x = 16 + (grey * 219 / 255) as u8;
    }
    SelectObject(dc, old);
    let _ = DeleteObject(bitmap.into());
    let _ = DeleteDC(dc);
    Some(Picture { data, pitch: wu, width: w, height: h, visible_width: w, visible_height: h })
}

/// Paints the cover's two lines into `rc` of `hdc`.
unsafe fn paint_cover(hdc: HDC, rc: RECT, dpi: i32, reason: &str) {
    FillRect(hdc, &rc, HBRUSH(GetStockObject(BLACK_BRUSH).0));
    // ClearType with natural widths spaces letters evenly (grey antialiasing rounds each
    // advance to whole pixels); its coloured fringes are averaged back to grey above.
    let font = |pt: i32, weight: i32| CreateFontW(-(pt * dpi / 72), 0, 0, 0, weight, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, FONT_QUALITY(CLEARTYPE_NATURAL_QUALITY as u8), 0, w!("Segoe UI"));
    let (title_font, reason_font) = (font(22, 600), font(15, 400));
    let margin = 24 * dpi / 96;
    let width = (rc.right - rc.left - 2 * margin).min(560 * dpi / 96).max(1);
    let left = rc.left + (rc.right - rc.left - width) / 2;
    let gap = 8 * dpi / 96;
    let mut title: Vec<u16> = "Disconnected".encode_utf16().collect();
    let mut body: Vec<u16> = reason.encode_utf16().collect();
    let flags = DT_CENTER | DT_WORDBREAK | DT_NOPREFIX;
    // Measure both lines, then centre them together.
    let measure = |f: HFONT, text: &mut Vec<u16>| {
        let old = SelectObject(hdc, f.into());
        let mut r = RECT { left, top: 0, right: left + width, bottom: 0 };
        DrawTextW(hdc, text, &mut r, flags | DT_CALCRECT);
        SelectObject(hdc, old);
        r.bottom - r.top
    };
    let th = measure(title_font, &mut title);
    let bh = if body.is_empty() { 0 } else { measure(reason_font, &mut body) };
    let total = th + if bh > 0 { gap + bh } else { 0 };
    let top = rc.top + (rc.bottom - rc.top - total) / 2;
    SetBkMode(hdc, TRANSPARENT);
    let draw = |f: HFONT, color: u32, text: &mut Vec<u16>, y: i32, h: i32| {
        let old = SelectObject(hdc, f.into());
        SetTextColor(hdc, windows::Win32::Foundation::COLORREF(color));
        let mut r = RECT { left, top: y, right: left + width, bottom: y + h };
        DrawTextW(hdc, text, &mut r, flags);
        SelectObject(hdc, old);
    };
    // White, and white at 75% on black (#BFBFBF).
    draw(title_font, 0x00FF_FFFF, &mut title, top, th);
    if bh > 0 {
        draw(reason_font, 0x00BF_BFBF, &mut body, top + th + gap, bh);
    }
    let _ = DeleteObject(title_font.into());
    let _ = DeleteObject(reason_font.into());
}
