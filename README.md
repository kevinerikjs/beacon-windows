# Beacon for Windows

**The Windows half of Beam. Beacon sends your PC's screen and sound to your iPhone, iPad or Apple TV.**

Beacon lives in the system tray. It captures a monitor, or a single window, along with the PC's sound,
and streams it to the [Beam](https://apps.apple.com/us/app/beam-stream-your-screen/id6760154962) app.
At home that happens over your own Wi-Fi. Away from home it can go over your own Tailscale network, or
through Beam Anywhere. There is no Beam account.

### Get Beacon from the [Microsoft Store](https://beamscreen.app/download)

Free, and the Store keeps it up to date. Pair it with
**[Beam on the App Store](https://apps.apple.com/us/app/beam-stream-your-screen/id6760154962)** and you'll
be watching your PC on your phone in a couple of minutes.

Beacon for Windows is version 2.0, the same version as Beacon for Mac 2.0, with the same features. Beam
connects to either one the same way.

## What it's for

Windows has no way to show your PC on an iPhone or iPad. Apple devices don't take Miracast, and Phone
Link goes the other way (your phone on your PC). Beacon and Beam fill that gap.

People use it to watch a render or a download from the couch, finish a film in bed, follow a livestream
from the kitchen, answer a dialog on a PC in another room, or play PC games with a controller.

## What Beacon does

- **Streams a whole monitor or one window.** Choose from the phone, or use **Beam a Specific Window…** in
  the tray menu. A global shortcut (Ctrl+Alt+Shift+B unless you change it) switches window mode on and
  off from anywhere, and Beacon can start every stream on a window you pick (Settings, Display).
- **Picks the monitor.** If you have more than one screen, choose which one to stream.
- **Sends sound.** The PC's sound goes with the picture, or not at all if you turn audio off in Beam.
- **Matches the quality you ask for.** Beam's quality presets, from 360p up to your monitor's native
  resolution, at 30 or 60 fps. Beacon tells Beam the largest size your monitor can produce, so Beam only
  offers sizes that make sense. Video is H.264, or HEVC when your PC has a hardware HEVC encoder.
- **Takes input from the phone.** Taps, drags and scrolling from Beam's click mode. Keys and text from
  Beam's live keyboard, including modifiers. Beam's ⌘ is Ctrl on Windows, ⌃ is the Windows key and ⌥ is
  Alt, and Beam shows the keys as ctrl, win and alt when it's connected to a PC.
- **Lets you design the phone's button bar.** In Settings, Controls, build a bar of up to eight buttons:
  keys, shortcuts, media keys, recorded macros, a text box, the keyboard and click. Two layouts come
  built in.
- **Turns the phone's controller into a PC gamepad.** A controller paired with the iPhone or iPad shows up
  on the PC as an Xbox 360 controller, or as a DualShock 4 if you change it in Settings, Controls. This
  needs the free [ViGEmBus](https://github.com/nefarius/ViGEmBus/releases/latest) driver, and Settings
  links to it.
- **Works away from home.** If Tailscale runs on the PC, Beacon tells the phone its Tailscale address,
  so Beam (with Beam Unlimited) can reach it from anywhere. With Beam Anywhere, an optional
  subscription, Beam reaches the PC from any network without Tailscale.
- **Views another computer too.** **Connect to Another Computer…** in the tray menu opens a Mac or PC
  running Beacon in a window on this PC, with its sound, keyboard and mouse.

What it doesn't do: Beacon doesn't make the phone an extra display, and it doesn't move files or sync the
clipboard between the phone and the PC.

Guides: [setup guide](https://beamscreen.app/guide/windows-pc-to-iphone) ·
[streaming away from home](https://beamscreen.app/guide/remote-streaming-tailscale) ·
[games with a controller](https://beamscreen.app/guide/controller-passthrough)

> **Why the source is public.** Beacon records your screen and your audio. That's a lot of trust to ask
> of any app, so the code is here for you to check. To use it, get it from the Microsoft Store. It's the
> same app, signed by Microsoft, and the Store keeps it up to date.

---

## How it works

| | |
| --- | --- |
| **Capture** | Windows.Graphics.Capture for a monitor or a window, WASAPI loopback for the sound |
| **Encode** | Media Foundation: H.264 always, HEVC when the PC has a hardware HEVC encoder (hardware encoder first, else Microsoft's software H.264). Audio as AAC-LC or PCM, whichever Beam asks for |
| **Discovery** | Bonjour (plain multicast DNS through the `mdns-sd` crate, no Apple software needed), advertising `_beam._tcp` |
| **Control connection** | TCP, encrypted with keys from the pairing secret (X25519, HKDF-SHA256 and AES-256-GCM): pairing, sign-in, settings, phone input |
| **Media** | The UDP peer transport (ICE, DTLS, SRTP) from [Phoros](https://github.com/kevinerikjs/phoros), with pure Rust crypto on Windows. If it stalls mid-stream, Beacon moves the stream to the TCP connection by itself |
| **Pairing** | Beam asks to pair, Beacon shows a 6-digit code, you type it on the phone. Pairing secrets are kept per Windows account, sealed with DPAPI |
| **Input** | Taps, keys and text are replayed with `SendInput` |
| **Controller** | A virtual Xbox 360 or DualShock 4 pad through the ViGEmBus driver, fed by the phone's controller reports |
| **Windows** | Settings, the pairing code, the first-run welcome and the window picker are HTML pages in Microsoft Edge WebView2, built into beacon.exe. Nothing loads from the network |
| **Idle cost** | Close to nothing when you're not streaming, just a Bonjour listener |

### In detail

| Area | Windows | How |
|---|---|---|
| Discovery | Bonjour `_beam._tcp`, TXT `enc=1` | `mdns-sd` crate |
| Pairing | six-digit code in a "Pair with Beam" window, `phoros-secure/1` after | X25519, HKDF-SHA256, AES-256-GCM |
| Paired devices | kept per Windows account, sealed with DPAPI | `paired-devices.json` in Beacon's data folder |
| Screen | whole monitor, any monitor, or one window | Windows.Graphics.Capture |
| Video | H.264 always, HEVC when the PC has a hardware HEVC encoder | Media Foundation (hardware MFT, else Microsoft's software H.264 MFT) |
| Quality | Beam's presets, Native (reports the monitor size), auto ladder, bitrate cap, pause and resume | |
| Transport | TCP, plus UDP (rtc2) with fallback to TCP after a 700 ms ack stall | `phoros-core` with `rust-crypto` |
| Sound | system sound, PCM or AAC-LC, whichever Beam asks for | WASAPI loopback, Media Foundation AAC |
| Input | taps, drags, scroll, keyboard, modifiers | SendInput. Beam's ⌘ is Ctrl, ⌃ is the Windows key, ⌥ is Alt |
| Viewport lock | Beam's crop is honored for capture and input | |
| Phone controls | layouts of up to eight buttons (Default and Computer Use built in), macros recorded from the keyboard | Settings, Controls |
| Controller | Beam's controller as a virtual Xbox 360 pad or DualShock 4 | ViGEmBus driver |
| Tray menu | status and Stop Streaming, Streaming Display, Beam a Specific Window…, Paired Devices (unpair, pair another), Connect to Another Computer…, Preferences… (opens Settings), Check for Updates…, Quit Beacon. The icon gets a violet dot while streaming and an orange one in window mode | `Shell_NotifyIcon` |
| Windows | Settings (General, Controls, Display, Devices), pairing code, first-run welcome, window picker with live previews, Send Feedback | HTML pages in WebView2, see below |
| Hotkey | Ctrl+Alt+Shift+B (change it in Settings): in window mode back to the whole screen, otherwise the window picker | `RegisterHotKey` |
| Cursor | in the picture for Beam, left out while every signed-in session is a Beacon viewer (which draws its own cursor), recomputed at each sign-in and session end | `GraphicsCaptureSession.IsCursorCaptureEnabled`, `cursor_in_capture` in host-core |
| Capture recovery | while a device is signed in, a capture that died or stalled is restarted on a new Direct3D device, back to the full screen when the window is gone, then a keyframe. See below | `capture_watchdog.rs` |
| Platform | tells Beam it is `"windows"` (Phoros 1.8.0 `hostPlatform`) so Beam shows a PC icon and Windows key names | |
| Desktop input | a Beacon viewer's physical keys (`keyEvent`, HID usages), `hover` and the middle button. Keys a session holds are released when it ends | SendInput by scan code (`hid.rs`), `supportsDesktopInput` |

## Privacy

On your own Wi-Fi, or over your own Tailscale network, your screen goes straight from your PC to your
phone and never goes to a server. Beacon has no analytics and no account system. With Beam Anywhere, a
relay server passes the stream along when the phone can't reach the PC directly, and it only ever
handles encrypted data it can't read.

Beacon makes these outside requests:

- **Send Feedback** in Settings sends what you write to `beamscreen.app/api/feedback`.
- **Purchases and Beam Anywhere.** Beacon asks `anywhere.beamscreen.app` whether this PC holds Beam
  Unlimited or Beam Anywhere, at launch, when Settings opens and every few hours, using a random id
  Beacon makes for this PC. It also tells that server which devices you've paired, so one purchase
  covers them. A Beam Anywhere connection goes through the same server.
- **Check for Updates** opens Beacon's page in the Microsoft Store. A build from source without a package
  reads `beamscreen.app/beacon-windows/latest.json` instead.

**Encryption.** Everything Beacon and Beam send each other is encrypted end to end, using the secret your
two devices agree on when you pair: the picture, the sound, and every click and key press. Beacon for
Windows only accepts encrypted connections, so it needs Beam 3.6 or later. See [SECURITY.md](./SECURITY.md).

## Dependencies

Beacon is written in Rust. Its main dependencies are all under licenses compatible with the AGPL
(MIT, Apache-2.0 or BSD):

| Crate | Why |
| --- | --- |
| [Phoros](https://github.com/kevinerikjs/phoros) (`phoros-core`) | The UDP media transport Beacon shares with Beam and Beacon for Mac. Pinned to a matching version, because apps that ship on different days must not drift apart on a shared protocol |
| [windows](https://github.com/microsoft/windows-rs) | Windows.Graphics.Capture, Direct3D 11, Media Foundation, WASAPI, SendInput, the tray |
| [webview2-com](https://github.com/wravery/webview2-rs) | Beacon's windows, as HTML in WebView2 |
| [mdns-sd](https://github.com/keepsimple1/mdns-sd) | Bonjour discovery |
| [vigem-client](https://github.com/CasualX/vigem-client) | The virtual controller, through the ViGEmBus driver |
| [tungstenite](https://github.com/snapview/tungstenite-rs) | Beam Anywhere's WebSocket connection, with TLS through Windows |

The Phoros wire protocol itself (framing, packets, messages, `phoros-secure/1`, pairing and sign-in) is
reimplemented in Rust in `crates/phoros-wire`, pinned to the Swift package's test vectors.

## Requirements

- Windows 11, on an x64 or Arm PC
- Microsoft Edge WebView2, which comes with Windows 11
- The free [ViGEmBus](https://github.com/nefarius/ViGEmBus/releases/latest) driver, only if you want
  controller passthrough
- An iPhone, iPad or Apple TV running Beam 3.6 or later, on the same network or on your Tailscale network

## Building from source

You don't need to build Beacon to use it. The [Microsoft Store](https://beamscreen.app/download) is the
easy way. If you want to read or change the code, you need [Rust](https://rustup.rs) with the MSVC
toolchain (the Visual Studio Build Tools).

Beacon builds against [Phoros](https://github.com/kevinerikjs/phoros), and `Cargo.toml` expects it in a
folder called `phoros` next to this repo, at the matching version:

```
git clone https://github.com/kevinerikjs/phoros.git
git -C phoros checkout 1.8.0
git clone https://github.com/kevinerikjs/beacon-windows.git
cd beacon-windows
cargo build --release -p beacon        # on Windows: target\release\beacon.exe
```

Other useful commands:

```
cargo test                                               # any OS: phoros-wire and host-core
cargo build -p beacon --features dev-harness,openh264    # a test build, never for release
```

Run `target\release\beacon.exe`. Beacon appears in the system tray.

> Screen capture, hardware encoding and the controller driver need a real PC, so test on Windows with a
> real iPhone, iPad or Apple TV running Beam at the other end.

Features, test builds only, never in a release:
- `dev-harness`: pre-pairs the Phoros latency harness client (a published test secret) and writes the
  pairing code to `pairing-code.txt` in Beacon's data folder. A `dev-capture.txt` there with `stall`
  (frames dropped), `close` (the capture session closed) or `lost` (device reported lost) breaks the
  live capture once, for the capture recovery tests.
- `openh264`: software H.264 when Media Foundation has none.

Switches (environment variables): `BEACON_NO_UDP` (TCP only), `BEACON_NO_AUDIO`,
`BEACON_RTC_LOOPBACK`, `BEACON_TRACE_WIRE` (logs every packet header).

Log: `beacon.log` in Beacon's data folder (Settings, General, Log Files).

### Testing with fake-phone

`apps/beacon-dev` includes `fake-phone`, a Beam client in Rust that pairs and streams like Beam does. It
reads the pairing code by running a command you give it (a `dev-harness` build writes the code to
`pairing-code.txt`):

```
FAKE_SECONDS=10 fake-phone <host>:7979 "<command that prints the code>" [preset]
```

- `FAKE_WINDOWS=1` also lists windows and picks `FAKE_WINDOW_APP` (Notepad unless you set it).
- `FAKE_TIMELINE=1` prints frames, keyframes and kilobytes per second and capture mode changes. A live
  screen shows about 30 frames a second, a frozen one only the host's resends (1 a second).
- `FAKE_KEY_EVENTS=1` plays a viewer's desktop input: Win+R, `notepad`, a typed line with Shift chords,
  hover moves, and a Shift left held for the host to release at session end.

Start Beacon in the signed-in desktop session, not from an SSH session: Windows.Graphics.Capture doesn't
work there.

## Capture recovery

Beacon for Mac restarts its capture pipeline after 15 s without a frame. Windows.Graphics.Capture
sends nothing at all while the screen is still, and the encoder resends the last frame on a still
screen anyway (a keyframe at least every 2 s), so a dead capture shows as a frozen picture, not a
silent stream. The watchdog (`capture_watchdog.rs`, pure logic with tests, ticked every second by
`App::watch_capture`) reads the capture's own frame counter and restarts on evidence:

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

## Beacon as the viewer

Beacon for Windows also views and controls another computer running Beacon (Mac or Windows).
Tray: "Connect to Another Computer…" (or `beacon.exe --connect`).

| Part | How |
|---|---|
| Find and pair | Bonjour `_beam._tcp` (not this PC), paired computers, a typed address (Tailscale too). The host's six-digit code is typed in a sheet. Secrets live in `viewer-pairings.json` (DPAPI) under the viewer's own device id, apart from the host's pairings |
| Connect | `secure_hello`, `auth_request` with `clientKind: "beacon-windows"`, rtc2 accepted like Beam (frame acks on the realtime lane), TCP when rtc2 is refused or falls back |
| Video | Media Foundation H.264 (HEVC when Windows' HEVC extension is installed), DXVA through a D3D11 device manager when the decoder takes it, else software. NV12 drawn by Direct3D 11 (flip swap chain, BT.709 shader), letterboxed, resizable, F11 borderless full screen. When the connection ends the window turns black with "Disconnected" and the reason (drawn through the same swap chain) until it is closed |
| Sound | WASAPI shared mode, PCM or AAC-LC (Media Foundation's AAC decoder), 40 to 200 ms jitter buffer, mute |
| Input | while the window has focus: mouse hover, move, buttons with click counts and wheel in points, keys as `keyEvent` (a low-level keyboard hook takes Win, Alt+Tab, Ctrl+Esc). Ctrl+Alt+Shift releases input and opens the menu (quality, Send Keyboard Shortcuts, mute, full screen, disconnect), and the title bar's menu has the same items. With Send Keyboard Shortcuts off, the Windows key and its shortcuts stay on this PC. The quality choice is kept for the next session, and Auto shows what it picked. The window ends a session after 20 s without a word from the host ("stopped answering") or 10 s without a frame ("The stream from … stopped."), like Beacon for Mac. A host without `supportsDesktopInput` gets Beam's pointer, keystroke and specialKey messages |
| Beam Anywhere | a paired computer that can't be reached directly (or has no address) goes through the relay when this PC has a running Beam Anywhere and the computer sent its `anywhereHost`: a pass from `POST /v1/pass` (this PC's hostID and hostKey and the viewer's device id, kept in memory until 5 minutes before it expires), `/v1/connect?host=` bridged to a loopback TCP connection so the encrypted session runs unchanged, rtc2 with the relay's ICE servers on the internet-facing interface. The window title says "Through Beam Anywhere". After any sign-in the viewer sends `anywhere_enable` when it has Beam Anywhere, so the computer registers with the relay (`viewer/relay.rs`) |
| Free tier | 30 minutes a day plus a 3-day first-stream trial, counted in `viewer-usage.dat` (DPAPI). `viewer_entitlement::is_unlocked()` lifts it with Beam Unlimited or a running Beam Anywhere (see Purchases below). "Unlock" opens beamscreen.app/buy |

Test hook (any build): `beacon.exe --view <host[:port]> [--code-file <path>] [--seconds N]
[--result <json>] [--preset P] [--no-rtc] [--anywhere] [--name N]` runs a viewer of its own beside the
running Beacon, pairs if needed (reading the code from the file once it is newer than the start),
streams in a real window and writes frames (TCP and rtc2), keyframes, decoded, presents, audio chunks
and frames played, rtc2 offered, connected and fell back, to the JSON. `--anywhere` skips the address
and goes through Beam Anywhere to the paired computer at that address (or `--name`). Log: `viewer.log`
in Beacon's data folder. Test builds (`dev-harness`) also read `BEACON_VIEWER_FREE_SECS` (the daily
limit) and `BEACON_VIEWER_NO_TRIAL`. `BEACON_VIEWER_SOFTWARE_DECODE` skips the GPU decoder.

### Purchases

`purchases.rs` asks the Beam Anywhere server (`POST /v1/entitlements` with this PC's hostID and
hostKey plus the viewer's device id) at launch, when Settings opens, before a viewer session (up
to 3 s, then the cache) and every 4 hours. The answer is cached in `entitlements.bin` (DPAPI). A
cached Beam Unlimited holds for 30 days without a connection. Settings, General, "Beam Unlimited"
shows the status, takes a licence key (`POST /v1/licence/activate`), lists the devices sharing the
purchase with Remove (`POST /v1/link/remove`) and links to beamscreen.app/buy. After a sign-in,
purchases are linked in the background, at most once an hour per client: a phone or viewer that
signs in to this PC (`POST /v1/link` with its deviceID, where 409 means nothing to share), and
another Beacon this PC's viewer signs in to (`target: host` with its `anywhereHost`).
`BEAM_ANYWHERE_URL` overrides the server. Test builds (`dev-harness`) run JavaScript in a page from
`dev-eval.json` in Beacon's data folder (`{"page": "settings", "open": true, "js": "..."}`, deleted
once run), and a page answers with `beacon.send("devLog", {...})` into beacon.log.

## Windows and settings

Beacon's windows are HTML pages (`apps/beacon/ui/`) in Microsoft Edge WebView2, styled after
Beacon for Mac's SwiftUI windows, light and dark. They are built into beacon.exe and served
from `https://beacon.ui/`. Nothing loads from the network. `web.rs` hosts them and passes
messages between a page (`chrome.webview.postMessage`) and the app (`ui.rs`). WebView2 ships
with Windows 11. `WebView2Loader.dll` must sit next to beacon.exe (`build.rs` puts it there,
see `apps/beacon/assets/webview2/README.md`).

- **General**: launch at login, the global hotkey and its shortcut, screen capture and
  controller driver status, Beam Unlimited, Send Feedback, links, the AGPL notice.
- **Controls**: the active layout (New, Duplicate, Rename, Delete), controller passthrough and
  type (Xbox 360 or DualShock 4), each button's icon, label, large flag, order and action (key
  or shortcut with a recorder, media key, macro, ask for text, live keyboard, click, modifier),
  and the macro library with the macro editor (records keys with their timing, previews them
  on a keyboard).
- **Display**: the streamed display, where a stream starts (last used, full display or a
  window found again by app and title) and the default quality.
- **Devices**: paired devices with last-seen time, Unpair Selected, the Tailscale address.

Beacon's data folder is `%APPDATA%\Beacon` for a build without a package, and the package's
`LocalState` folder for the Microsoft Store build. It holds `settings.json`,
`phone-controls.json`, `paired-devices.json` (DPAPI-sealed), `viewer-pairings.json` and
`viewer-usage.dat` (the viewer, DPAPI) and `beacon.log`. Starting Beacon again opens Settings in
the running copy (`--settings=controls|display|devices`, `--picker`).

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
reserved. Upload `Beacon_<version>.msixbundle` unsigned. Release builds set `BEAM_FEEDBACK_SECRET`
so Send Feedback is marked verified. A build without it still sends feedback, unverified.
Add-AppxPackage fails over SSH (access denied), so install a test package from the desktop session.

What the package changes (`apps/beacon/src/package.rs`, the same beacon.exe runs either way):
- Data lives in the package's `LocalState` folder instead of `%APPDATA%\Beacon`, and WebView2's
  profile in `LocalState\WebView2`. Uninstalling removes both.
- Launch at login is the manifest's StartupTask `BeaconStartup`, on from the first launch like
  Beacon for Mac's login item. Turned off in Task Manager's Startup apps, only the person can turn
  it back on, and Settings says so.
- Check for Updates opens Beacon's page in the Store (`ms-windows-store://pdp/?PFN=`). Beacon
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

## Project layout

- `crates/phoros-wire`: the Phoros protocol in Rust (framing, packets, messages,
  `phoros-secure/1`, pairing and sign-in). Platform independent, pinned to the Swift package's
  test vectors.
- `crates/beacon-host-core`: the host engine (sessions, pairing store trait, fan-out to several
  clients, control messages, UDP media through `phoros-core`). Platform independent.
- `apps/beacon`: the Windows app (capture, encode, sound, input, controller, tray, discovery,
  the viewer, and the WebView2 pages in `ui/`).
- `apps/beacon-dev`: the host engine with synthetic frames for interop tests on any OS, plus
  `fake-phone` (a Rust Beam client) and `gcm-kat`.
- `packaging`: the Microsoft Store package.
- `tools/win-vm`: a recipe for an unattended Windows 11 Arm test VM in VMware Fusion.

## Contributing

Issues and pull requests are welcome. A few ground rules:

- A wire change starts in [Phoros](https://github.com/kevinerikjs/phoros), with a pinned fixture test,
  and lands here as a version bump, together with the matching change in Beacon for Mac and Beam.
- Keep Beacon for Windows and Beacon for Mac at the same features. If something only works on one, say
  so in the PR.
- Test on real hardware. A PR that has only been compiled hasn't been tested.
- Open an issue before a large change, so you don't spend a weekend on something that won't fit.

Contributions need a short **[Contributor License Agreement](./CLA.md)**: one line in your PR description.
[The CLA](./CLA.md) explains why. In short, it's what makes the dual licensing below possible.

## Project documents

| Document | What it covers |
| --- | --- |
| [SECURITY.md](./SECURITY.md) | How to report a vulnerability privately, and what's in scope |
| [LICENSE](./LICENSE) | The AGPL-3.0 text |
| [COMMERCIAL-LICENSE.md](./COMMERCIAL-LICENSE.md) | Using Beacon without the AGPL obligations |
| [CLA.md](./CLA.md) | The one line contributors add to a PR, and why |
| [CODE_OF_CONDUCT.md](./CODE_OF_CONDUCT.md) | How people are expected to treat each other here |
| [RELEASE_TEMPLATE.md](./RELEASE_TEMPLATE.md) | Steps for cutting a release |

**Found a security problem? Please don't open an issue.** Read [SECURITY.md](./SECURITY.md) and email
[support@beamscreen.app](mailto:support@beamscreen.app).

## License

Beacon is **dual licensed**.

**By default it's [AGPL-3.0](./LICENSE).** You can use, study, change and share it, commercially too. In
return, if you distribute Beacon or something built from it, you publish your source under the AGPL as
well.

**A commercial license is available** if you want to build on Beacon without that obligation, for example
inside a closed-source product. Terms are open to discussion. Email
**[support@beamscreen.app](mailto:support@beamscreen.app)** with the subject `Commercial license` and a
paragraph about what you're building. [COMMERCIAL-LICENSE.md](./COMMERCIAL-LICENSE.md) has the details.

The **Beam** and **Beacon** names, logos and icons aren't part of the AGPL grant. Fork the code freely,
but please ship it under your own name.

Copyright © Kevin Erik Iin.
