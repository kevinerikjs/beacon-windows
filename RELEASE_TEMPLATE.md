# Beacon for Windows Release Template

Use this for every new Beacon for Windows release. Beacon for Windows ships through the Microsoft Store
only. The packaging details are in the README, under "Microsoft Store package".

Beacon for Windows and Beacon for Mac share one version number and the same features. A release here
usually goes out alongside the matching Beacon for Mac release.

---

## Version Naming

```
major.minor.patch   (the package version is major.minor.patch.0, the Store wants the fourth part 0)

major: breaking protocol change or a full redesign
minor: new features people will notice
patch: bug fixes and polish only
```

Current: v2.0.0. Next patch: v2.0.1.

---

## Pre-Release Checklist

- [ ] All commits pushed to `beacon-windows` main
- [ ] Version bumped: `version` in `apps/beacon/Cargo.toml` (`build-msix.ps1` reads it from there)
- [ ] Version bump committed and pushed
- [ ] The Phoros checkout next to this repo is on the tag Beacon for Mac and Beam ship with, and the
      README's Build section names that tag
- [ ] `cargo test` passes
- [ ] Tested on a real Windows PC with a real iPhone, iPad or Apple TV running Beam: pairing, a full
      screen stream, a window stream, sound, keyboard, the phone's buttons and, with ViGEmBus
      installed, a controller
- [ ] Tested on both x64 and Arm if the change touches capture, encoding or input

---

## Build & Publish Steps

Run on Windows, from the repo root, with the Phoros checkout next to this repo at the pinned version.

```powershell
# 1. A test package first: install it on a test PC and check it from the desktop session
.\packaging\build-msix.ps1 -TestSign -TrustTestCert

# 2. The Store package. The identity values come from Partner Center, Product management,
#    Product identity. Set BEAM_FEEDBACK_SECRET so Send Feedback is marked verified.
$env:BEAM_FEEDBACK_SECRET = "..."
.\packaging\build-msix.ps1 -IdentityName <Package/Identity/Name> -Publisher "<Package/Identity/Publisher>" `
  -PublisherDisplayName "<PublisherDisplayName>" -DisplayName "<reserved app name>"
# Output: packaging\out\Beacon_<version>.msixbundle (x64 and arm64)
```

3. In Partner Center, create a new submission for Beacon, upload `Beacon_<version>.msixbundle`
   unsigned (the Store signs it), and fill in "What's new in this version" with the release notes.
4. Submit for certification. The Store sends the update to existing installs once it passes.
5. Tag the source commit that was packaged:

```
git tag vX.Y.Z && git push origin vX.Y.Z
```

6. Publish a GitHub release on `kevinerikjs/beacon-windows` with the same notes, so the source for
   each Store version is easy to find. There is no installer to attach: the Store is the only
   download.

---

## Release Notes Template

Keep it short: plain English, one idea per bullet. The same text goes to the Store's "What's new" and
the GitHub release.

**Patch (bug fix):**
```
Fixed: <one-line description of what was wrong and what it affected>
Fixed: <second fix if any>
```

**Minor (new features):**
```
What's new in Beacon X.Y.0

<Category>
- <Feature or fix description>
- <Feature or fix description>

<Category>
- <Feature or fix description>
```

---

## Release Notes Style

- Lead each bullet with a short headline, then one or two plain sentences about what changed for the
  person using it. Use "Fix:" for fixes.
- Say which Beam version a feature needs, if it needs one.
- No internal names (no "WGC", "rtc2", "MFT", ticket numbers).
- Three or four bullets for a patch is plenty.

**Examples:**
- `Higher-resolution streaming. Beacon supports Beam's 1440p, 4K and Native quality options, and tells Beam the largest size your monitor can produce.`
- `Fix: after a Ctrl shortcut from the phone, Ctrl no longer stays held for the next keys you type.`
