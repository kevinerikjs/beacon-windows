//! Beacon's host engine, platform independent. The Windows app plugs in capture, encoding,
//! input and UI through [`HostDelegate`] and [`PairingStore`]; everything on the wire lives here.
//!
//! One thread reads each connection and one writes it. Media goes out through
//! [`Host::broadcast_video`] and friends into a bounded queue per client. A client that falls
//! behind drops video until the next keyframe instead of slowing everyone down.

use phoros_wire::framing::{self, FrameDecoder};
use phoros_wire::message::{ControlMessage, PairingMessage, PairingType, TransportOffer};
use phoros_wire::packet::{self, AudioCodec, ControllerReport, Packet, PacketType, VideoCodec};
use phoros_wire::pairing::{self, HostCapabilities, PairOutcome, PairingHost};
use phoros_wire::secure::{self, FrameCipher, HandshakeMessage, HandshakeType};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

pub use phoros_wire;

#[cfg(feature = "rtc")]
pub mod rtc;

/// Queue depth per client, in frames on the wire (a 1080p keyframe is ~100 fragments).
const QUEUE_DEPTH: usize = 2048;
const HEARTBEAT_EVERY: Duration = Duration::from_secs(2);
/// No frame from the client for this long ends the session.
const READ_TIMEOUT: Duration = Duration::from_secs(30);
/// Media on v1 through the Beam Anywhere relay (rtc2 failed or not up yet): it flows through
/// the relay's Durable Object. 8 Mbps keeps 1080p watchable without the 720p lock a 3 Mbps
/// cap forced (BEAM-ANYWHERE.md).
pub const V1_RELAY_CAP_BPS: u64 = 8_000_000;
/// How long rtc2 may go without a frame acknowledgement before media falls back to v1. A
/// relayed path (TURN, cellular) needs longer: the first keyframe after the switch can take
/// most of a second to cross it.
const STALL_LAN: Duration = Duration::from_millis(700);
const STALL_RELAYED: Duration = Duration::from_secs(3);
/// A Beam Anywhere session whose rtc2 failed tries again this long after, up to twice, so it
/// doesn't spend the whole session on the slower v1 relay.
const RTC_RETRY_AFTER: Duration = Duration::from_secs(5);
const RTC_RETRIES: u8 = 2;
/// How long a relayed session's rtc2 offer waits for srflx and relay candidates.
const GATHER_WAIT: Duration = Duration::from_secs(2);
/// A relayed session reports its TURN bytes this often while a relay carries it.
const USAGE_EVERY: Duration = Duration::from_secs(60);

/// Called with (Anywhere session id, relayed bytes so far) for the relay's usage accounting.
pub type UsageReporter = Arc<dyn Fn(&str, u64) + Send + Sync>;

/// The smaller of two caps where 0 means none.
pub fn min_cap(a: u64, b: u64) -> u64 {
    match (a, b) {
        (0, x) | (x, 0) => x,
        (a, b) => a.min(b),
    }
}

/// Where pairing secrets live (Windows: DPAPI-sealed file).
pub trait PairingStore: Send + Sync {
    fn secret(&self, device_id: &str) -> Option<[u8; 32]>;
    fn store(&self, device_id: &str, device_name: &str, secret: [u8; 32]);
}

/// What the app does in response to the engine.
pub trait HostDelegate: Send + Sync {
    /// Show the six-digit code to the person at the computer.
    fn show_code(&self, device_name: &str, code: &str);
    fn hide_code(&self);
    /// A client signed in. Start capture if this is the first one.
    fn session_started(&self, session: SessionId, info: &SessionInfo);
    fn session_ended(&self, session: SessionId);
    /// Control messages the engine does not answer itself (quality, window, media_key, …).
    fn control(&self, session: SessionId, message: &ControlMessage);
    fn controller(&self, session: SessionId, attached: bool, report: &ControllerReport);
    /// A client lost video and needs a keyframe.
    fn keyframe_needed(&self);
}

pub type SessionId = u64;

/// A session that came through the Beam Anywhere relay (BEAM-154). The relay bridge connects to
/// the engine over loopback and marks the connection's local port before sending a byte.
#[derive(Clone, Debug)]
pub struct AnywhereSession {
    pub session_id: String,
    /// 0 means no cap. Otherwise the most the stream may use while it goes through TURN.
    pub relay_cap_kbps: u32,
    /// WebRTC-shaped ICE servers JSON from the relay, for rtc2.
    pub ice_servers: String,
}

/// The address of the interface that carries internet traffic, for rtc2 on a relayed session
/// (its TCP connection is loopback, which says nothing about the network).
pub fn default_route_ip() -> Option<std::net::IpAddr> {
    let s = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect("1.1.1.1:53").ok()?;
    s.local_addr().ok().map(|a| a.ip())
}

/// Whether the captured picture should include the cursor, given the `clientKind` of every
/// signed-in session (BEAM-155). A Beacon viewer (`beacon-*`) draws its own computer's cursor,
/// so a second one in the stream only lags behind it: the cursor stays out while every session
/// is a Beacon viewer. Beam (no clientKind) has no cursor of its own, so it comes back as soon
/// as one Beam client is signed in. With nobody signed in it is included (the default).
pub fn cursor_in_capture<'a>(client_kinds: impl IntoIterator<Item = Option<&'a str>>) -> bool {
    let mut any = false;
    for kind in client_kinds {
        any = true;
        if !kind.is_some_and(|k| k.starts_with("beacon-")) {
            return true;
        }
    }
    !any
}

