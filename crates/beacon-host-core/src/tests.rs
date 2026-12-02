//! End-to-end over loopback TCP with a fake phone built on `phoros_wire::secure::Client`:
//! pair with the code the host shows, sign in on a second connection, receive parameter sets,
//! video and heartbeats, answer ping and clock probes, refuse plaintext.

use super::*;
use phoros_wire::secure::Client as SecureClient;
use std::sync::Condvar;

#[derive(Default)]
struct MemStore(Mutex<HashMap<String, [u8; 32]>>);
impl PairingStore for MemStore {
    fn secret(&self, id: &str) -> Option<[u8; 32]> {
        self.0.lock().unwrap().get(id).copied()
    }
    fn store(&self, id: &str, _name: &str, secret: [u8; 32]) {
        self.0.lock().unwrap().insert(id.into(), secret);
    }
}

#[derive(Default)]
struct Recorder {
    code: Mutex<Option<String>>,
    code_shown: Condvar,
    started: Mutex<Vec<SessionInfo>>,
    controls: Mutex<Vec<String>>,
    keyframes: AtomicU64,
}
impl HostDelegate for Recorder {
    fn show_code(&self, _name: &str, code: &str) {
        *self.code.lock().unwrap() = Some(code.into());
        self.code_shown.notify_all();
    }
    fn hide_code(&self) {}
    fn session_started(&self, _s: SessionId, info: &SessionInfo) {
        self.started.lock().unwrap().push(info.clone());
    }
    fn session_ended(&self, _s: SessionId) {}
    fn control(&self, _s: SessionId, m: &ControlMessage) {
        self.controls.lock().unwrap().push(m.kind.clone());
    }
    fn controller(&self, _s: SessionId, _attached: bool, _r: &ControllerReport) {}
    fn keyframe_needed(&self) {
        self.keyframes.fetch_add(1, Ordering::Relaxed);
    }
}

struct Phone {
    stream: TcpStream,
    decoder: FrameDecoder,
    keys: secure::Keys,
}

impl Phone {
    fn connect(addr: SocketAddr, client: SecureClient) -> Result<Self, secure::SecureError> {
        Self::over(TcpStream::connect(addr).unwrap(), client)
    }

    /// Like the Beam Anywhere bridge: marks the connection's local port before the first byte.
    fn connect_relayed(addr: SocketAddr, client: SecureClient, host: &Host, session: AnywhereSession) -> Result<Self, secure::SecureError> {
        let stream = TcpStream::connect(addr).unwrap();
        host.mark_anywhere(stream.local_addr().unwrap().port(), session);
        Self::over(stream, client)
    }

    fn over(mut stream: TcpStream, client: SecureClient) -> Result<Self, secure::SecureError> {
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        stream.write_all(&framing::encode(&client.hello().encode())).unwrap();
        let mut decoder = FrameDecoder::new();
        let mut buf = vec![0; 65536];
        let reply = read_frame(&mut stream, &mut decoder, &mut buf).unwrap();
        let keys = client.finish(&HandshakeMessage::parse(&reply).unwrap())?;
        Ok(Self { stream, decoder, keys })
    }

    fn send(&mut self, body: &[u8]) {
        let sealed = self.keys.sending.seal(body);
        self.stream.write_all(&framing::encode(&sealed)).unwrap();
    }

    fn recv(&mut self) -> Option<Vec<u8>> {
        let mut buf = vec![0; 65536];
        let sealed = read_frame(&mut self.stream, &mut self.decoder, &mut buf)?;
        Some(self.keys.receiving.open(&sealed).unwrap())
    }

    /// Next non-heartbeat packet.
    fn next_packet(&mut self) -> Packet {
        loop {
            let p = Packet::parse(&self.recv().expect("frame")).expect("host sends packets");
            if p.kind != PacketType::Heartbeat {
                return p;
            }
        }
    }

    fn next_pairing(&mut self) -> PairingMessage {
        let p = self.next_packet();
        assert_eq!(p.kind, PacketType::Control);
        PairingMessage::parse(&p.payload).expect("pairing message")
    }
}

fn start() -> (Arc<Host>, Arc<Recorder>, SocketAddr) {
    start_on("127.0.0.1:0")
}

