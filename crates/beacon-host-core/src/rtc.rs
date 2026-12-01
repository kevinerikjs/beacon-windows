//! The UDP media transport (`rtc2`, phoros/docs/realtime.md) on the host side, over
//! phoros-core. After sign-in the host offers it on the TCP connection; a client that answers
//! gets video as RTP and parameter sets, audio and control on SCTP lanes, while TCP keeps
//! carrying control. If frames go unacknowledged for 700 ms, or the peer ends, media moves
//! back to TCP for the rest of the session (one-way, as in Beacon for Mac).
//!
//! Lane messages are `[tag][payload]`, the same tags as Swift `PhorosPeerTransport`.

use phoros_core::peer::*;
use std::ffi::{c_void, CStr, CString};
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const KIND: &str = "rtc2";
const PORTS: std::ops::RangeInclusive<u16> = 7981..=7990;

const TAG_PARAMETER_SETS: u8 = 2;
const TAG_CONTROL: u8 = 3;
const TAG_INPUT: u8 = 4;
const TAG_AUDIO: u8 = 5;
const TAG_FRAME_ACK: u8 = 6;

const LANE_RELIABLE: u32 = 0;
const LANE_AUDIO: u32 = 2;

pub enum RtcEvent {
    Ready,
    Ended,
    KeyframeRequested,
    Input { attached: bool, report: Vec<u8> },
    Control(Vec<u8>),
}

pub struct Rtc {
    peer: AtomicPtr<PhorosPeer>,
    ready: AtomicBool,
    closed: AtomicBool,
    last_ack: Mutex<Instant>,
    /// When the oldest frame not yet acknowledged went out (None: everything acknowledged).
    first_unacked: Mutex<Option<Instant>>,
    on_event: Arc<dyn Fn(RtcEvent) + Send + Sync>,
    /// Counters for the log: acknowledgements received, video frames handed to the core.
    pub acks: std::sync::atomic::AtomicU64,
    pub sent: std::sync::atomic::AtomicU64,
    pub send_failures: std::sync::atomic::AtomicU64,
}

unsafe extern "C" fn event_cb(user: *mut c_void, kind: u32, _value: i64) {
    let rtc = &*(user as *const Rtc);
    if rtc.closed.load(Ordering::SeqCst) {
        return;
    }
    match kind {
        PHOROS_PEER_EVENT_CONNECTED => {
            *rtc.last_ack.lock().unwrap() = Instant::now();
            rtc.ready.store(true, Ordering::SeqCst);
            (rtc.on_event)(RtcEvent::Ready);
        }
        PHOROS_PEER_EVENT_DISCONNECTED => (rtc.on_event)(RtcEvent::Ended),
        PHOROS_PEER_EVENT_KEYFRAME_REQUEST => (rtc.on_event)(RtcEvent::KeyframeRequested),
        _ => {}
    }
}

unsafe extern "C" fn data_cb(user: *mut c_void, _channel: u32, bytes: *const u8, len: usize) {
    let rtc = &*(user as *const Rtc);
    if rtc.closed.load(Ordering::SeqCst) || bytes.is_null() || len == 0 {
        return;
    }
    let msg = std::slice::from_raw_parts(bytes, len);
    match msg[0] {
        TAG_FRAME_ACK => {
            *rtc.last_ack.lock().unwrap() = Instant::now();
            *rtc.first_unacked.lock().unwrap() = None;
            rtc.acks.fetch_add(1, Ordering::Relaxed);
        }
        TAG_INPUT if len >= 2 => (rtc.on_event)(RtcEvent::Input { attached: msg[1] & 1 == 1, report: msg[2..].to_vec() }),
        TAG_CONTROL => (rtc.on_event)(RtcEvent::Control(msg[1..].to_vec())),
        _ => {}
    }
}

impl Rtc {
    /// Opens a host peer on `ip` (the interface the client reached us on), first free port of
    /// 7981–7990. Returns the peer, its address and its info line for the offer.
    pub fn open(ip: IpAddr, on_event: Arc<dyn Fn(RtcEvent) + Send + Sync>) -> Option<(Arc<Rtc>, String, String)> {
        for port in PORTS {
            let rtc = Arc::new(Rtc {
                peer: AtomicPtr::new(std::ptr::null_mut()),
                ready: AtomicBool::new(false),
                closed: AtomicBool::new(false),
                last_ack: Mutex::new(Instant::now()),
                first_unacked: Mutex::new(None),
                on_event: on_event.clone(),
                acks: Default::default(),
                sent: Default::default(),
                send_failures: Default::default(),
            });
            let addr = format!("{ip}:{port}");
            let c_addr = CString::new(addr.clone()).ok()?;
            // The callbacks get the Arc's address; it stays valid until close().
            let user = Arc::as_ptr(&rtc) as *mut c_void;
            unsafe {
                let p = phoros_peer_create(user, Some(event_cb), Some(data_cb), true, c_addr.as_ptr());
                if p.is_null() {
                    return None;
                }
                if phoros_peer_run_own_socket(p) != 0 {
                    rtc.closed.store(true, Ordering::SeqCst);
                    phoros_peer_destroy(p);
                    continue; // port taken: try the next one
                }
                rtc.peer.store(p, Ordering::SeqCst);
                let mut buf = vec![0u8; 512];
                if phoros_peer_local_info(p, buf.as_mut_ptr() as *mut _, buf.len()) <= 0 {
                    rtc.close();
                    return None;
                }
                let info = CStr::from_ptr(buf.as_ptr() as *const _).to_string_lossy().into_owned();
                return Some((rtc, addr, info));
            }
        }
        None
    }

