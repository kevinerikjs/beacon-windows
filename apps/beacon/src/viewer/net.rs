//! The viewer's side of the wire (BEAM-155): the same client Beam is. Encrypted v1 first
//! (`secure_hello`), pairing with the six-digit code when there is no secret yet, then
//! `auth_request` with `clientKind`. Media arrives on the TCP connection until the host offers
//! rtc2, which this side accepts like Beam (phoros-core client peer, frames acknowledged on
//! the realtime lane); when the peer ends, media is back on TCP.
//!
//! A paired computer that can't be reached directly is reached through Beam Anywhere when this
//! PC has it (`relay.rs`): the relay is bridged to a loopback TCP connection, so the same
//! encrypted session runs over it, and rtc2 gets the relay's ICE servers.
//!
//! Everything received goes to one [`Sink`] callback, from the reader thread and the rtc2
//! core's thread. Everything sent goes through a writer thread, so the keyboard hook never
//! waits on the network.

use super::relay::{self, Plan};
use super::store::ViewerStore;
use beacon_host_core::phoros_wire::framing::{self, FrameDecoder};
use beacon_host_core::phoros_wire::message::{ControlMessage, PairingMessage, PairingType, TransportOffer, CLIENT_KIND_BEACON_WINDOWS};
use beacon_host_core::phoros_wire::packet::{AudioCodec, Packet, PacketType, VideoCodec};
use beacon_host_core::phoros_wire::secure::{Client, FrameCipher, HandshakeMessage, HandshakeType, UNKNOWN_DEVICE};
use beacon_host_core::phoros_wire::DEFAULT_PORT;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// What the session hands the window.
pub enum Media {
    ParameterSets { codec: VideoCodec, annex_b: Vec<u8> },
    /// One access unit, Annex B. `contiguous` is false after a gap rtc2 could not repair.
    Frame {
        annex_b: Vec<u8>,
        keyframe: bool,
        #[allow(dead_code)]
        contiguous: bool,
    },
    Audio { codec: AudioCodec, data: Vec<u8> },
    AudioFormat { rate: u32, channels: u32 },
    Quality(String),
    /// rtc2 carries media now (true) or not any more (false).
    Rtc(bool),
    /// The connection is gone, with the reason to show.
    Ended(String),
}

pub type Sink = Arc<dyn Fn(Media) + Send + Sync>;

/// Asks the person for the code the host shows. `error` is the host's answer to the last
/// wrong code. None cancels pairing.
pub trait CodePrompt: Send + Sync {
    fn code(&self, host: &str, error: Option<&str>) -> Option<String>;
    /// The host showed its code (pairing started), before the first `code` call.
    fn challenge(&self, _host: &str) {}
    /// The computer isn't reachable directly: connecting through Beam Anywhere now.
    fn relaying(&self, _host: &str) {}
}

/// Where to connect: an address typed or found over Bonjour, with the computer's name when
/// known (Bonjour, or a paired computer).
#[derive(Clone, Debug)]
pub struct Target {
    pub address: String,
    pub name: Option<String>,
}

/// What the host said about itself when it let us in.
#[derive(Clone, Debug, Default)]
pub struct HostInfo {
    pub name: String,
    #[allow(dead_code)]
    pub address: String,
    pub supports_pointer: bool,
    pub supports_desktop_input: bool,
    pub supports_audio_toggle: bool,
    pub maximum_video_dimension: u32,
    pub platform: Option<String>,
    pub video_codec: String,
    pub audio_codec: String,
    /// The host's click-mode and live-keyboard buttons: a host without desktop input routes
    /// pointer and keystroke messages by them (Beam tags its input the same way).
    pub click_control: Option<String>,
    pub keyboard_control: Option<String>,
    pub paired_now: bool,
    /// The host's Beam Anywhere id from auth_success, for linking purchases (BEAM-155).
    pub anywhere_host: Option<String>,
    /// The session runs through the Beam Anywhere relay.
    pub relayed: bool,
    /// The host drops input until its operating system allows it (macOS Accessibility): the
    /// window says the session is view only. Input is still sent, it may be allowed mid-session.
    pub input_needs_permission: bool,
}

/// Counters for the log and the test hook.
#[derive(Default)]
pub struct Stats {
    pub frames_tcp: AtomicU64,
    pub frames_rtc: AtomicU64,
    pub keyframes: AtomicU64,
    pub frames_lost: AtomicU64,
    pub parameter_sets: AtomicU64,
    pub audio_chunks: AtomicU64,
    pub video_bytes: AtomicU64,
    pub rtc_offered: AtomicBool,
    pub rtc_connected: AtomicBool,
    pub rtc_fell_back: AtomicBool,
    /// Frame acknowledgements the rtc2 core couldn't take (lane busy or not open yet).
    pub acks_failed: AtomicU64,
}

/// An open session. Dropping it closes the connection.
pub struct Conn {
    out: Sender<Vec<u8>>,
    stream: TcpStream,
    closed: Arc<AtomicBool>,
    pub stats: Arc<Stats>,
    rtc: Arc<Mutex<Option<rtc::Client>>>,
}

impl Conn {
    pub fn send(&self, m: &ControlMessage) {
        if !self.closed.load(Ordering::SeqCst) {
            let _ = self.out.send(m.encode());
        }
    }

    pub fn close(&self) {
        if self.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        if let Some(c) = self.rtc.lock().unwrap().take() {
            c.close();
        }
        let _ = self.stream.shutdown(std::net::Shutdown::Both);
    }

