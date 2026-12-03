//! Beam Unlimited and Beam Anywhere on this PC (BEAM-155 phase 3, BEACON-VIEWER.md): what the
//! Beam Anywhere server says this PC holds, the licence key from a web purchase, and links that
//! share a purchase between paired devices. Contract: beam-anywhere/README.md, "Web purchases
//! and linking".
//!
//! This PC asks as itself (hostID + hostKey, like the relay) together with its viewer's device
//! id, so a purchase linked to either counts. The answer is cached DPAPI-protected in
//! %APPDATA%\Beacon\entitlements.bin: a cached Beam Unlimited holds for up to 30 days without a
//! connection. Checked at launch, when Settings opens, before a viewer session and every few
//! hours.
//!
//! After an authenticated session, purchases are linked quietly in the background: a phone or
//! viewer signing in to this PC gets this PC's purchases (`POST /v1/link` with its deviceID),
//! and another Beacon this PC's viewer signs in to gets them too (`target: host`). Nothing
//! waits for these calls, and each client is linked at most once an hour.

use serde_json::{json, Value};
use std::sync::mpsc::channel;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// A cached Beam Unlimited holds this long without reaching the server.
const OFFLINE_GRACE: u64 = 30 * 24 * 3600;
/// The background re-check.
const RECHECK: Duration = Duration::from_secs(4 * 3600);
/// One link call per client per hour at most.
const LINK_EVERY: Duration = Duration::from_secs(3600);
/// How long a viewer session waits for the re-check before it goes on with the cache.
const SESSION_WAIT: Duration = Duration::from_secs(3);

struct State {
    loaded: bool,
    /// The server's last answer and when it came (Unix seconds).
    answer: Option<Value>,
    checked_at: u64,
    /// The last check failed (no connection, server error).
    offline: bool,
    in_flight: bool,
    last_attempt: Option<Instant>,
    /// When each client was last linked.
    linked: Vec<(String, Instant)>,
}

static STATE: Mutex<State> = Mutex::new(State {
    loaded: false,
    answer: None,
    checked_at: 0,
    offline: false,
    in_flight: false,
    last_attempt: None,
    linked: Vec::new(),
});

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn cache_path() -> std::path::PathBuf {
    crate::logging::data_dir().join("entitlements.bin")
}

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    let mut g = STATE.lock().unwrap();
    if !g.loaded {
        g.loaded = true;
        let cached = std::fs::read(cache_path()).ok().and_then(|b| crate::store::unprotect(&b)).and_then(|b| serde_json::from_slice::<Value>(&b).ok());
        if let Some(c) = cached {
            g.checked_at = c.get("checkedAt").and_then(|v| v.as_u64()).unwrap_or(0);
            g.answer = c.get("answer").cloned().filter(|a| a.is_object());
        }
    }
    f(&mut g)
}

fn save(answer: &Value, checked_at: u64) {
    let body = json!({ "answer": answer, "checkedAt": checked_at }).to_string();
    if let Some(sealed) = crate::store::protect(body.as_bytes()) {
        let path = cache_path();
        let tmp = path.with_extension("tmp");
        if std::fs::write(&tmp, sealed).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
    }
}

// MARK: the server

fn credentials() -> Value {
    json!({ "hostID": crate::anywhere::host_id(), "hostKey": crate::anywhere::host_key() })
}

/// POSTs JSON to the Beam Anywhere server. Err is a transport failure; any HTTP answer is Ok.
fn post(path: &str, body: &Value) -> Result<(u32, Value), String> {
    let url = format!("{}{path}", crate::anywhere::base());
    let r = crate::http::request_url("POST", &url, &[("Content-Type", "application/json"), ("Accept", "application/json")], Some(body.to_string().as_bytes()))?;
    let v = serde_json::from_slice::<Value>(&r.body).unwrap_or(Value::Null);
    Ok((r.status, v))
}

fn store_answer(answer: Value) {
    let t = now();
    save(&answer, t);
    let changed = with(|s| {
        let was = unlocked_in(s, t);
        s.answer = Some(answer);
        s.checked_at = t;
        s.offline = false;
        was != unlocked_in(s, t)
    });
    if changed {
        log::info!("this PC is {}", if unlocked() { "on Beam Unlimited" } else { "on the free tier" });
    }
}

