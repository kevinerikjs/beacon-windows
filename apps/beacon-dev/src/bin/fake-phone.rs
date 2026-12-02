//! fake-phone: plays Beam against a Beacon over the network, for tests without a phone.
//!
//!   fake-phone <host:port> <code-command> [preset]
//!
//! Pairs (the code comes from running <code-command>, e.g. `ssh beaconwin type …`), signs in
//! on a new connection, asks for <preset>, counts video for 3 s, then sends a tap at the
//! bottom-left corner (the Start button) and types into whatever has focus.
//!
//! It accepts an rtc2 `transport_offer` like Beam: a client peer from phoros-core, the offer's
//! candidates added, frames acknowledged on the realtime lane. `FAKE_ICE_FILE` names a file with
//! the relay's `ready` message (or just its `iceServers` list) for a Beam Anywhere session;
//! `PHOROS_ICE_POLICY=relay` then forces the TURN path. `FAKE_NO_RTC=1` ignores the offer.
//! `FAKE_TIMELINE=1` prints frames, keyframes and video kilobytes for every second (TCP and
//! rtc2 together): a live screen shows many frames, a frozen one only the host's resends.

use beacon_host_core::phoros_wire::framing::{self, FrameDecoder};
use beacon_host_core::phoros_wire::message::{ControlMessage, PairingMessage, PairingType, TransportOffer};
use beacon_host_core::phoros_wire::packet::{Packet, PacketType};
use beacon_host_core::phoros_wire::secure::{Client, HandshakeMessage, Keys};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::atomic::Ordering;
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

/// The rtc2 client side, on phoros-core (what Beam's `PhorosPeerTransport` does).
mod rtc_client {
    use phoros_core::peer::*;
    use std::ffi::{c_void, CStr, CString};
    use std::sync::atomic::{AtomicPtr, AtomicU64, Ordering};
    use std::time::Duration;

    #[derive(Default)]
    pub struct Shared {
        peer: AtomicPtr<PhorosPeer>,
        pub frames: AtomicU64,
        pub keyframes: AtomicU64,
        pub parameter_sets: AtomicU64,
        pub audio: AtomicU64,
        pub bytes: AtomicU64,
    }

    pub struct Client {
        pub shared: &'static Shared,
        peer: *mut PhorosPeer,
    }

    unsafe extern "C" fn on_event(_user: *mut c_void, kind: u32, value: i64) {
        match kind {
            PHOROS_PEER_EVENT_CONNECTED => println!("rtc2: connected"),
            PHOROS_PEER_EVENT_DISCONNECTED => println!("rtc2: disconnected"),
            PHOROS_PEER_EVENT_GATHERED => println!("rtc2: gathered {value} local candidates"),
            _ => {}
        }
    }

    unsafe extern "C" fn on_data(user: *mut c_void, channel: u32, bytes: *const u8, len: usize) {
        let s = &*(user as *const Shared);
        if bytes.is_null() || len == 0 {
            return;
        }
        let msg = std::slice::from_raw_parts(bytes, len);
        if channel == PHOROS_CHANNEL_VIDEO {
            // 8 bytes RTP time, 1 byte keyframe, 1 byte contiguous, Annex B.
            let n = s.frames.fetch_add(1, Ordering::Relaxed) as u32 + 1;
            s.bytes.fetch_add(len as u64, Ordering::Relaxed);
            if len > 8 && msg[8] == 1 {
                s.keyframes.fetch_add(1, Ordering::Relaxed);
            }
            // The host falls back to TCP when frames go unacknowledged for 700 ms.
            let ack = [6u8, (n >> 24) as u8, (n >> 16) as u8, (n >> 8) as u8, n as u8];
            let p = s.peer.load(Ordering::SeqCst);
            if !p.is_null() {
                phoros_peer_send(p, PHOROS_CHANNEL_REALTIME, ack.as_ptr(), ack.len());
            }
            return;
        }
        match msg[0] {
            2 => drop(s.parameter_sets.fetch_add(1, Ordering::Relaxed)),
            5 => drop(s.audio.fetch_add(1, Ordering::Relaxed)),
            _ => {}
        }
    }