    pub fn rtc_path(&self) -> Option<(&'static str, &'static str)> {
        self.rtc.lock().unwrap().as_ref().map(|c| c.path())
    }
}

impl Drop for Conn {
    fn drop(&mut self) {
        self.close();
    }
}

/// `host`, `host:port`, `[v6]:port`: the port defaults to Beacon's.
pub fn resolve(address: &str) -> Result<SocketAddr, String> {
    let a = address.trim();
    if a.is_empty() {
        return Err("Type the computer's address first.".into());
    }
    let with_port = if a.parse::<SocketAddr>().is_ok() || a.matches(':').count() == 1 {
        a.to_string()
    } else if a.parse::<std::net::Ipv6Addr>().is_ok() {
        format!("[{a}]:{DEFAULT_PORT}")
    } else {
        format!("{a}:{DEFAULT_PORT}")
    };
    with_port
        .to_socket_addrs()
        .map_err(|_| format!("Can't find {a}."))?
        .find(|s| s.is_ipv4())
        .or_else(|| with_port.to_socket_addrs().ok()?.next())
        .ok_or_else(|| format!("Can't find {a}."))
}

const NO_ANSWER: &str = "The computer didn't answer. Check that Beacon is running there, then try again.";

/// Why opening the encrypted connection failed.
#[derive(Debug)]
enum OpenError {
    /// Nothing answered: the address isn't found, the connection is refused or times out, or it
    /// closes before the handshake. Beam Anywhere may still reach the computer.
    Unreachable(String),
    /// The computer answered and refused, or answered in a way this Beacon doesn't understand.
    Failed(String),
}

impl From<OpenError> for String {
    fn from(e: OpenError) -> String {
        match e {
            OpenError::Unreachable(m) | OpenError::Failed(m) => m,
        }
    }
}

/// How patient one connection attempt is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Attempt {
    /// Direct with nothing else to try: 6 s to connect, one retry.
    Patient,
    /// Direct with Beam Anywhere behind it: one try, 4 s to connect.
    Quick,
    /// The relay's loopback bridge: one try, the handshake crosses the internet twice.
    Relay,
}

struct Link {
    s: TcpStream,
    d: FrameDecoder,
    sending: FrameCipher,
    receiving: FrameCipher,
}

fn read_frame(s: &mut TcpStream, d: &mut FrameDecoder) -> Option<Vec<u8>> {
    let mut buf = vec![0u8; 65536];
    loop {
        match d.next_frame() {
            Ok(Some(f)) => return Some(f),
            Ok(None) => {}
            Err(_) => return None,
        }
        match s.read(&mut buf) {
            Ok(0) | Err(_) => return None,
            Ok(n) => d.push(&buf[..n]),
        }
    }
}

/// How long a signed-in host may send nothing at all.
const STALL: Duration = Duration::from_secs(20);

/// `read_frame` for a signed-in session: Err(true) when the read timed out (the host went
/// quiet), Err(false) when the connection closed or broke.
fn read_frame_timed(s: &mut TcpStream, d: &mut FrameDecoder) -> Result<Vec<u8>, bool> {
    let mut buf = vec![0u8; 65536];
    loop {
        match d.next_frame() {
            Ok(Some(f)) => return Ok(f),
            Ok(None) => {}
            Err(_) => return Err(false),
        }
        match s.read(&mut buf) {
            Ok(0) => return Err(false),
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => return Err(true),
            Err(_) => return Err(false),
            Ok(n) => d.push(&buf[..n]),
        }
    }
}

enum Opened {
    Ok(Link),
    /// The host doesn't know this device (secure_reject unknown_device): pair again.
    Unknown,
}

impl Link {
    /// Opens the encrypted connection. With nothing else to try, a host that doesn't take the
    /// connection within 6 s, or doesn't answer the handshake within 8 s, gets one more try (a
    /// Mac on Wi-Fi sometimes misses the first one after a quiet spell).
    fn open(addr: SocketAddr, client: impl Fn() -> Client, attempt: Attempt) -> Result<Opened, OpenError> {
        match attempt {
            Attempt::Patient => match Self::open_once(addr, client(), Duration::from_secs(6), Duration::from_secs(8)) {
                Err(OpenError::Unreachable(e)) if e == NO_ANSWER || e.contains("didn't answer") => {
                    log::info!("viewer: {addr} didn't answer; trying once more");
                    Self::open_once(addr, client(), Duration::from_secs(6), Duration::from_secs(12))
                }
                other => other,
            },
            Attempt::Quick => Self::open_once(addr, client(), Duration::from_secs(4), Duration::from_secs(8)),
            Attempt::Relay => Self::open_once(addr, client(), Duration::from_secs(6), Duration::from_secs(15)),
        }
    }