#[derive(Clone, Debug)]
pub struct SessionInfo {
    pub device_id: String,
    pub device_name: Option<String>,
    pub peer: SocketAddr,
    pub video_codec: VideoCodec,
    pub audio_codec: AudioCodec,
    pub wants_audio: bool,
    pub maximum_frame_rate: Option<f64>,
    pub preferred_audio_sample_rate: Option<f64>,
    /// Set when the session came through Beam Anywhere.
    pub anywhere: Option<AnywhereSession>,
    /// `clientKind` from auth_request: `beacon-mac` or `beacon-windows` for a Beacon viewer,
    /// None for Beam (BEAM-155).
    pub client_kind: Option<String>,
}

enum Outbound {
    Frame(Vec<u8>),
    Close,
}

struct Client {
    tx: SyncSender<Outbound>,
    /// The UDP transport once offered; media goes there while it is ready.
    #[cfg(feature = "rtc")]
    rtc: Option<Arc<rtc::Rtc>>,
    video_codec: VideoCodec,
    audio_codec: AudioCodec,
    /// `video_pause` (picture in picture closed, app in the background): no video until
    /// `video_resume`, which restarts from parameter sets and a keyframe.
    video_paused: bool,
    /// The paired device signed in on this connection.
    device_id: Option<String>,
    signed_in: bool,
    wants_audio: bool,
    /// Dropping video until the next keyframe after a full queue.
    waiting_for_keyframe: AtomicBool,
    anywhere: Option<AnywhereSession>,
    /// rtc2 retries used on a Beam Anywhere session, and when media last fell back to v1.
    rtc_retries: u8,
    fell_back_at: Option<Instant>,
    /// Relayed bytes of rtc2 peers this session already closed (a fallback), for usage.
    relayed_bytes_closed: u64,
    last_usage_report: Instant,
    /// The rtc2 path last logged: (local, remote) candidate types.
    logged_path: (u32, u32),
}

pub struct Host {
    caps: Mutex<HostCapabilities>,
    store: Arc<dyn PairingStore>,
    delegate: Arc<dyn HostDelegate>,
    clients: Mutex<HashMap<SessionId, Client>>,
    next_id: AtomicU64,
    clock: Instant,
    /// Last parameter sets, so a client that joins mid-stream can decode at once.
    last_parameter_sets: Mutex<Option<(VideoCodec, Vec<u8>)>>,
    /// Offer the UDP transport after sign-in (rtc builds).
    pub offer_rtc: AtomicBool,
    /// Loopback ports the Beam Anywhere bridge has marked, waiting for their connection.
    anywhere_ports: Mutex<HashMap<u16, AnywhereSession>>,
    port: Mutex<Option<u16>>,
    usage_reporter: Mutex<Option<UsageReporter>>,
}

impl Host {
    pub fn new(caps: HostCapabilities, store: Arc<dyn PairingStore>, delegate: Arc<dyn HostDelegate>) -> Arc<Self> {
        let mut caps = caps;
        caps.supports_encryption = true;
        caps.supports_clock_sync = true;
        caps.supports_video_hold = true;
        Arc::new(Self {
            caps: Mutex::new(caps),
            store,
            delegate,
            clients: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
            clock: Instant::now(),
            last_parameter_sets: Mutex::new(None),
            offer_rtc: AtomicBool::new(cfg!(feature = "rtc")),
            anywhere_ports: Mutex::new(HashMap::new()),
            port: Mutex::new(None),
            usage_reporter: Mutex::new(None),
        })
    }

    /// Microseconds on the host's media clock: video and audio timestamps and clock replies.
    pub fn now_micros(&self) -> i64 {
        self.clock.elapsed().as_micros() as i64
    }

    pub fn set_capabilities(&self, f: impl FnOnce(&mut HostCapabilities)) {
        f(&mut self.caps.lock().unwrap());
    }

    /// Accepts connections on `addr` in a background thread.
    pub fn listen(self: &Arc<Self>, addr: SocketAddr) -> std::io::Result<SocketAddr> {
        let listener = TcpListener::bind(addr)?;
        let bound = listener.local_addr()?;
        *self.port.lock().unwrap() = Some(bound.port());
        let host = Arc::clone(self);
        thread::Builder::new().name("beacon-accept".into()).spawn(move || {
            for stream in listener.incoming().flatten() {
                let host = Arc::clone(&host);
                let _ = thread::Builder::new().name("beacon-conn".into()).spawn(move || host.run_connection(stream));
            }
        })?;
        Ok(bound)
    }

    /// The TCP port `listen` bound.
    pub fn listening_port(&self) -> Option<u16> {
        *self.port.lock().unwrap()
    }

    /// Marks the loopback connection from `local_port` as a Beam Anywhere session.
    pub fn mark_anywhere(&self, local_port: u16, session: AnywhereSession) {
        self.anywhere_ports.lock().unwrap().insert(local_port, session);
    }

    /// Where relayed sessions report the bytes TURN carried (the app queues a `usage` message
    /// on its relay registration).
    pub fn set_usage_reporter(&self, reporter: UsageReporter) {
        *self.usage_reporter.lock().unwrap() = Some(reporter);
    }

