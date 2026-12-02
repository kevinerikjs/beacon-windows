//! Beam Anywhere for the viewer (BEAM-155 phase 4): reaching a paired computer through the
//! relay when it can't be reached directly. Contract: beam/BEAM-ANYWHERE.md.
//!
//! The relay's WebSocket is bridged to a loopback TCP listener, so the encrypted v1 session
//! (`net.rs`) runs over it unchanged: open `/v1/connect?host=` with a pass, wait for `ready`
//! (which carries the ICE servers for rtc2), then accept one connection on 127.0.0.1 and copy
//! bytes both ways until either side ends. Pairing never runs through the relay.

use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::purchases::PassError;
use serde_json::Value;
use tungstenite::client::IntoClientRequest;
use tungstenite::Message;

/// How a session reaches the computer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Plan {
    /// At its address only (LAN, or a typed address such as Tailscale).
    Direct,
    /// At its address first, through Beam Anywhere when that fails before sign-in.
    DirectThenRelay,
    /// Through Beam Anywhere only: there is no address to try.
    Relay,
}

/// The relay is an option when this PC holds a running Beam Anywhere and the computer is
/// paired (pairing needs the same network) and told us its Beam Anywhere id.
pub fn relay_possible(paired: bool, anywhere_running: bool, anywhere_host: Option<&str>) -> bool {
    paired && anywhere_running && anywhere_host.is_some_and(|h| !h.trim().is_empty())
}

/// Which way to go. None: there is nothing to try (no address and no relay).
pub fn plan(has_address: bool, relay_possible: bool) -> Option<Plan> {
    match (has_address, relay_possible) {
        (true, false) => Some(Plan::Direct),
        (true, true) => Some(Plan::DirectThenRelay),
        (false, true) => Some(Plan::Relay),
        (false, false) => None,
    }
}

/// What to say when the relay closes the connection with `code` (None: no close code).
/// `signed_in`: the session was already running.
pub fn closed_message(code: Option<u16>, name: &str, signed_in: bool) -> String {
    match code {
        Some(4404) => format!("{name} isn't reachable through Beam Anywhere right now. Check that it's on and Beacon is running."),
        Some(4401) => "Beam Anywhere couldn't confirm your subscription. Check it in Beacon's Settings.".into(),
        Some(4408) => format!("{name} didn't answer through Beam Anywhere. Check that it's on and Beacon is running, then try again."),
        _ if signed_in => format!("The connection to {name} was lost."),
        _ => format!("Couldn't reach {name} through Beam Anywhere."),
    }
}

/// What to say when there is no pass.
pub fn pass_message(e: &PassError) -> String {
    match e {
        PassError::NotEntitled => "This PC has no Beam Anywhere subscription running. Check it in Beacon's Settings.".into(),
        PassError::Refused => "Beam Anywhere couldn't start just now. Try again in a moment.".into(),
        PassError::Offline => "Beacon couldn't reach Beam Anywhere. Check your internet connection and try again.".into(),
    }
}

/// The relay's `ready` message: Some(ICE servers) once the remote computer has joined. The
/// inner value is the `iceServers` JSON array, None when the relay sent none.
pub fn ready_ice_servers(text: &str) -> Option<Option<String>> {
    let v: Value = serde_json::from_str(text).ok()?;
    if v.get("type").and_then(|t| t.as_str()) != Some("ready") {
        return None;
    }
    Some(v.get("iceServers").filter(|s| s.as_array().is_some_and(|a| !a.is_empty())).map(|s| s.to_string()))
}

/// An open relay path: connect the v1 session to `addr`.
pub struct Bridge {
    pub addr: SocketAddr,
    /// The relay's ICE servers (WebRTC JSON) for rtc2.
    pub ice_servers: Option<String>,
    /// Set when the relay closed the session, with the sentence to show.
    pub ended: Arc<Mutex<Option<String>>>,
}

/// How long the relay may take to say `ready` (it waits up to 10 s for the computer).
const READY_WAIT: Duration = Duration::from_secs(20);
/// How long the bridge waits for the viewer's own loopback connection.
const ACCEPT_WAIT: Duration = Duration::from_secs(10);