    fn open_once(addr: SocketAddr, c: Client, connect: Duration, wait: Duration) -> Result<Opened, OpenError> {
        use OpenError::{Failed, Unreachable};
        let mut s = TcpStream::connect_timeout(&addr, connect).map_err(|e| {
            Unreachable(match e.kind() {
                std::io::ErrorKind::TimedOut => format!("{addr} didn't answer. Check that Beacon is running there."),
                std::io::ErrorKind::ConnectionRefused => format!("{addr} refused the connection. Check that Beacon is running there."),
                _ => format!("Can't reach {addr}: {e}"),
            })
        })?;
        let _ = s.set_nodelay(true);
        s.set_read_timeout(Some(wait)).ok();
        s.write_all(&framing::encode(&c.hello().encode())).map_err(|e| Unreachable(e.to_string()))?;
        let mut d = FrameDecoder::new();
        let reply = read_frame(&mut s, &mut d).ok_or_else(|| Unreachable(NO_ANSWER.into()))?;
        s.set_read_timeout(Some(Duration::from_secs(15))).ok();
        let msg = HandshakeMessage::parse(&reply).ok_or_else(|| Failed("This computer runs a Beacon too old to connect to. Update it first.".into()))?;
        if msg.kind == HandshakeType::Reject {
            if msg.error.as_deref() == Some(UNKNOWN_DEVICE) {
                return Ok(Opened::Unknown);
            }
            return Err(Failed(format!("The computer refused the connection ({}).", msg.error.unwrap_or_default())));
        }
        let keys = c.finish(&msg).map_err(|_| Failed("The computer couldn't prove it holds the pairing. Pair again.".into()))?;
        Ok(Opened::Ok(Link { s, d, sending: keys.sending, receiving: keys.receiving }))
    }

    fn send(&mut self, body: &[u8]) -> Result<(), String> {
        let sealed = self.sending.seal(body);
        self.s.write_all(&framing::encode(&sealed)).map_err(|e| e.to_string())
    }

    fn packet(&mut self) -> Option<Packet> {
        let sealed = read_frame(&mut self.s, &mut self.d)?;
        let body = self.receiving.open(&sealed).ok()?;
        if Packet::is_packet(&body) {
            Packet::parse(&body)
        } else {
            // A bare JSON frame (allowed in both directions): treat it as a control packet.
            Some(Packet::new(PacketType::Control, 0, body))
        }
    }

    /// The next pairing message, skipping media and control.
    fn pairing(&mut self) -> Option<PairingMessage> {
        loop {
            let p = self.packet()?;
            if p.kind == PacketType::Control {
                if let Some(m) = PairingMessage::parse(&p.payload) {
                    return Some(m);
                }
            }
        }
    }
}

/// Codecs this PC decodes, preferred first.
pub fn video_codecs() -> Vec<String> {
    let mut v = vec![];
    if super::decode::available(VideoCodec::Hevc) {
        v.push("hevc".to_string());
    }
    v.push("h264".to_string());
    v
}

pub fn audio_codecs() -> Vec<String> {
    if super::sound::aac_available() {
        vec!["aac_lc".into(), "pcm_f32le".into()]
    } else {
        vec!["pcm_f32le".into()]
    }
}

fn pair(addr: SocketAddr, target: &Target, store: &ViewerStore, prompt: &dyn CodePrompt) -> Result<String, String> {
    let Opened::Ok(mut link) = Link::open(addr, Client::pair, Attempt::Patient)? else { return Err("The computer refused pairing.".into()) };
    let mut hello = PairingMessage::new(PairingType::Hello);
    hello.device_id = Some(store.device_id());
    hello.device_name = Some(crate::discovery::computer_name());
    hello.client_kind = Some(CLIENT_KIND_BEACON_WINDOWS.into());
    hello.supported_video_codecs = Some(video_codecs());
    hello.supported_audio_codecs = Some(audio_codecs());
    link.send(&hello.encode())?;
    let challenge = link.pairing().ok_or("The computer closed the connection before showing a code.")?;
    if challenge.kind == PairingType::PairFailed {
        return Err(challenge.error.unwrap_or_else(|| "The computer refused pairing.".into()));
    }
    if challenge.kind != PairingType::Challenge {
        return Err("The computer didn't start pairing.".into());
    }
    let host_name = challenge.device_name.clone().or_else(|| target.name.clone()).unwrap_or_else(|| target.address.clone());
    prompt.challenge(&host_name);
    // The code can take a while to type: no read timeout while waiting for the person.
    let mut error: Option<String> = None;
    loop {
        // The host ends a connection after 30 s of silence: ping while the person types.
        let asked: Result<Option<String>, String> = std::thread::scope(|scope| {
            let (tx, rx) = channel();
            let e = error.clone();
            let host = host_name.clone();
            scope.spawn(move || {
                let _ = tx.send(prompt.code(&host, e.as_deref()));
            });
            loop {
                match rx.recv_timeout(Duration::from_secs(5)) {
                    Ok(code) => return Ok(code),
                    Err(RecvTimeoutError::Timeout) => link.send(&ControlMessage::ping().encode())?,
                    Err(RecvTimeoutError::Disconnected) => return Ok(None),
                }
            }
        });
        let Some(code) = asked? else { return Err(String::new()) };
        let mut verify = PairingMessage::new(PairingType::CodeVerify);
        verify.code = Some(code.chars().filter(|c| c.is_ascii_digit()).collect());
        link.send(&verify.encode())?;
        let reply = link.pairing().ok_or("The computer closed the connection. Try pairing again.")?;
        match reply.kind {
            PairingType::PairSuccess => {
                let secret: [u8; 32] = reply
                    .shared_secret
                    .as_deref()
                    .and_then(|h| hex::decode(h).ok())
                    .and_then(|v| v.try_into().ok())
                    .ok_or("The computer sent a broken pairing.")?;
                let name = reply.device_name.clone().unwrap_or(host_name);
                store.store(&name, &target.address, reply.host_platform.as_deref(), secret);
                log::info!("viewer: paired with {name}");
                return Ok(name);
            }
            PairingType::PairFailed => {
                let e = reply.error.unwrap_or_else(|| "Incorrect code".into());
                if e.starts_with("Too many") {
                    return Err(e);
                }
                error = Some(e);
            }
            _ => {}
        }
    }
}