    fn report_usage(&self, session_id: &str, bytes: u64) {
        let reporter = self.usage_reporter.lock().unwrap().clone();
        if let Some(r) = reporter {
            log::info!("Beam Anywhere session {session_id}: {bytes} relayed bytes reported");
            r(session_id, bytes);
        }
    }

    /// The most the shared encoder may send for the Beam Anywhere sessions, in bits per
    /// second (0: no cap). A session on rtc2 whose selected path goes through TURN gets the
    /// relay's `relayCapKbps`; one whose media is on v1 (rtc2 not up yet, failed, or off)
    /// flows through the relay's Durable Object and gets [`V1_RELAY_CAP_BPS`]. Direct paths
    /// and LAN sessions are never capped here.
    pub fn relay_bitrate_cap(&self) -> u64 {
        let clients = self.clients.lock().unwrap();
        let mut cap = 0u64;
        for c in clients.values().filter(|c| c.signed_in) {
            let Some(a) = c.anywhere.as_ref() else { continue };
            let relay_cap = a.relay_cap_kbps as u64 * 1000;
            let this = if c.on_rtc() {
                if relay_cap > 0 && c.rtc_relayed() { relay_cap } else { 0 }
            } else {
                min_cap(V1_RELAY_CAP_BPS, relay_cap)
            };
            cap = min_cap(cap, this);
        }
        cap
    }

    pub fn signed_in_count(&self) -> usize {
        self.clients.lock().unwrap().values().filter(|c| c.signed_in).count()
    }

    // MARK: media out

    pub fn broadcast_parameter_sets(&self, codec: VideoCodec, annex_b: &[u8]) {
        *self.last_parameter_sets.lock().unwrap() = Some((codec, annex_b.to_vec()));
        #[cfg(feature = "rtc")]
        for c in self.clients.lock().unwrap().values() {
            if let Some(r) = c.rtc.as_ref().filter(|r| r.is_ready()) {
                r.send_parameter_sets(codec as u8, annex_b);
            }
        }
        let body = packet::parameter_sets_packet(codec, annex_b).encode();
        self.fan_out(|c| !c.on_rtc(), &[body], false);
    }

    pub fn broadcast_video(&self, frame_number: u32, pts_micros: i64, keyframe: bool, annex_b: &[u8]) {
        #[cfg(feature = "rtc")]
        for c in self.clients.lock().unwrap().values() {
            if c.video_paused {
                continue;
            }
            if let Some(r) = c.rtc.as_ref().filter(|r| r.is_ready()) {
                if !r.send_video(annex_b, pts_micros, c.video_codec == VideoCodec::Hevc, keyframe) && !keyframe {
                    self.delegate.keyframe_needed();
                }
            }
        }
        let bodies: Vec<Vec<u8>> = packet::video_packets(frame_number, pts_micros, keyframe, annex_b).iter().map(Packet::encode).collect();
        self.fan_out(|c| !c.on_rtc() && !c.video_paused, &bodies, true);
        if keyframe {
            for c in self.clients.lock().unwrap().values() {
                c.waiting_for_keyframe.store(false, Ordering::Relaxed);
            }
        }
    }

    pub fn broadcast_audio(&self, codec: AudioCodec, sequence: u32, pts_micros: i64, audio: &[u8]) {
        #[cfg(feature = "rtc")]
        for c in self.clients.lock().unwrap().values().filter(|c| c.wants_audio && c.audio_codec == codec) {
            if let Some(r) = c.rtc.as_ref().filter(|r| r.is_ready()) {
                r.send_audio(codec as u8, sequence, pts_micros, audio);
            }
        }
        let body = packet::audio_packet(codec, sequence, pts_micros, audio).encode();
        self.fan_out(|c| c.wants_audio && c.audio_codec == codec && !c.on_rtc(), &[body], false);
    }

    /// Ends every connection (the menu's Stop Streaming). Phones go back to their home
    /// screen and can connect again.
    pub fn disconnect_all(&self) {
        for c in self.clients.lock().unwrap().values() {
            let _ = c.tx.try_send(Outbound::Close);
        }
    }

    /// A device was forgotten on this computer: its connections are told `unpaired` (the
    /// phone drops its pairing) and closed.
    pub fn unpair(&self, device_id: &str) {
        let clients = self.clients.lock().unwrap();
        for c in clients.values().filter(|c| c.device_id.as_deref() == Some(device_id)) {
            let msg = PairingMessage::new(PairingType::Unpaired);
            let _ = c.tx.try_send(Outbound::Frame(Packet::new(PacketType::Control, 0, msg.encode()).encode()));
            let _ = c.tx.try_send(Outbound::Close);
        }
    }

    /// Sends the cached parameter sets to one client, but only when they are for the codec the
    /// shared encoder uses now. Sets from an earlier session's codec (HEVC, then an H.264-only
    /// client) would make that client decode against the wrong ones. When the codec changes the
    /// encoder restarts and broadcasts fresh sets anyway.
    fn replay_parameter_sets(&self, tx: &SyncSender<Outbound>) {
        let cached = self.last_parameter_sets.lock().unwrap().clone();
        if let Some((codec, ps)) = cached {
            if codec == self.shared_video_codec() {
                let _ = tx.try_send(Outbound::Frame(packet::parameter_sets_packet(codec, &ps).encode()));
            }
        }
    }

