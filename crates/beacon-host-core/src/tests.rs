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
        let mut stream = TcpStream::connect(addr).unwrap();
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
    let caps = HostCapabilities {
        device_name: Some("Test PC".into()),
        video_codecs: vec![VideoCodec::H264],
        audio_codecs: vec![AudioCodec::PcmF32le],
        maximum_video_dimension: Some(3440),
        ..Default::default()
    };
    let rec = Arc::new(Recorder::default());
    let host = Host::new(caps, Arc::new(MemStore::default()), rec.clone());
    let addr = host.listen("127.0.0.1:0".parse().unwrap()).unwrap();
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
    let mut phone = Phone::connect(addr, SecureClient::authenticate(device, secret)).unwrap();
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
    host.broadcast_parameter_sets(VideoCodec::Hevc, &[0, 0, 0, 1, 0x40]);
    let secret = pair(addr, &rec, "late");
    let mut phone = sign_in(addr, "late", secret);
    let ps = phone.next_packet();
    assert_eq!((ps.kind, ps.flags, ps.payload), (PacketType::ParameterSets, 1, vec![0, 0, 0, 1, 0x40]));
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