fn start_on(listen: &str) -> (Arc<Host>, Arc<Recorder>, SocketAddr) {
    let caps = HostCapabilities {
        device_name: Some("Test PC".into()),
        video_codecs: vec![VideoCodec::H264],
        audio_codecs: vec![AudioCodec::PcmF32le],
        maximum_video_dimension: Some(3440),
        ..Default::default()
    };
    let rec = Arc::new(Recorder::default());
    let host = Host::new(caps, Arc::new(MemStore::default()), rec.clone());
    let addr = host.listen(listen.parse().unwrap()).unwrap();
    (host, rec, addr)
}

fn pair(addr: SocketAddr, rec: &Recorder, device: &str) -> [u8; 32] {
    let mut phone = Phone::connect(addr, SecureClient::pair()).unwrap();
    let mut hello = PairingMessage::new(PairingType::Hello);
    hello.device_id = Some(device.into());
    hello.device_name = Some("iPhone".into());
    phone.send(&hello.encode());
    assert_eq!(phone.next_pairing().kind, PairingType::Challenge);
    let code = {
        let guard = rec.code.lock().unwrap();
        let guard = rec.code_shown.wait_timeout_while(guard, Duration::from_secs(5), |c| c.is_none()).unwrap().0;
        guard.clone().unwrap()
    };
    let mut verify = PairingMessage::new(PairingType::CodeVerify);
    verify.code = Some(code);
    phone.send(&verify.encode());
    let success = phone.next_pairing();
    assert_eq!(success.kind, PairingType::PairSuccess);
    assert_eq!(success.supports_encryption, Some(true));
    assert_eq!(success.maximum_video_dimension, Some(3440));
    hex::decode(success.shared_secret.unwrap()).unwrap().try_into().unwrap()
}

fn sign_in(addr: SocketAddr, device: &str, secret: [u8; 32]) -> Phone {
    sign_in_on(Phone::connect(addr, SecureClient::authenticate(device, secret)).unwrap(), device, secret)
}

fn sign_in_on(mut phone: Phone, device: &str, secret: [u8; 32]) -> Phone {
    let mut req = PairingMessage::new(PairingType::AuthRequest);
    req.device_id = Some(device.into());
    req.shared_secret = Some(hex::encode(secret));
    req.supported_video_codecs = Some(vec!["hevc".into(), "h264".into()]);
    req.supported_audio_codecs = Some(vec!["aac_lc".into(), "pcm_f32le".into()]);
    phone.send(&req.encode());
    let ok = phone.next_pairing();
    assert_eq!(ok.kind, PairingType::AuthSuccess, "{ok:?}");
    assert_eq!(ok.selected_video_codec.as_deref(), Some("h264"));
    assert_eq!(ok.selected_audio_codec.as_deref(), Some("pcm_f32le"));
    phone
}

#[test]
fn pair_then_sign_in_and_stream() {
    let (host, rec, addr) = start();
    let secret = pair(addr, &rec, "phone-1");
    let mut phone = sign_in(addr, "phone-1", secret);
    assert_eq!(rec.started.lock().unwrap().len(), 1);
    assert!(rec.keyframes.load(Ordering::Relaxed) >= 1, "a new client asks for a keyframe");

    host.broadcast_parameter_sets(VideoCodec::H264, &[0, 0, 0, 1, 0x67, 1, 2]);
    host.broadcast_video(1, 1000, true, &vec![9u8; 3000]);
    let ps = phone.next_packet();
    assert_eq!((ps.kind, ps.flags), (PacketType::ParameterSets, 0));
    let mut bytes = vec![];
    for _ in 0..3 {
        let p = phone.next_packet();
        assert_eq!(p.kind, PacketType::VideoKeyframe);
        bytes.extend_from_slice(&p.payload[16..]);
    }
    assert_eq!(bytes, vec![9u8; 3000]);

    phone.send(&ControlMessage::ping().encode());
    let pong = phone.next_packet();
    assert_eq!(ControlMessage::parse(&pong.payload).unwrap().kind, "pong");

    phone.send(&ControlMessage::new("clock_probe", Some(serde_json::json!({"id": 7, "sentAt": 123}))).encode());
    let reply = ControlMessage::parse(&phone.next_packet().payload).unwrap();
    assert_eq!(reply.kind, "clock_reply");
    assert_eq!(reply.field("id").and_then(|v| v.as_i64()), Some(7));

    phone.send(&ControlMessage::new("quality_request", Some(serde_json::json!({"preset": "native60"}))).encode());
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline && !rec.controls.lock().unwrap().contains(&"quality_request".to_string()) {
        thread::sleep(Duration::from_millis(10));
    }
    assert!(rec.controls.lock().unwrap().contains(&"quality_request".to_string()));
}

