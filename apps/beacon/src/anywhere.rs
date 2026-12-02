//! Beam Anywhere (BEAM-154), Beacon's side: this PC's Anywhere identity, its registration with
//! the relay, and one bridge per relayed session. Contract: beam/BEAM-ANYWHERE.md.
//!
//! A relayed session reaches the engine as an ordinary local TCP connection: the bridge opens
//! the session's WebSocket at the relay, connects to Beacon's own port on 127.0.0.1, marks that
//! connection's local port as an Anywhere session in the engine, and copies bytes both ways. The
//! engine serves it like a LAN client, except that it refuses pairing and gives rtc2 the relay's
//! ICE servers.
//!
//! Beacon registers only after a paired device said it uses Beam Anywhere, and while the setting
//! is on, so a PC whose devices never use it keeps no connection to our server.

use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use beacon_host_core::{AnywhereSession, Host};
use serde_json::{json, Value};
use tungstenite::client::IntoClientRequest;
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Message, WebSocket};

pub(crate) type Socket = WebSocket<MaybeTlsStream<TcpStream>>;

// LAUNCH (BEAM-154): back to https://anywhere.beamscreen.app once the custom domain is live.
const DEFAULT_BASE: &str = "https://beam-anywhere.kevinerik-iin.workers.dev";
/// Largest binary message sent to the relay. The stream is cut anywhere, boundaries mean nothing.
const CHUNK: usize = 64 * 1024;

static RUNNING: AtomicBool = AtomicBool::new(false);
static REGISTERED: AtomicBool = AtomicBool::new(false);
static HOST: OnceLock<Arc<Host>> = OnceLock::new();
static USAGE_OUT: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// The relay. `BEAM_ANYWHERE_URL` overrides it for development.
pub(crate) fn base() -> String {
    std::env::var("BEAM_ANYWHERE_URL").unwrap_or_else(|_| DEFAULT_BASE.into()).trim_end_matches('/').to_string()
}

pub(crate) fn ws_url(path: &str) -> String {
    let b = base();
    let b = b.strip_prefix("https://").map(|r| format!("wss://{r}")).or_else(|| b.strip_prefix("http://").map(|r| format!("ws://{r}"))).unwrap_or(b);
    format!("{b}{path}")
}

// MARK: identity

/// 32 hex chars, made once. Shared with paired devices as `anywhereHost`.
pub fn host_id() -> String {
    let s = crate::settings::get();
    if s.anywhere_host_id.len() == 32 {
        return s.anywhere_host_id;
    }
    let id = random_hex(16);
    crate::settings::update(|s| s.anywhere_host_id = id.clone());
    id
}

/// 64 hex chars, DPAPI-protected on disk, never shared with phones.
pub(crate) fn host_key() -> String {
    let path = crate::logging::data_dir().join("anywhere-key.bin");
    if let Some(key) = std::fs::read(&path).ok().and_then(|b| crate::store::unprotect(&b)).and_then(|b| String::from_utf8(b).ok()) {
        if key.len() == 64 {
            return key;
        }
    }
    let key = random_hex(32);
    if let Some(sealed) = crate::store::protect(key.as_bytes()) {
        let _ = std::fs::write(&path, sealed);
    }
    key
}

fn random_hex(bytes: usize) -> String {
    let mut b = vec![0u8; bytes];
    getrandom::fill(&mut b).expect("random bytes");
    hex::encode(b)
}

// MARK: switches

pub fn is_registered() -> bool {
    REGISTERED.load(Ordering::Relaxed)
}

/// A paired, signed-in device sent `anywhere_enable`.
pub fn device_enabled() {
    if !crate::settings::get().anywhere_enabled_by_device {
        log::info!("a paired device uses Beam Anywhere, registering with the relay");
        crate::settings::update(|s| s.anywhere_enabled_by_device = true);
    }
    refresh();
}

/// Starts the registration when the settings want it. Call at launch with the engine.
pub fn start(host: Arc<Host>) {
    let _ = HOST.set(host);
    refresh();
}

