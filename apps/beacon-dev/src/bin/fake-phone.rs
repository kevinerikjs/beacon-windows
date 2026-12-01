//! fake-phone: plays Beam against a Beacon over the network, for tests without a phone.
//!
//!   fake-phone <host:port> <code-command> [preset]
//!
//! Pairs (the code comes from running <code-command>, e.g. `ssh beaconwin type …`), signs in
//! on a new connection, asks for <preset>, counts video for 3 s, then sends a tap at the
//! bottom-left corner (the Start button) and types into whatever has focus.

use beacon_host_core::phoros_wire::framing::{self, FrameDecoder};
use beacon_host_core::phoros_wire::message::{ControlMessage, PairingMessage, PairingType};
use beacon_host_core::phoros_wire::packet::{Packet, PacketType};
use beacon_host_core::phoros_wire::secure::{Client, HandshakeMessage, Keys};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

struct Link {
    s: TcpStream,
    d: FrameDecoder,
    k: Keys,
}

impl Link {
    fn open(addr: &str, c: Client) -> Link {
        let mut s = TcpStream::connect(addr).expect("connect");
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        s.write_all(&framing::encode(&c.hello().encode())).unwrap();
        let mut d = FrameDecoder::new();
        let reply = read(&mut s, &mut d).expect("handshake reply");
        let k = c.finish(&HandshakeMessage::parse(&reply).unwrap()).expect("secure handshake");
        Link { s, d, k }
    }
    fn send(&mut self, body: &[u8]) {
        let sealed = self.k.sending.seal(body);
        self.s.write_all(&framing::encode(&sealed)).unwrap();
    }
    fn packet(&mut self) -> Option<Packet> {
        let sealed = read(&mut self.s, &mut self.d)?;
        match self.k.receiving.open(&sealed) {
            Ok(body) => Packet::parse(&body),
            Err(_) => {
                eprintln!("DECRYPT FAILED on a {}-byte frame", sealed.len());
                None
            }
        }
    }
    fn pairing(&mut self) -> PairingMessage {
        loop {
            let p = self.packet().expect("packet");
            if p.kind == PacketType::Control {
                if let Some(m) = PairingMessage::parse(&p.payload) {
                    return m;
                }
            }
        }
    }
}

fn read(s: &mut TcpStream, d: &mut FrameDecoder) -> Option<Vec<u8>> {
    let mut buf = vec![0u8; 65536];
    loop {
        if let Ok(Some(f)) = d.next_frame() {
            return Some(f);
        }
        match s.read(&mut buf) {
            Ok(0) | Err(_) => return None,
            Ok(n) => d.push(&buf[..n]),
        }
    }
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let (addr, code_cmd) = (a[1].clone(), a[2].clone());
    let preset = a.get(3).cloned().unwrap_or_else(|| "native60".into());
    let id = format!("fake-phone-{}", std::process::id());

    let mut link = Link::open(&addr, Client::pair());
    let mut hello = PairingMessage::new(PairingType::Hello);
    hello.device_id = Some(id.clone());
    hello.device_name = Some("Fake iPhone".into());
    link.send(&hello.encode());
    assert_eq!(link.pairing().kind, PairingType::Challenge);
    println!("challenge received; waiting 3 s so the code window can be seen");
    std::thread::sleep(Duration::from_secs(3));
    let out = std::process::Command::new("sh").arg("-c").arg(&code_cmd).output().expect("code command");
    let code: String = String::from_utf8_lossy(&out.stdout).chars().filter(|c| c.is_ascii_digit()).collect();
    println!("code from host: {code}");
    let mut verify = PairingMessage::new(PairingType::CodeVerify);
    verify.code = Some(code);
    link.send(&verify.encode());
    let paired = link.pairing();
    assert_eq!(paired.kind, PairingType::PairSuccess, "{paired:?}");
    let secret: [u8; 32] = hex::decode(paired.shared_secret.unwrap()).unwrap().try_into().unwrap();
    println!("paired with {}", paired.device_name.unwrap_or_default());
    drop(link);

    let mut link = Link::open(&addr, Client::authenticate(&id, secret));
    let mut auth = PairingMessage::new(PairingType::AuthRequest);
    auth.device_id = Some(id.clone());
    auth.shared_secret = Some(hex::encode(secret));
    auth.supported_video_codecs = Some(vec!["h264".into()]);
    auth.supported_audio_codecs = Some(vec!["pcm_f32le".into()]);
    link.send(&auth.encode());
    let ok = link.pairing();
    assert_eq!(ok.kind, PairingType::AuthSuccess, "{ok:?}");
    println!("signed in; host max dimension {:?}, pointer {:?}", ok.maximum_video_dimension, ok.supports_pointer);
    link.send(&ControlMessage::new("quality_request", Some(serde_json::json!({ "preset": preset }))).encode());

    let (mut frames, mut keyframes, mut ps, mut audio) = (0, 0, 0, 0);
    let start = Instant::now();
    let seconds: u64 = std::env::var("FAKE_SECONDS").ok().and_then(|v| v.parse().ok()).unwrap_or(3);
    let (mut next_probe, mut next_press, mut probe_id, mut press_id) = (Instant::now(), Instant::now(), 0u32, 0u32);
    let like_harness = std::env::var_os("FAKE_LIKE_HARNESS").is_some();
    while start.elapsed() < Duration::from_secs(seconds) {
        if like_harness && Instant::now() >= next_probe {
            probe_id += 1;
            link.send(&ControlMessage::new("clock_probe", Some(serde_json::json!({ "id": probe_id, "sentAt": start.elapsed().as_micros() as i64 }))).encode());
            next_probe += Duration::from_millis(250);
        }
        if like_harness && Instant::now() >= next_press {
            press_id += 1;
            link.send(&ControlMessage::new("media_key", Some(serde_json::json!({ "key": "play_pause", "controlID": format!("harness.press.{press_id}") }))).encode());
            next_press += Duration::from_millis(700);
        }
        match link.packet() {
            Some(p) => match p.kind {
                PacketType::ParameterSets => ps += 1,
                PacketType::VideoKeyframe | PacketType::Video => {
                    if u16::from_be_bytes([p.payload[4], p.payload[5]]) == 0 {
                        frames += 1;
                        if p.kind == PacketType::VideoKeyframe {
                            keyframes += 1;
                        }
                    }
                }
                PacketType::Audio => audio += 1,
                _ => {}
            },
            None => break,
        }
    }
    println!("in {seconds} s: {ps} parameter sets, {frames} frames ({keyframes} keyframes), {audio} audio chunks");

    let tap = serde_json::json!({ "key": "play_pause", "click": { "x": 0.33, "y": 0.97, "button": "left" } });
    link.send(&ControlMessage::new("media_key", Some(tap)).encode());
    std::thread::sleep(Duration::from_millis(1500));
    let typed = serde_json::json!({ "key": "play_pause", "keystroke": "beacon" });
    link.send(&ControlMessage::new("media_key", Some(typed)).encode());
    std::thread::sleep(Duration::from_millis(1500));
    println!("sent a tap on Start and typed \"beacon\"");
}
