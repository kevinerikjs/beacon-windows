# Beacon for Windows

The Windows half of Beam: streams a Windows PC's screen and sound to Beam on iPhone, iPad and
Apple TV, and plays taps, keys and a game controller back on the PC. It speaks the Phoros wire
protocol, so the Beam app connects to it like it connects to Beacon for Mac.

Status: in development (BEAM-151, part of Beam 4.0 / BEAM-146).

## Layout

- `crates/phoros-wire`: the Phoros protocol in Rust (framing, packets, messages, the
  `phoros-secure/1` channel, pairing and sign-in). Platform independent, tested on any machine,
  and pinned to the Swift package's test vectors.
- Windows app (coming): capture (Windows.Graphics.Capture), encode (Media Foundation),
  system audio (WASAPI loopback), input (SendInput), tray icon, MSIX package.

The UDP media transport comes from `phoros/Core/phoros-core` with its `rust-crypto` feature.

## Build

```
cargo test
```
