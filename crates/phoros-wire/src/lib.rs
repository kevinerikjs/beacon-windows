//! The Phoros wire protocol (version 1) in Rust, written from `phoros/docs/wire-format.md`
//! and `phoros/docs/session.md`. Platform independent: Beacon for Windows builds on it, and
//! its tests run on any machine.
//!
//! - [`framing`]: the 4-byte length prefix, with a size limit checked before allocating.
//! - [`packet`]: the 10-byte packet header, video and audio headers, controller reports.
//! - [`message`]: the JSON pairing and control messages.
//! - [`secure`]: the `phoros-secure/1` handshake and AES-256-GCM frame sealing.
//! - [`pairing`]: the host side of pairing (six-digit code) and authentication.

pub mod framing;
pub mod message;
pub mod packet;
pub mod pairing;
pub mod secure;

/// Protocol version this crate speaks.
pub const PROTOCOL_VERSION: u32 = 1;

/// TCP port Beacon listens on.
pub const DEFAULT_PORT: u16 = 7979;

/// Bonjour service type Beam browses for.
pub const SERVICE_TYPE: &str = "_beam._tcp";
