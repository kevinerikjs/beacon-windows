//! Host side of pairing and authentication (session.md; Swift `PairingHost` and
//! `HostAuthenticator`). The six-digit code is shown on the host and typed on the client;
//! it never crosses the wire.

use crate::message::{ControlButton, PairingMessage, PairingType};
use crate::packet::{AudioCodec, VideoCodec};
use rand_core::{OsRng, RngCore};
use std::time::{Duration, Instant};
use subtle::ConstantTimeEq;

/// How long a shown code stays valid.
pub const CODE_LIFETIME: Duration = Duration::from_secs(300);
/// Wrong codes allowed before the attempt ends and a new `hello` is needed.
pub const MAX_WRONG_CODES: u32 = 5;

/// What the host can do, sent in `pair_success` and `auth_success`.
#[derive(Clone, Debug, Default)]
pub struct HostCapabilities {
    pub device_name: Option<String>,
    pub remote_hosts: Vec<String>,
    pub supports_video_hold: bool,
    pub supports_audio_toggle: bool,
    pub supports_window_selection: bool,
    pub controls: Vec<ControlButton>,
    pub supports_controller_input: bool,
    pub supports_clock_sync: bool,
    pub supports_pointer: bool,
    pub maximum_video_dimension: Option<u32>,
    pub supports_encryption: bool,
    /// "windows" for Beacon for Windows; None for a Mac.
    pub host_platform: Option<String>,
    /// This host's Beam Anywhere id, shared with paired devices (BEAM-154).
    pub anywhere_host: Option<String>,
    /// The host acts on `media_key.keyEvent`, pointer `hover` and button `middle` (BEAM-155).
    pub supports_desktop_input: bool,
    /// Video codecs this machine can encode, best first.
    pub video_codecs: Vec<VideoCodec>,
    /// Audio codecs this machine can encode, best first.
    pub audio_codecs: Vec<AudioCodec>,
}

impl HostCapabilities {
    fn message(&self, kind: PairingType) -> PairingMessage {
        let flag = |b: bool| b.then_some(true);
        let mut m = PairingMessage::new(kind);
        m.device_name = self.device_name.clone();
        m.tailscale_hosts = (!self.remote_hosts.is_empty()).then(|| self.remote_hosts.clone());
        m.supports_remote_access = Some(true);
        m.supports_video_hold = flag(self.supports_video_hold);
        m.supports_audio_toggle = flag(self.supports_audio_toggle);
        m.supports_window_selection = flag(self.supports_window_selection);
        m.phone_controls = (!self.controls.is_empty()).then(|| self.controls.clone());
        m.supports_controller_input = flag(self.supports_controller_input);
        m.supports_clock_sync = flag(self.supports_clock_sync);
        m.supports_pointer = flag(self.supports_pointer);
        m.maximum_video_dimension = self.maximum_video_dimension;
        m.supports_encryption = flag(self.supports_encryption);
        m.host_platform = self.host_platform.clone();
        m.anywhere_host = self.anywhere_host.clone();
        m.supports_desktop_input = flag(self.supports_desktop_input);
        m
    }
}

/// A uniformly random six-digit code, `000000` to `999999`.
pub fn generate_code() -> String {
    // Rejection sampling keeps every code equally likely.
    loop {
        let v = OsRng.next_u32();
        if v < u32::MAX - (u32::MAX % 1_000_000) {
            return format!("{:06}", v % 1_000_000);
        }
    }
}

/// 32 random bytes, the pairing secret.
pub fn generate_secret() -> [u8; 32] {
    let mut s = [0u8; 32];
    OsRng.fill_bytes(&mut s);
    s
}

#[derive(Debug, PartialEq)]
pub enum PairOutcome {
    /// Store the secret for `device_id`, send `reply`, hide the code.
    Paired { device_id: String, device_name: String, secret: [u8; 32], reply: PairingMessage },
    /// Wrong code; the attempt stays open unless `ended`.
    Rejected { reply: PairingMessage, ended: bool },
    /// Not a code_verify, or no attempt open, or it expired.
    Ignored,
}

/// One pairing attempt at a time per connection.
#[derive(Default)]
pub struct PairingHost {
    peer_id: Option<String>,
    peer_name: Option<String>,
    code: Option<String>,
    expires: Option<Instant>,
    wrong: u32,
}