/// Connects, pairs when needed and signs in. Media starts flowing to `sink` once this returns.
///
/// A paired computer goes directly first (its address, LAN or Tailscale). When that fails before
/// sign-in, or there is no address, and this PC has a running Beam Anywhere and the computer
/// told us its Beam Anywhere id, the session goes through the relay instead.
pub fn connect(target: &Target, store: &ViewerStore, prompt: &dyn CodePrompt, preset: &str, sink: Sink) -> Result<(Conn, HostInfo), String> {
    let address = target.address.trim();
    let mut paired_now = false;
    for attempt in 0..2 {
        let known = store.find(target.name.as_deref(), address);
        let (name, secret) = match known {
            Some(k) => k,
            None => {
                let addr = resolve(address)?;
                let name = pair(addr, target, store, prompt)?;
                paired_now = true;
                match store.find(Some(&name), address) {
                    Some(k) => k,
                    None => return Err("The pairing couldn't be saved.".into()),
                }
            }
        };
        let anywhere_host = store.anywhere_host(&name);
        let relay_ok = relay::relay_possible(true, crate::purchases::anywhere_running(), anywhere_host.as_deref());
        let Some(plan) = relay::plan(!address.is_empty(), relay_ok) else {
            return Err(format!("There's no address for {name}. Type its address, or connect on the same network."));
        };
        let client = || Client::authenticate(&store.device_id(), secret);
        let direct = match plan {
            Plan::Relay => Err(OpenError::Unreachable(String::new())),
            Plan::Direct | Plan::DirectThenRelay => match resolve(address) {
                Ok(addr) => Link::open(addr, client, if plan == Plan::Direct { Attempt::Patient } else { Attempt::Quick }).map(|o| (o, addr)),
                Err(e) => Err(OpenError::Unreachable(e)),
            },
        };
        let mut bridge: Option<relay::Bridge> = None;
        let (opened, addr) = match direct {
            Ok(x) => x,
            Err(OpenError::Unreachable(e)) if plan != Plan::Direct => {
                if e.is_empty() {
                    log::info!("viewer: no address for {name}; connecting through Beam Anywhere");
                } else {
                    log::info!("viewer: {name} isn't reachable directly ({e}); trying Beam Anywhere");
                }
                prompt.relaying(&name);
                let b = relay::open(anywhere_host.as_deref().unwrap_or_default(), &name)?;
                let opened = Link::open(b.addr, client, Attempt::Relay).map_err(|e| {
                    log::info!("viewer: the session through Beam Anywhere didn't open: {e:?}");
                    b.ended.lock().unwrap().take().unwrap_or_else(|| match e {
                        OpenError::Unreachable(_) => relay::closed_message(None, &name, false),
                        OpenError::Failed(m) => m,
                    })
                })?;
                let addr = b.addr;
                bridge = Some(b);
                (opened, addr)
            }
            Err(e) => return Err(e.into()),
        };
        let relayed = bridge.is_some();
        let mut link = match opened {
            Opened::Ok(l) => l,
            Opened::Unknown => {
                log::info!("viewer: {name} doesn't know this PC any more; pairing again");
                store.forget(&name);
                if relayed {
                    return Err(format!("{name} no longer knows this PC. Pair again on the same network as {name}."));
                }
                continue;
            }
        };
        let mut auth = PairingMessage::new(PairingType::AuthRequest);
        auth.device_id = Some(store.device_id());
        auth.shared_secret = Some(hex::encode(secret));
        auth.client_kind = Some(CLIENT_KIND_BEACON_WINDOWS.into());
        auth.supported_video_codecs = Some(video_codecs());
        auth.supported_audio_codecs = Some(audio_codecs());
        auth.wants_audio = Some(true);
        auth.preferred_audio_sample_rate = super::sound::device_rate().map(|r| r as f64);
        auth.maximum_frame_rate = Some(super::window::refresh_rate() as f64);
        link.send(&auth.encode())?;
        let ok = link.pairing().ok_or("The computer closed the connection while signing in.")?;
        if ok.kind == PairingType::AuthFailed || ok.kind == PairingType::Unpaired {
            store.forget(&name);
            if attempt == 0 && !relayed {
                log::info!("viewer: sign-in refused ({:?}); pairing again", ok.error);
                continue;
            }
            if relayed {
                return Err(format!("{name} refused the sign-in. Pair again on the same network as {name}."));
            }
            return Err(ok.error.unwrap_or_else(|| "The computer refused the sign-in.".into()));
        }
        if ok.kind != PairingType::AuthSuccess {
            return Err("The computer answered in a way this Beacon doesn't understand.".into());
        }
        let host_name = ok.device_name.clone().unwrap_or(name.clone());
        if host_name != name {
            store.rename(&name, &host_name);
        }
        // The relay's loopback address is no place to come back to.
        let reached_at = (!relayed && !address.is_empty()).then_some(address);
        store.touch(&host_name, reached_at, ok.host_platform.as_deref(), ok.anywhere_host.as_deref());
        let controls = ok.phone_controls.clone().unwrap_or_default();
        let control_with = |modes: &[&str]| controls.iter().find(|c| modes.contains(&c.mode.as_deref().unwrap_or("tap"))).map(|c| c.id.clone());
        let info = HostInfo {
            name: host_name,
            address: target.address.clone(),
            supports_pointer: ok.supports_pointer == Some(true),
            supports_desktop_input: ok.supports_desktop_input == Some(true),
            supports_audio_toggle: ok.supports_audio_toggle == Some(true),
            maximum_video_dimension: ok.maximum_video_dimension.unwrap_or(1920),
            platform: ok.host_platform.clone(),
            video_codec: ok.selected_video_codec.clone().unwrap_or_else(|| "h264".into()),
            audio_codec: ok.selected_audio_codec.clone().unwrap_or_else(|| "pcm_f32le".into()),
            click_control: control_with(&["click", "click_left"]),
            keyboard_control: control_with(&["keyboard"]),
            paired_now,
            anywhere_host: ok.anywhere_host.clone().filter(|h| !h.is_empty()),
            relayed,
            input_needs_permission: ok.input_needs_permission == Some(true),
        };
        let via = if relayed { "through Beam Anywhere".to_string() } else { format!("at {addr}") };
        log::info!(
            "viewer: signed in to {} {via} ({}, {}; pointer {}, desktop input {}{})",
            info.name,
            info.video_codec,
            info.audio_codec,
            info.supports_pointer,
            info.supports_desktop_input,
            if info.input_needs_permission { ", input needs permission there" } else { "" }
        );
        // A host registers with the relay only once a paired device that has Beam Anywhere asks
        // (BEAM-154), so a computer paired only with viewers stays reachable too.
        if info.anywhere_host.is_some() && crate::purchases::anywhere_running() {
            link.send(&ControlMessage::new("anywhere_enable", Some(serde_json::json!({ "enabled": true }))).encode())?;
            log::info!("viewer: asked {} to stay reachable through Beam Anywhere", info.name);
        }
        link.send(&ControlMessage::new("quality_request", Some(serde_json::json!({ "preset": preset }))).encode())?;
        let name = info.name.clone();
        return Ok((start(link, sink, bridge, name), info));
    }
    Err("The computer refused the sign-in.".into())
}