#[test]
fn a_client_that_joins_late_gets_the_last_parameter_sets() {
    let (host, rec, addr) = start();
    host.broadcast_parameter_sets(VideoCodec::H264, &[0, 0, 0, 1, 0x67]);
    let secret = pair(addr, &rec, "late");
    let mut phone = sign_in(addr, "late", secret);
    let ps = phone.next_packet();
    assert_eq!((ps.kind, ps.flags, ps.payload), (PacketType::ParameterSets, 0, vec![0, 0, 0, 1, 0x67]));
}

#[test]
fn parameter_sets_of_another_codec_are_not_replayed() {
    // An HEVC session left its sets behind. An H.264 client must not get them: the encoder
    // restarts for H.264 and broadcasts its own. (Vultr A16 test, 2026-12-02.)
    let (host, rec, addr) = start();
    host.broadcast_parameter_sets(VideoCodec::Hevc, &[0, 0, 0, 1, 0x40]);
    let secret = pair(addr, &rec, "h264-only");
    let mut phone = sign_in(addr, "h264-only", secret);
    phone.send(&ControlMessage::ping().encode());
    let next = phone.next_packet();
    assert_ne!(next.kind, PacketType::ParameterSets, "stale HEVC sets were replayed");
    assert_eq!(ControlMessage::parse(&next.payload).unwrap().kind, "pong");
    // video_resume restates the current codec's sets, paused or not.
    host.broadcast_parameter_sets(VideoCodec::H264, &[0, 0, 0, 1, 0x67]);
    let ps = phone.next_packet();
    assert_eq!((ps.kind, ps.flags), (PacketType::ParameterSets, 0));
    phone.send(&ControlMessage::new("video_resume", None).encode());
    let again = phone.next_packet();
    assert_eq!((again.kind, again.payload), (PacketType::ParameterSets, vec![0, 0, 0, 1, 0x67]));
}

