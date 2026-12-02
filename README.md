# Dewil (`moli-sns`)

A decentralized illustration SNS built on **Veilid** (DHT & Private Routes) and **JPEG XL (JXL)** progressive image delivery, with no central user database or media server.

Veilid（DHT / Private Route）と JPEG XL（JXL プログレッシブ配信）を使った、中央サーバー不要の分散型イラスト SNS です。

---

## Features / 主な特徴

- **Decentralized P2P Storage & Routing (Veilid)**
  - User timelines, post manifests, and reactions are stored on the Veilid DHT and exchanged over Veilid Private Routes.
  - No central account server; identity and timeline ownership keys stay on your device (with JSON key backup/restore).
- **JPEG XL (JXL) Progressive Delivery**
  - Illustrations are encoded as `thumb` (512px) and `main` (1600px) JXL images, displaying thumbnails quickly and upgrading progressively to high resolution.
- **QR Code Key Sharing & Scanning**
  - Share and scan `Timeline Key` and `Post Key` via QR codes (camera or image file).
- **Privacy & Moderation Helpers**
  - Comments from non-followed users are collapsed behind a click-to-reveal cushion.
  - Offline reactions (likes/comments) are queued locally (up to 50 items / 7 days) and retried automatically when peers come back online.
- **Bilingual UI (Japanese / English)**
  - Responsive layout for desktop and mobile (bottom tab navigation).

---

## Repository Structure / ディレクトリ構成

| Path | Description |
| :--- | :--- |
| `crates/moli-core` | Shared protocol, state, and JXL helper library |
| `crates/moli-relay` | Optional WebSocket-to-UDP relay helper for browser Wasm nodes |
| `moli-app/` | **Tauri v2** Desktop (macOS) & Mobile (iOS) app |
| `moli-wasm/` | Browser **WebAssembly** edition (`https://sns.moli-green.xyz/`) |
| `src/` & `static/` | Standalone local Rust server & web UI (`cargo run`) |
| `manage.sh` | Interactive Japanese CLI menu for building, running, and cache cleanup |

---

## Quick Start / ビルドと起動

### Interactive Helper (macOS)
```bash
./manage.sh
```

### Desktop App (Tauri)
```bash
cd moli-app
npm install
npx tauri dev      # Development mode
npx tauri build    # Release bundle (.app)
```

### iOS App (Tauri)
Prerequisites: Xcode, `rustup target add aarch64-apple-ios aarch64-apple-ios-sim`, `xcodegen`, `cocoapods`.
```bash
cd moli-app
npx tauri ios init
npx tauri ios build --debug --open
```

### Local Test Server (`moli-sns`)
Requires `cjxl` (`libjxl`) in `PATH` when running the standalone server.
```bash
cargo run -- --name Alice --port 3001 --data-dir ./data/alice
```
Open `http://127.0.0.1:3001` in your browser.

---

## License

Licensed under the [MIT License](./LICENSE).  
Uses `veilid-core` (MPL-2.0) and open-source Rust / JavaScript dependencies.
