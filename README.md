# RemoteDesk

Windows host streams its primary screen over WebRTC (H.264) to another PC on the same network, and takes mouse and keyboard input back. The viewer can be the RemoteDesk desktop app or a plain browser.

## Features
- **Share this PC:** session code, Accept/Decline prompt for every request (on by default), optional unattended-access password, lockout after 5 wrong codes, a red frame and banner while controlled, live permission toggles (mouse & keyboard / clipboard / files), chat, and Disconnect. Closing the window while sharing keeps it in the tray.
- **Connect:** finds RemoteDesk PCs on your network automatically, plus recent connections and an address book with favorites. Connection history for both directions.
- **In a session:** monitor switching, quality presets (Best quality / Balanced / Fastest), Fit or 1:1 view, a view-only mode, special keys (Win, Alt+Tab, Task Manager…), two-way clipboard sync, chat, file sending (button or drag-and-drop, saved to `Downloads\RemoteDesk` on the other PC), screenshots (`Pictures\RemoteDesk`), the remote cursor, live stats and auto-reconnect.
- The protocol is documented in [docs/PROTOCOL.md](docs/PROTOCOL.md).

```
apps/desktop/         RemoteDesk desktop app (Tauri 2 + React): "Share this PC" and "Connect to a PC"
host/                 Rust host engine (library + small CLI)
  src/lib.rs          Host::start: HTTP (viewer page + POST /offer), WebRTC session
  src/main.rs         CLI wrapper that prints the links
  src/capture.rs      primary-monitor capture + OpenH264 encode
  src/input.rs        mouse/keyboard injection (enigo), releases held keys on disconnect
  static/index.html   controller/viewer (plain browser page, served by the host)
```

## Build requirements (Windows)
- Rust (`winget install Rustlang.Rustup`)
- VS 2022 Build Tools with the C++ workload (OpenH264 is compiled from source)
- NASM on PATH (`winget install NASM.NASM`). Without it OpenH264 quietly builds without its SIMD assembly and encodes about 4× slower.
- For the desktop app, also Node.js and pnpm.

## Run the desktop app

```
cd apps/desktop
pnpm install
pnpm tauri dev      # development
pnpm tauri build    # installer in target/release/bundle/
```

On the PC to be controlled, click **Share this PC** and give the other person the code and address. On the other PC, open **Connect to a PC** and enter them, or paste the link. A red banner appears on the shared PC while someone is connected, with a Disconnect button.

## Run the host without the app (CLI)

On the PC to be controlled:

```
cd host
cargo run --release
```

It prints a link like `http://192.168.1.20:8080/?token=...`. Open that link in Chrome or Edge on the other PC. Allow the Windows Firewall prompt (private networks) the first time.

Anyone who has the link can control the PC. A new token is generated on every start.

## Known limits (by design, for now)
- LAN only. Connecting over the internet needs a signaling server and STUN/TURN, which aren't built yet.
- No remote audio, and files only go from the viewer to the shared PC.
- One viewer at a time, primary monitor only, software H.264, up to 30 fps at ~8 Mbps. Capture uses DXGI, so a still screen costs almost nothing.
- Measured encode speed on this PC: about 25 ms per 1080p frame when the whole screen is moving.
- The remote cursor isn't drawn into the video, because DXGI leaves it out. Your local pointer over the video stands in for it.
- A keyframe is sent every 2 s instead of answering PLI requests, so after packet loss the picture recovers within about 2 s.
- Alt+Tab, the Win key and Esc are captured only in fullscreen and only on HTTPS or localhost (browser Keyboard Lock). On plain LAN http they stay local.
- UAC prompts and Ctrl+Alt+Del don't come through: the host runs as a normal user, not as a SYSTEM service.
- For latency, fps and RTT details, use the stats in the viewer toolbar and `chrome://webrtc-internals`.