impl PairingHost {
    /// On `hello`: returns the `challenge` to send and the code to show on screen.
    pub fn begin(&mut self, hello: &PairingMessage, caps: &HostCapabilities, now: Instant) -> Option<(PairingMessage, String)> {
        if hello.kind != PairingType::Hello {
            return None;
        }
        let id = hello.device_id.clone()?;
        let code = generate_code();
        self.peer_name = Some(hello.device_name.clone().unwrap_or_else(|| id.clone()));
        self.peer_id = Some(id);
        self.code = Some(code.clone());
        self.expires = Some(now + CODE_LIFETIME);
        self.wrong = 0;
        let mut challenge = PairingMessage::new(PairingType::Challenge);
        challenge.device_name = caps.device_name.clone();
        Some((challenge, code))
    }

    pub fn is_active(&self) -> bool {
        self.code.is_some()
    }

    pub fn verify(&mut self, message: &PairingMessage, caps: &HostCapabilities, now: Instant) -> PairOutcome {
        let (Some(expected), Some(expires)) = (self.code.clone(), self.expires) else { return PairOutcome::Ignored };
        if message.kind != PairingType::CodeVerify {
            return PairOutcome::Ignored;
        }
        if now >= expires {
            self.cancel();
            return PairOutcome::Ignored;
        }
        let typed = message.code.as_deref().unwrap_or("");
        if typed.as_bytes().ct_eq(expected.as_bytes()).unwrap_u8() != 1 {
            self.wrong += 1;
            let ended = self.wrong >= MAX_WRONG_CODES;
            if ended {
                self.cancel();
            }
            let mut reply = PairingMessage::new(PairingType::PairFailed);
            reply.error = Some(if ended { "Too many wrong codes. Start pairing again." } else { "Incorrect code" }.into());
            return PairOutcome::Rejected { reply, ended };
        }
        let secret = generate_secret();
        let mut reply = caps.message(PairingType::PairSuccess);
        reply.shared_secret = Some(hex::encode(secret));
        let device_id = self.peer_id.clone().unwrap_or_default();
        let device_name = self.peer_name.clone().unwrap_or_default();
        self.cancel();
        PairOutcome::Paired { device_id, device_name, secret, reply }
    }

    pub fn cancel(&mut self) {
        self.code = None;
        self.expires = None;
    }
}

/// A signed-in session's choices.
#[derive(Debug, PartialEq)]
pub struct Session {
    pub device_id: String,
    /// `clientKind` from the request: a Beacon viewer, or None for Beam.
    pub client_kind: Option<String>,
    pub video_codec: VideoCodec,
    pub audio_codec: AudioCodec,
    pub wants_audio: bool,
    pub maximum_frame_rate: Option<f64>,
    pub preferred_audio_sample_rate: Option<f64>,
    pub reply: PairingMessage,
}