    /// The codec to encode: HEVC only when every signed-in client negotiated it (frames
    /// decode against the latest parameter sets, so an HEVC client takes H.264 too).
    pub fn shared_video_codec(&self) -> VideoCodec {
        let clients = self.clients.lock().unwrap();
        let mut signed_in = clients.values().filter(|c| c.signed_in).peekable();
        if signed_in.peek().is_none() {
            return VideoCodec::H264;
        }
        if signed_in.all(|c| c.video_codec == VideoCodec::Hevc) { VideoCodec::Hevc } else { VideoCodec::H264 }
    }

    /// Whether any signed-in client takes audio in `codec`, so the app encodes only what is
    /// needed.
    pub fn wants_audio_codec(&self, codec: AudioCodec) -> bool {
        self.clients.lock().unwrap().values().any(|c| c.signed_in && c.wants_audio && c.audio_codec == codec)
    }

    /// Sends a control message to one client, or to all when `session` is None.
    pub fn send_control(&self, session: Option<SessionId>, message: &ControlMessage) {
        let body = Packet::new(PacketType::Control, 0, message.encode()).encode();
        let clients = self.clients.lock().unwrap();
        for (id, c) in clients.iter() {
            if c.signed_in && session.map_or(true, |s| s == *id) {
                let _ = c.tx.try_send(Outbound::Frame(body.clone()));
            }
        }
    }

    fn fan_out(&self, include: impl Fn(&Client) -> bool, bodies: &[Vec<u8>], is_video: bool) {
        let mut need_keyframe = false;
        let clients = self.clients.lock().unwrap();
        for c in clients.values().filter(|c| c.signed_in && include(c)) {
            if is_video && c.waiting_for_keyframe.load(Ordering::Relaxed) {
                continue;
            }
            for body in bodies {
                match c.tx.try_send(Outbound::Frame(body.clone())) {
                    Ok(()) => {}
                    Err(TrySendError::Full(_)) if is_video => {
                        c.waiting_for_keyframe.store(true, Ordering::Relaxed);
                        need_keyframe = true;
                        break;
                    }
                    Err(_) => break,
                }
            }
        }
        drop(clients);
        if need_keyframe {
            self.delegate.keyframe_needed();
        }
    }

    // MARK: one connection

    fn run_connection(self: Arc<Self>, mut stream: TcpStream) {
        let peer = match stream.peer_addr() {
            Ok(p) => p,
            Err(_) => return,
        };
        let _ = stream.set_nodelay(true);
        let _ = stream.set_read_timeout(Some(READ_TIMEOUT));
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let mut decoder = FrameDecoder::new();
        let mut buf = vec![0u8; 64 * 1024];

        // First frame: secure_hello. Beacon for Windows accepts encrypted connections only.
        let Some(first) = read_frame(&mut stream, &mut decoder, &mut buf) else { return };
        // The Beam Anywhere bridge marks its loopback port before it forwards a byte, so the
        // mark is there by the time the first frame is.
        let anywhere = if peer.ip().is_loopback() { self.anywhere_ports.lock().unwrap().remove(&peer.port()) } else { None };
        let hello = match HandshakeMessage::parse(&first) {
            Some(h) if h.kind == HandshakeType::Hello => h,
            _ => {
                // Beam before 3.6 speaks plaintext. Tell it why, then close.
                let mut m = PairingMessage::new(PairingType::AuthFailed);
                m.error = Some("Update Beam to connect to this PC.".into());
                let body = Packet::new(PacketType::Control, 0, m.encode()).encode();
                let _ = stream.write_all(&framing::encode(&body));
                log::info!("refused a plaintext connection from {peer}");
                return;
            }
        };
        let store = Arc::clone(&self.store);
        let keys = match secure::host_accept(&hello, |d| store.secret(d)) {
            Ok((reply, keys)) => {
                if stream.write_all(&framing::encode(&reply.encode())).is_err() {
                    return;
                }
                keys
            }
            Err((reply, err)) => {
                let _ = stream.write_all(&framing::encode(&reply.encode()));
                log::info!("secure handshake from {peer} refused: {err:?}");
                return;
            }
        };
        let secure_device = keys.device_id.clone();
        let mut receiving = keys.receiving;

        // Writer thread: seals and sends everything queued for this client, plus heartbeats.
        let (tx, rx) = sync_channel::<Outbound>(QUEUE_DEPTH);
        let Ok(write_stream) = stream.try_clone() else { return };
        let writer = thread::Builder::new().name("beacon-write".into()).spawn(move || write_loop(write_stream, keys.sending, rx));
        if writer.is_err() {
            return;
        }
        self.clients.lock().unwrap().insert(id, Client {
            tx: tx.clone(),
            #[cfg(feature = "rtc")]
            rtc: None,
            video_codec: VideoCodec::H264,
            audio_codec: AudioCodec::PcmF32le,
            video_paused: false,
            device_id: None,
            signed_in: false,
            wants_audio: true,
            waiting_for_keyframe: AtomicBool::new(false),
            anywhere: anywhere.clone(),
            rtc_retries: 0,
            fell_back_at: None,
            relayed_bytes_closed: 0,
            last_usage_report: Instant::now(),
            logged_path: (0, 0),
        });
        // A relayed session's TCP leg is loopback: rtc2 uses the internet-facing interface.
        let local_ip = if anywhere.is_some() { default_route_ip() } else { stream.local_addr().map(|a| a.ip()).ok() };

        let mut pairing_host = PairingHost::default();
        let mut device_name: Option<String> = None;
        loop {
            let Some(sealed) = read_frame(&mut stream, &mut decoder, &mut buf) else { break };
            let Ok(body) = receiving.open(&sealed) else {
                log::info!("frame from {peer} did not open, closing");
                break;
            };
            if Packet::is_packet(&body) {
                if let Some(p) = Packet::parse(&body) {
                    self.handle_packet(id, &p);
                }
                continue;
            }
            if let Some(msg) = PairingMessage::parse(&body) {
                if !self.handle_pairing(id, peer, local_ip, &tx, &mut pairing_host, &mut device_name, secure_device.as_deref(), &msg) {
                    break;
                }
                continue;
            }
            if let Some(ctrl) = ControlMessage::parse(&body) {
                if self.is_signed_in(id) {
                    self.handle_control(id, &tx, &ctrl);
                }
            }
        }

        if pairing_host.is_active() {
            self.delegate.hide_code();
        }
        let removed = self.clients.lock().unwrap().remove(&id);
        #[cfg(feature = "rtc")]
        if let Some(r) = removed.as_ref().and_then(|c| c.rtc.clone()) {
            r.close();
        }
        // A relayed session's last usage report: everything TURN carried for it.
        if let Some(c) = removed.as_ref().filter(|c| c.signed_in) {
            if let Some(a) = c.anywhere.as_ref() {
                self.report_usage(&a.session_id, c.relayed_bytes());
            }
        }
        let was_signed_in = removed.map_or(false, |c| c.signed_in);
        // The last signed-in session ended: the next one may use another codec, so forget the
        // old sets. (A pairing connection closing doesn't count.)
        if was_signed_in && !self.clients.lock().unwrap().values().any(|c| c.signed_in) {
            *self.last_parameter_sets.lock().unwrap() = None;
        }
        let _ = tx.try_send(Outbound::Close);
        // Let the writer send what is queued first (an auth_failed or pair_failed with its
        // reason), up to half a second, then close.
        if let Ok(w) = writer.as_ref() {
            let until = Instant::now() + Duration::from_millis(500);
            while !w.is_finished() && Instant::now() < until {
                thread::sleep(Duration::from_millis(5));
            }
        }
        let _ = stream.shutdown(std::net::Shutdown::Both);
        if was_signed_in {
            self.delegate.session_ended(id);
        }
        log::info!("connection {id} from {peer} closed");
    }