/// Starts or stops the registration to match the settings.
pub fn refresh() {
    let s = crate::settings::get();
    let want = s.anywhere_allowed && s.anywhere_enabled_by_device && HOST.get().is_some();
    if want && !RUNNING.swap(true, Ordering::SeqCst) {
        let _ = thread::Builder::new().name("anywhere-host".into()).spawn(registration_loop);
    } else if !want {
        RUNNING.store(false, Ordering::SeqCst);
    }
}

/// Reports how many bytes a session has sent through the TURN relay so far.
pub fn report_usage(session_id: &str, relayed_bytes: u64) {
    let msg = json!({ "type": "usage", "sessionID": session_id, "relayedBytes": relayed_bytes }).to_string();
    USAGE_OUT.lock().unwrap().push(msg);
}

// MARK: registration

fn registration_loop() {
    let delays = [1u64, 2, 5, 10, 30, 60];
    let mut attempt = 0usize;
    while RUNNING.load(Ordering::SeqCst) {
        match register_once() {
            Ok(()) => attempt = 0,
            Err(e) => log::warn!("relay registration: {e}"),
        }
        REGISTERED.store(false, Ordering::Relaxed);
        if !RUNNING.load(Ordering::SeqCst) {
            break;
        }
        let wait = delays[attempt.min(delays.len() - 1)];
        attempt += 1;
        let until = Instant::now() + Duration::from_secs(wait);
        while Instant::now() < until && RUNNING.load(Ordering::SeqCst) {
            thread::sleep(Duration::from_millis(250));
        }
    }
    log::info!("relay registration stopped");
}

pub(crate) fn set_read_timeout(ws: &Socket, t: Duration) {
    let _ = match ws.get_ref() {
        MaybeTlsStream::Plain(s) => s.set_read_timeout(Some(t)),
        MaybeTlsStream::NativeTls(s) => s.get_ref().set_read_timeout(Some(t)),
        _ => Ok(()),
    };
}

pub(crate) fn is_timeout(e: &tungstenite::Error) -> bool {
    matches!(e, tungstenite::Error::Io(io) if matches!(io.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut))
}

fn register_once() -> Result<(), String> {
    // ?host= lets the relay route straight to this PC's room.
    let (mut ws, _) = tungstenite::connect(ws_url(&format!("/v1/host?host={}", host_id()))).map_err(|e| e.to_string())?;
    let hello = json!({
        "type": "hello", "hostID": host_id(), "hostKey": host_key(),
        "platform": "windows", "version": env!("CARGO_PKG_VERSION"),
    });
    ws.send(Message::text(hello.to_string())).map_err(|e| e.to_string())?;
    set_read_timeout(&ws, Duration::from_millis(500));
    let mut last_ping = Instant::now();
    while RUNNING.load(Ordering::SeqCst) {
        for msg in std::mem::take(&mut *USAGE_OUT.lock().unwrap()) {
            ws.send(Message::text(msg)).map_err(|e| e.to_string())?;
        }
        if last_ping.elapsed() >= Duration::from_secs(30) {
            ws.send(Message::text("ping")).map_err(|e| e.to_string())?;
            last_ping = Instant::now();
        }
        match ws.read() {
            Ok(Message::Text(t)) => handle(t.as_str()),
            Ok(Message::Close(frame)) => {
                if frame.as_ref().map(|f| u16::from(f.code)) == Some(4401) {
                    log::error!("the relay rejected this PC's key");
                }
                return Err("closed by the relay".into());
            }
            Ok(_) => {}
            Err(e) if is_timeout(&e) => {}
            Err(e) => return Err(e.to_string()),
        }
    }
    let _ = ws.close(None);
    Ok(())
}

fn handle(text: &str) {
    if text == "pong" {
        return;
    }
    let Ok(v) = serde_json::from_str::<Value>(text) else { return };
    match v.get("type").and_then(|t| t.as_str()) {
        Some("registered") => {
            REGISTERED.store(true, Ordering::Relaxed);
            log::info!("registered with the Beam Anywhere relay");
        }
        Some("session") => {
            let Some(id) = v.get("sessionID").and_then(|s| s.as_str()).map(str::to_string) else { return };
            let session = AnywhereSession {
                session_id: id.clone(),
                relay_cap_kbps: v.get("relayCapKbps").and_then(|c| c.as_u64()).unwrap_or(0) as u32,
                ice_servers: v.get("iceServers").map(|s| s.to_string()).unwrap_or_else(|| "[]".into()),
            };
            let _ = thread::Builder::new().name("anywhere-bridge".into()).spawn(move || {
                if let Err(e) = bridge(session) {
                    log::warn!("Beam Anywhere session {id}: {e}");
                }
            });
        }
        _ => {}
    }
}

