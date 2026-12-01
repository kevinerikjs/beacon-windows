//! `phoros-secure/1` (wire-format.md, Encrypted connections).
//!
//! The client opens with `secure_hello` in the clear and the host answers `secure_accept` or
//! `secure_reject`. Every later frame body is sealed with AES-256-GCM, one key and one frame
//! counter per direction. Keys come from a fresh X25519 exchange mixed with the pairing secret
//! (when the client is already paired), so only the host that holds the secret can produce
//! `proof`, and a recorded session stays unreadable if the secret leaks later.

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use rand_core::{OsRng, RngCore};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use x25519_dalek::{PublicKey, StaticSecret};

const LABEL: &[u8] = b"phoros-secure/1";
pub const TAG_LEN: usize = 16;
pub const UNKNOWN_DEVICE: &str = "unknown_device";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Pair,
    Authenticate,
}

impl Mode {
    fn as_str(self) -> &'static str {
        match self {
            Mode::Pair => "pair",
            Mode::Authenticate => "authenticate",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum HandshakeType {
    #[serde(rename = "secure_hello")]
    Hello,
    #[serde(rename = "secure_accept")]
    Accept,
    #[serde(rename = "secure_reject")]
    Reject,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HandshakeMessage {
    #[serde(rename = "type")]
    pub kind: HandshakeType,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<Mode>,
    #[serde(rename = "deviceID", skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nonce: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proof: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl HandshakeMessage {
    fn empty(kind: HandshakeType) -> Self {
        Self { kind, mode: None, device_id: None, key: None, nonce: None, proof: None, error: None }
    }
    pub fn parse(body: &[u8]) -> Option<Self> {
        serde_json::from_slice(body).ok()
    }
    pub fn encode(&self) -> Vec<u8> {
        serde_json::to_vec(self).unwrap_or_default()
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum SecureError {
    /// `authenticate` for a device this host has no secret for: the client must pair again.
    UnknownDevice,
    /// A missing or malformed field.
    Malformed,
    /// The host's proof did not verify: it does not hold the secret.
    HostNotAuthenticated,
    /// A sealed frame did not open (tampered, dropped, replayed or reordered).
    Integrity,
}

/// The three keys derived for one connection.
pub struct Schedule {
    pub client_to_host: [u8; 32],
    pub host_to_client: [u8; 32],
    pub confirm: [u8; 32],
}

/// The key schedule, byte for byte as `SecureChannel.schedule` in the Swift package.
pub fn schedule(
    mode: Mode, device_id: Option<&str>, secret: Option<&[u8; 32]>, agreement: &[u8; 32],
    client_key: &[u8], client_nonce: &[u8], host_key: &[u8], host_nonce: &[u8],
) -> Schedule {
    let id = device_id.unwrap_or("").as_bytes();
    let mut transcript = Vec::with_capacity(256);
    transcript.extend_from_slice(LABEL);
    transcript.extend_from_slice(mode.as_str().as_bytes());
    transcript.extend_from_slice(&(id.len() as u32).to_be_bytes());
    transcript.extend_from_slice(id);
    transcript.extend_from_slice(client_key);
    transcript.extend_from_slice(client_nonce);
    transcript.extend_from_slice(host_key);
    transcript.extend_from_slice(host_nonce);

    let mut ikm = agreement.to_vec();
    if let Some(secret) = secret {
        ikm.extend_from_slice(secret);
    }
    let salt = Sha256::digest(&transcript);
    let mut info = LABEL.to_vec();
    info.extend_from_slice(b" keys");
    let mut okm = [0u8; 96];
    Hkdf::<Sha256>::new(Some(&salt), &ikm).expand(&info, &mut okm).expect("96 bytes is a valid HKDF length");
    let mut s = Schedule { client_to_host: [0; 32], host_to_client: [0; 32], confirm: [0; 32] };
    s.client_to_host.copy_from_slice(&okm[0..32]);
    s.host_to_client.copy_from_slice(&okm[32..64]);
    s.confirm.copy_from_slice(&okm[64..96]);
    s
}

fn proof(confirm: &[u8; 32]) -> [u8; 32] {
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(confirm).expect("any key length works");
    mac.update(LABEL);
    mac.update(b" host");
    mac.finalize().into_bytes().into()
}

/// AES-256-GCM for one direction. The nonce is four zero bytes and a big-endian u64 frame
/// counter that starts at 0 and is never sent.
pub struct FrameCipher {
    cipher: Aes256Gcm,
    counter: u64,
}

impl FrameCipher {
    pub fn new(key: &[u8; 32]) -> Self {
        Self { cipher: Aes256Gcm::new(key.into()), counter: 0 }
    }

    fn next_nonce(&mut self) -> [u8; 12] {
        let mut n = [0u8; 12];
        n[4..].copy_from_slice(&self.counter.to_be_bytes());
        self.counter += 1;
        n
    }

    /// Ciphertext followed by the 16-byte tag.
    pub fn seal(&mut self, plaintext: &[u8]) -> Vec<u8> {
        let nonce = self.next_nonce();
        self.cipher
            .encrypt(Nonce::from_slice(&nonce), Payload { msg: plaintext, aad: &[] })
            .expect("AES-GCM sealing does not fail for in-memory input")
    }

    pub fn open(&mut self, sealed: &[u8]) -> Result<Vec<u8>, SecureError> {
        if sealed.len() < TAG_LEN {
            return Err(SecureError::Integrity);
        }
        let nonce = self.next_nonce();
        self.cipher
            .decrypt(Nonce::from_slice(&nonce), Payload { msg: sealed, aad: &[] })
            .map_err(|_| SecureError::Integrity)
    }
}

/// The two directions of an established connection, from one side's point of view.
pub struct Keys {
    pub sending: FrameCipher,
    pub receiving: FrameCipher,
    pub mode: Mode,
    /// The device whose secret keyed the connection (`authenticate` only). A host must refuse
    /// an `auth_request` for any other device on this connection.
    pub device_id: Option<String>,
}

fn decode32(s: Option<&String>) -> Result<[u8; 32], SecureError> {
    let bytes = B64.decode(s.ok_or(SecureError::Malformed)?).map_err(|_| SecureError::Malformed)?;
    bytes.try_into().map_err(|_| SecureError::Malformed)
}

fn random32() -> [u8; 32] {
    let mut b = [0u8; 32];
    OsRng.fill_bytes(&mut b);
    b
}

/// Host side: answers a `secure_hello`. `stored_secret` finds a paired device's secret.
/// On success the reply goes out in the clear, then every frame is sealed with the keys.
pub fn host_accept(
    hello: &HandshakeMessage,
    stored_secret: impl Fn(&str) -> Option<[u8; 32]>,
) -> Result<(HandshakeMessage, Keys), (HandshakeMessage, SecureError)> {
    let reject = |e: SecureError| {
        let mut r = HandshakeMessage::empty(HandshakeType::Reject);
        if e == SecureError::UnknownDevice {
            r.error = Some(UNKNOWN_DEVICE.into());
        }
        (r, e)
    };
    if hello.kind != HandshakeType::Hello {
        return Err(reject(SecureError::Malformed));
    }
    let mode = hello.mode.ok_or_else(|| reject(SecureError::Malformed))?;
    let client_key = decode32(hello.key.as_ref()).map_err(reject)?;
    let client_nonce = decode32(hello.nonce.as_ref()).map_err(reject)?;
    let (device_id, secret) = match mode {
        Mode::Pair => (None, None),
        Mode::Authenticate => {
            let id = hello.device_id.clone().ok_or_else(|| reject(SecureError::Malformed))?;
            let secret = stored_secret(&id).ok_or_else(|| reject(SecureError::UnknownDevice))?;
            (Some(id), Some(secret))
        }
    };
    let ephemeral = StaticSecret::from(random32());
    let host_key = PublicKey::from(&ephemeral);
    let host_nonce = random32();
    let agreement = ephemeral.diffie_hellman(&PublicKey::from(client_key)).to_bytes();
    let s = schedule(mode, device_id.as_deref(), secret.as_ref(), &agreement, &client_key, &client_nonce, host_key.as_bytes(), &host_nonce);
    let mut reply = HandshakeMessage::empty(HandshakeType::Accept);
    reply.key = Some(B64.encode(host_key.as_bytes()));
    reply.nonce = Some(B64.encode(host_nonce));
    reply.proof = Some(B64.encode(proof(&s.confirm)));
    Ok((reply, Keys { sending: FrameCipher::new(&s.host_to_client), receiving: FrameCipher::new(&s.client_to_host), mode, device_id }))
}

/// Client side, for tests and the fake phone: builds `secure_hello`, then checks the reply.
pub struct Client {
    mode: Mode,
    device_id: Option<String>,
    secret: Option<[u8; 32]>,
    ephemeral: StaticSecret,
    nonce: [u8; 32],
}

impl Client {
    pub fn pair() -> Self {
        Self { mode: Mode::Pair, device_id: None, secret: None, ephemeral: StaticSecret::from(random32()), nonce: random32() }
    }

    pub fn authenticate(device_id: &str, secret: [u8; 32]) -> Self {
        Self { mode: Mode::Authenticate, device_id: Some(device_id.into()), secret: Some(secret), ephemeral: StaticSecret::from(random32()), nonce: random32() }
    }

    pub fn hello(&self) -> HandshakeMessage {
        let mut m = HandshakeMessage::empty(HandshakeType::Hello);
        m.mode = Some(self.mode);
        m.device_id = self.device_id.clone();
        m.key = Some(B64.encode(PublicKey::from(&self.ephemeral).as_bytes()));
        m.nonce = Some(B64.encode(self.nonce));
        m
    }

    pub fn finish(self, reply: &HandshakeMessage) -> Result<Keys, SecureError> {
        if reply.kind == HandshakeType::Reject {
            return Err(if reply.error.as_deref() == Some(UNKNOWN_DEVICE) { SecureError::UnknownDevice } else { SecureError::Malformed });
        }
        let host_key = decode32(reply.key.as_ref())?;
        let host_nonce = decode32(reply.nonce.as_ref())?;
        let their_proof = B64.decode(reply.proof.as_ref().ok_or(SecureError::Malformed)?).map_err(|_| SecureError::Malformed)?;
        let client_key = PublicKey::from(&self.ephemeral);
        let agreement = self.ephemeral.diffie_hellman(&PublicKey::from(host_key)).to_bytes();
        let s = schedule(self.mode, self.device_id.as_deref(), self.secret.as_ref(), &agreement, client_key.as_bytes(), &self.nonce, &host_key, &host_nonce);
        use subtle::ConstantTimeEq;
        if proof(&s.confirm).ct_eq(&their_proof).unwrap_u8() != 1 {
            return Err(SecureError::HostNotAuthenticated);
        }
        Ok(Keys { sending: FrameCipher::new(&s.client_to_host), receiving: FrameCipher::new(&s.host_to_client), mode: self.mode, device_id: self.device_id })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Same inputs and expected bytes as `SecureChannelTests.testKeySchedulePinned`.
    #[test]
    fn key_schedule_matches_the_swift_package() {
        let client = StaticSecret::from([1u8; 32]);
        let host = StaticSecret::from([2u8; 32]);
        let agreement = client.diffie_hellman(&PublicKey::from(&host)).to_bytes();
        let s = schedule(
            Mode::Authenticate, Some("phone-1"), Some(&[0x42; 32]), &agreement,
            PublicKey::from(&client).as_bytes(), &[3; 32], PublicKey::from(&host).as_bytes(), &[4; 32],
        );
        assert_eq!(hex::encode(s.client_to_host), "666c36fb4546f7f7b583a53fa1fb337c529eaf66bc1f7aedbe5f4f00966189ee");
        assert_eq!(hex::encode(s.host_to_client), "9bfd722397ece61f1ed3a12183e9065d7526eb54b7ef4571ef082b0fa6707cea");
        assert_eq!(hex::encode(s.confirm), "1e198e8ae6ac532373002a3a5ee3097fedc31b1a8b7d16b999c49274869d0946");
        let mut cipher = FrameCipher::new(&s.client_to_host);
        assert_eq!(hex::encode(cipher.seal(b"phoros")), "d2ccd69a0f05681f92a2d4f3086058e6107d07829553");
    }

    #[test]
    fn authenticated_handshake_and_sealed_frames_both_ways() {
        let secret = [7u8; 32];
        let client = Client::authenticate("dev", secret);
        let hello = HandshakeMessage::parse(&client.hello().encode()).unwrap();
        let (reply, mut host) = host_accept(&hello, |id| (id == "dev").then_some(secret)).unwrap();
        let mut phone = client.finish(&HandshakeMessage::parse(&reply.encode()).unwrap()).unwrap();
        assert_eq!(host.device_id.as_deref(), Some("dev"));
        for i in 0..3u8 {
            let up = phone.sending.seal(&[i; 5]);
            assert_eq!(host.receiving.open(&up).unwrap(), vec![i; 5]);
            let down = host.sending.seal(b"frame");
            assert_eq!(phone.receiving.open(&down).unwrap(), b"frame");
        }
    }

    #[test]
    fn unknown_device_wrong_secret_and_replay_are_refused() {
        let client = Client::authenticate("ghost", [1; 32]);
        let (reply, err) = host_accept(&client.hello(), |_| None).err().unwrap();
        assert_eq!(err, SecureError::UnknownDevice);
        assert_eq!(reply.error.as_deref(), Some(UNKNOWN_DEVICE));

        // A host with a different secret cannot prove itself.
        let client = Client::authenticate("dev", [1; 32]);
        let (reply, _) = host_accept(&client.hello(), |_| Some([2; 32])).unwrap();
        assert_eq!(client.finish(&reply).err(), Some(SecureError::HostNotAuthenticated));

        // A replayed frame does not open: the counter has moved on.
        let client = Client::pair();
        let (reply, mut host) = host_accept(&client.hello(), |_| None).unwrap();
        let mut phone = client.finish(&reply).unwrap();
        let sealed = phone.sending.seal(b"once");
        assert!(host.receiving.open(&sealed).is_ok());
        assert_eq!(host.receiving.open(&sealed), Err(SecureError::Integrity));
    }
}