/// Asks the server now. Blocking. True when it answered.
pub fn check_now() -> bool {
    with(|s| {
        s.in_flight = true;
        s.last_attempt = Some(Instant::now());
    });
    let mut body = credentials();
    body["deviceID"] = Value::String(crate::viewer::device_id());
    let result = post("/v1/entitlements", &body);
    let ok = match result {
        Ok((200, answer)) if answer.is_object() => {
            store_answer(answer);
            true
        }
        Ok((status, v)) => {
            log::warn!("the server answered {status} to the entitlement check: {}", v.get("error").and_then(|e| e.as_str()).unwrap_or(""));
            false
        }
        Err(e) => {
            log::info!("entitlement check failed: {e}");
            false
        }
    };
    with(|s| {
        s.in_flight = false;
        if !ok {
            s.offline = true;
        }
    });
    crate::ui::refresh();
    ok
}

/// Checks in the background unless a check started less than `min_age` ago (or is running).
pub fn refresh(min_age: Duration) {
    let go = with(|s| !s.in_flight && s.last_attempt.map(|t| t.elapsed() >= min_age).unwrap_or(true));
    if go {
        with(|s| s.in_flight = true);
        let _ = std::thread::Builder::new().name("purchases".into()).spawn(|| {
            check_now();
        });
    }
}

/// At launch: check now, then every few hours.
pub fn start() {
    let _ = std::thread::Builder::new().name("purchases".into()).spawn(|| loop {
        check_now();
        std::thread::sleep(RECHECK);
    });
}

/// Before a viewer session: a fresh answer if one comes within a few seconds, else the cache.
pub fn refresh_before_session() {
    let recent = with(|s| s.last_attempt.map(|t| t.elapsed() < Duration::from_secs(60)).unwrap_or(false) && !s.offline);
    if recent {
        return;
    }
    let (tx, rx) = channel();
    let _ = std::thread::Builder::new().name("purchases".into()).spawn(move || {
        let _ = tx.send(check_now());
    });
    let _ = rx.recv_timeout(SESSION_WAIT);
}

// MARK: the answer

fn unlocked_in(s: &State, t: u64) -> bool {
    let Some(a) = &s.answer else { return false };
    if t > s.checked_at + OFFLINE_GRACE {
        return false;
    }
    let unlimited = a.get("unlimited").and_then(|v| v.as_bool()).unwrap_or(false);
    let anywhere = a.get("anywhere").and_then(|w| w.get("endsAt")).and_then(|e| e.as_u64()).map(|e| e > t).unwrap_or(false);
    unlimited || anywhere
}

/// Beam Unlimited (or a running Beam Anywhere) on this PC: the viewer has no daily limit.
pub fn unlocked() -> bool {
    with(|s| unlocked_in(s, now()))
}

fn anywhere_in(s: &State, t: u64) -> bool {
    let Some(a) = &s.answer else { return false };
    t <= s.checked_at + OFFLINE_GRACE && a.get("anywhere").and_then(|w| w.get("endsAt")).and_then(|e| e.as_u64()).map(|e| e > t).unwrap_or(false)
}

/// A running Beam Anywhere on this PC (subscription or free months, own or linked): the viewer
/// may connect through the relay (BEAM-155 phase 4).
pub fn anywhere_running() -> bool {
    with(|s| anywhere_in(s, now()))
}

fn holds_nothing_for_sure() -> bool {
    // A fresh answer that says so: no purchase to share, the server would answer 409.
    with(|s| s.answer.is_some() && !s.offline && now() < s.checked_at + 3600 && !unlocked_in(s, now()))
}

