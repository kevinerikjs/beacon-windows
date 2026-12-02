# Beacon for Windows

The Windows half of Beam. It streams a Windows PC's screen and sound to Beam on iPhone, iPad
and Apple TV, and plays taps, keys, phone buttons and a game controller back on the PC. It
speaks the Phoros wire protocol, so Beam connects to it the same way it connects to Beacon for
Mac.

Status: feature complete for 2.0, in testing (BEAM-151, part of Beam 4.0 / BEAM-146). Not
released and not pushed; packaged for the Microsoft Store by `packaging/build-msix.ps1`.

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
| Phone controls | layouts of up to eight buttons (Default and Computer Use built in), macros recorded from the keyboard | Settings, Controls |
| Controller | Beam's controller as a virtual Xbox 360 pad | ViGEmBus driver (needs install, x64/real PC) |
| Tray menu | Beacon for Mac's menu: status and Stop Streaming, Streaming Display, Beam a Specific Window…, Paired Devices (unpair, pair another), Connect to Another Computer…, Preferences…, Check for Updates…, Quit. The icon gets a violet dot while streaming and an orange one in window mode | `Shell_NotifyIcon` |
| Windows | Settings (General, Controls, Display, Devices), pairing code, first-run welcome, window picker with live previews, Send Feedback | HTML pages in WebView2, see below |
| Hotkey | Ctrl+Alt+Shift+B (change it in Settings): in window mode back to the whole screen, otherwise the window picker, as on the Mac | `RegisterHotKey` |
| Cursor (BEAM-155) | in the picture for Beam, left out while every signed-in session is a Beacon viewer (which draws its own cursor), recomputed at each sign-in and session end | `GraphicsCaptureSession.IsCursorCaptureEnabled`, `cursor_in_capture` in host-core |
| Capture recovery (BEAM-151) | while a device is signed in, a capture that died or stalled is restarted on a new Direct3D device, back to the full screen when the window is gone, then a keyframe (Beacon for Mac's capture watchdog). See below | `capture_watchdog.rs` |
| Platform | tells Beam it is `"windows"` (Phoros 1.8.0 `hostPlatform`) so Beam shows a PC icon and Windows key names | |
| Desktop input (BEAM-155) | a Beacon viewer's physical keys (`keyEvent`, HID usages), `hover` and the middle button; keys a session holds are released when it ends | SendInput by scan code (`hid.rs`), `supportsDesktopInput` |

Not verified yet (the ARM VM can't do them): ViGEmBus (both pad types), hardware Media
Foundation encoders and HEVC. These wait for a real GPU PC (BEAM-82/83).

## Capture recovery (BEAM-151)

Beacon for Mac restarts its capture pipeline after 15 s without a frame. Windows.Graphics.Capture
sends nothing at all while the screen is still, and the encoder resends the last frame on a still
screen anyway (a keyframe at least every 2 s), so a dead capture shows as a frozen picture, not a
silent stream. The watchdog (`capture_watchdog.rs`, pure logic with tests; `App::watch_capture`
ticks it every second) reads the capture's own frame counter and restarts on evidence:

- no capture running (it failed to start, or a restart failed),
- the Direct3D device removed (`GetDeviceRemovedReason`, or DXGI device-removed errors in the
  frame handler), or 10 frame errors in a row,
- the capture item closed, the window gone, or the captured display no longer listed,
- a stall: no frame for 3 s, then a 160x90 GDI copy of the same screen area changed and still no
  frame within 2 s. A still screen never changes the GDI copy, so it never restarts. A window that
  is minimised, cloaked or covered gives no verdict.

A restart builds a new D3D device, capture item and session (the same window while it exists,
else the chosen display or the primary one), keeps the viewport lock, requests a keyframe, and
tells clients when the mode fell back to the full screen. Restarts back off (2, 4, 8, 16, 30 s)
until a frame arrives. Display mode changes need no restart: the frame pool follows the new size
and the encoder restarts at it. Logged as `capture watchdog:`, `capture recovery:` and
`capture recovered:`.

## Beacon as the viewer (BEAM-155)

Beacon for Windows also views and controls another computer running Beacon (Mac or Windows),
per `../BEACON-VIEWER.md`. Tray: "Connect to Another Computer…" (or `beacon.exe --connect`).

| Part | How |
|---|---|
| Find and pair | Bonjour `_beam._tcp` (not this PC), paired computers, a typed address (Tailscale too); the host's six-digit code typed in a sheet. Secrets in `%APPDATA%\Beacon\viewer-pairings.json` (DPAPI) under the viewer's own device id, apart from the host's pairings |
| Connect | `secure_hello`, `auth_request` with `clientKind: "beacon-windows"`, rtc2 accepted like Beam (frame acks on the realtime lane), TCP when rtc2 is refused or falls back |
| Video | Media Foundation H.264 (HEVC when Windows' HEVC extension is installed), DXVA through a D3D11 device manager when the decoder takes it, else software; NV12 drawn by Direct3D 11 (flip swap chain, BT.709 shader), letterboxed, resizable, F11 borderless full screen. When the connection ends the window turns black with "Disconnected" and the reason (drawn through the same swap chain) until it is closed |
| Sound | WASAPI shared mode, PCM or AAC-LC (Media Foundation's AAC decoder), 40 to 200 ms jitter buffer, mute |
| Input | while the window has focus: mouse hover/move/buttons with click counts/wheel in points, keys as `keyEvent` (a low-level keyboard hook takes Win, Alt+Tab, Ctrl+Esc). Ctrl+Alt+Shift releases input and opens the menu (quality, Send Keyboard Shortcuts, mute, full screen, disconnect); the title bar's menu has the same items. With Send Keyboard Shortcuts off, the Windows key and its shortcuts stay on this PC. The quality choice is kept for the next session, and Auto shows what it picked. The window ends a session after 20 s without a word from the host ("stopped answering") or 10 s without a frame ("The stream from … stopped."), like Beacon for Mac. A host without `supportsDesktopInput` gets Beam's pointer, keystroke and specialKey messages |
| Beam Anywhere | a paired computer that can't be reached directly (or has no address) goes through the relay when this PC has a running Beam Anywhere and the computer sent its `anywhereHost`: a pass from `POST /v1/pass` (this PC's hostID + hostKey and the viewer's device id, kept in memory until 5 minutes before it expires), `/v1/connect?host=` bridged to a loopback TCP connection so the encrypted session runs unchanged, rtc2 with the relay's ICE servers on the internet-facing interface. The window title says "Through Beam Anywhere". After any sign-in the viewer sends `anywhere_enable` when it has Beam Anywhere, so the computer registers with the relay (`viewer/relay.rs`) |
| Free tier | 30 minutes a day plus a 3-day first-stream trial, counted in `viewer-usage.dat` (DPAPI); `viewer_entitlement::is_unlocked()` lifts it with Beam Unlimited or a running Beam Anywhere (see Purchases below); "Unlock" opens beamscreen.app/buy |

Test hook (any build): `beacon.exe --view <host[:port]> [--code-file <path>] [--seconds N]
[--result <json>] [--preset P] [--no-rtc] [--anywhere] [--name N]` runs a viewer of its own beside the running Beacon,
pairs if needed (reading the code from the file once it is newer than the start), streams in a
real window and writes frames (TCP and rtc2), keyframes, decoded, presents, audio chunks and
frames played, rtc2 offered/connected/fell back, to the JSON. `--anywhere` skips the
address and goes through Beam Anywhere to the paired computer at that address (or `--name`). Log: `%APPDATA%\Beacon\viewer.log`.
Test builds (`dev-harness`) also read `BEACON_VIEWER_FREE_SECS` (the daily limit) and
`BEACON_VIEWER_NO_TRIAL`. `BEACON_VIEWER_SOFTWARE_DECODE` skips the GPU decoder.

### Purchases (BEAM-155 phase 3)

`purchases.rs` asks the Beam Anywhere server (`POST /v1/entitlements` with this PC's hostID and
hostKey plus the viewer's device id) at launch, when Settings opens, before a viewer session (up
to 3 s, then the cache) and every 4 hours. The answer is cached in `entitlements.bin` (DPAPI); a
cached Beam Unlimited holds for 30 days without a connection. Settings, General, "Beam Unlimited"
shows the status, takes a licence key (`POST /v1/licence/activate`), lists the devices sharing the
purchase with Remove (`POST /v1/link/remove`) and links to beamscreen.app/buy. After a sign-in,
purchases are linked in the background, at most once an hour per client: a phone or viewer that
signs in to this PC (`POST /v1/link` with its deviceID; 409 means nothing to share), and another
Beacon this PC's viewer signs in to (`target: host` with its `anywhereHost`). `BEAM_ANYWHERE_URL`
overrides the server. Test builds (`dev-harness`) run JavaScript in a page from
`%APPDATA%\Beacon\dev-eval.json` (`{"page": "settings", "open": true, "js": "..."}`, deleted once
run); a page answers with `beacon.send("devLog", {...})` into beacon.log.

## Windows and settings

Beacon's windows are HTML pages (`apps/beacon/ui/`) in Microsoft Edge WebView2, styled after
Beacon for Mac's SwiftUI windows, light and dark. They are built into beacon.exe and served
from `https://beacon.ui/`; nothing loads from the network. `web.rs` hosts them and passes
messages between a page (`chrome.webview.postMessage`) and the app (`ui.rs`). WebView2 ships
with Windows 11; `WebView2Loader.dll` must sit next to beacon.exe (`build.rs` puts it there,
see `apps/beacon/assets/webview2/README.md`).

- **General**: launch at login, the global hotkey and its shortcut, screen capture and
  controller driver status, Send Feedback, links, the AGPL notice.
- **Controls**: the active layout (New, Duplicate, Rename, Delete), controller passthrough and
  type (Xbox 360 or DualShock 4), each button's icon, label, large flag, order and action (key
  or shortcut with a recorder, media key, macro, ask for text, live keyboard, click, modifier),
  and the macro library with the macro editor (records keys with their timing, previews them
  on a keyboard).
- **Display**: the streamed display, where a stream starts (last used, full display or a
  window found again by app and title) and the default quality.
- **Devices**: paired devices with last-seen time, Unpair Selected, the Tailscale address.

Files in `%APPDATA%\Beacon`: `settings.json`, `phone-controls.json`, `paired-devices.json`
(DPAPI-sealed), `viewer-pairings.json` and `viewer-usage.dat` (the viewer, DPAPI), `beacon.log`. Starting Beacon again opens Settings in the running copy
(`--settings=controls|display|devices`, `--picker`).

Check for Updates reads `https://beamscreen.app/beacon-windows/latest.json`
(`{"version": "2.0.0", "url": "https://…"}`) in a build without a package. The Microsoft Store
build opens its own Store page instead (see below).

## Microsoft Store package

Beacon for Windows ships through the Microsoft Store only, as MSIX (Microsoft signs it).
`packaging/` holds the manifest (`AppxManifest.xml`), the logos (`Assets/`, made by
`make-assets.py` from Beam's 1024 px icon) and `build-msix.ps1`, which builds beacon.exe for x64
and arm64, packs one .msix per architecture plus a .msixbundle into `packaging\out`, and gets
makeappx, makepri and signtool from the Windows SDK or Microsoft's SDK BuildTools NuGet package.

```
.\packaging\build-msix.ps1 -TestSign -TrustTestCert   # a test package for this PC (admin for the trust step)
.\packaging\build-msix.ps1 -IdentityName <Package/Identity/Name> -Publisher "<Package/Identity/Publisher>" `
  -PublisherDisplayName "<PublisherDisplayName>" -DisplayName "<reserved app name>"   # for Partner Center
```

The values in angle brackets are on Partner Center's Product identity page once the app name is
reserved. Upload `Beacon_<version>.msixbundle` unsigned. Set `BEAM_FEEDBACK_SECRET` when building
a release so Send Feedback is marked verified (the same secret as Beacon for Mac's builds).
Add-AppxPackage fails over SSH (access denied): install from the desktop session, for example
through a scheduled task as the VM's README scripts do.

What the package changes (`apps/beacon/src/package.rs`, the same beacon.exe runs either way):
- Data lives in the package's `LocalState` folder instead of `%APPDATA%\Beacon`, and WebView2's
  profile in `LocalState\WebView2`. Uninstalling removes both.
- Launch at login is the manifest's StartupTask `BeaconStartup`, on from the first launch like
  Beacon for Mac's login item. Turned off in Task Manager's Startup apps, only the person can turn
  it back on, and Settings says so.
- Check for Updates opens Beacon's page in the Store (`ms-windows-store://pdp/?PFN=`); Beacon
  never downloads anything itself.
- Firewall: the manifest's `windows.firewallRules` adds inbound TCP 7979, UDP 7981-7990 (rtc2)
  and UDP 5353 (Bonjour) for beacon.exe on private and domain networks at install, so Windows
  doesn't ask. Tailscale marks its adapter private. Beam Anywhere and the viewer only make
  outgoing connections.
- Capabilities: `runFullTrust`, `internetClientServer`, `privateNetworkClientServer`,
  `graphicsCaptureProgrammatic` and `graphicsCaptureWithoutBorder` (no yellow border). SendInput,
  WASAPI loopback and ViGEmBus need no capability in a full-trust package.
- `WebView2Loader.dll` is inside the package next to beacon.exe. Everything else beacon.exe loads
  is part of Windows (checked with `llvm-objdump -p`).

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

The UDP transport builds `../phoros/Core/phoros-core` (Phoros checkout next to this repo). HEAD
needs phoros-core from Phoros 2 (`wt-phoros-18`, branch feat/BEAM-150-core-rust-crypto): the VM
has it in `C:\src\phoros`; on a Mac, build a copy with a `phoros` link to that worktree next to it.

Features, test builds only, never in a release:
- `dev-harness`: pre-pairs the Phoros latency harness client (a published test secret) and
  writes the pairing code to `%APPDATA%\Beacon\pairing-code.txt`. `%APPDATA%\Beacon\dev-capture.txt`
  with `stall` (frames dropped), `close` (the capture session closed) or `lost` (device reported
  lost) breaks the live capture once, for the capture recovery tests.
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
`FAKE_TIMELINE=1` prints frames, keyframes and kilobytes per second and capture mode changes: a
live screen shows ~30 frames a second, a frozen one only the host's resends (1 a second).
`FAKE_KEY_EVENTS=1` plays a viewer's desktop input: Win+R, `notepad`, a typed line with Shift chords, hover
moves, and a Shift left held for the host to release at session end.