#[test]
fn unknown_devices_and_plaintext_are_refused() {
    let (_host, _rec, addr) = start();
    let err = Phone::connect(addr, SecureClient::authenticate("nobody", [1; 32])).err();
    assert_eq!(err, Some(secure::SecureError::UnknownDevice));

    let mut stream = TcpStream::connect(addr).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    stream.write_all(&framing::encode(br#"{"type":"hello","deviceID":"old"}"#)).unwrap();
    let mut decoder = FrameDecoder::new();
    let mut buf = vec![0; 4096];
    let body = read_frame(&mut stream, &mut decoder, &mut buf).unwrap();
    let msg = PairingMessage::parse(&Packet::parse(&body).unwrap().payload).unwrap();
    assert_eq!(msg.kind, PairingType::AuthFailed);
}

fn relayed_session(cap_kbps: u32, ice_servers: &str) -> AnywhereSession {
    AnywhereSession { session_id: "s-1".into(), relay_cap_kbps: cap_kbps, ice_servers: ice_servers.into() }
}

#[test]
fn media_on_v1_through_the_relay_is_capped_and_lan_is_not() {
    let (host, rec, addr) = start();
    host.offer_rtc.store(false, Ordering::Relaxed);
    let secret = pair(addr, &rec, "cap");
    let _lan = sign_in(addr, "cap", secret);
    assert_eq!(host.relay_bitrate_cap(), 0, "a LAN session is never capped");

    let relayed = Phone::connect_relayed(addr, SecureClient::authenticate("cap", secret), &host, relayed_session(0, "[]")).unwrap();
    let _relayed = sign_in_on(relayed, "cap", secret);
    assert_eq!(rec.started.lock().unwrap().last().unwrap().anywhere.as_ref().map(|a| a.session_id.as_str()), Some("s-1"));
    assert_eq!(host.relay_bitrate_cap(), V1_RELAY_CAP_BPS, "v1 media through the relay: 8 Mbps");

    let throttled = Phone::connect_relayed(addr, SecureClient::authenticate("cap", secret), &host, relayed_session(2000, "[]")).unwrap();
    let _throttled = sign_in_on(throttled, "cap", secret);
    assert_eq!(host.relay_bitrate_cap(), 2_000_000, "a lower relay cap wins");
}

#[test]
fn min_cap_treats_zero_as_none() {
    assert_eq!((min_cap(0, 0), min_cap(0, 5), min_cap(7, 0), min_cap(7, 5)), (0, 5, 7, 5));
}

/// The first `transport_offer` on this connection.
#[cfg(feature = "rtc")]
fn next_offer(phone: &mut Phone) -> TransportOffer {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        let p = phone.next_packet();
        if p.kind != PacketType::Control {
            continue;
        }
        if let Some(m) = ControlMessage::parse(&p.payload).filter(|m| m.kind == "transport_offer") {
            return TransportOffer::from_message(&m).expect("offer payload");
        }
    }
    panic!("no transport_offer");
}

#[cfg(feature = "rtc")]
#[test]
fn rtc_offers_carry_candidates_only_for_relayed_sessions() {
    // The engine offers rtc2 on the interface the client came in on, never loopback, so the
    // LAN phone connects on the machine's own address.
    let Some(route) = default_route_ip() else { return }; // no network: nothing to offer on
    let (host, rec, any) = start_on("0.0.0.0:0");
    let (lan_addr, addr) = (SocketAddr::new(route, any.port()), SocketAddr::from(([127, 0, 0, 1], any.port())));
    let secret = pair(addr, &rec, "rtc");

    // LAN: exactly as before, no candidate list.
    let mut lan = sign_in(lan_addr, "rtc", secret);
    let offer = next_offer(&mut lan);
    assert_eq!(offer.kind, "rtc2");
    assert_eq!(offer.candidates, None, "{offer:?}");
    assert!(offer.address.starts_with(&format!("{route}:")), "{offer:?}");
    let raw = serde_json::to_value(&offer).unwrap();
    assert!(raw.get("candidates").is_none());

    // Relayed (through the bridge on loopback): the ICE servers are set and the gathered
    // candidates go in the offer. The STUN server here never answers, so gathering ends at its
    // timeout with the host candidate.
    let started = Instant::now();
    let relayed = Phone::connect_relayed(addr, SecureClient::authenticate("rtc", secret), &host, relayed_session(5000, r#"[{"urls":["stun:127.0.0.1:9"]}]"#)).unwrap();
    let mut relayed = sign_in_on(relayed, "rtc", secret);
    let offer = next_offer(&mut relayed);
    let candidates = offer.candidates.clone().expect("a relayed offer lists candidates");
    assert_eq!(candidates.first(), Some(&format!("host {}", offer.address)), "{offer:?}");
    assert!(offer.address.starts_with(&format!("{route}:")), "rtc2 uses the internet-facing interface: {offer:?}");
    assert!(started.elapsed() < Duration::from_secs(4), "gathering waits at most {GATHER_WAIT:?}");
}

#[test]
fn the_cursor_stays_out_of_the_picture_only_while_every_session_is_a_beacon_viewer() {
    assert!(cursor_in_capture([]), "nobody signed in: the default");
    assert!(!cursor_in_capture([Some("beacon-windows")]));
    assert!(!cursor_in_capture([Some("beacon-mac"), Some("beacon-windows")]));
    assert!(cursor_in_capture([None]), "Beam has no cursor of its own");
    assert!(cursor_in_capture([Some("beacon-mac"), None]), "one Beam client brings it back");
    assert!(cursor_in_capture([None, Some("beacon-windows")]));
    assert!(cursor_in_capture([Some("something-else")]), "an unknown client kind is treated like Beam");
}