/// Splits the link into a reader thread and a writer thread. `bridge`: the session runs through
/// the relay (its ICE servers go to rtc2, its close reason to the window).
fn start(link: Link, sink: Sink, bridge: Option<relay::Bridge>, name: String) -> Conn {
    let Link { s, d, sending, receiving } = link;
    // The host answers the writer's ping every 5 s, so 20 s of silence means it is gone (a
    // computer that lost power or its network sends no FIN): Beacon for Mac's limit.
    let _ = s.set_read_timeout(Some(STALL));
    let closed = Arc::new(AtomicBool::new(false));
    let stats = Arc::new(Stats::default());
    let rtc: Arc<Mutex<Option<rtc::Client>>> = Arc::new(Mutex::new(None));
    let (tx, rx) = channel::<Vec<u8>>();

    // Writer: seals and sends; a ping every 5 s keeps the host's 30 s read timeout away.
    {
        let mut ws = s.try_clone().expect("socket clone");
        let closed = closed.clone();
        let mut cipher = sending;
        std::thread::Builder::new()
            .name("viewer-write".into())
            .spawn(move || {
                let mut last = Instant::now();
                while !closed.load(Ordering::SeqCst) {
                    let body = match rx.recv_timeout(Duration::from_millis(500)) {
                        Ok(b) => b,
                        Err(RecvTimeoutError::Timeout) if last.elapsed() >= Duration::from_secs(5) => ControlMessage::ping().encode(),
                        Err(RecvTimeoutError::Timeout) => continue,
                        Err(RecvTimeoutError::Disconnected) => break,
                    };
                    last = Instant::now();
                    let sealed = cipher.seal(&body);
                    if ws.write_all(&framing::encode(&sealed)).is_err() {
                        break;
                    }
                }
            })
            .ok();
    }

    // Reader.
    {
        let mut rs = s.try_clone().expect("socket clone");
        let (closed, stats, rtc, tx) = (closed.clone(), stats.clone(), rtc.clone(), tx.clone());
        let route = RtcRoute { relayed: bridge.is_some(), ice_servers: bridge.as_ref().and_then(|b| b.ice_servers.clone()) };
        let relay_end = bridge.map(|b| b.ended);
        std::thread::Builder::new()
            .name("viewer-read".into())
            .spawn(move || {
                let mut link_d = d;
                let mut rcv = receiving;
                let mut asm = Assembler::default();
                let reason = loop {
                    let sealed = match read_frame_timed(&mut rs, &mut link_d) {
                        Ok(f) => f,
                        Err(true) => break format!("{name} stopped answering."),
                        Err(false) => break "The connection to the computer was lost.".to_string(),
                    };
                    let Ok(body) = rcv.open(&sealed) else { break "The connection failed its integrity check.".to_string() };
                    let p = if Packet::is_packet(&body) {
                        match Packet::parse(&body) {
                            Some(p) => p,
                            None => continue,
                        }
                    } else {
                        Packet::new(PacketType::Control, 0, body)
                    };
                    match p.kind {
                        PacketType::Control => {
                            if let Some(m) = ControlMessage::parse(&p.payload) {
                                handle_control(&m, &sink, &tx, &rtc, &stats, &route);
                            } else if let Some(m) = PairingMessage::parse(&p.payload) {
                                if m.kind == PairingType::Unpaired {
                                    break "The computer removed this PC from its paired devices.".to_string();
                                }
                            }
                        }
                        PacketType::ParameterSets => {
                            stats.parameter_sets.fetch_add(1, Ordering::Relaxed);
                            let codec = if p.flags & 0x0F == 1 { VideoCodec::Hevc } else { VideoCodec::H264 };
                            if p.flags & 0x0F <= 1 {
                                sink(Media::ParameterSets { codec, annex_b: p.payload });
                            }
                        }
                        PacketType::Video | PacketType::VideoKeyframe => {
                            if let Some((annex_b, keyframe)) = asm.push(&p, &stats) {
                                stats.frames_tcp.fetch_add(1, Ordering::Relaxed);
                                stats.video_bytes.fetch_add(annex_b.len() as u64, Ordering::Relaxed);
                                if keyframe {
                                    stats.keyframes.fetch_add(1, Ordering::Relaxed);
                                }
                                sink(Media::Frame { annex_b, keyframe, contiguous: true });
                            }
                        }
                        PacketType::Audio if p.payload.len() > 12 => {
                            let codec = match p.flags & 0x0F {
                                0 => AudioCodec::PcmF32le,
                                1 => AudioCodec::AacLc,
                                _ => continue,
                            };
                            stats.audio_chunks.fetch_add(1, Ordering::Relaxed);
                            sink(Media::Audio { codec, data: p.payload[12..].to_vec() });
                        }
                        _ => {}
                    }
                };
                // The relay said why it closed (the computer left, the pass was revoked).
                let reason = relay_end.as_ref().and_then(|e| e.lock().unwrap().take()).unwrap_or(reason);
                if !closed.swap(true, Ordering::SeqCst) {
                    log::info!("viewer: {reason}");
                    if let Some(c) = rtc.lock().unwrap().take() {
                        c.close();
                    }
                    sink(Media::Ended(reason));
                }
            })
            .ok();
    }
    Conn { out: tx, stream: s, closed, stats, rtc }
}