    /// The interface that carries internet traffic.
    pub fn route_ip() -> String {
        let s = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
        s.connect("1.1.1.1:53").unwrap();
        s.local_addr().unwrap().ip().to_string()
    }

    /// Answers `offer`; returns the client and its answer.
    pub fn accept(offer: &super::TransportOffer, ice_servers: Option<String>) -> Option<(Client, super::TransportOffer)> {
        let shared: &'static Shared = Box::leak(Box::default());
        let address = format!("{}:7982", route_ip());
        let c_addr = CString::new(address.clone()).ok()?;
        unsafe {
            let p = phoros_peer_create(shared as *const Shared as *mut c_void, Some(on_event), Some(on_data), false, c_addr.as_ptr());
            if p.is_null() {
                return None;
            }
            shared.peer.store(p, Ordering::SeqCst);
            if let Some(json) = ice_servers {
                let json = CString::new(json).ok()?;
                println!("rtc2: ICE servers set: {}", phoros_peer_set_ice_servers(p, json.as_ptr()));
            }
            if phoros_peer_run_own_socket(p) != 0 {
                println!("rtc2: socket on {address} failed");
                return None;
            }
            let (info, remote) = (CString::new(offer.info.clone()).ok()?, CString::new(offer.address.clone()).ok()?);
            if phoros_peer_set_remote(p, info.as_ptr(), remote.as_ptr(), 0) != 0 {
                println!("rtc2: offer not accepted");
                return None;
            }
            if let Some(list) = offer.candidates.as_ref() {
                let text = CString::new(list.join("\n")).ok()?;
                let mut added = 0u32;
                phoros_peer_add_remote_candidates(p, text.as_ptr(), 0, &mut added);
                println!("rtc2: added {added} of the offer's candidates");
            }
            phoros_peer_wait_gathered(p, 2000);
            let mut buf = vec![0u8; 4096];
            let n = phoros_peer_local_candidates(p, buf.as_mut_ptr() as *mut _, buf.len());
            let candidates: Vec<String> = if n > 0 { String::from_utf8_lossy(&buf[..n as usize]).lines().map(str::to_string).collect() } else { vec![] };
            let mut ibuf = vec![0u8; 512];
            phoros_peer_local_info(p, ibuf.as_mut_ptr() as *mut _, ibuf.len());
            let local_info = CStr::from_ptr(ibuf.as_ptr() as *const _).to_string_lossy().into_owned();
            let answer = super::TransportOffer { kind: "rtc2".into(), address, info: local_info, host_micros: None, candidates: Some(candidates) };
            Some((Client { shared, peer: p }, answer))
        }
    }

    impl Client {
        /// (local type, remote type, relayed bytes) of the selected pair.
        pub fn path(&self) -> (&'static str, &'static str, u64) {
            let mut s = PhorosIceStats::default();
            unsafe { phoros_peer_ice_stats(self.peer, &mut s) };
            let name = |t| match t {
                PHOROS_CANDIDATE_HOST => "host",
                PHOROS_CANDIDATE_SRFLX => "srflx",
                PHOROS_CANDIDATE_PRFLX => "prflx",
                PHOROS_CANDIDATE_RELAY => "relay",
                _ => "none",
            };
            (name(s.local_type), name(s.remote_type), s.relayed_bytes)
        }

        pub fn close(self) {
            self.shared.peer.store(std::ptr::null_mut(), Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(20));
            unsafe { phoros_peer_destroy(self.peer) };
        }
    }
}

