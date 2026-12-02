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

    // FAKE_AUTH_ADDR signs in somewhere else after pairing, e.g. through a Beam Anywhere bridge.
    let auth_addr = std::env::var("FAKE_AUTH_ADDR").unwrap_or_else(|_| addr.clone());
    if let Ok(pair_again) = std::env::var("FAKE_PAIR_VIA_AUTH_ADDR") {
        // Pairing over the relay must be refused.
        let _ = pair_again;
        let mut l = Link::open(&auth_addr, Client::pair());
        let mut h = PairingMessage::new(PairingType::Hello);
        h.device_id = Some(format!("{id}-relay"));
        h.device_name = Some("Fake iPhone".into());
        l.send(&h.encode());
        let reply = loop {
            match l.packet() {
                Some(p) if p.kind == PacketType::Control => {
                    if let Some(m) = PairingMessage::parse(&p.payload) { break Some(m); }
                }
                Some(_) => {}
                None => break None,
            }
        };
        match reply {
            Some(m) => println!("pairing over the relay: {:?} ({})", m.kind, m.error.unwrap_or_default()),
            None => println!("pairing over the relay: connection closed with no reply"),
        }
    }
    let mut link = Link::open(&auth_addr, Client::authenticate(&id, secret));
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

    if std::env::var_os("FAKE_WINDOWS").is_some() {
        link.send(&ControlMessage::new("window_list_request", None).encode());
        let mut chosen: Option<u64> = None;
        let until = Instant::now() + Duration::from_secs(5);
        while Instant::now() < until && chosen.is_none() {
            let Some(p) = link.packet() else { break };
            if p.kind != PacketType::Control { continue }
            if let Some(m) = ControlMessage::parse(&p.payload) {
                if m.kind == "window_list" {
                    let list = m.field("windows").and_then(|v| v.as_array()).cloned().unwrap_or_default();
                    for w in &list { println!("window: {} | {} | {}", w["id"], w["app"], w["title"]); }
                    let want = std::env::var("FAKE_WINDOW_APP").unwrap_or_else(|_| "Notepad".into()).to_lowercase();
                    chosen = list.iter().find(|w| w["app"].as_str().unwrap_or("").to_lowercase().contains(&want)).and_then(|w| w["id"].as_u64());
                    break;
                }
            }
        }
        if let Some(id) = chosen {
            link.send(&ControlMessage::new("window_select_request", Some(serde_json::json!({ "windowID": id }))).encode());
            let until = Instant::now() + Duration::from_secs(3);
            while Instant::now() < until {
                let Some(p) = link.packet() else { break };
                if p.kind == PacketType::Control {
                    if let Some(m) = ControlMessage::parse(&p.payload) {
                        if m.kind == "capture_mode_changed" { println!("capture mode: {}", m.payload.unwrap_or_default()); }
                    }
                }
            }
            link.send(&ControlMessage::new("viewport_lock_request", Some(serde_json::json!({ "locked": true, "x": 0.25, "y": 0.25, "width": 0.5, "height": 0.5 }))).encode());
            std::thread::sleep(Duration::from_millis(1500));
            link.send(&ControlMessage::new("viewport_lock_request", Some(serde_json::json!({ "locked": false }))).encode());
            std::thread::sleep(Duration::from_millis(800));
            link.send(&ControlMessage::new("window_select_request", Some(serde_json::json!({ "windowID": 0 }))).encode());
            std::thread::sleep(Duration::from_millis(1500));
            println!("window test done");
        } else {
            println!("no matching window in the list");
        }
    }

    if std::env::var_os("FAKE_SESSION").is_some() {
        // Pause: no video for 1.5 s. Resume: parameter sets and a keyframe come back.
        link.send(&ControlMessage::new("video_pause", None).encode());
        std::thread::sleep(Duration::from_millis(300));
        let (mut v, start) = (0, Instant::now());
        while start.elapsed() < Duration::from_millis(1500) {
            match link.packet() {
                Some(p) if matches!(p.kind, PacketType::Video | PacketType::VideoKeyframe) => v += 1,
                Some(_) => {}
                None => break,
            }
        }
        println!("paused: {v} video packets in 1.5 s");
        link.send(&ControlMessage::new("video_resume", None).encode());
        let (mut ps, mut key, start) = (0, 0, Instant::now());
        while start.elapsed() < Duration::from_secs(2) && key == 0 {
            match link.packet() {
                Some(p) if p.kind == PacketType::ParameterSets => ps += 1,
                Some(p) if p.kind == PacketType::VideoKeyframe => key += 1,
                Some(_) => {}
                None => break,
            }
        }
        println!("resumed: {ps} parameter sets, keyframe {}", if key > 0 { "yes" } else { "no" });
        // Auto with poor feedback, then a bitrate cap.
        link.send(&ControlMessage::new("quality_request", Some(serde_json::json!({ "preset": "auto" }))).encode());
        for _ in 0..6 {
            link.send(&ControlMessage::new("quality_feedback", Some(serde_json::json!({ "quality": 0.3 }))).encode());
            let t = Instant::now();
            while t.elapsed() < Duration::from_millis(600) { if link.packet().is_none() { break } }
        }
        link.send(&ControlMessage::new("bitrate_cap_request", Some(serde_json::json!({ "bitsPerSecond": 1_000_000 }))).encode());
        let t = Instant::now();
        while t.elapsed() < Duration::from_millis(800) { if link.packet().is_none() { break } }
        println!("session test done");
    }

    // Like Beam: a click carries the ID of the click-mode button that is on, a live
    // keyboard key the ID of the keyboard button (Beacon for Windows' defaults: win.0, win.6).
    let tap = serde_json::json!({ "key": "play_pause", "controlID": "win.0", "click": { "x": 0.33, "y": 0.97, "button": "left" } });
    link.send(&ControlMessage::new("media_key", Some(tap)).encode());
    std::thread::sleep(Duration::from_millis(1500));
    let typed = serde_json::json!({ "key": "play_pause", "controlID": "win.6", "keystroke": "beacon" });
    link.send(&ControlMessage::new("media_key", Some(typed)).encode());
    std::thread::sleep(Duration::from_millis(1500));
    println!("sent a tap on Start and typed \"beacon\"");
}
