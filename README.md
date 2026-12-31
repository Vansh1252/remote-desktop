# RemoteDesk

An AnyDesk-style remote desktop for Windows, Mac and Linux. A host PC streams its screen over WebRTC (H.264) and
takes mouse and keyboard input back.

- **On the same network**, connect by address or pick the PC from the list. No server is needed.
- **Over the internet**, connect by a 9-digit device ID through a connection server you run
  yourself. A TURN relay is used only when the two PCs can't reach each other directly.

The PC being controlled runs Windows, macOS ([first-time setup](#mac)) or Linux ([which desktops](#linux)). To view and control it, use:

| From | With |
|---|---|
| Windows, Mac | The RemoteDesk desktop app |
| Android, iPhone, iPad, Linux, ChromeOS, or a Mac without the app | The web app: open your connection server's address (`https://connect.example.com`) in the browser |
| Any PC on the same network, without a server | The link the host shows, in Chrome or Edge (video and input only) |

An Android phone can itself be viewed and controlled from a browser on the same Wi-Fi with [Phone Share](apps/phone/README.md),
a separate small app. iPhones and iPads can't be controlled: Apple doesn't allow any app to do that.

## Features

**Sharing this PC**
- A session code that works once: a new one each time you start sharing and after every session.
- An Accept/Decline prompt for each request (on by default), with a 30 s timeout.
- An optional unattended-access password (at least 12 characters).
- A 60 s lockout after 5 wrong codes from one IP.
- A red banner while someone is in control, with live toggles for mouse and keyboard, clipboard and
  file transfer, plus chat and Disconnect.
- Closing the window while sharing keeps it running in the tray.

**Connecting**
- LAN discovery, connecting by address or pasted link, or by device ID over the internet.
- An account: log in on each of your PCs, and they list each other ("Your devices") and connect in one
  click, with no code and no prompt. Needs a connection server.
- Recent connections, an address book with favorites and saved passwords, and history for both
  directions.

**In a session**
- **Display:** pick which monitor to view, with the remote cursor drawn over the video. Fit or 1:1
  view, and fullscreen.
- **Quality:** three presets (12 / 6 / 2.5 Mbps), and an automatic step down when packets are being
  lost.
- **Input:** a view-only mode, and special keys (Win, Alt+Tab, Task Manager and more).
- **Clipboard:** two-way text sync.
- **Chat.**
- **Files:** send files to the other PC with the button or by drag and drop. They are saved to
  `Downloads\RemoteDesk` there.
- **Screenshots:** saved to `Pictures\RemoteDesk`.
- **Stats:** fps, bitrate, round trip, packet loss, and whether the route is direct or relayed.
- **Auto-reconnect:** after a network drop, without asking the host to approve again (resume
  token).

**On a phone or tablet** (the web app)
- Tap to click, tap twice to double-click, hold to right-click, drag with one finger to drag, with two to scroll, pinch to zoom.
- **Type** opens the phone's keyboard; **Keys** has Esc, Tab, Ctrl+C and the like, and "Paste from this device".
- "Add to Home Screen" in the browser's menu makes it open like an app, without the browser's bars.

## Mac

A Mac (macOS 12.3 or newer, Apple Silicon or Intel) can be viewed and controlled, and its app can control other PCs.
**The Mac side is new: GitHub's build machine tests it, but nobody has used it on a real Mac yet.**

1. **Get the app** from [Releases](../../releases), or build it on a Mac (below). Drag RemoteDesk into Applications.
2. **Open it.** It isn't signed by an Apple-registered developer, so macOS refuses the first time. Go to System Settings →
   Privacy & Security, scroll down and click **Open Anyway**.
3. **Turn on sharing.** macOS asks for two permissions, both under System Settings → Privacy & Security: **Screen & System
   Audio Recording** (to show the screen) and **Accessibility** (to move the mouse and type). Turn RemoteDesk on in both,
   quit it, open it again and turn on sharing.

- **Keys from a Windows or Linux keyboard:** the left Ctrl is ⌘, so Ctrl+C copies. The Windows key and the right Ctrl are ⌃,
  Alt is ⌥.
- **After installing a new version**, macOS may ask for both permissions again, because the app isn't signed with an Apple
  certificate. If RemoteDesk is already on in the list, remove it there and add it again.
- **Newer versions of macOS ask every month or so** whether RemoteDesk may keep recording the screen. Someone has to click Allow
  at the Mac.
- A sleeping Mac can't be reached: for unattended access, turn off automatic sleep.
- Retina screens are sent at half their pixels, so text looks a little softer than on the Mac itself.

## Linux

A Linux PC can be viewed and controlled like a Windows one:

| Desktop | Works |
|---|---|
| GNOME and KDE Plasma on Wayland (the default on Ubuntu, Fedora, Debian and most others) | Yes. GNOME asks once what to share: pick the screen, turn on **Allow Remote Interaction**, then Share. It remembers the answer. KDE Plasma 5 only shows a notice. |
| Any desktop on X11 ("Xorg" on the login screen), such as Xfce, Cinnamon or MATE | Yes, without asking |
| Sway, Hyprland and other Wayland desktops without the RemoteDesktop portal | No |

- GNOME ends the sharing when the screen locks or someone clicks its orange Stop button. Turn sharing on again in RemoteDesk
  afterwards; for unattended access, switch off automatic screen lock.
- The Linux app shares this PC but can't show other PCs, because the web view Linux gives apps has no WebRTC. To connect *from*
  Linux, use the web app in Firefox or Chrome.
- Tested on Ubuntu 24.04: GNOME on Wayland and Xorg, KDE Plasma 5.27 on Wayland.

## Download

Every release has the Windows, Mac and Linux apps in one place: [Releases](../../releases), with
[how to install each](docs/INSTALL.md). To make a new one:

1. Set the new `version` in `apps/desktop/src-tauri/tauri.conf.json` and commit it.
2. Tag it with the same number and push the tag. GitHub builds all three systems and makes the page:

```sh
git tag v0.1.0
git push origin v0.1.0
```

To build only for the computer you're on, run `pnpm install`, then `pnpm package` in `apps/desktop`: the installers land in
`downloads/`. A Mac app can only be built on a Mac and a Linux app on Linux, which is why GitHub does all of them.

## Quick start

**Build requirements (Linux):** Rust, Node.js 24+, pnpm, and on Ubuntu or Debian:

```sh
sudo apt install build-essential clang nasm pkg-config libpipewire-0.3-dev libwebkit2gtk-4.1-dev libayatana-appindicator3-dev librsvg2-dev
```

`pnpm package` then makes a `.deb`, an `.rpm` (for Fedora; needs `rpm` installed) and an `.AppImage` (for the rest).

**Build requirements (Mac):** Xcode's command line tools (`xcode-select --install`), Rust, Node.js 24+ and pnpm.
`pnpm package` then makes a `.dmg` for Apple Silicon and Intel. NASM (`brew install nasm`) matters only on Intel Macs.

**Build requirements (Windows):**
- Rust (`winget install Rustlang.Rustup`).
- VS 2022 Build Tools with the C++ workload, because OpenH264 is compiled from source.
- NASM on PATH (`winget install NASM.NASM`). Without it, encoding is about 4× slower.
- Node.js 24+ and pnpm.

```sh
cd apps/desktop
pnpm install
pnpm tauri dev      # development
pnpm package        # installer in downloads/
```

**Releasing.** The installer isn't signed and the app doesn't update itself yet, so Windows warns about it and users can't
check that it's yours. Before you hand it to others: get a code signing certificate and set
`bundle.windows.certificateThumbprint` (with `digestAlgorithm` and `timestampUrl`) in `apps/desktop/src-tauri/tauri.conf.json`,
and add Tauri's updater plugin with a signing key (`pnpm tauri signer generate`) and an HTTPS address for the updates.
Keep the certificate and the private key out of the repo. For Macs, join the Apple Developer Program, then set
`APPLE_SIGNING_IDENTITY` and the notarization variables Tauri documents; without that every user has to click **Open Anyway**.

**On the same network:**
1. On the PC to be controlled, turn on **Share this PC**.
2. On the other PC, open **Connect**, pick the PC from "On your network" (or enter its address),
   and type the session code.
3. Allow the Windows Firewall prompt (private networks) the first time.

**Over the internet:**
1. Deploy the connection server ([docs/DEPLOY.md](docs/DEPLOY.md)), or run it locally:
   `cd server && pnpm install && node src/index.js`.
2. Set **Settings → Connection server** on both PCs.
3. The host shows **Your ID**. Connect with that ID plus the session code.

**Without the app (CLI host):**
1. Run `cd host && cargo run --release`. Add `-- --server <url>` to register an ID as well.
2. It prints a link like `http://192.168.1.20:8080/#token=...`. Open it in Chrome or Edge on the
   other PC.

The CLI host doesn't ask for approval: anyone with the link controls the PC.

## Known limits

**What it can't do**
- No audio. Files go only from the viewer to the host.
- One viewer at a time: a new viewer replaces the current one.
- On Linux it depends on the desktop: see [Linux](#linux).
- UAC prompts and Ctrl+Alt+Del can't be seen or controlled, because the host runs as the
  logged-in user, not as a service.

**Video**
- Software H.264 (OpenH264), up to 60 fps, encoded on all CPU cores. A still screen sends almost nothing.
- After packet loss, the picture recovers on the next keyframe. The viewer asks for one, and one is
  sent at least every 2 s.

**Security**
- The code or password never travels. The viewer proves it, bound to both sides' encryption keys, so
  neither the LAN nor the connection server can read it or sit in the middle (docs/PROTOCOL.md §1.1).
- Passwords are proven with a PAKE (SPAKE2): a recorded login can't be used to guess the password
  offline; every guess is a live attempt, and the host locks out guessers (§1.2).
- Saved passwords are sealed: with Windows DPAPI, readable only by your Windows account; on Linux and Macs with a key in a file only
  your account can read (`RemoteDesk/secret.key` in `~/.config` or `~/Library/Application Support`), so a backup that includes your home folder can open them.
- Accounts: the server lists your devices but can't open them. Each PC has its own key, certified by
  a key only your password makes; Remove (with the password) locks a lost PC out of the others
  (§5.3). There's no password reset, for the same reason; you can change it if you know it.
- The connection server still relays the SDP and sees who connects to which ID. Run your own.

**Web app**
- It views and controls PCs; it can't share the device it runs on, and it connects by ID, not by network address.
- It comes from your connection server, so whoever controls that server could change it to read what you type into it,
  passwords included. The desktop app doesn't have that weakness.
- Your login and saved passwords are kept in the browser's storage, which only the device's own lock protects. Don't use it on
  a shared computer. Safari forgets them after 7 days without a visit, unless it's on the Home Screen.

**Browser viewer (the host's link)**
- LAN only, with video and input only.
- Win, Alt+Tab and Esc are captured only in fullscreen, and only on HTTPS or localhost.

**Connection server**
- A single instance (see [ARCHITECTURE.md §11](docs/ARCHITECTURE.md#11-scaling)).

## Documentation

- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md): how it fits together, why it's built this way, how
  errors are handled, the security model, scaling.
- [docs/TESTING.md](docs/TESTING.md): automated suites, a manual checklist for each feature, and
  testing the internet path locally.
- [docs/PROTOCOL.md](docs/PROTOCOL.md): the wire contract between host, viewer, shell and server.
- [docs/DEPLOY.md](docs/DEPLOY.md): running the connection server with TURN and HTTPS.

```
apps/desktop/src/        React UI (host screens + viewer)
apps/desktop/src-tauri/  Tauri shell: commands, events, tray
host/                    Rust engine (library + CLI) and the plain-browser viewer
server/                  Node connection server (device IDs, offer relay, TURN credentials)
deploy/                  docker-compose: server + coturn + Caddy
docs/                    the documents above
.github/workflows/       CI: the checks in docs/TESTING.md §1, on Windows and Linux runners
```
