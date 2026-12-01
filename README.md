# Beacon for Windows

The Windows half of Beam. It streams a Windows PC's screen and sound to Beam on iPhone, iPad
and Apple TV, and plays taps, keys, phone buttons and a game controller back on the PC. It
speaks the Phoros wire protocol, so Beam connects to it the same way it connects to Beacon for
Mac.

Status: feature complete for 1.0, in testing (BEAM-151, part of Beam 4.0 / BEAM-146). Not
released, not packaged, not pushed.

## What it does (parity with Beacon for Mac)

| Area | Windows | How |
|---|---|---|
| Discovery | Bonjour `_beam._tcp`, TXT `enc=1` | `mdns-sd` crate (plain multicast DNS, no Apple software needed) |
| Pairing | six-digit code in a "Pair with Beam" window, `phoros-secure/1` after | X25519, HKDF-SHA256, AES-256-GCM |
| Paired devices | kept per Windows account, sealed with DPAPI | `%APPDATA%\Beacon\paired-devices.json` |
| Screen | whole monitor, any monitor, or one window | Windows.Graphics.Capture |
| Video | H.264 always, HEVC when the PC has a hardware HEVC encoder | Media Foundation (hardware MFT, else Microsoft's software H.264 MFT) |
| Quality | Beam's presets, Native (reports the monitor size), auto ladder, bitrate cap, pause/resume | |
| Transport | TCP, plus UDP (rtc2) with fallback to TCP after a 700 ms ack stall | `phoros-core` with `rust-crypto` |
| Sound | system sound, PCM or AAC-LC, whichever Beam asks for | WASAPI loopback, Media Foundation AAC |
| Input | taps, drags, scroll, keyboard, modifiers | SendInput. Beam's ⌘ is Ctrl, ⌃ is the Windows key, ⌥ is Alt; Beam shows "ctrl win alt" for a Windows computer |
| Viewport lock | Beam's crop is honored for capture and input | |
| Phone buttons | eight buttons, Beacon for Mac's Default layout to start | `%APPDATA%\Beacon\phone-buttons.json`, see below |
| Controller | Beam's controller as a virtual Xbox 360 pad | ViGEmBus driver (needs install, x64/real PC) |
| Tray | status, Start with Windows, Stream (whole screen or a window), Display, Paired devices (forget one or all), Edit phone buttons…, Open log, Quit | `Shell_NotifyIcon` |
| Hotkey | Ctrl+Alt+Shift+B streams the front window, or goes back to the whole screen | `RegisterHotKey` |
| Platform | tells Beam it is `"windows"` (Phoros 1.8.0 `hostPlatform`) so Beam shows a PC icon and Windows key names | |

Not verified yet (the ARM VM can't do them): ViGEmBus, hardware Media Foundation encoders and
HEVC. These wait for a real GPU PC (BEAM-82/83).

## Phone buttons

`%APPDATA%\Beacon\phone-buttons.json` holds up to eight buttons. The tray's "Edit phone
buttons…" opens it in Notepad. Beam picks up changes on its next connection. Each button has a
`label` and an SF Symbols `symbol` (the phone draws it), optional `"prominent": true`, and one
action:

```json
{"label": "New Tab", "symbol": "plus.square", "keys": "ctrl+t"}
{"label": "Play/Pause", "symbol": "playpause.fill", "media": "play_pause"}
{"label": "Search", "symbol": "magnifyingglass", "text": true, "prompt": "Search for…"}
{"label": "Hi", "symbol": "hand.wave", "steps": [{"keys": "win+r"}, {"wait_ms": 200}, {"text": "notepad"}, {"keys": "enter"}]}
{"label": "Keyboard", "symbol": "keyboard", "mode": "keyboard"}
{"label": "Right Click", "symbol": "cursorarrow.click.2", "mode": "click_right"}
{"label": "Ctrl", "symbol": "control", "modifier": "ctrl"}
```

Keys: `ctrl alt shift win` plus a key (`a`, `f5`, `left`, `enter`, `esc`, `tab`, `space`,
`backspace`, `delete`, `home`, `end`, `pageup`, `pagedown`). Media: `play_pause next previous
volume_up volume_down mute`. Modes: `keyboard click_left click_right click`. Modifiers: `ctrl
alt shift win`.

## Layout

- `crates/phoros-wire`: the Phoros protocol in Rust (framing, packets, messages,
  `phoros-secure/1`, pairing and sign-in). Platform independent, pinned to the Swift package's
  test vectors.
- `crates/beacon-host-core`: the host engine (sessions, pairing store trait, fan-out to several
  clients, control messages, UDP media through `phoros-core`). Platform independent.
- `apps/beacon`: the Windows app (capture, encode, sound, input, controller, tray, discovery).
- `apps/beacon-dev`: the host engine with synthetic frames for interop tests on any OS, plus
  `fake-phone` (a Rust Beam client) and `gcm-kat`.
- `tools/win-vm`: the Windows 11 ARM test VM recipe for the lab MacBook.

## Build

```
cargo test                                   # any OS: phoros-wire and host-core
cargo build --release -p beacon              # on Windows: target\release\beacon.exe
cargo build -p beacon --features dev-harness,openh264   # test build only
```

The UDP transport builds `../phoros/Core/phoros-core` (Phoros checkout next to this repo).

Features, test builds only, never in a release:
- `dev-harness`: pre-pairs the Phoros latency harness client (a published test secret) and
  writes the pairing code to `%APPDATA%\Beacon\pairing-code.txt`.
- `openh264`: software H.264 when Media Foundation has none.

Switches (environment variables): `BEACON_NO_UDP` (TCP only), `BEACON_NO_AUDIO`,
`BEACON_RTC_LOOPBACK`, `BEACON_TRACE_WIRE` (logs every packet header).

Log: `%APPDATA%\Beacon\beacon.log` (tray, "Open log").

## Test in the lab VM

From the lab MacBook: `ssh beaconwin`. The source is in `C:\src`, scripts in `C:\Users\beam`:
`run-beacon.ps1` starts Beacon in the signed-in desktop session (Windows.Graphics.Capture
doesn't work from an SSH session). `fake-phone` pairs and streams like Beam does, reading the
code with a shell command (a dev-harness build writes it to `pairing-code.txt`):
`FAKE_SECONDS=10 fake-phone <host>:7979 "<command that prints the code>" [preset]`.
`FAKE_WINDOWS=1` also lists windows and picks `FAKE_WINDOW_APP` (default Notepad).
