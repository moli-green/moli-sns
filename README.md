# Dewil

A decentralized peer-to-peer (P2P) illustration SNS built with **Veilid** (DHT & Private Routes), **JPEG XL (JXL)** progressive image delivery, and **Tauri v2** — with no central user database or media server.

![Dewil Desktop App](./docs/screenshot.webp)

---

## Features

- **Decentralized P2P Architecture (Veilid)**
  - User timelines, post manifests, and reactions are stored on the Veilid DHT and exchanged over encrypted Veilid Private Routes.
  - No central account server or email registration. Identity and timeline keys remain on your device (with JSON key backup and restore).
- **JPEG XL (JXL) Progressive Delivery**
  - Illustrations are automatically encoded into a fast `thumb` (512px) and a high-resolution `main` (1600px) JXL image.
  - Optional DHT storage for `main` images lets followers view full illustrations even while the author is offline.
- **QR Code Sharing & Scanning**
  - Generate and scan QR codes for `Timeline Key` and `Post Key` using your device camera or an image file.
- **Thoughtful UX & Privacy**
  - **Repost** posts to your followers, with automatic filtering of reposts from blocked authors.
  - **Block / Hide / Report** controls and collapsed post details by default.
  - Comments from non-followed users are collapsed behind a click-to-reveal cushion.
  - Likes and comments sent while a recipient is offline/asleep are queued locally (up to 50 items / 7 days) and retried automatically when both peers are online.
- **Cross-Platform + Bilingual UI (English / Japanese)**
  - Responsive layout across Desktop (macOS / Windows / Linux), iOS, Android, and Web (Chrome / Firefox via Veilid 0.6.0 WebTransport).

---

## Try It Now (Web Edition — Zero Install)

Thanks to **Veilid v0.6.0 WebTransport**, you can run Dewil directly in your browser on HTTPS with no installation or custom relay server:

- **Web Edition (Chrome / Edge / Firefox)**: https://moli-green.github.io/moli-sns/web/
- *(Safari does not currently support WebTransport on HTTPS; iPhone/iPad users can use the iOS TestFlight app below.)*

---

## Download & Install

Prebuilt desktop packages for **Linux** (`.AppImage` / `.deb`), **Windows** (`.exe` / `.msi`), and **macOS** (`.dmg`) are available on the [Releases](../../releases) page.

> **Note on First Launch (macOS Unsigned App):**  
> Release builds are not yet notarized with an Apple Developer ID. On recent macOS versions, downloaded unsigned apps may show *"Dewil is damaged and can't be opened"*. After dragging `Dewil.app` to `/Applications`, run the following command in Terminal to clear the download quarantine attribute:
> ```bash
> xattr -cr /Applications/Dewil.app
> ```
> (If macOS still asks for confirmation, open **System Settings → Privacy & Security** and click **Open Anyway**.)

---

## Try Following a Sample Timeline

If you're trying Dewil for the first time and want to see a sample post, paste the author's Timeline Key into **Follow & Fetch**:

```text
VLD0:TRQJVWZoSVzeRuErGaUK7Not9RmvAvVtIffqpbCs_AY:OHMU3JwrfKu0sV4FgaBNq9djdoRkJ3FUPM5tYNHIGik
```

---

## Documentation

- **Web Edition (Veilid 0.6.0 / WebTransport)**: https://moli-green.github.io/moli-sns/web/
- **Landing Page**: https://moli-green.github.io/moli-sns/
- **User Manual**: https://moli-green.github.io/moli-sns/help.html
- **Privacy Policy**: https://moli-green.github.io/moli-sns/privacy.html
- **Child Safety Standards**: https://moli-green.github.io/moli-sns/child-safety.html
- **iOS TestFlight Beta**: https://testflight.apple.com/join/n5u3Rkqy
- **Android Closed Testing (Google Play)**:
  1. Join the Google Group: https://groups.google.com/g/dewil-testers
  2. Opt in & install via Google Play: https://play.google.com/apps/testing/is.moli_green.sns

---

## Repository Structure

| Path | Description |
| :--- | :--- |
| `moli-app/` | **Tauri v2** Desktop (macOS / Windows / Linux) & Mobile (iOS / Android) app |
| `crates/moli-core` | Shared protocol, state, and JXL helper library |
| `crates/moli-relay` | Lightweight Veilid WSS relay node |
| `moli-wasm/` | Browser WebAssembly edition powered by Veilid 0.6.0 WebTransport (deployed to `docs/web/`) |
| `src/` & `static/` | Standalone local Rust server & web UI (`cargo run`) |
| `manage.sh` | Interactive CLI helper for building, running, and cache cleanup |

---

## Building from Source

### Desktop App (macOS)
```bash
cd moli-app
npm install
npx tauri dev      # Development mode
npx tauri build    # Release bundle (.app and .dmg)
```

### iOS App (iPhone)
Prerequisites: Xcode, `rustup target add aarch64-apple-ios aarch64-apple-ios-sim`, `xcodegen`, `cocoapods`.
```bash
cd moli-app
npx tauri ios init
npx tauri ios build --debug --open
```

### Local Test Server (`moli-sns`)
Requires `cjxl` (`libjxl`) in `PATH`.
```bash
cargo run -- --name Alice --port 3001 --data-dir ./data/alice
```
Open `http://127.0.0.1:3001` in your browser.

---

## License

Licensed under the [MIT License](./LICENSE).  
Uses `veilid-core` (MPL-2.0) and open-source Rust / JavaScript dependencies.