    fn is_signed_in(&self, id: SessionId) -> bool {
        self.clients.lock().unwrap().get(&id).map_or(false, |c| c.signed_in)
    }

    /// Returns false when the connection should close.
    #[allow(clippy::too_many_arguments)]
    fn handle_pairing(
        self: &Arc<Self>, id: SessionId, peer: SocketAddr, local_ip: Option<std::net::IpAddr>, tx: &SyncSender<Outbound>, pairing_host: &mut PairingHost,
        device_name: &mut Option<String>, secure_device: Option<&str>, msg: &PairingMessage,
    ) -> bool {
        let caps = self.caps.lock().unwrap().clone();
        let send = |m: &PairingMessage| {
            let _ = tx.try_send(Outbound::Frame(Packet::new(PacketType::Control, 0, m.encode()).encode()));
        };
        // Pairing needs the code on screen in front of you: never over Beam Anywhere.
        let relayed = self.clients.lock().unwrap().get(&id).map_or(false, |c| c.anywhere.is_some());
        if relayed && matches!(msg.kind, PairingType::Hello | PairingType::CodeVerify) {
            let mut m = PairingMessage::new(PairingType::PairFailed);
            m.error = Some("Pair on the same network first, then Beam Anywhere works from anywhere.".into());
            send(&m);
            log::info!("refused pairing over Beam Anywhere from connection {id}");
            return false;
        }
        match msg.kind {
            PairingType::Hello => {
                if let Some((challenge, code)) = pairing_host.begin(msg, &caps, Instant::now()) {
                    *device_name = msg.device_name.clone();
                    self.delegate.show_code(msg.device_name.as_deref().unwrap_or("A device"), &code);
                    send(&challenge);
                }
                true
            }
            PairingType::CodeVerify => match pairing_host.verify(msg, &caps, Instant::now()) {
                PairOutcome::Paired { device_id, device_name: name, secret, reply } => {
                    self.store.store(&device_id, &name, secret);
                    self.delegate.hide_code();
                    send(&reply);
                    true
                }
                PairOutcome::Rejected { reply, ended } => {
                    send(&reply);
                    if ended {
                        self.delegate.hide_code();
                    }
                    !ended
                }
                PairOutcome::Ignored => true,
            },
            PairingType::AuthRequest => {
                let store = Arc::clone(&self.store);
                match pairing::authenticate(msg, &caps, |d| store.secret(d), secure_device) {
                    Ok(session) => {
                        send(&session.reply);
                        if let Some(c) = self.clients.lock().unwrap().get_mut(&id) {
                            c.signed_in = true;
                            c.wants_audio = session.wants_audio;
                            c.video_codec = session.video_codec;
                            c.audio_codec = session.audio_codec;
                            c.device_id = Some(session.device_id.clone());
                        }
                        self.replay_parameter_sets(tx);
                        let info = SessionInfo {
                            device_id: session.device_id,
                            device_name: device_name.clone(),
                            peer,
                            video_codec: session.video_codec,
                            audio_codec: session.audio_codec,
                            wants_audio: session.wants_audio,
                            maximum_frame_rate: session.maximum_frame_rate,
                            preferred_audio_sample_rate: session.preferred_audio_sample_rate,
                            anywhere: self.clients.lock().unwrap().get(&id).and_then(|c| c.anywhere.clone()),
                            client_kind: session.client_kind.clone(),
                        };
                        self.delegate.session_started(id, &info);
                        self.delegate.keyframe_needed();
                        #[cfg(feature = "rtc")]
                        if let Some(ip) = local_ip.filter(|ip| !ip.is_loopback() || std::env::var_os("BEACON_RTC_LOOPBACK").is_some()) {
                            if self.offer_rtc.load(Ordering::Relaxed) {
                                self.offer_transport(id, ip, tx);
                            }
                        }
                        let _ = local_ip;
                        true
                    }
                    Err(reply) => {
                        send(&reply);
                        false
                    }
                }
            }
            _ => true,
        }
    }

