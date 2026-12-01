//! Packets (wire-format.md, Packet header, Video, Audio, Controller reports).

/// "BEAM": the first four bytes of every packet. No JSON document can start with them.
pub const MAGIC: u32 = 0x4245_414D;
pub const HEADER_LEN: usize = 10;
/// The reference host keeps each video payload at or under this many bytes.
pub const MAX_VIDEO_PAYLOAD: usize = 1400;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum PacketType {
    Video = 0x01,
    Audio = 0x02,
    Control = 0x03,
    Heartbeat = 0x04,
    ParameterSets = 0x05,
    VideoKeyframe = 0x06,
    Input = 0x07,
}

impl PacketType {
    pub fn from_u8(v: u8) -> Option<Self> {
        Some(match v {
            0x01 => Self::Video,
            0x02 => Self::Audio,
            0x03 => Self::Control,
            0x04 => Self::Heartbeat,
            0x05 => Self::ParameterSets,
            0x06 => Self::VideoKeyframe,
            0x07 => Self::Input,
            _ => return None,
        })
    }
}

/// Codec ids in the low nibble of `.parameterSets` flags.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoCodec {
    H264 = 0,
    Hevc = 1,
}

impl VideoCodec {
    pub fn wire_name(self) -> &'static str {
        match self {
            Self::H264 => "h264",
            Self::Hevc => "hevc",
        }
    }
    pub fn from_wire_name(name: &str) -> Option<Self> {
        match name {
            "h264" => Some(Self::H264),
            "hevc" => Some(Self::Hevc),
            _ => None,
        }
    }
}

/// Codec ids in the low nibble of `.audio` flags.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioCodec {
    PcmF32le = 0,
    AacLc = 1,
}

impl AudioCodec {
    pub fn wire_name(self) -> &'static str {
        match self {
            Self::PcmF32le => "pcm_f32le",
            Self::AacLc => "aac_lc",
        }
    }
    pub fn from_wire_name(name: &str) -> Option<Self> {
        match name {
            "pcm_f32le" => Some(Self::PcmF32le),
            "aac_lc" => Some(Self::AacLc),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Packet {
    pub kind: PacketType,
    /// Low nibble only; the high nibble is reserved and written as zero.
    pub flags: u8,
    pub payload: Vec<u8>,
}

impl Packet {
    pub fn new(kind: PacketType, flags: u8, payload: Vec<u8>) -> Self {
        Self { kind, flags: flags & 0x0F, payload }
    }

    /// Header plus payload, ready to go inside a frame.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(HEADER_LEN + self.payload.len());
        out.extend_from_slice(&MAGIC.to_be_bytes());
        out.push(self.kind as u8);
        out.push(self.flags & 0x0F);
        out.extend_from_slice(&(self.payload.len() as u32).to_be_bytes());
        out.extend_from_slice(&self.payload);
        out
    }

    /// True when a frame body is a packet rather than bare JSON.
    pub fn is_packet(body: &[u8]) -> bool {
        body.len() >= 4 && u32::from_be_bytes([body[0], body[1], body[2], body[3]]) == MAGIC
    }

    /// Parses a frame body. None for bare JSON, an unassigned type, or a length mismatch.
    pub fn parse(body: &[u8]) -> Option<Self> {
        if body.len() < HEADER_LEN || !Self::is_packet(body) {
            return None;
        }
        let kind = PacketType::from_u8(body[4])?;
        let flags = body[5] & 0x0F;
        let len = u32::from_be_bytes([body[6], body[7], body[8], body[9]]) as usize;
        if body.len() != HEADER_LEN + len {
            return None;
        }
        Some(Self { kind, flags, payload: body[HEADER_LEN..].to_vec() })
    }
}

/// Splits one encoded frame (Annex B) into `.video` or `.videoKeyframe` packets, each with
/// the 16-byte fragment header and at most [`MAX_VIDEO_PAYLOAD`] bytes of payload.
pub fn video_packets(frame_number: u32, pts_micros: i64, keyframe: bool, bitstream: &[u8]) -> Vec<Packet> {
    let room = MAX_VIDEO_PAYLOAD - 16;
    let chunks: Vec<&[u8]> = if bitstream.is_empty() { vec![&[][..]] } else { bitstream.chunks(room).collect() };
    let count = chunks.len() as u16;
    let kind = if keyframe { PacketType::VideoKeyframe } else { PacketType::Video };
    chunks
        .into_iter()
        .enumerate()
        .map(|(i, chunk)| {
            let mut payload = Vec::with_capacity(16 + chunk.len());
            payload.extend_from_slice(&frame_number.to_be_bytes());
            payload.extend_from_slice(&(i as u16).to_be_bytes());
            payload.extend_from_slice(&count.to_be_bytes());
            payload.extend_from_slice(&pts_micros.to_be_bytes());
            payload.extend_from_slice(chunk);
            Packet::new(kind, 0, payload)
        })
        .collect()
}

/// One `.audio` packet: 12-byte header, then exactly one chunk (never fragmented).
pub fn audio_packet(codec: AudioCodec, sequence: u32, pts_micros: i64, audio: &[u8]) -> Packet {
    let mut payload = Vec::with_capacity(12 + audio.len());
    payload.extend_from_slice(&sequence.to_be_bytes());
    payload.extend_from_slice(&pts_micros.to_be_bytes());
    payload.extend_from_slice(audio);
    Packet::new(PacketType::Audio, codec as u8, payload)
}

/// A `.parameterSets` packet: SPS/PPS (H.264) or VPS/SPS/PPS (HEVC) in Annex B form.
pub fn parameter_sets_packet(codec: VideoCodec, annex_b: &[u8]) -> Packet {
    Packet::new(PacketType::ParameterSets, codec as u8, annex_b.to_vec())
}

/// Controller report, `.input` payload (14 bytes, or 16 with a sequence since 1.4.2).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ControllerReport {
    /// Bit 0 upward: A, B, X, Y, left shoulder, right shoulder, left thumbstick, right
    /// thumbstick, D-pad up, down, left, right, menu, options, home.
    pub buttons: u32,
    pub left_x: i16,
    /// Up positive.
    pub left_y: i16,
    pub right_x: i16,
    pub right_y: i16,
    pub left_trigger: u8,
    pub right_trigger: u8,
    pub sequence: Option<u16>,
}