/// How rtc2 is set up for this session.
struct RtcRoute {
    /// Through the relay: bind on the internet-facing interface, not the loopback one.
    relayed: bool,
    /// The relay's ICE servers (WebRTC JSON), set on the peer before it runs.
    ice_servers: Option<String>,
}

fn handle_control(m: &ControlMessage, sink: &Sink, tx: &Sender<Vec<u8>>, rtc: &Arc<Mutex<Option<rtc::Client>>>, stats: &Arc<Stats>, route: &RtcRoute) {
    match m.kind.as_str() {
        "ping" => {
            let _ = tx.send(ControlMessage::pong().encode());
        }
        "quality_changed" => {
            if let Some(p) = m.field("preset").and_then(|v| v.as_str()) {
                sink(Media::Quality(p.to_string()));
            }
        }
        "audio_format_changed" => {
            let rate = m.field("sampleRate").and_then(|v| v.as_f64()).unwrap_or(48000.0) as u32;
            let channels = m.field("channels").and_then(|v| v.as_u64()).unwrap_or(2) as u32;
            sink(Media::AudioFormat { rate, channels });
        }
        "transport_offer" if std::env::var_os("BEACON_VIEWER_NO_RTC").is_none() => {
            let Some(offer) = TransportOffer::from_message(m).filter(|o| o.kind == "rtc2") else { return };
            if rtc.lock().unwrap().is_some() {
                return;
            }
            stats.rtc_offered.store(true, Ordering::SeqCst);
            log::info!("viewer: rtc2 offered at {} ({} candidates)", offer.address, offer.candidates.as_ref().map_or(0, |c| c.len()));
            let tx2 = tx.clone();
            let on_end: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
                // The peer ended: tell the host media must come back on TCP.
                let _ = tx2.send(ControlMessage::transport_fallback().encode());
            });
            match rtc::accept(&offer, route.relayed, route.ice_servers.as_deref(), sink.clone(), stats.clone(), on_end) {
                Some((client, answer)) => {
                    let _ = tx.send(ControlMessage::transport_answer(&answer).encode());
                    *rtc.lock().unwrap() = Some(client);
                }
                None => log::warn!("viewer: rtc2 offer could not be accepted, staying on TCP"),
            }
        }
        "transport_fallback" => {
            log::info!("viewer: the host moved media back to TCP");
            stats.rtc_fell_back.store(true, Ordering::SeqCst);
            if let Some(c) = rtc.lock().unwrap().take() {
                c.close();
            }
            sink(Media::Rtc(false));
        }
        _ => {}
    }
}

/// Puts v1 video fragments back together (wire-format.md, Video). A frame with a missing
/// fragment is dropped, and so is everything after it until the next keyframe.
#[derive(Default)]
struct Assembler {
    number: Option<u32>,
    parts: Vec<Option<Vec<u8>>>,
    keyframe: bool,
    waiting_for_keyframe: bool,
}

impl Assembler {
    fn push(&mut self, p: &Packet, stats: &Stats) -> Option<(Vec<u8>, bool)> {
        if p.payload.len() < 16 {
            return None;
        }
        let b = &p.payload;
        let number = u32::from_be_bytes([b[0], b[1], b[2], b[3]]);
        let index = u16::from_be_bytes([b[4], b[5]]) as usize;
        let count = u16::from_be_bytes([b[6], b[7]]) as usize;
        if count == 0 || index >= count {
            return None;
        }
        if self.number != Some(number) {
            if self.number.is_some() && self.parts.iter().any(Option::is_none) {
                stats.frames_lost.fetch_add(1, Ordering::Relaxed);
                self.waiting_for_keyframe = true;
            }
            self.number = Some(number);
            self.parts = vec![None; count];
            self.keyframe = p.kind == PacketType::VideoKeyframe;
        }
        if self.parts.len() != count {
            return None;
        }
        self.parts[index] = Some(b[16..].to_vec());
        if self.parts.iter().any(Option::is_none) {
            return None;
        }
        let frame: Vec<u8> = self.parts.drain(..).flatten().flatten().collect();
        self.number = None;
        if self.waiting_for_keyframe && !self.keyframe {
            return None;
        }
        self.waiting_for_keyframe = false;
        Some((frame, self.keyframe))
    }
}