    /// The client's `transport_answer`.
    pub fn set_remote(&self, info: &str, address: &str) -> bool {
        let p = self.peer.load(Ordering::SeqCst);
        let (Ok(i), Ok(a)) = (CString::new(info), CString::new(address)) else { return false };
        !p.is_null() && unsafe { phoros_peer_set_remote(p, i.as_ptr(), a.as_ptr(), 0) } == 0
    }

    pub fn is_ready(&self) -> bool {
        self.ready.load(Ordering::SeqCst) && !self.closed.load(Ordering::SeqCst)
    }

    /// A frame has gone unacknowledged for longer than `t`. Measured from that frame, not
    /// from the last acknowledgement: with a still screen frames go out a second apart, and
    /// the last acknowledgement is always old when the next frame leaves.
    pub fn is_stalled(&self, t: Duration) -> bool {
        self.first_unacked.lock().unwrap().map_or(false, |sent| sent.elapsed() > t)
    }

    fn send_lane(&self, lane: u32, tag: u8, payload: &[u8], retry_for: Duration) -> bool {
        let p = self.peer.load(Ordering::SeqCst);
        if p.is_null() {
            return false;
        }
        let mut msg = Vec::with_capacity(1 + payload.len());
        msg.push(tag);
        msg.extend_from_slice(payload);
        let start = Instant::now();
        loop {
            let status = unsafe { phoros_peer_send(p, lane, msg.as_ptr(), msg.len()) };
            if status == 0 {
                return true;
            }
            // Busy: the association's window is full. Reliable messages wait a little.
            if start.elapsed() >= retry_for {
                return false;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Parameter sets must arrive. Right after the connection comes up the data channels may
    /// not be open yet, so this keeps trying for up to 3 s.
    pub fn send_parameter_sets(&self, codec_flag: u8, annex_b: &[u8]) -> bool {
        let mut payload = vec![codec_flag];
        payload.extend_from_slice(annex_b);
        let ok = self.send_lane(LANE_RELIABLE, TAG_PARAMETER_SETS, &payload, Duration::from_secs(3));
        if !ok {
            log::warn!("rtc: parameter sets could not be sent");
        }
        ok
    }

    pub fn send_video(&self, annex_b: &[u8], pts_micros: i64, hevc: bool, keyframe: bool) -> bool {
        let p = self.peer.load(Ordering::SeqCst);
        if p.is_null() {
            return false;
        }
        self.first_unacked.lock().unwrap().get_or_insert_with(Instant::now);
        let codec = if hevc { PHOROS_CODEC_H265 } else { PHOROS_CODEC_H264 };
        let status = unsafe { phoros_peer_send_video(p, annex_b.as_ptr(), annex_b.len(), pts_micros, codec, keyframe) };
        self.sent.fetch_add(1, Ordering::Relaxed);
        if status != 0 {
            self.send_failures.fetch_add(1, Ordering::Relaxed);
            log::warn!("rtc video send failed: {status}");
        }
        status == 0
    }

    pub fn send_audio(&self, codec_flag: u8, sequence: u32, pts_micros: i64, audio: &[u8]) -> bool {
        let mut payload = Vec::with_capacity(13 + audio.len());
        payload.push(codec_flag);
        payload.extend_from_slice(&sequence.to_be_bytes());
        payload.extend_from_slice(&pts_micros.to_be_bytes());
        payload.extend_from_slice(audio);
        self.send_lane(LANE_AUDIO, TAG_AUDIO, &payload, Duration::ZERO)
    }

    /// Full teardown: no more callbacks, socket closed, peer destroyed. Idempotent.
    pub fn close(&self) {
        if self.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        self.ready.store(false, Ordering::SeqCst);
        let p = self.peer.swap(std::ptr::null_mut(), Ordering::SeqCst);
        if !p.is_null() {
            unsafe { phoros_peer_destroy(p) };
        }
    }
}

impl Drop for Rtc {
    fn drop(&mut self) {
        self.close();
    }
}