/// The relay's ICE servers from `FAKE_ICE_FILE` (its `ready` message, or the list itself).
fn ice_servers_from_file() -> Option<String> {
    let path = std::env::var("FAKE_ICE_FILE").ok()?;
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
    let list = if v.is_array() { v } else { v.get("iceServers")?.clone() };
    Some(list.to_string())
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
    let (shell, flag) = if cfg!(windows) { ("cmd", "/C") } else { ("sh", "-c") };
    let out = std::process::Command::new(shell).arg(flag).arg(&code_cmd).output().expect("code command");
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
    let mut rtc: Option<rtc_client::Client> = None;
    let mut next_report = Instant::now() + Duration::from_secs(5);
    // Like Beam: something on TCP now and then, or the host ends the session after 30 s of
    // silence (media and acks are on rtc2).
    let mut next_ping = Instant::now() + Duration::from_secs(5);
    let start = Instant::now();
    let seconds: u64 = std::env::var("FAKE_SECONDS").ok().and_then(|v| v.parse().ok()).unwrap_or(3);
    let (mut next_probe, mut next_press, mut probe_id, mut press_id) = (Instant::now(), Instant::now(), 0u32, 0u32);
    let like_harness = std::env::var_os("FAKE_LIKE_HARNESS").is_some();
    // FAKE_TIMELINE: (frames, keyframes, bytes) per second, TCP and rtc2 together.
    let timeline = std::env::var_os("FAKE_TIMELINE").is_some();
    let (mut tcp_bytes, mut last_tick, mut next_tick) = (0u64, (0u64, 0u64, 0u64), Instant::now() + Duration::from_secs(1));
    while start.elapsed() < Duration::from_secs(seconds) {
        if timeline && Instant::now() >= next_tick {
            let (rf, rk, rb) = rtc.as_ref().map_or((0, 0, 0), |r| {
                let s = r.shared;
                (s.frames.load(Ordering::Relaxed), s.keyframes.load(Ordering::Relaxed), s.bytes.load(Ordering::Relaxed))
            });
            let now = (frames as u64 + rf, keyframes as u64 + rk, tcp_bytes + rb);
            println!("t {:>3} s: {:>3} frames, {} keyframes, {:>5} KB", start.elapsed().as_secs(), now.0 - last_tick.0, now.1 - last_tick.1, (now.2 - last_tick.2) / 1024);
            last_tick = now;
            next_tick += Duration::from_secs(1);
        }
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
        if Instant::now() >= next_ping {
            link.send(&ControlMessage::ping().encode());
            next_ping += Duration::from_secs(5);
        }
        if let Some(r) = rtc.as_ref().filter(|_| Instant::now() >= next_report) {
            let (local, remote, relayed) = r.path();
            let s = r.shared;
            println!(
                "{:>3} s: rtc2 path {local} -> {remote}, {} frames ({} keyframes, {} KB) on rtc2, {} audio chunks; {frames} frames on TCP; client relayed {relayed} bytes",
                start.elapsed().as_secs(), s.frames.load(Ordering::Relaxed), s.keyframes.load(Ordering::Relaxed), s.bytes.load(Ordering::Relaxed) / 1024, s.audio.load(Ordering::Relaxed)
            );
            next_report += Duration::from_secs(10);
        }
        match link.packet() {
            Some(p) if p.kind == PacketType::Control => {
                if let Some(m) = ControlMessage::parse(&p.payload) {
                    match m.kind.as_str() {
                        "transport_offer" if std::env::var_os("FAKE_NO_RTC").is_none() && rtc.is_none() => {
                            let Some(offer) = TransportOffer::from_message(&m).filter(|o| o.kind == "rtc2") else { continue };
                            println!("rtc2 offer: address {}, candidates {:?}", offer.address, offer.candidates);
                            if let Some((client, answer)) = rtc_client::accept(&offer, ice_servers_from_file()) {
                                println!("rtc2 answer: address {}, candidates {:?}", answer.address, answer.candidates);
                                link.send(&ControlMessage::transport_answer(&answer).encode());
                                rtc = Some(client);
                            }
                        }
                        "transport_fallback" => println!("host fell back to TCP at {} s", start.elapsed().as_secs()),
                        "capture_mode_changed" if timeline => println!("capture mode at {} s: {}", start.elapsed().as_secs(), m.payload.unwrap_or_default()),
                        _ => {}
                    }
                }
            }
            Some(p) => match p.kind {
                PacketType::ParameterSets => ps += 1,
                PacketType::VideoKeyframe | PacketType::Video => {
                    tcp_bytes += p.payload.len() as u64;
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
    if let Some(r) = rtc.take() {
        let (local, remote, relayed) = r.path();
        let s = r.shared;
        println!(
            "rtc2 in {seconds} s: path {local} -> {remote}, {} parameter sets, {} frames ({} keyframes, {} KB), {} audio chunks; client relayed {relayed} bytes",
            s.parameter_sets.load(Ordering::Relaxed), s.frames.load(Ordering::Relaxed), s.keyframes.load(Ordering::Relaxed), s.bytes.load(Ordering::Relaxed) / 1024, s.audio.load(Ordering::Relaxed)
        );
        r.close();
    }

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

    // FAKE_LONE_MODIFIER: Beam's lone modifier press (BEAM-151), an empty keystroke with the
    // modifier mask, here ⌃ (0x1000), which Beacon for Windows plays as the Windows key.
    if std::env::var_os("FAKE_LONE_MODIFIER").is_some() {
        let mask: u64 = std::env::var("FAKE_LONE_MODIFIER").ok().and_then(|v| v.parse().ok()).unwrap_or(0x1000);
        let lone = serde_json::json!({ "key": "play_pause", "controlID": "win.6", "keystroke": "", "keystrokeModifiers": mask });
        link.send(&ControlMessage::new("media_key", Some(lone)).encode());
        std::thread::sleep(Duration::from_millis(1500));
        println!("sent a lone modifier press, mask {mask:#x}");
        return;
    }

    // FAKE_KEY_EVENTS: a Beacon viewer's desktop input (BEAM-155) to a host that advertised
    // supportsDesktopInput: Win+R, "notepad", Return, then a typed line with Shift chords,
    // hover moves, and a Shift left held so the host must release it at the end.
    if std::env::var_os("FAKE_KEY_EVENTS").is_some() {
        println!("host supportsDesktopInput: {:?}", ok.supports_desktop_input);
        let key = |link: &mut Link, usage: u32, down: bool| link.send(&ControlMessage::key_event(usage, down).encode());
        let tap = |link: &mut Link, usage: u32| {
            key(link, usage, true);
            key(link, usage, false);
        };
        // HID usages: letters from 0x04, digits 1..9 0 from 0x1E, space 0x2C, Return 0x28.
        let type_text = |link: &mut Link, text: &str| {
            for c in text.chars() {
                let (usage, shift) = match c {
                    'a'..='z' => (0x04 + (c as u32 - 'a' as u32), false),
                    'A'..='Z' => (0x04 + (c as u32 - 'A' as u32), true),
                    '1'..='9' => (0x1E + (c as u32 - '1' as u32), false),
                    '0' => (0x27, false),
                    ' ' => (0x2C, false),
                    '!' => (0x1E, true),
                    '-' => (0x2D, false),
                    _ => continue,
                };
                if shift { key(link, 0xE1, true); }
                tap(link, usage);
                if shift { key(link, 0xE1, false); }
                std::thread::sleep(Duration::from_millis(15));
            }
        };
        key(&mut link, 0xE3, true); // left GUI: the Windows key
        tap(&mut link, 0x15); // R
        key(&mut link, 0xE3, false);
        std::thread::sleep(Duration::from_millis(1200));
        type_text(&mut link, "notepad");
        tap(&mut link, 0x28);
        std::thread::sleep(Duration::from_millis(2500));
        type_text(&mut link, "Hello from keyEvent BEAM-155!");
        tap(&mut link, 0x28);
        for i in 0..=20 {
            let t = i as f64 / 20.0;
            link.send(&ControlMessage::pointer("hover", 0.3 + 0.4 * t, 0.3 + 0.2 * t, None).encode());
            std::thread::sleep(Duration::from_millis(20));
        }
        key(&mut link, 0xE1, true); // held on purpose
        std::thread::sleep(Duration::from_millis(500));
        println!("sent Win+R, notepad, a typed line, 21 hover moves, and left Shift held at the end");
        return;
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