/// For Settings, General tab. `name` turns a link target into a name the person knows.
pub fn settings_json(name: &dyn Fn(&str, &str) -> Option<String>) -> Value {
    let (answer, offline, checked) = with(|s| (s.answer.clone(), s.offline, s.checked_at));
    let on = unlocked();
    let a = answer.unwrap_or(Value::Null);
    let (status, subtitle) = if on { purchase_text(&a, now()) } else { ("Free tier".to_string(), "30 minutes a day".to_string()) };
    let note = if offline && checked > 0 && on {
        "Beacon couldn't reach the Beam server just now. Your purchase keeps working offline for up to 30 days."
    } else if offline && checked == 0 {
        "Beacon couldn't reach the Beam server just now. It tries again later."
    } else {
        ""
    };

    // Devices sharing the purchase. This PC appears as its host id and its viewer's device id:
    // one row.
    let me_host = crate::anywhere::host_id();
    let me_viewer = crate::viewer::device_id();
    let mut this_pc: Vec<Value> = vec![];
    let mut rows: Vec<Value> = vec![];
    if on {
        for l in a.get("links").and_then(|v| v.as_array()).cloned().unwrap_or_default() {
            let id = l.get("target").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let kind = l.get("type").and_then(|v| v.as_str()).unwrap_or("device").to_string();
            if id.is_empty() {
                continue;
            }
            let target = json!({ "type": kind, "id": id });
            if id == me_host || id == me_viewer {
                this_pc.push(target);
                continue;
            }
            let label = name(&kind, &id).unwrap_or_else(|| if kind == "host" { "A computer with Beacon".into() } else { "An iPhone, iPad or computer".into() });
            rows.push(json!({ "name": label, "thisPC": false, "targets": [target] }));
        }
        if !this_pc.is_empty() {
            rows.insert(0, json!({ "name": "This PC", "thisPC": true, "targets": this_pc }));
        }
    }
    // complete: a one-time Unlimited and a running Beam Anywhere, so Settings hides the licence
    // key and buy options (nothing left to get; they return if Anywhere lapses), as on the Mac.
    let complete = on && holds_everything(&a, now());
    json!({ "unlocked": on, "complete": complete, "status": status, "subtitle": subtitle, "note": note, "links": rows })
}

/// Where a purchase came from, in Settings' words.
fn source_text(source: Option<&str>) -> &'static str {
    match source {
        Some("licence") => "bought on the web",
        Some("appstore") => "bought in the App Store",
        _ => "from a paired device's purchase",
    }
}