/// The rtc2 client peer on phoros-core (Beam's `PhorosPeerTransport`).
mod rtc {
    use super::{Media, Sink, Stats};
    use beacon_host_core::phoros_wire::message::{ControlMessage, TransportOffer};
    use beacon_host_core::phoros_wire::packet::{AudioCodec, VideoCodec};
    use phoros_core::peer::*;
    use std::ffi::{c_void, CStr, CString};
    use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    const TAG_PARAMETER_SETS: u8 = 2;
    const TAG_CONTROL: u8 = 3;
    const TAG_AUDIO: u8 = 5;
    const TAG_FRAME_ACK: u8 = 6;

    pub struct Shared {
        peer: AtomicPtr<PhorosPeer>,
        closed: AtomicBool,
        frames: AtomicU32,
        sink: Sink,
        stats: Arc<Stats>,
        on_end: Arc<dyn Fn() + Send + Sync>,
        waiting_for_keyframe: AtomicBool,
    }

    pub struct Client {
        shared: Arc<Shared>,
    }

    unsafe extern "C" fn on_event(user: *mut c_void, kind: u32, _value: i64) {
        let s = &*(user as *const Shared);
        if s.closed.load(Ordering::SeqCst) {
            return;
        }
        match kind {
            PHOROS_PEER_EVENT_CONNECTED => {
                log::info!("viewer: rtc2 connected");
                s.stats.rtc_connected.store(true, Ordering::SeqCst);
                (s.sink)(Media::Rtc(true));
            }
            PHOROS_PEER_EVENT_DISCONNECTED => {
                log::info!("viewer: rtc2 disconnected");
                if !s.closed.swap(true, Ordering::SeqCst) {
                    (s.on_end)();
                    (s.sink)(Media::Rtc(false));
                }
            }
            _ => {}
        }
    }

    unsafe extern "C" fn on_data(user: *mut c_void, channel: u32, bytes: *const u8, len: usize) {
        let s = &*(user as *const Shared);
        if s.closed.load(Ordering::SeqCst) || bytes.is_null() || len == 0 {
            return;
        }
        let msg = std::slice::from_raw_parts(bytes, len);
        if channel == PHOROS_CHANNEL_VIDEO {
            // 8 bytes media time, 1 byte keyframe, 1 byte contiguous, Annex B.
            if len <= 10 {
                return;
            }
            let n = s.frames.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
            // The host falls back to TCP when frames go unacknowledged for 700 ms.
            let ack = [TAG_FRAME_ACK, (n >> 24) as u8, (n >> 16) as u8, (n >> 8) as u8, n as u8];
            let p = s.peer.load(Ordering::SeqCst);
            if !p.is_null() && phoros_peer_send(p, PHOROS_CHANNEL_REALTIME, ack.as_ptr(), ack.len()) != 0 {
                s.stats.acks_failed.fetch_add(1, Ordering::Relaxed);
            }
            let keyframe = msg[8] == 1;
            let contiguous = msg[9] == 1;
            s.stats.frames_rtc.fetch_add(1, Ordering::Relaxed);
            s.stats.video_bytes.fetch_add(len as u64, Ordering::Relaxed);
            if keyframe {
                s.stats.keyframes.fetch_add(1, Ordering::Relaxed);
            }
            // After a gap the core asked for a keyframe (PLI): skip until it comes.
            if !contiguous {
                s.stats.frames_lost.fetch_add(1, Ordering::Relaxed);
                s.waiting_for_keyframe.store(true, Ordering::Relaxed);
            }
            if keyframe {
                s.waiting_for_keyframe.store(false, Ordering::Relaxed);
            }
            if s.waiting_for_keyframe.load(Ordering::Relaxed) {
                return;
            }
            (s.sink)(Media::Frame { annex_b: msg[10..].to_vec(), keyframe, contiguous });
            return;
        }
        match msg[0] {
            TAG_PARAMETER_SETS if len > 2 => {
                s.stats.parameter_sets.fetch_add(1, Ordering::Relaxed);
                let codec = if msg[1] & 0x0F == 1 { VideoCodec::Hevc } else { VideoCodec::H264 };
                (s.sink)(Media::ParameterSets { codec, annex_b: msg[2..].to_vec() });
            }
            TAG_AUDIO if len > 14 => {
                let codec = match msg[1] & 0x0F {
                    0 => AudioCodec::PcmF32le,
                    1 => AudioCodec::AacLc,
                    _ => return,
                };
                s.stats.audio_chunks.fetch_add(1, Ordering::Relaxed);
                (s.sink)(Media::Audio { codec, data: msg[14..].to_vec() });
            }
            TAG_CONTROL => {
                if let Some(m) = ControlMessage::parse(&msg[1..]) {
                    if m.kind == "quality_changed" {
                        if let Some(p) = m.field("preset").and_then(|v| v.as_str()) {
                            (s.sink)(Media::Quality(p.to_string()));
                        }
                    }
                }
            }
            _ => {}
        }
    }

