//! JSON messages (wire-format.md, Handshake messages and Control messages).
//!
//! Every key except `type` is optional and left out when it does not apply. Codec lists are
//! strings, so an unknown future codec can never fail the message that carries credentials.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PairingType {
    Hello,
    Challenge,
    CodeVerify,
    PairSuccess,
    PairFailed,
    AuthRequest,
    AuthSuccess,
    AuthFailed,
    Unpaired,
}

/// A button the client renders (wire-format.md, ControlButton).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ControlButton {
    pub id: String,
    pub symbol: String,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prominent: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompts_for_text: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text_prompt: Option<String>,
    /// `tap` (default), `text`, `keyboard`, `click`, `click_left`, `click_right`, `modifier`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub modifier: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairingMessage {
    #[serde(rename = "type")]
    pub kind: PairingType,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device_name: Option<String>,
    #[serde(rename = "deviceID", skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shared_secret: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tailscale_hosts: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supports_remote_access: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supports_video_hold: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selected_audio_codec: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selected_video_codec: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supports_audio_toggle: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supports_window_selection: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phone_controls: Option<Vec<ControlButton>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supports_controller_input: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preferred_audio_sample_rate: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supported_audio_codecs: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supported_video_codecs: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wants_audio: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub maximum_frame_rate: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supports_clock_sync: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supports_pointer: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub maximum_video_dimension: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supports_encryption: Option<bool>,
    /// "windows" from Beacon for Windows; absent means macOS (package 1.8.0).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_platform: Option<String>,
    /// The host's Beam Anywhere id (package 1.8.0, BEAM-154). Absent: no Beam Anywhere.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub anywhere_host: Option<String>,
}

impl PairingMessage {
    pub fn new(kind: PairingType) -> Self {
        Self {
            kind,
            device_name: None,
            device_id: None,
            code: None,
            shared_secret: None,
            error: None,
            tailscale_hosts: None,
            supports_remote_access: None,
            supports_video_hold: None,
            selected_audio_codec: None,
            selected_video_codec: None,
            supports_audio_toggle: None,
            supports_window_selection: None,
            phone_controls: None,
            supports_controller_input: None,
            preferred_audio_sample_rate: None,
            supported_audio_codecs: None,
            supported_video_codecs: None,
            wants_audio: None,
            maximum_frame_rate: None,
            supports_clock_sync: None,
            supports_pointer: None,
            maximum_video_dimension: None,
            supports_encryption: None,
            host_platform: None,
            anywhere_host: None,
        }
    }

    /// None when the body is not a pairing message (it may be a control message).
    pub fn parse(body: &[u8]) -> Option<Self> {
        serde_json::from_slice(body).ok()
    }

    pub fn encode(&self) -> Vec<u8> {
        serde_json::to_vec(self).unwrap_or_default()
    }
}

/// A control message: `{"type": …, "payload": {…}}`. Kept as JSON so a host can ignore types
/// and fields it does not know (a receiver rejects only that message, never the session).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ControlMessage {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payload: Option<Value>,
}

impl ControlMessage {
    pub fn new(kind: &str, payload: Option<Value>) -> Self {
        Self { kind: kind.to_string(), payload }
    }

    pub fn parse(body: &[u8]) -> Option<Self> {
        let msg: Self = serde_json::from_slice(body).ok()?;
        // Pairing types share the `type` key; they are not control messages.
        if serde_json::from_value::<PairingType>(Value::String(msg.kind.clone())).is_ok() {
            return None;
        }
        Some(msg)
    }

    pub fn encode(&self) -> Vec<u8> {
        serde_json::to_vec(self).unwrap_or_default()
    }

    /// A field of the payload, if present.
    pub fn field(&self, key: &str) -> Option<&Value> {
        self.payload.as_ref()?.get(key)
    }

    pub fn ping() -> Self { Self::new("ping", None) }
    pub fn pong() -> Self { Self::new("pong", None) }
    pub fn quality_changed(preset: &str) -> Self { Self::new("quality_changed", Some(json!({ "preset": preset }))) }
    pub fn audio_format_changed(sample_rate: f64, channels: u32) -> Self {
        Self::new("audio_format_changed", Some(json!({ "sampleRate": sample_rate, "channels": channels })))
    }
    pub fn clock_reply(id: &Value, sent_at: &Value, received_at: i64, replied_at: i64) -> Self {
        Self::new("clock_reply", Some(json!({ "id": id, "sentAt": sent_at, "receivedAt": received_at, "repliedAt": replied_at })))
    }
    pub fn transport_offer(offer: &TransportOffer) -> Self {
        Self::new("transport_offer", serde_json::to_value(offer).ok())
    }
    pub fn transport_answer(answer: &TransportOffer) -> Self {
        Self::new("transport_answer", serde_json::to_value(answer).ok())
    }
    pub fn transport_fallback() -> Self { Self::new("transport_fallback", None) }
    pub fn window_list(windows: &[(u64, String, String)]) -> Self {
        let list: Vec<Value> = windows.iter().map(|(id, title, app)| json!({ "id": id, "title": title, "app": app })).collect();
        Self::new("window_list", Some(json!({ "windows": list })))
    }
    pub fn capture_mode_changed(window: Option<(u64, &str, &str)>) -> Self {
        match window {
            Some((id, title, app)) => Self::new("capture_mode_changed", Some(json!({ "windowMode": true, "windowID": id, "title": title, "app": app }))),
            None => Self::new("capture_mode_changed", Some(json!({ "windowMode": false }))),
        }
    }
}