/// "6 Mar" for a Unix time (UTC).
fn day_month(t: u64) -> String {
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = (t / 86400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    format!("{day} {}", MONTHS[(month - 1) as usize])
}

fn capitalised(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

/// Both a one-time Unlimited and a running Beam Anywhere (purchase_text's "both" case).
fn holds_everything(a: &Value, t: u64) -> bool {
    let running = a.get("anywhere").filter(|w| w.is_object()).and_then(|w| w.get("endsAt")).and_then(|e| e.as_u64()).is_some_and(|e| e > t);
    let unlimited = a.get("unlimitedPurchase").and_then(|v| v.as_bool()).unwrap_or_else(|| a.get("unlimited").and_then(|v| v.as_bool()).unwrap_or(false) && !running);
    running && unlimited
}

/// Settings' title and subtitle for a PC that holds a purchase (Beacon for Mac's
/// BeamUnlimitedSettings): a one-time Unlimited, a running Beam Anywhere, or both.
/// `unlimitedPurchase` says whether a one-time Unlimited is held besides the Unlimited that
/// comes with Anywhere; an older server leaves it out, and then Unlimited without a running
/// Anywhere must be a purchase.
fn purchase_text(a: &Value, t: u64) -> (String, String) {
    let anywhere = a.get("anywhere").filter(|w| w.is_object());
    let running = anywhere.and_then(|w| w.get("endsAt")).and_then(|e| e.as_u64()).is_some_and(|e| e > t);
    let unlimited = a.get("unlimitedPurchase").and_then(|v| v.as_bool()).unwrap_or_else(|| a.get("unlimited").and_then(|v| v.as_bool()).unwrap_or(false) && !running);
    let unlimited_source = source_text(a.get("unlimitedSource").and_then(|v| v.as_str()));
    // "bought in the App Store", or "free until 6 Mar" for claimed free months.
    let anywhere_detail = || {
        let w = anywhere.unwrap_or(&Value::Null);
        match (w.get("kind").and_then(|k| k.as_str()), w.get("endsAt").and_then(|e| e.as_u64())) {
            (Some(kind), Some(ends)) if kind != "subscription" => format!("free until {}", day_month(ends)),
            _ => source_text(w.get("source").and_then(|v| v.as_str())).to_string(),
        }
    };
    match (unlimited, running) {
        (true, true) => ("Beam Unlimited + Beam Anywhere".into(), format!("Unlimited {unlimited_source}. Beam Anywhere {}", anywhere_detail())),
        (false, true) => ("Beam Anywhere".into(), format!("{}. Includes everything in Beam Unlimited while it runs", capitalised(&anywhere_detail()))),
        _ => ("Beam Unlimited".into(), capitalised(unlimited_source)),
    }
}

// MARK: relay passes for the viewer

/// A pass for `/v1/connect`, kept in memory only.
#[derive(Clone)]
struct Pass {
    token: String,
    expires_at: u64,
}

static PASS: Mutex<Option<Pass>> = Mutex::new(None);

/// A pass is used until five minutes before it expires, then a new one is asked for.
const PASS_MARGIN: u64 = 300;

fn pass_usable(expires_at: u64, t: u64) -> bool {
    expires_at > t + PASS_MARGIN
}

/// Why there is no pass.
#[derive(Debug, PartialEq)]
pub enum PassError {
    /// The server says this PC holds no Beam Anywhere.
    NotEntitled,
    /// The server refused this PC's credentials, or answered with an error.
    Refused,
    /// No connection to the server.
    Offline,
}

/// Reads a `/v1/pass` answer: the pass and its expiry when entitled.
fn parse_pass(status: u32, v: &Value) -> Result<Pass, PassError> {
    // 401: the server refused this PC's host key.
    if status != 200 {
        return Err(PassError::Refused);
    }
    if v.get("entitled").and_then(|e| e.as_bool()) != Some(true) {
        return Err(PassError::NotEntitled);
    }
    let token = v.get("pass").and_then(|p| p.as_str()).filter(|p| !p.is_empty()).ok_or(PassError::Refused)?;
    let expires_at = v.get("passExpiresAt").and_then(|e| e.as_f64()).map(|e| e as u64).ok_or(PassError::Refused)?;
    Ok(Pass { token: token.to_string(), expires_at })
}

/// A relay pass for a viewer session, asked for as this PC (hostID + hostKey) with the viewer's
/// device id, so a purchase linked to either counts. Cached until five minutes before it
/// expires. Blocking. The token is never logged.
pub fn relay_pass() -> Result<String, PassError> {
    if let Some(p) = PASS.lock().unwrap().clone().filter(|p| pass_usable(p.expires_at, now())) {
        return Ok(p.token);
    }
    let mut body = credentials();
    body["deviceID"] = Value::String(crate::viewer::device_id());
    body["transactions"] = json!([]);
    let (status, v) = post("/v1/pass", &body).map_err(|e| {
        log::info!("relay pass request failed: {e}");
        PassError::Offline
    })?;
    match parse_pass(status, &v) {
        Ok(p) => {
            log::info!("relay pass for the viewer, good for {} min", p.expires_at.saturating_sub(now()) / 60);
            let token = p.token.clone();
            *PASS.lock().unwrap() = Some(p);
            Ok(token)
        }
        Err(e) => {
            log::info!("no relay pass: HTTP {status}, {e:?}");
            Err(e)
        }
    }
}

/// The relay refused the pass (4401): the next session asks for a new one, and the
/// entitlements are checked again.
pub fn forget_pass() {
    *PASS.lock().unwrap() = None;
    refresh(Duration::ZERO);
}

// MARK: licence key, removing a link

/// `POST /v1/licence/activate` with this PC. Blocking. Err is the sentence to show.
pub fn activate(key: &str) -> Result<(), String> {
    let mut body = credentials();
    body["key"] = Value::String(key.trim().to_string());
    match post("/v1/licence/activate", &body) {
        Ok((200, answer)) => {
            log::info!("licence key activated on this PC (already linked: {})", answer.get("alreadyLinked").and_then(|v| v.as_bool()).unwrap_or(false));
            // The full answer includes the viewer's device id; the activation's answer is the
            // fallback when that check fails.
            if !check_now() {
                store_answer(answer);
            }
            Ok(())
        }
        Ok((400, _)) => Err("That isn't a licence key. A key looks like BEAM-XXXX-XXXX-XXXX-XXXX.".into()),
        Ok((404, _)) => Err("This key isn't known. Check that you typed it exactly as shown after your purchase.".into()),
        Ok((409, _)) => Err("This key is already used on 10 devices, the most it allows. Remove one in Beacon's Settings on a device that uses it, then try again.".into()),
        Ok((410, _)) => Err("This purchase was refunded, so its key no longer works.".into()),
        Ok((429, _)) => Err("Too many tries. Wait a minute and try again.".into()),
        Ok((401, _)) => Err("The Beam server didn't accept this PC. Send feedback and we'll sort it out.".into()),
        Ok((status, _)) => {
            log::warn!("activate answered {status}");
            Err("Something went wrong on the Beam server. Try again in a moment.".into())
        }
        Err(e) => {
            log::info!("activate failed: {e}");
            Err("Beacon couldn't reach the Beam server. Check your internet connection and try again.".into())
        }
    }
}

/// `POST /v1/link/remove` for each target (one row in Settings). Blocking.
pub fn remove(targets: &[Value]) -> Result<(), String> {
    let mut failed = false;
    for t in targets {
        let mut body = credentials();
        body["target"] = t.clone();
        match post("/v1/link/remove", &body) {
            Ok((200, v)) => log::info!("removed {} link(s) to a {}", v.get("removed").and_then(|n| n.as_u64()).unwrap_or(0), t.get("type").and_then(|v| v.as_str()).unwrap_or("?")),
            Ok((status, _)) => {
                log::warn!("link/remove answered {status}");
                failed = true;
            }
            Err(e) => {
                log::info!("link/remove failed: {e}");
                failed = true;
            }
        }
    }
    check_now();
    if failed {
        Err("Beacon couldn't remove it. Check your internet connection and try again.".into())
    } else {
        Ok(())
    }
}

// MARK: linking after a sign-in

/// Claims the hourly slot for `id`. False when it was used less than an hour ago.
fn claim_link_slot(id: &str) -> bool {
    with(|s| {
        s.linked.retain(|(_, t)| t.elapsed() < LINK_EVERY);
        if s.linked.iter().any(|(k, _)| k == id) {
            return false;
        }
        s.linked.push((id.to_string(), Instant::now()));
        true
    })
}

fn link(target_kind: &'static str, id: String) {
    if holds_nothing_for_sure() || !claim_link_slot(&id) {
        return;
    }
    let _ = std::thread::Builder::new().name("purchases-link".into()).spawn(move || {
        let mut body = credentials();
        if target_kind == "device" {
            body["deviceID"] = Value::String(id.clone());
        } else {
            body["target"] = json!({ "type": target_kind, "id": id });
        }
        match post("/v1/link", &body) {
            Ok((200, v)) => {
                let n = |k: &str| v.get(k).and_then(|x| x.as_u64()).unwrap_or(0);
                log::info!("linked a {target_kind} ({} added, {} already, {} full)", n("added"), n("alreadyLinked"), n("full"));
                if n("added") > 0 {
                    check_now();
                }
            }
            // This PC holds no purchase (or every one is full): nothing to share.
            Ok((409, _)) => log::debug!("nothing to link to the {target_kind}"),
            Ok((status, _)) => {
                log::info!("link answered {status}");
                with(|s| s.linked.retain(|(k, _)| *k != id));
            }
            Err(e) => {
                log::info!("link failed: {e}");
                with(|s| s.linked.retain(|(k, _)| *k != id));
            }
        }
    });
}

/// A phone or a Beacon viewer signed in to this PC's host.
pub fn device_signed_in(device_id: &str) {
    if device_id.is_empty() || device_id == "harness-client" {
        return;
    }
    link("device", device_id.to_string());
}

/// This PC's viewer signed in to another Beacon (`anywhereHost` from its auth_success).
pub fn signed_in_to_host(anywhere_host: Option<&str>) {
    if let Some(h) = anywhere_host.filter(|h| !h.is_empty() && *h != crate::anywhere::host_id()) {
        link("host", h.to_string());
    }
    // The other Beacon may have linked this viewer to its purchase just now.
    let _ = std::thread::Builder::new().name("purchases".into()).spawn(|| {
        std::thread::sleep(Duration::from_secs(5));
        check_now();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pass_is_renewed_five_minutes_before_it_expires() {
        let t = 1_800_000_000;
        assert!(pass_usable(t + 24 * 3600, t));
        assert!(pass_usable(t + 301, t));
        assert!(!pass_usable(t + 300, t));
        assert!(!pass_usable(t + 60, t));
        assert!(!pass_usable(t - 1, t));
    }

    #[test]
    fn pass_answers() {
        let ok = json!({"entitled": true, "kind": "subscription", "pass": "abc.def", "passExpiresAt": 1_800_086_400u64});
        let p = parse_pass(200, &ok).unwrap();
        assert_eq!((p.token.as_str(), p.expires_at), ("abc.def", 1_800_086_400));
        assert_eq!(parse_pass(200, &json!({"entitled": false, "offer": null})).err(), Some(PassError::NotEntitled));
        assert_eq!(parse_pass(200, &json!({"entitled": false, "offer": {"kind": "gift", "days": 90}})).err(), Some(PassError::NotEntitled));
        assert_eq!(parse_pass(401, &json!({"error": "bad host key"})).err(), Some(PassError::Refused));
        assert_eq!(parse_pass(500, &Value::Null).err(), Some(PassError::Refused));
        assert_eq!(parse_pass(200, &json!({"entitled": true})).err(), Some(PassError::Refused));
    }

    #[test]
    fn settings_names_every_purchase_held() {
        let t = 1_800_000_000; // 15 Jan 2027
        let sub = |source: &str| json!({"kind": "subscription", "endsAt": t + 30 * 86400, "source": source});
        // Both: a one-time Unlimited and a running Beam Anywhere.
        let both = json!({"unlimited": true, "unlimitedPurchase": true, "unlimitedSource": "licence", "anywhere": sub("appstore")});
        assert_eq!(purchase_text(&both, t), ("Beam Unlimited + Beam Anywhere".to_string(), "Unlimited bought on the web. Beam Anywhere bought in the App Store".to_string()));
        assert!(holds_everything(&both, t));
        let both_free = json!({"unlimited": true, "unlimitedPurchase": true, "unlimitedSource": "appstore", "anywhere": {"kind": "gift", "endsAt": 1_807_747_200u64, "source": "appstore"}});
        assert_eq!(purchase_text(&both_free, t).1, "Unlimited bought in the App Store. Beam Anywhere free until 15 Apr");
        // Anywhere only.
        let anywhere = json!({"unlimited": true, "unlimitedPurchase": false, "unlimitedSource": "link", "anywhere": sub("link")});
        assert_eq!(purchase_text(&anywhere, t), ("Beam Anywhere".to_string(), "From a paired device's purchase. Includes everything in Beam Unlimited while it runs".to_string()));
        let intro = json!({"unlimited": true, "unlimitedPurchase": false, "anywhere": {"kind": "intro", "endsAt": 1_802_563_200u64, "source": "licence"}});
        assert_eq!(purchase_text(&intro, t).1, "Free until 14 Feb. Includes everything in Beam Unlimited while it runs");
        // Unlimited only.
        let unlimited = json!({"unlimited": true, "unlimitedPurchase": true, "unlimitedSource": "appstore", "anywhere": null});
        assert_eq!(purchase_text(&unlimited, t), ("Beam Unlimited".to_string(), "Bought in the App Store".to_string()));
        // An older server without unlimitedPurchase: Unlimited with a running Anywhere is Anywhere's.
        let old_anywhere = json!({"unlimited": true, "unlimitedSource": "licence", "anywhere": sub("licence")});
        assert_eq!(purchase_text(&old_anywhere, t).0, "Beam Anywhere");
        let old_unlimited = json!({"unlimited": true, "unlimitedSource": "link", "anywhere": {"kind": "subscription", "endsAt": t - 10, "source": "link"}});
        assert_eq!(purchase_text(&old_unlimited, t), ("Beam Unlimited".to_string(), "From a paired device's purchase".to_string()));
        assert!(holds_everything(&both_free, t));
        assert!(!holds_everything(&anywhere, t));
        assert!(!holds_everything(&unlimited, t));
        for (title, sub) in [purchase_text(&both, t), purchase_text(&anywhere, t), purchase_text(&intro, t)] {
            assert!(!title.contains(';') && !sub.contains(';') && !sub.contains('\u{2014}'));
        }
    }

    #[test]
    fn dates_read_as_day_and_month() {
        assert_eq!(day_month(0), "1 Jan");
        assert_eq!(day_month(1_800_000_000), "15 Jan");
        assert_eq!(day_month(1_709_164_800), "29 Feb"); // 2024, a leap day
        assert_eq!(day_month(1_798_761_599), "31 Dec");
    }

    #[test]
    fn anywhere_counts_while_it_runs_and_the_cache_is_fresh() {
        let t = 1_800_000_000;
        let state = |answer: Value, checked_at: u64| State { loaded: true, answer: Some(answer), checked_at, offline: false, in_flight: false, last_attempt: None, linked: vec![] };
        assert!(anywhere_in(&state(json!({"unlimited": true, "anywhere": {"kind": "subscription", "endsAt": t + 10}}), t), t));
        assert!(!anywhere_in(&state(json!({"unlimited": true, "anywhere": {"kind": "subscription", "endsAt": t - 10}}), t), t));
        assert!(!anywhere_in(&state(json!({"unlimited": true, "anywhere": null}), t), t));
        assert!(!anywhere_in(&state(json!({"anywhere": {"endsAt": t + 90 * 86400}}), t - OFFLINE_GRACE - 1), t));
    }
}