/// Opens the relay to the computer with Beam Anywhere id `anywhere_host` (`name` for messages).
/// Blocking until the relay is ready. Err is the sentence to show.
pub fn open(anywhere_host: &str, name: &str) -> Result<Bridge, String> {
    let pass = crate::purchases::relay_pass().map_err(|e| pass_message(&e))?;
    let url = crate::anywhere::ws_url(&format!("/v1/connect?host={anywhere_host}"));
    let mut request = url.into_client_request().map_err(|e| e.to_string())?;
    let bearer = format!("Bearer {pass}").parse().map_err(|_| pass_message(&PassError::Refused))?;
    request.headers_mut().insert("Authorization", bearer);
    let mut ws = match tungstenite::connect(request) {
        Ok((ws, _)) => ws,
        Err(tungstenite::Error::Http(r)) => {
            let status = r.status().as_u16();
            log::info!("viewer: the relay refused the connection (HTTP {status})");
            let code = match status {
                401 | 403 => Some(4401),
                404 => Some(4404),
                _ => None,
            };
            if code == Some(4401) {
                crate::purchases::forget_pass();
            }
            return Err(closed_message(code, name, false));
        }
        Err(e) => {
            log::info!("viewer: can't open the relay: {e}");
            return Err(pass_message(&PassError::Offline));
        }
    };

    crate::anywhere::set_read_timeout(&ws, Duration::from_millis(500));
    let deadline = Instant::now() + READY_WAIT;
    let ice_servers = loop {
        if Instant::now() > deadline {
            let _ = ws.close(None);
            return Err(closed_message(Some(4408), name, false));
        }
        match ws.read() {
            Ok(Message::Text(t)) => {
                if let Some(ice) = ready_ice_servers(t.as_str()) {
                    break ice;
                }
            }
            Ok(Message::Close(frame)) => {
                let code = frame.map(|f| u16::from(f.code));
                log::info!("viewer: the relay closed before ready ({code:?})");
                if code == Some(4401) {
                    crate::purchases::forget_pass();
                }
                return Err(closed_message(code, name, false));
            }
            Ok(_) => {}
            Err(e) if crate::anywhere::is_timeout(&e) => {}
            Err(e) => {
                log::info!("viewer: the relay connection failed before ready: {e}");
                return Err(closed_message(None, name, false));
            }
        }
    };
    log::info!("viewer: the relay is ready ({} ICE servers)", ice_servers.as_deref().map_or(0, |s| serde_json::from_str::<Vec<Value>>(s).map_or(0, |v| v.len())));

    let listener = TcpListener::bind(("127.0.0.1", 0)).map_err(|e| e.to_string())?;
    let addr = listener.local_addr().map_err(|e| e.to_string())?;
    let ended: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let (slot, name) = (ended.clone(), name.to_string());
    std::thread::Builder::new()
        .name("viewer-relay".into())
        .spawn(move || {
            let Some(tcp) = accept_one(&listener, ACCEPT_WAIT) else {
                log::warn!("viewer: the session never connected to the relay bridge");
                let _ = ws.close(None);
                return;
            };
            drop(listener);
            let _ = tcp.set_nodelay(true);
            let on_close = |code: u16| {
                if code == 4401 {
                    crate::purchases::forget_pass();
                }
                *slot.lock().unwrap() = Some(closed_message(Some(code), &name, true));
            };
            let code = crate::anywhere::pump(ws, tcp, &on_close);
            log::info!("viewer: relay bridge closed ({})", code.map_or("by this PC".to_string(), |c| format!("relay code {c}")));
        })
        .map_err(|e| e.to_string())?;
    Ok(Bridge { addr, ice_servers, ended })
}

/// Accepts one connection within `wait`.
fn accept_one(listener: &TcpListener, wait: Duration) -> Option<TcpStream> {
    listener.set_nonblocking(true).ok()?;
    let until = Instant::now() + wait;
    while Instant::now() < until {
        match listener.accept() {
            Ok((s, _)) => {
                s.set_nonblocking(false).ok()?;
                return Some(s);
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(5)),
            Err(_) => return None,
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn which_way_to_go() {
        assert_eq!(plan(true, false), Some(Plan::Direct));
        assert_eq!(plan(true, true), Some(Plan::DirectThenRelay));
        assert_eq!(plan(false, true), Some(Plan::Relay));
        assert_eq!(plan(false, false), None);
    }

    #[test]
    fn the_relay_needs_a_subscription_a_pairing_and_an_anywhere_id() {
        let id = Some("154d868cfdcd517435c9590b31a757b3");
        assert!(relay_possible(true, true, id));
        assert!(!relay_possible(false, true, id), "pairing never runs through the relay");
        assert!(!relay_possible(true, false, id), "no running Beam Anywhere on this PC");
        assert!(!relay_possible(true, true, None), "a Beacon too old for Beam Anywhere");
        assert!(!relay_possible(true, true, Some(" ")));
    }

    #[test]
    fn close_codes_read_as_sentences() {
        assert_eq!(closed_message(Some(4404), "Studio Mac", false), "Studio Mac isn't reachable through Beam Anywhere right now. Check that it's on and Beacon is running.");
        assert!(closed_message(Some(4401), "Studio Mac", true).contains("subscription"));
        assert!(closed_message(Some(4408), "Studio Mac", false).starts_with("Studio Mac didn't answer"));
        assert_eq!(closed_message(Some(1000), "Studio Mac", true), "The connection to Studio Mac was lost.");
        assert_eq!(closed_message(None, "Studio Mac", false), "Couldn't reach Studio Mac through Beam Anywhere.");
        for e in [PassError::NotEntitled, PassError::Refused, PassError::Offline] {
            let m = pass_message(&e);
            assert!(!m.contains(';') && !m.contains('\u{2014}'), "{m}");
        }
    }

    #[test]
    fn ready_carries_the_ice_servers() {
        let ready = r#"{"type":"ready","sessionID":"s-1","iceServers":[{"urls":["stun:stun.cloudflare.com:3478"]}]}"#;
        let ice = ready_ice_servers(ready).unwrap().unwrap();
        assert_eq!(serde_json::from_str::<Value>(&ice).unwrap()[0]["urls"][0], "stun:stun.cloudflare.com:3478");
        assert_eq!(ready_ice_servers(r#"{"type":"ready","sessionID":"s-1","iceServers":[]}"#), Some(None));
        assert_eq!(ready_ice_servers(r#"{"type":"ready"}"#), Some(None));
        assert_eq!(ready_ice_servers(r#"{"type":"waiting"}"#), None);
        assert_eq!(ready_ice_servers("pong"), None);
    }
}