/// Checks an `auth_request`. `secure_device` is the device whose secret keyed an encrypted
/// connection; a request for any other device is refused.
pub fn authenticate(
    request: &PairingMessage,
    caps: &HostCapabilities,
    stored_secret: impl Fn(&str) -> Option<[u8; 32]>,
    secure_device: Option<&str>,
) -> Result<Session, PairingMessage> {
    let failed = |why: &str| {
        let mut m = PairingMessage::new(PairingType::AuthFailed);
        m.error = Some(why.into());
        m
    };
    if request.kind != PairingType::AuthRequest {
        return Err(failed("Expected auth_request"));
    }
    let id = request.device_id.clone().ok_or_else(|| failed("Missing device ID"))?;
    if let Some(bound) = secure_device {
        if bound != id {
            return Err(failed("Device does not match the encrypted connection"));
        }
    }
    let stored = stored_secret(&id).ok_or_else(|| failed("Device not paired"))?;
    let given = request.shared_secret.as_deref().and_then(|h| hex::decode(h).ok()).unwrap_or_default();
    if given.len() != 32 || given.as_slice().ct_eq(&stored).unwrap_u8() != 1 {
        return Err(failed("Device not paired"));
    }
    let pick_video = || {
        let wanted = request.supported_video_codecs.clone().unwrap_or_else(|| vec!["h264".into()]);
        wanted.iter().filter_map(|n| VideoCodec::from_wire_name(n)).find(|c| caps.video_codecs.contains(c)).unwrap_or(VideoCodec::H264)
    };
    let pick_audio = || {
        let wanted = request.supported_audio_codecs.clone().unwrap_or_else(|| vec!["pcm_f32le".into()]);
        wanted.iter().filter_map(|n| AudioCodec::from_wire_name(n)).find(|c| caps.audio_codecs.contains(c)).unwrap_or(AudioCodec::PcmF32le)
    };
    let (video_codec, audio_codec) = (pick_video(), pick_audio());
    let mut reply = caps.message(PairingType::AuthSuccess);
    reply.selected_video_codec = Some(video_codec.wire_name().into());
    reply.selected_audio_codec = Some(audio_codec.wire_name().into());
    Ok(Session {
        device_id: id,
        client_kind: request.client_kind.clone(),
        video_codec,
        audio_codec,
        wants_audio: request.wants_audio.unwrap_or(true),
        maximum_frame_rate: request.maximum_frame_rate,
        preferred_audio_sample_rate: request.preferred_audio_sample_rate,
        reply,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hello(id: &str) -> PairingMessage {
        let mut m = PairingMessage::new(PairingType::Hello);
        m.device_id = Some(id.into());
        m.device_name = Some("iPhone".into());
        m
    }

    fn verify_msg(code: &str) -> PairingMessage {
        let mut m = PairingMessage::new(PairingType::CodeVerify);
        m.code = Some(code.into());
        m
    }

    #[test]
    fn codes_are_six_digits() {
        for _ in 0..200 {
            let c = generate_code();
            assert_eq!(c.len(), 6);
            assert!(c.bytes().all(|b| b.is_ascii_digit()));
        }
    }

    #[test]
    fn right_code_pairs_and_returns_the_secret_once() {
        let caps = HostCapabilities { device_name: Some("PC".into()), supports_encryption: true, supports_desktop_input: true, ..Default::default() };
        let now = Instant::now();
        let mut host = PairingHost::default();
        let (challenge, code) = host.begin(&hello("D"), &caps, now).unwrap();
        assert_eq!(challenge.kind, PairingType::Challenge);
        match host.verify(&verify_msg(&code), &caps, now) {
            PairOutcome::Paired { device_id, secret, reply, .. } => {
                assert_eq!(device_id, "D");
                assert_eq!(reply.shared_secret.as_deref(), Some(hex::encode(secret).as_str()));
                assert_eq!(reply.supports_encryption, Some(true));
                assert_eq!(reply.supports_desktop_input, Some(true));
                assert_eq!(reply.input_needs_permission, None);
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(host.verify(&verify_msg(&code), &caps, now), PairOutcome::Ignored);
    }

    #[test]
    fn wrong_codes_end_the_attempt_and_codes_expire() {
        let caps = HostCapabilities::default();
        let now = Instant::now();
        let mut host = PairingHost::default();
        let (_, code) = host.begin(&hello("D"), &caps, now).unwrap();
        let wrong = if code == "000000" { "000001" } else { "000000" };
        for i in 1..=MAX_WRONG_CODES {
            match host.verify(&verify_msg(wrong), &caps, now) {
                PairOutcome::Rejected { ended, .. } => assert_eq!(ended, i == MAX_WRONG_CODES),
                other => panic!("{other:?}"),
            }
        }
        assert!(!host.is_active());
        let (_, code) = host.begin(&hello("D"), &caps, now).unwrap();
        assert_eq!(host.verify(&verify_msg(&code), &caps, now + CODE_LIFETIME), PairOutcome::Ignored);
    }

    #[test]
    fn auth_checks_secret_device_binding_and_picks_codecs() {
        let secret = [9u8; 32];
        let caps = HostCapabilities { video_codecs: vec![VideoCodec::H264], audio_codecs: vec![AudioCodec::AacLc, AudioCodec::PcmF32le], ..Default::default() };
        let mut req = PairingMessage::new(PairingType::AuthRequest);
        req.device_id = Some("D".into());
        req.shared_secret = Some(hex::encode(secret));
        req.supported_video_codecs = Some(vec!["hevc".into(), "h264".into()]);
        req.supported_audio_codecs = Some(vec!["aac_lc".into(), "pcm_f32le".into()]);
        let store = |id: &str| (id == "D").then_some(secret);
        req.client_kind = Some("beacon-windows".into());
        let s = authenticate(&req, &caps, store, Some("D")).unwrap();
        assert_eq!((s.video_codec, s.audio_codec), (VideoCodec::H264, AudioCodec::AacLc));
        assert_eq!(s.client_kind.as_deref(), Some("beacon-windows"));
        assert_eq!(s.reply.supports_desktop_input, None);
        assert_eq!(s.reply.input_needs_permission, None);
        assert_eq!(s.reply.selected_video_codec.as_deref(), Some("h264"));
        assert!(authenticate(&req, &caps, store, Some("OTHER")).is_err());
        req.shared_secret = Some(hex::encode([8u8; 32]));
        assert_eq!(authenticate(&req, &caps, store, None).unwrap_err().error.as_deref(), Some("Device not paired"));
    }
}