    fn handle_control(&self, id: SessionId, tx: &SyncSender<Outbound>, msg: &ControlMessage) {
        let reply = |m: ControlMessage| {
            let _ = tx.try_send(Outbound::Frame(Packet::new(PacketType::Control, 0, m.encode()).encode()));
        };
        match msg.kind.as_str() {
            "ping" => reply(ControlMessage::pong()),
            "pong" => {}
            "clock_probe" => {
                let received = self.now_micros();
                if let (Some(pid), Some(sent)) = (msg.field("id"), msg.field("sentAt")) {
                    reply(ControlMessage::clock_reply(pid, sent, received, self.now_micros()));
                }
            }
            #[cfg(feature = "rtc")]
            "transport_answer" => {
                let Some(answer) = TransportOffer::from_message(msg) else { return };
                if answer.kind != rtc::KIND {
                    return;
                }
                let (r, relayed) = self.clients.lock().unwrap().get(&id).map(|c| (c.rtc.clone(), c.anywhere.is_some())).unwrap_or((None, false));
                if let Some(r) = r {
                    if !r.set_remote(&answer.info, &answer.address) {
                        log::warn!("session {id}: transport answer not accepted");
                        return;
                    }
                    // Only a relayed session runs full ICE with the client's candidates; a LAN
                    // session stays host to host, as before.
                    if relayed {
                        let list = answer.candidates.unwrap_or_default();
                        let added = r.add_remote_candidates(&list);
                        log::info!("session {id}: client candidates {list:?} ({added} added)");
                    }
                }
            }
            "video_pause" => {
                if let Some(c) = self.clients.lock().unwrap().get_mut(&id) {
                    c.video_paused = true;
                }
            }
            "video_resume" => {
                let resumed = self.clients.lock().unwrap().get_mut(&id).map(|c| std::mem::replace(&mut c.video_paused, false)).unwrap_or(false);
                // Always restated, paused or not: a viewer also sends video_resume when it has
                // frames but no parameter sets, or a broken picture, to get a fresh start.
                let _ = resumed;
                self.replay_parameter_sets(tx);
                self.delegate.keyframe_needed();
            }
            "audio_enable_request" => {
                if let Some(enabled) = msg.field("enabled").and_then(|v| v.as_bool()) {
                    if let Some(c) = self.clients.lock().unwrap().get_mut(&id) {
                        c.wants_audio = enabled;
                    }
                }
                self.delegate.control(id, msg);
            }
            _ => self.delegate.control(id, msg),
        }
    }

    fn handle_packet(&self, id: SessionId, p: &Packet) {
        match p.kind {
            PacketType::Input if self.is_signed_in(id) => {
                if let Some(report) = ControllerReport::parse(&p.payload) {
                    self.delegate.controller(id, p.flags & 1 == 1, &report);
                }
            }
            PacketType::Control => {
                // Clients may wrap JSON in a packet; both forms are valid.
                if let Some(ctrl) = ControlMessage::parse(&p.payload) {
                    let tx = self.clients.lock().unwrap().get(&id).filter(|c| c.signed_in).map(|c| c.tx.clone());
                    if let Some(tx) = tx {
                        self.handle_control(id, &tx, &ctrl);
                    }
                }
            }
            _ => {}
        }
    }
}

impl Client {
    /// Everything TURN carried for this session so far (closed peers plus the current one).
    fn relayed_bytes(&self) -> u64 {
        #[cfg(feature = "rtc")]
        let current = self.rtc.as_ref().map_or(0, |r| r.path_stats().relayed_bytes);
        #[cfg(not(feature = "rtc"))]
        let current = 0;
        self.relayed_bytes_closed + current
    }

    /// The rtc2 path in use goes through a TURN relay on either end.
    fn rtc_relayed(&self) -> bool {
        #[cfg(feature = "rtc")]
        {
            self.rtc.as_ref().map_or(false, |r| r.refresh_ice_stats().is_relayed())
        }
        #[cfg(not(feature = "rtc"))]
        {
            false
        }
    }