/// The payload of `transport_offer` and `transport_answer` (wire-format.md): where the other
/// side listens and what its transport needs (for rtc2: ICE ufrag, password and DTLS
/// fingerprint, newline separated).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TransportOffer {
    pub kind: String,
    pub address: String,
    pub info: String,
    /// The offering host's media clock in microseconds (1.4.2). Offers only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_micros: Option<i64>,
    /// ICE candidates (1.8.0), each `"<typ> <ip:port>"` with `typ` one of `host`, `srflx`,
    /// `relay`. `address` stays the first host candidate for older peers. Sent only when set.
    /// A list that is not all strings is dropped, so it costs the extra paths, never the offer.
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "lenient_strings")]
    pub candidates: Option<Vec<String>>,
}

fn lenient_strings<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Vec<String>>, D::Error> {
    let v = Value::deserialize(d)?;
    Ok(serde_json::from_value::<Vec<String>>(v).ok())
}

impl TransportOffer {
    /// From a `transport_offer` / `transport_answer` control message's payload.
    pub fn from_message(m: &ControlMessage) -> Option<Self> {
        serde_json::from_value(m.payload.clone()?).ok()
    }
}

/// Stream presets (wire-format.md, Preset names).
pub const PRESETS: &[&str] = &[
    "auto", "360p30", "480p30", "720p30", "720p60", "1080p30", "1080p60",
    "1440p30", "1440p60", "2160p30", "2160p60", "native30", "native60",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairing_message_uses_wire_names_and_omits_absent_keys() {
        let mut m = PairingMessage::new(PairingType::AuthSuccess);
        m.device_name = Some("PC".into());
        m.tailscale_hosts = Some(vec!["100.1.2.3".into()]);
        m.supports_encryption = Some(true);
        m.maximum_video_dimension = Some(3440);
        let v: Value = serde_json::from_slice(&m.encode()).unwrap();
        assert_eq!(v, json!({"type":"auth_success","deviceName":"PC","tailscaleHosts":["100.1.2.3"],"supportsEncryption":true,"maximumVideoDimension":3440}));
    }

    #[test]
    fn parses_a_client_auth_request() {
        let body = br#"{"type":"auth_request","deviceID":"D-1","sharedSecret":"ab","supportedAudioCodecs":["aac_lc","pcm_f32le","future"],"supportedVideoCodecs":["hevc","h264"],"wantsAudio":false,"maximumFrameRate":120,"preferredAudioSampleRate":48000}"#;
        let m = PairingMessage::parse(body).unwrap();
        assert_eq!(m.kind, PairingType::AuthRequest);
        assert_eq!(m.device_id.as_deref(), Some("D-1"));
        assert_eq!(m.supported_audio_codecs.unwrap().len(), 3);
        assert_eq!(m.wants_audio, Some(false));
        assert_eq!(m.maximum_frame_rate, Some(120.0));
    }

    #[test]
    fn transport_offer_carries_candidates_only_when_set() {
        let mut o = TransportOffer { kind: "rtc2".into(), address: "192.168.1.2:7981".into(), info: "u\np\nf".into(), host_micros: Some(5), candidates: None };
        let v: Value = serde_json::from_slice(&ControlMessage::transport_offer(&o).encode()).unwrap();
        assert_eq!(v, json!({"type":"transport_offer","payload":{"kind":"rtc2","address":"192.168.1.2:7981","info":"u\np\nf","hostMicros":5}}));
        o.candidates = Some(vec!["host 192.168.1.2:7981".into(), "relay 104.30.148.39:63105".into()]);
        let m = ControlMessage::parse(&ControlMessage::transport_answer(&o).encode()).unwrap();
        assert_eq!(m.kind, "transport_answer");
        assert_eq!(TransportOffer::from_message(&m), Some(o));
    }

    #[test]
    fn a_malformed_candidate_list_is_dropped_not_the_offer() {
        let m = ControlMessage::parse(br#"{"type":"transport_answer","payload":{"kind":"rtc2","address":"a:1","info":"i","candidates":[1,2]}}"#).unwrap();
        let o = TransportOffer::from_message(&m).unwrap();
        assert_eq!((o.address.as_str(), o.candidates), ("a:1", None));
        let m = ControlMessage::parse(br#"{"type":"transport_answer","payload":{"kind":"rtc2","address":"a:1","info":"i"}}"#).unwrap();
        assert_eq!(TransportOffer::from_message(&m).unwrap().candidates, None);
    }

    #[test]
    fn control_and_pairing_messages_are_told_apart() {
        assert!(ControlMessage::parse(br#"{"type":"hello","deviceID":"x"}"#).is_none());
        let c = ControlMessage::parse(br#"{"type":"quality_request","payload":{"preset":"720p60"}}"#).unwrap();
        assert_eq!(c.kind, "quality_request");
        assert_eq!(c.field("preset").and_then(Value::as_str), Some("720p60"));
        assert!(PairingMessage::parse(br#"{"type":"quality_request"}"#).is_none());
    }
}
