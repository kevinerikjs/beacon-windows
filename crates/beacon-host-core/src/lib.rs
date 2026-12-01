//! Beacon's host engine, platform independent. The Windows app plugs in capture, encoding,
//! input and UI through [`HostDelegate`] and [`PairingStore`]; everything on the wire lives here.
//!
//! One thread reads each connection and one writes it. Media goes out through
//! [`Host::broadcast_video`] and friends into a bounded queue per client. A client that falls
//! behind drops video until the next keyframe instead of slowing everyone down.

use phoros_wire::framing::{self, FrameDecoder};
use phoros_wire::message::{ControlMessage, PairingMessage, PairingType};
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

/// Queue depth per client, in frames on the wire (a 1080p keyframe is ~100 fragments).
const QUEUE_DEPTH: usize = 2048;
const HEARTBEAT_EVERY: Duration = Duration::from_secs(2);
/// No frame from the client for this long ends the session.
const READ_TIMEOUT: Duration = Duration::from_secs(30);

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
}

enum Outbound {
    Frame(Vec<u8>),
    Close,
}

struct Client {
    tx: SyncSender<Outbound>,
    signed_in: bool,
    wants_audio: bool,
    /// Dropping video until the next keyframe after a full queue.
    waiting_for_keyframe: AtomicBool,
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
}

impl Host {
    pub fn new(caps: HostCapabilities, store: Arc<dyn PairingStore>, delegate: Arc<dyn HostDelegate>) -> Arc<Self> {
        let mut caps = caps;
        caps.supports_encryption = true;
        caps.supports_clock_sync = true;
        Arc::new(Self {
            caps: Mutex::new(caps),
            store,
            delegate,
            clients: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
            clock: Instant::now(),
            last_parameter_sets: Mutex::new(None),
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
        let host = Arc::clone(self);
        thread::Builder::new().name("beacon-accept".into()).spawn(move || {
            for stream in listener.incoming().flatten() {
                let host = Arc::clone(&host);
                let _ = thread::Builder::new().name("beacon-conn".into()).spawn(move || host.run_connection(stream));
            }
        })?;
        Ok(bound)
    }

    pub fn signed_in_count(&self) -> usize {
        self.clients.lock().unwrap().values().filter(|c| c.signed_in).count()
    }

    // MARK: media out

    pub fn broadcast_parameter_sets(&self, codec: VideoCodec, annex_b: &[u8]) {
        *self.last_parameter_sets.lock().unwrap() = Some((codec, annex_b.to_vec()));
        let body = packet::parameter_sets_packet(codec, annex_b).encode();
        self.fan_out(|_| true, &[body], false);
    }

    pub fn broadcast_video(&self, frame_number: u32, pts_micros: i64, keyframe: bool, annex_b: &[u8]) {
        let bodies: Vec<Vec<u8>> = packet::video_packets(frame_number, pts_micros, keyframe, annex_b).iter().map(Packet::encode).collect();
        self.fan_out(|_| true, &bodies, true);
        if keyframe {
            for c in self.clients.lock().unwrap().values() {
                c.waiting_for_keyframe.store(false, Ordering::Relaxed);
            }
        }
    }

    pub fn broadcast_audio(&self, codec: AudioCodec, sequence: u32, pts_micros: i64, audio: &[u8]) {
        let body = packet::audio_packet(codec, sequence, pts_micros, audio).encode();
        self.fan_out(|c| c.wants_audio, &[body], false);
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
        self.clients.lock().unwrap().insert(id, Client { tx: tx.clone(), signed_in: false, wants_audio: true, waiting_for_keyframe: AtomicBool::new(false) });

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
                if !self.handle_pairing(id, peer, &tx, &mut pairing_host, &mut device_name, secure_device.as_deref(), &msg) {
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
        let was_signed_in = self.clients.lock().unwrap().remove(&id).map_or(false, |c| c.signed_in);
        let _ = tx.try_send(Outbound::Close);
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
        &self, id: SessionId, peer: SocketAddr, tx: &SyncSender<Outbound>, pairing_host: &mut PairingHost,
        device_name: &mut Option<String>, secure_device: Option<&str>, msg: &PairingMessage,
    ) -> bool {
        let caps = self.caps.lock().unwrap().clone();
        let send = |m: &PairingMessage| {
            let _ = tx.try_send(Outbound::Frame(Packet::new(PacketType::Control, 0, m.encode()).encode()));
        };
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
                        }
                        if let Some((codec, ps)) = self.last_parameter_sets.lock().unwrap().clone() {
                            let _ = tx.try_send(Outbound::Frame(packet::parameter_sets_packet(codec, &ps).encode()));
                        }
                        let info = SessionInfo {
                            device_id: session.device_id,
                            device_name: device_name.clone(),
                            peer,
                            video_codec: session.video_codec,
                            audio_codec: session.audio_codec,
                            wants_audio: session.wants_audio,
                            maximum_frame_rate: session.maximum_frame_rate,
                            preferred_audio_sample_rate: session.preferred_audio_sample_rate,
                        };
                        self.delegate.session_started(id, &info);
                        self.delegate.keyframe_needed();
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
    loop {
        let item = match rx.recv_timeout(HEARTBEAT_EVERY) {
            Ok(Outbound::Close) => return,
            Ok(Outbound::Frame(body)) => body,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => heartbeat.clone(),
            Err(_) => return,
        };
        let sealed = cipher.seal(&item);
        if stream.write_all(&framing::encode(&sealed)).is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests;