    fn on_rtc(&self) -> bool {
        #[cfg(feature = "rtc")]
        {
            self.rtc.as_ref().map_or(false, |r| r.is_ready())
        }
        #[cfg(not(feature = "rtc"))]
        {
            false
        }
    }
}

#[cfg(feature = "rtc")]
impl Host {
    /// Opens a UDP peer on the interface the client used and offers it on TCP. A Beam Anywhere
    /// session's peer gets the relay's ICE servers and its offer carries the gathered
    /// candidates; a LAN session's offer is exactly as before (host candidate, no list).
    fn offer_transport(self: &Arc<Self>, id: SessionId, ip: std::net::IpAddr, tx: &SyncSender<Outbound>) {
        let weak = Arc::downgrade(self);
        let on_event: Arc<dyn Fn(rtc::RtcEvent) + Send + Sync> = Arc::new(move |ev| {
            let Some(host) = weak.upgrade() else { return };
            match ev {
                rtc::RtcEvent::Ready => {
                    log::info!("session {id}: media moves to UDP");
                    // Not on this thread: it is phoros-core's socket thread, and the data
                    // channels open on it while the send waits for them.
                    let r = host.clients.lock().unwrap().get(&id).and_then(|c| c.rtc.clone());
                    let want = host.shared_video_codec();
                    let ps = host.last_parameter_sets.lock().unwrap().clone().filter(|(codec, _)| *codec == want);
                    let delegate = host.delegate.clone();
                    let _ = thread::Builder::new().name("beacon-rtc-ready".into()).spawn(move || {
                        if let (Some(r), Some((codec, ps))) = (r, ps) {
                            r.send_parameter_sets(codec as u8, &ps);
                        }
                        delegate.keyframe_needed();
                    });
                }
                rtc::RtcEvent::Ended => host.fall_back(id, "peer ended"),
                rtc::RtcEvent::KeyframeRequested => host.delegate.keyframe_needed(),
                rtc::RtcEvent::Input { attached, report } => {
                    if let Some(r) = ControllerReport::parse(&report) {
                        host.delegate.controller(id, attached, &r);
                    }
                }
                rtc::RtcEvent::Control(json) => {
                    if let Some(ctrl) = ControlMessage::parse(&json) {
                        let tx = host.clients.lock().unwrap().get(&id).map(|c| c.tx.clone());
                        if let Some(tx) = tx {
                            host.handle_control(id, &tx, &ctrl);
                        }
                    }
                }
            }
        });
        let ice_servers = self.clients.lock().unwrap().get(&id).and_then(|c| c.anywhere.as_ref().map(|a| a.ice_servers.clone()));
        let Some((r, address, info)) = rtc::Rtc::open(ip, ice_servers.as_deref(), on_event) else {
            log::warn!("session {id}: no UDP port free, staying on TCP");
            return;
        };
        if let Some(c) = self.clients.lock().unwrap().get_mut(&id) {
            c.rtc = Some(r.clone());
        }
        let mut offer = TransportOffer { kind: rtc::KIND.into(), address: address.clone(), info, host_micros: Some(self.now_micros()), candidates: None };
        self.start_watchdog();
        if ice_servers.is_none() {
            let _ = tx.try_send(Outbound::Frame(Packet::new(PacketType::Control, 0, ControlMessage::transport_offer(&offer).encode()).encode()));
            log::info!("session {id}: offered UDP on {address}");
            return;
        }
        // Relayed: wait for the srflx and relay candidates off the connection's reader thread.
        let (tx, weak) = (tx.clone(), Arc::downgrade(self));
        let _ = thread::Builder::new().name("beacon-rtc-gather".into()).spawn(move || {
            let gathered = r.wait_gathered(GATHER_WAIT);
            let Some(host) = weak.upgrade() else { return };
            offer.candidates = Some(r.local_candidates());
            offer.host_micros = Some(host.now_micros());
            let _ = tx.try_send(Outbound::Frame(Packet::new(PacketType::Control, 0, ControlMessage::transport_offer(&offer).encode()).encode()));
            log::info!("session {id}: offered UDP on {address} through Beam Anywhere, candidates {:?}{}", offer.candidates.as_deref().unwrap_or_default(), if gathered { "" } else { " (gathering timed out)" });
        });
    }

    /// Media back to TCP for the rest of the session.
    fn fall_back(&self, id: SessionId, reason: &str) {
        let (r, tx) = {
            let mut clients = self.clients.lock().unwrap();
            let Some(c) = clients.get_mut(&id) else { return };
            (c.rtc.take(), c.tx.clone())
        };
        let Some(r) = r else { return };
        let was_ready = r.is_ready();
        r.close();
        if let Some(c) = self.clients.lock().unwrap().get_mut(&id) {
            c.relayed_bytes_closed += r.path_stats().relayed_bytes;
            c.fell_back_at = Some(Instant::now());
        }
        if was_ready {
            log::info!(
                "session {id}: media back to TCP ({reason}); {} frames sent on UDP, {} failed, {} acks",
                r.sent.load(Ordering::Relaxed), r.send_failures.load(Ordering::Relaxed), r.acks.load(Ordering::Relaxed)
            );
            let _ = tx.try_send(Outbound::Frame(Packet::new(PacketType::Control, 0, ControlMessage::transport_fallback().encode()).encode()));
            self.replay_parameter_sets(&tx);
            self.delegate.keyframe_needed();
        }
    }