    /// The local address on the interface that reaches `remote`.
    fn local_ip_toward(remote: &str) -> Option<String> {
        let s = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
        s.connect(remote).ok()?;
        Some(s.local_addr().ok()?.ip().to_string())
    }

    /// Answers `offer`: returns the client and its answer.
    ///
    /// On the LAN the peer binds on the interface that reaches the host and offers its host
    /// candidate. Through Beam Anywhere (`relayed`) it binds on the internet-facing interface,
    /// gets the relay's ICE servers before it runs, and answers with the server-reflexive and
    /// relay candidates it gathered within 2 s, so ICE can go direct through both routers or
    /// fall back to TURN.
    pub fn accept(offer: &TransportOffer, relayed: bool, ice_servers: Option<&str>, sink: Sink, stats: Arc<Stats>, on_end: Arc<dyn Fn() + Send + Sync>) -> Option<(Client, TransportOffer)> {
        let ip = if relayed {
            beacon_host_core::default_route_ip().map(|ip| ip.to_string()).or_else(|| local_ip_toward(&offer.address))
        } else {
            local_ip_toward(&offer.address)
        }?;
        let c_servers = match ice_servers.filter(|_| relayed) {
            Some(json) => Some(CString::new(json).ok()?),
            None => None,
        };
        for port in 7982u16..=7992 {
            let shared = Arc::new(Shared {
                peer: AtomicPtr::new(std::ptr::null_mut()),
                closed: AtomicBool::new(false),
                frames: AtomicU32::new(0),
                sink: sink.clone(),
                stats: stats.clone(),
                on_end: on_end.clone(),
                waiting_for_keyframe: AtomicBool::new(false),
            });
            let address = format!("{ip}:{port}");
            let c_addr = CString::new(address.clone()).ok()?;
            unsafe {
                let user = Arc::as_ptr(&shared) as *mut c_void;
                let p = phoros_peer_create(user, Some(on_event), Some(on_data), false, c_addr.as_ptr());
                if p.is_null() {
                    return None;
                }
                if let Some(json) = c_servers.as_ref() {
                    let status = phoros_peer_set_ice_servers(p, json.as_ptr());
                    if status != 0 {
                        log::warn!("viewer: rtc2 ICE servers not accepted ({status}), host candidate only");
                    }
                }
                if phoros_peer_run_own_socket(p) != 0 {
                    shared.closed.store(true, Ordering::SeqCst);
                    phoros_peer_destroy(p);
                    continue; // port taken (another viewer, or fake-phone): try the next
                }
                shared.peer.store(p, Ordering::SeqCst);
                let client = Client { shared: shared.clone() };
                let (info, remote) = (CString::new(offer.info.clone()).ok()?, CString::new(offer.address.clone()).ok()?);
                if phoros_peer_set_remote(p, info.as_ptr(), remote.as_ptr(), 0) != 0 {
                    client.close();
                    return None;
                }
                if let Some(list) = offer.candidates.as_ref().filter(|l| !l.is_empty()) {
                    let text = CString::new(list.join("\n")).ok()?;
                    let mut added = 0u32;
                    phoros_peer_add_remote_candidates(p, text.as_ptr(), 0, &mut added);
                }
                phoros_peer_wait_gathered(p, 2000);
                let mut buf = vec![0u8; 4096];
                let n = phoros_peer_local_candidates(p, buf.as_mut_ptr() as *mut _, buf.len());
                let candidates: Vec<String> = if n > 0 { String::from_utf8_lossy(&buf[..n as usize]).lines().filter(|l| !l.is_empty()).map(str::to_string).collect() } else { vec![] };
                let mut ibuf = vec![0u8; 512];
                if phoros_peer_local_info(p, ibuf.as_mut_ptr() as *mut _, ibuf.len()) <= 0 {
                    client.close();
                    return None;
                }
                let local_info = CStr::from_ptr(ibuf.as_ptr() as *const _).to_string_lossy().into_owned();
                if relayed {
                    log::info!("viewer: rtc2 answered through Beam Anywhere from {address} with candidates {candidates:?}");
                }
                let answer = TransportOffer {
                    kind: "rtc2".into(),
                    address,
                    info: local_info,
                    host_micros: None,
                    candidates: (!candidates.is_empty()).then_some(candidates),
                };
                return Some((client, answer));
            }
        }
        None
    }

    impl Client {
        /// (local, remote) candidate types of the selected pair.
        pub fn path(&self) -> (&'static str, &'static str) {
            let p = self.shared.peer.load(Ordering::SeqCst);
            if p.is_null() {
                return ("none", "none");
            }
            let mut s = PhorosIceStats::default();
            unsafe { phoros_peer_ice_stats(p, &mut s) };
            let name = |t| match t {
                PHOROS_CANDIDATE_HOST => "host",
                PHOROS_CANDIDATE_SRFLX => "srflx",
                PHOROS_CANDIDATE_PRFLX => "prflx",
                PHOROS_CANDIDATE_RELAY => "relay",
                _ => "none",
            };
            (name(s.local_type), name(s.remote_type))
        }

        pub fn close(self) {
            self.shared.closed.store(true, Ordering::SeqCst);
            let p = self.shared.peer.swap(std::ptr::null_mut(), Ordering::SeqCst);
            if !p.is_null() {
                std::thread::sleep(Duration::from_millis(20));
                unsafe { phoros_peer_destroy(p) };
            }
            // Callbacks may still hold the pointer for a moment on the core's thread.
            std::mem::forget(self.shared);
        }
    }
}
