# Security Policy

## Reporting a vulnerability

Email **[support@beamscreen.app](mailto:support@beamscreen.app)** with the subject `Security`.

Please do not open a public issue for a security problem. Beacon captures screens and audio, so a
public report gives every user of the current build a problem before there is a fix available.

You should get a first response within 72 hours. If you do not hear back, send a follow-up, since
it more likely means the mail went astray than that it was ignored.

Useful things to include, as far as you have them: what you did, what happened, what you expected,
the Beacon version, and your Windows version and build. A proof of concept helps but is not
required to file.

## What is in scope

Beacon runs on your PC, captures the screen and sound, replays input with `SendInput`, and accepts
network connections from paired devices. The areas most worth looking at:

- **Pairing and authentication.** `crates/phoros-wire/src/pairing.rs`,
  `crates/phoros-wire/src/secure.rs` and `crates/beacon-host-core/src/lib.rs`. Anything that lets
  an unpaired device connect, or lets a paired device escalate, is serious.
- **The wire protocol.** `crates/phoros-wire` and `crates/beacon-host-core`. Malformed packet
  handling, panics, and anything reachable before authentication.
- **Stored secrets.** `apps/beacon/src/store.rs` and `apps/beacon/src/viewer/store.rs`: how
  pairing secrets are sealed with DPAPI, scoped to the Windows account, and cleared on unpair.
- **Beam Anywhere.** `apps/beacon/src/anywhere.rs` and `apps/beacon/src/viewer/relay.rs`. The
  relay must only ever see encrypted data, and pairing is not allowed through it.
- **Input and capture.** Anything that causes capture to run, or keep running, without the user
  knowing, or that lets a connection send input to the PC without being signed in.
- **The windows.** Beacon's Settings and pairing windows are HTML pages in WebView2
  (`apps/beacon/ui/`, `apps/beacon/src/web.rs`). Anything that gets outside content to run in
  them is in scope.

Reports that an attacker already on your PC with your account's privileges can read your data are
not vulnerabilities. That is what having your password means.

## How the connection is encrypted

The connection is encrypted with keys derived from the pairing secret and a fresh X25519 exchange,
then sealed with AES-256-GCM. The UDP media transport's DTLS fingerprint travels inside that
connection, so its DTLS-SRTP is tied to the pairing too. Beacon for Windows never accepts a
plaintext connection, so Beam versions before 3.6 can't connect to it. The design and its limits
are in [Phoros SECURITY.md](https://github.com/kevinerikjs/phoros/blob/main/SECURITY.md). One limit
you don't need to report: pairing itself has no secret to start from, so someone actively
intercepting the connection during the pairing minute could still read the secret. Anything beyond
that is very welcome.

## Out of scope

- Findings from automated scanners with no demonstrated exploit path
- Denial of service that requires the attacker to already be on your local network and paired
- Social engineering, physical access, and anything targeting Windows, WebView2 or the ViGEmBus
  driver rather than Beacon's use of them
- Missing hardening that has no exploit behind it, reported as a finding on its own

## Disclosure

Report privately, give us a reasonable window to ship a fix, then publish whatever you like. If a
fix is taking too long, say so and we will agree a date rather than let it drift. Fixes ship
through the Microsoft Store, and the release notes will credit you unless you would rather stay
anonymous.

There is no bug bounty. This is a one-person project with no budget for one.

## Scope of this policy

This policy covers Beacon for Windows (this repository),
[Beacon for Mac](https://github.com/kevinerikjs/beacon-macos) and
[Beam for iOS](https://github.com/kevinerikjs/beam-ios). Report issues in any of them to the same
address.