impl ControllerReport {
    pub fn parse(payload: &[u8]) -> Option<Self> {
        if payload.len() < 14 {
            return None;
        }
        let i16_at = |o: usize| i16::from_be_bytes([payload[o], payload[o + 1]]);
        Some(Self {
            buttons: u32::from_be_bytes([payload[0], payload[1], payload[2], payload[3]]),
            left_x: i16_at(4),
            left_y: i16_at(6),
            right_x: i16_at(8),
            right_y: i16_at(10),
            left_trigger: payload[12],
            right_trigger: payload[13],
            sequence: (payload.len() >= 16).then(|| u16::from_be_bytes([payload[14], payload[15]])),
        })
    }

    /// Wrapping comparison of two sequence numbers.
    pub fn is_newer(a: u16, than: u16) -> bool {
        a != than && a.wrapping_sub(than) < 0x8000
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_round_trip_masks_reserved_nibble() {
        let p = Packet::new(PacketType::Audio, 0xF1, vec![1, 2, 3]);
        let bytes = p.encode();
        assert_eq!(&bytes[..6], &[0x42, 0x45, 0x41, 0x4D, 0x02, 0x01]);
        assert_eq!(Packet::parse(&bytes), Some(Packet::new(PacketType::Audio, 1, vec![1, 2, 3])));
    }

    #[test]
    fn json_is_not_a_packet_and_unknown_types_are_rejected() {
        assert!(!Packet::is_packet(br#"{"type":"hello"}"#));
        let mut bytes = Packet::new(PacketType::Heartbeat, 0, vec![]).encode();
        bytes[4] = 0x09;
        assert_eq!(Packet::parse(&bytes), None);
    }

    #[test]
    fn video_fragments_fit_and_number_in_order() {
        let frame = vec![7u8; 5000];
        let packets = video_packets(42, -5, true, &frame);
        assert_eq!(packets.len(), 4);
        let mut joined = vec![];
        for (i, p) in packets.iter().enumerate() {
            assert_eq!(p.kind, PacketType::VideoKeyframe);
            assert!(p.payload.len() <= MAX_VIDEO_PAYLOAD);
            assert_eq!(u32::from_be_bytes(p.payload[0..4].try_into().unwrap()), 42);
            assert_eq!(u16::from_be_bytes(p.payload[4..6].try_into().unwrap()), i as u16);
            assert_eq!(u16::from_be_bytes(p.payload[6..8].try_into().unwrap()), 4);
            assert_eq!(i64::from_be_bytes(p.payload[8..16].try_into().unwrap()), -5);
            joined.extend_from_slice(&p.payload[16..]);
        }
        assert_eq!(joined, frame);
    }

    #[test]
    fn controller_report_with_and_without_sequence() {
        let mut payload = vec![0, 0, 0, 0b101, 0x7F, 0xFF, 0x80, 0x00, 0, 1, 0xFF, 0xFF, 10, 255];
        let r = ControllerReport::parse(&payload).unwrap();
        assert_eq!((r.buttons, r.left_x, r.left_y, r.right_x, r.right_y), (5, i16::MAX, i16::MIN, 1, -1));
        assert_eq!((r.left_trigger, r.right_trigger, r.sequence), (10, 255, None));
        payload.extend_from_slice(&[0xFF, 0xFE]);
        assert_eq!(ControllerReport::parse(&payload).unwrap().sequence, Some(0xFFFE));
        assert!(ControllerReport::is_newer(1, 0xFFFE));
        assert!(!ControllerReport::is_newer(0xFFFE, 1));
    }
}