    /// Every second: reads each relayed session's ICE stats, logs path changes, and reports
    /// its TURN bytes every [`USAGE_EVERY`] while a relay carries it.
    fn check_relayed_paths(&self) {
        let mut reports = vec![];
        for (id, c) in self.clients.lock().unwrap().iter_mut() {
            let (Some(a), Some(r)) = (c.anywhere.as_ref(), c.rtc.as_ref()) else { continue };
            let stats = r.refresh_ice_stats();
            if (stats.local_type, stats.remote_type) != c.logged_path {
                c.logged_path = (stats.local_type, stats.remote_type);
                log::info!(
                    "session {id}: rtc2 path {} -> {}{}",
                    rtc::candidate_type_name(stats.local_type), rtc::candidate_type_name(stats.remote_type),
                    if stats.is_relayed() { " (through TURN)" } else { "" }
                );
            }
            if stats.is_relayed() && c.last_usage_report.elapsed() >= USAGE_EVERY {
                c.last_usage_report = Instant::now();
                reports.push((a.session_id.clone(), c.relayed_bytes_closed + stats.relayed_bytes));
            }
        }
        for (session, bytes) in reports {
            self.report_usage(&session, bytes);
        }
    }

    /// Every 250 ms: a peer whose frames go unacknowledged for 700 ms falls back.
    fn start_watchdog(self: &Arc<Self>) {
        static STARTED: std::sync::Once = std::sync::Once::new();
        let weak = Arc::downgrade(self);
        STARTED.call_once(move || {
            let mut tick = 0u64;
            let _ = thread::Builder::new().name("beacon-rtc-watchdog".into()).spawn(move || loop {
                thread::sleep(Duration::from_millis(250));
                let Some(host) = weak.upgrade() else { return };
                tick += 1;
                if tick % 4 == 0 {
                    host.check_relayed_paths();
                }
                let stalled: Vec<(SessionId, Duration)> = host
                    .clients
                    .lock()
                    .unwrap()
                    .iter()
                    .filter_map(|(id, c)| {
                        let limit = if c.anywhere.is_some() { STALL_RELAYED } else { STALL_LAN };
                        c.rtc.as_ref().filter(|r| r.is_ready() && r.is_stalled(limit)).map(|_| (*id, limit))
                    })
                    .collect();
                for (id, limit) in stalled {
                    host.fall_back(id, &format!("no frame acks for {} ms", limit.as_millis()));
                }
                // Beam Anywhere: try rtc2 again a little after it failed.
                let retry: Vec<(SessionId, SyncSender<Outbound>)> = {
                    let mut clients = host.clients.lock().unwrap();
                    clients
                        .iter_mut()
                        .filter(|(_, c)| {
                            c.signed_in && c.anywhere.is_some() && c.rtc.is_none() && c.rtc_retries < RTC_RETRIES
                                && c.fell_back_at.map_or(false, |t| t.elapsed() >= RTC_RETRY_AFTER)
                        })
                        .map(|(id, c)| {
                            c.rtc_retries += 1;
                            c.fell_back_at = None;
                            (*id, c.tx.clone())
                        })
                        .collect()
                };
                for (id, tx) in retry {
                    if let Some(ip) = default_route_ip() {
                        log::info!("session {id}: trying UDP again through Beam Anywhere");
                        host.offer_transport(id, ip, &tx);
                    }
                }
            });
        });
    }
}

fn read_frame(stream: &mut TcpStream, decoder: &mut FrameDecoder, buf: &mut [u8]) -> Option<Vec<u8>> {
    loop {
        match decoder.next_frame() {
            Ok(Some(f)) => return Some(f),
            Ok(None) => {}
            Err(_) => return None,
        }
        match stream.read(buf) {
            Ok(0) | Err(_) => return None,
            Ok(n) => decoder.push(&buf[..n]),
        }
    }
}

fn write_loop(mut stream: TcpStream, mut cipher: FrameCipher, rx: Receiver<Outbound>) {
    let heartbeat = Packet::new(PacketType::Heartbeat, 0, vec![]).encode();
    let (mut frames, mut bytes) = (0u64, 0u64);
    loop {
        let item = match rx.recv_timeout(HEARTBEAT_EVERY) {
            Ok(Outbound::Close) => break,
            Ok(Outbound::Frame(body)) => body,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => heartbeat.clone(),
            Err(_) => break,
        };
        if frames < 60 && std::env::var_os("BEACON_TRACE_WIRE").is_some() {
            let kind = Packet::parse(&item).map(|p| format!("{:?}/{}", p.kind, p.payload.len())).unwrap_or_else(|| "json".into());
            let text = if item.len() > 10 && item[4] == PacketType::Control as u8 { String::from_utf8_lossy(&item[10..item.len().min(90)]).into_owned() } else { String::new() };
            log::info!("wire #{frames} {kind} {text}");
        }
        let sealed = cipher.seal(&item);
        let wire = framing::encode(&sealed);
        if let Err(e) = stream.write_all(&wire) {
            log::info!("writer: write failed after {frames} frames ({bytes} bytes): {e}");
            return;
        }
        frames += 1;
        bytes += wire.len() as u64;
    }
    log::info!("writer: closed after {frames} frames ({bytes} bytes)");
}

#[cfg(test)]
mod tests;