// MARK: one relayed session

fn bridge(session: AnywhereSession) -> Result<(), String> {
    let host = HOST.get().ok_or("engine not running")?.clone();
    let mut request = ws_url(&format!("/v1/session?id={}", session.session_id)).into_client_request().map_err(|e| e.to_string())?;
    request.headers_mut().insert("X-Beam-Host", format!("{}:{}", host_id(), host_key()).parse().map_err(|_| "header")?);
    let (mut ws, _) = tungstenite::connect(request).map_err(|e| e.to_string())?;

    // Wait for the relay's "ready" before joining the engine.
    set_read_timeout(&ws, Duration::from_secs(15));
    loop {
        match ws.read().map_err(|e| e.to_string())? {
            Message::Text(t) if t.as_str().contains("\"ready\"") => break,
            Message::Close(_) => return Err("closed before ready".into()),
            _ => {}
        }
    }

    let port = host.listening_port().ok_or("engine not listening")?;
    let tcp = TcpStream::connect(SocketAddr::from(([127, 0, 0, 1], port))).map_err(|e| e.to_string())?;
    let _ = tcp.set_nodelay(true);
    let local = tcp.local_addr().map_err(|e| e.to_string())?;
    // Marked before any byte reaches the engine, so it knows from the first frame.
    host.mark_anywhere(local.port(), session.clone());
    log::info!("Beam Anywhere session {} joined (relay cap {} kbps)", session.session_id, session.relay_cap_kbps);

    pump(ws, tcp, &|_| {});
    log::info!("Beam Anywhere session {} ended", session.session_id);
    Ok(())
}

/// Copies bytes between a relay WebSocket and a local TCP connection until either side ends,
/// then closes both. Binary messages carry the stream (cut into at most 64 KiB), text messages
/// are server control and are skipped. `on_close` hears the relay's close code before the TCP
/// side is shut, so whoever reads that side can tell why it ended. Returns that code.
pub(crate) fn pump(ws: Socket, tcp: TcpStream, on_close: &dyn Fn(u16)) -> Option<u16> {
    set_read_timeout(&ws, Duration::from_millis(20));
    let ws = Arc::new(Mutex::new(ws));
    let done = Arc::new(AtomicBool::new(false));
    let mut tcp = tcp;
    let mut code = None;

    // TCP to the relay.
    let (ws_w, done_w) = (ws.clone(), done.clone());
    let Ok(mut tcp_r) = tcp.try_clone() else {
        let _ = ws.lock().unwrap().close(None);
        return None;
    };
    let writer = thread::spawn(move || {
        let mut buf = vec![0u8; CHUNK];
        loop {
            match tcp_r.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if ws_w.lock().unwrap().send(Message::binary(buf[..n].to_vec())).is_err() {
                        break;
                    }
                }
            }
        }
        done_w.store(true, Ordering::SeqCst);
    });

    // The relay to TCP.
    while !done.load(Ordering::SeqCst) {
        let msg = ws.lock().unwrap().read();
        match msg {
            Ok(Message::Binary(b)) => {
                if tcp.write_all(&b).is_err() {
                    break;
                }
            }
            Ok(Message::Close(frame)) => {
                code = frame.map(|f| u16::from(f.code));
                if let Some(c) = code {
                    on_close(c);
                }
                break;
            }
            Ok(_) => {}
            Err(e) if is_timeout(&e) => thread::sleep(Duration::from_millis(1)),
            Err(_) => break,
        }
    }
    done.store(true, Ordering::SeqCst);
    let _ = tcp.shutdown(std::net::Shutdown::Both);
    let _ = ws.lock().unwrap().close(None);
    let _ = writer.join();
    code
}
