# Testing RemoteDesk

This document explains how to check every piece of RemoteDesk: the automated suites, a manual
checklist for each feature, how to test the internet path without a VPS, and what still has no
automated test. [ARCHITECTURE.md](ARCHITECTURE.md) explains why the code behaves as described here.
[PROTOCOL.md](PROTOCOL.md) is the contract that the expected results come from.

## 1. Automated suites

Run all of these before you commit. They take a few minutes in total. `pnpm lint` is the slow one.
CI (`.github/workflows/ci.yml`) runs the Rust checks on Linux too, under a virtual X screen, and on a Mac. On Windows it runs the
same list on every push to `main` and every pull request: the server tests; the app's lint, `tsc`,
both test files and build; then the Rust checks in §1.3 (format, clippy with warnings as errors,
tests). A red CI run means one of these failed locally too; run that one to see why.

### 1.1 Connection server

```sh
cd server
pnpm install
pnpm test          # node --test, finds test/server.test.js
```

Requires Node 24 or later, because the server uses `node:sqlite`.

Each test starts a real server on a random port, usually with an in-memory database. Hosts are real
WebSocket clients and viewers use `fetch`, so nothing is mocked.

**Registration** (`server.test.js`)

| Test | What it covers |
|---|---|
| register new, then reuse the same identity | A new 9-digit ID and 43-character key; the same ID and key work again after a reconnect |
| bad_key for a wrong key and for an unknown ID | A wrong key or an unknown ID gets `bad_key` and the socket closes |
| bad_request for malformed register | `id` given without a `key` gets `bad_request` and the socket closes |
| a second registration of the same ID replaces the first | The old socket gets `replaced`; offers then go to the new socket |
| a host that does not register in time is closed | `REGISTER_TIMEOUT_MS` |
| identities persist in a file DB across restarts | A file database, with its folder created on demand; the identity survives a restart |

**Offer relay**

| Test | What it covers |
|---|---|
| offer is relayed and the 200 answer body passed through | Offer fields (`sid`, `token`, `name`, `ip`, `sdp`, `ice`); 200 with a JSON content type and CORS |
| 401 from the host passes through | The host's status and body are mirrored to the viewer |
| 404 offline for an unknown ID and for a host that drops mid-offer | Unknown ID, malformed ID, and a host that disconnects while an offer is pending |
| 504 when the host never answers | `OFFER_TIMEOUT_MS` |
| a late answer after 504 is ignored and the host stays connected | Settling twice is harmless (idempotent `settle`) |
| a replaced host's pending offers get 404 | Pending offers are cleaned up when a socket is replaced |
| a host cannot answer another host's offer | A forged `sid` from another host is ignored |
| 400 for a body that is not an SDP offer | Body validation and the 256-character limit on parameters |
| 413 for a body over 64 KB | The body limit; the 413 still carries CORS headers |

**Rate limits and client IP**

| Test | What it covers |
|---|---|
| 429 after 20 offers per minute from one IP | `offerLimit` counts offers even when the answer is 404 |
| 429 after 30 /ice per minute from one IP | `iceLimit` |
| one IP cannot open unlimited /host connections | `WS_PER_MIN`; the extra socket is terminated (code 1006) |
| one IP cannot mint unlimited device IDs | `NEW_IDS_PER_HOUR`; known IDs still get in |
| X-Forwarded-For is used only with TRUST_PROXY=1 | The last hop is used only with `TRUST_PROXY=1`; otherwise the header is ignored |

**TURN credentials**

| Test | What it covers |
|---|---|
| /ice returns TURN credentials with a valid coturn HMAC | Username `<expiry>:<client hash>`, a TTL of about 24 h, HMAC-SHA1 matching coturn |
| TURN usernames are per client, so coturn counts each client against its own quota | The part after the colon is stable per IP (IPv6 /48), differs between IPs, and the host's isn't the viewer's |
| /ice is STUN only when TURN is not configured | A secret without URLs gives STUN only |
| the .env.example TURN secret is refused | `configFromEnv` throws on `change-me` |

**Robustness**

| Test | What it covers |
|---|---|
| a DB error costs one connection, not the process | The try/catch in the WebSocket handler, `busy_timeout`, recovery afterwards |
| a malformed URL is a 400, not a 500 | `GET //[` |
| /health, CORS preflight, unknown route | 200 `ok`, a 204 preflight with CORS, 404 for anything else |
| close() drops hosts and answers pending viewers 404 | Graceful shutdown |

**Accounts** (PROTOCOL §5.3)

| Test | What it covers |
|---|---|
| signup, login, logout | A 43-character token; the email is taken in any case or spacing (409); login returns a new token and the revoked list (null until one is signed); a wrong password and an unknown email are the same 401; a logged-out token is 401 while the account's other logins keep working |
| malformed account requests are 400s, unknown routes 404 | Bad email, uppercase or short `auth`, missing or non-hex `pub`/`device`, a 300-character email, non-object JSON bodies; no or unknown token is 401 |
| a host registered with a login token shows in that account, online or not | Name cleaned of control characters; another account doesn't see it or can't remove it; logout unlinks the device its login linked, even offline; the owner can remove it, which ends that PC's login so it can't register itself back |
| registering without a token, or with a stale one, leaves the account | No `account` (older hosts) unlinks; a revoked token still registers but unlinks |
| bad account fields in register are refused | Non-string or over-256-character `account`/`name` get `bad_request` |
| password guessing is capped per account across IPs, and per IP | One IP's 10 wrong tries cap that IP but not the owner elsewhere; 100 wrong passwords from many IPs, then the right one is 429 too; 10 logins a minute per IP |
| accounts and links survive a restart; logins of one account are capped | A file DB; only the 50 newest logins stay valid |
| revoking a device key ends its logins; only the account key signs a revocation | Lists signed with the Node vectors: a list signed by a device key or for another version is 403, an unsorted or oversized one 400; the right one is 204, ends that device key's logins (its PC leaves the list) but not the others, is returned by the device list and at login; the same version again is 409; an `ac1.` offer from the revoked key is refused by the relay (401 `revoked`) |
| a PC with a device key can't be removed without the password, except by itself | `DELETE` is 409 for another PC's, 204 for the caller's own |
| one login lists one device ID, so it can't fill the account's list | Three new IDs with one login: only the last is listed |
| a dropped login takes its PC off the list, trimmed (50 newer ones) or unused for too long | The PC leaves the device list in both cases; its device key stays listed, so it can still be revoked |
| logging out a made-up token writes nothing, and finds a login by index | Logout works while another connection holds the write lock; the unlink query uses `devices_session` |
| changing the password logs every other PC out; deleting the account frees the email | 401 without the current password, 409 for the same one; old logins and the old password stop working, and the relay refuses the old device keys; deletion needs the password and leaves other accounts alone |
| PCs that never shared or logged out are listed by device key, so they can be locked out | `keys` in the device list: named at login, own key and other accounts' left out, not listed twice while sharing, kept after logout, gone once revoked; a DB from before `device_keys` is filled from its logins |

To run a single test: `node --test --test-name-pattern="504" test/server.test.js`.

### 1.2 Desktop UI

```sh
cd apps/desktop
pnpm install
pnpm build                                         # tsc (type check) + vite build
pnpm lint                                          # eslint --max-warnings 0 src
node --experimental-strip-types src/features/remote-session/rtc.test.ts      # prints "rtc.test: ok"
node --experimental-strip-types src/features/remote-session/touch.test.ts    # prints "touch.test: ok" (gestures, zoom, phone typing)
node --experimental-strip-types src/features/authentication/account.test.ts  # prints "account.test: ok" (starts ../../server, ~5 s)
```

**`account.test.ts`.** The PROTOCOL §5.3 vectors (`auth` and the account public key, from Node's
`crypto`); email case and spaces and Unicode normalization give the same keys; `revokedOk` accepts the
signed vector list and rejects another signer, unsorted or duplicate keys, a changed version and over
500 keys. Then the real server from `server/src/app.js` (in-memory DB, needs `server`'s `pnpm install`):
sign-up, the short-password and taken-email errors, a second PC's login gets a certificate the first
PC's account key verifies, wrong password and unknown email, a host registering with a token is listed
online then offline with its device key, revoking it (and a stale version's 409), the list seen by the
other PC and by a fresh login, the revoked PC's token 401, a list signed with another key refused,
removing a PC from before device keys, logout (and the `signedOut` flag), an unreachable server.

**`pnpm build`.** `tsc` type-checks the whole UI against the `lib/api.ts` contract types. A renamed
field in `HostStatus` or `HostEvent` fails here.

**`pnpm lint`.** typescript-eslint recommended plus `eslint-plugin-react-hooks` v7, which includes
the React Compiler rules. It catches missing effect dependencies, `setState` in effects, and
mutation during render. Zero warnings are allowed. It can take a few minutes.

**`rtc.test.ts`.** Plain assertions on the pure functions. It needs no browser and no test
framework.

| Function | Checks |
|---|---|
| `classify` | 9-digit IDs with or without spaces or dashes; a leading 0, 8 digits or 10 digits fall back to a LAN address; trimming |
| `fmtId` | `123 456 789`; non-IDs come back unchanged |
| `serverUrl` | Empty means off; trailing slashes are stripped; a path is kept; rejects no scheme, `ftp:`, and a query string |
| `routeOf` | `relay` on either side means relayed; host, srflx and prflx mean direct; a missing side gives `''` |
| `fitsMsg` | Exact `MAX_MSG` boundaries, including JSON escaping (`"`, `\n`, control characters) and multi-byte UTF-8 (`é`) |
| `adaptQuality` | Three lossy ticks step down one preset; never below `speed`; exactly 5 % loss resets the count; the count restarts after a step |
| `secondsLeft` | The approval countdown rounds up and reaches 0 only at expiry |
| `parseHostMsg` | Every host message type passes when well-formed; wrong types, missing fields, unknown or prototype names (`constructor`) and a chat over `MAX_CHAT` are dropped. Why: the host is untrusted, and a bad field (`monitors: "x"`, `error: {}`) used to reach React state and crash the render |
| `fromNorm` | A host cursor far outside 0..1 is clamped to the screen edge |
| `addMsg` | The chat log keeps the last 500 messages, so a flooding peer can't grow memory without bound |
| `fingerprints`, `authKey`, `offerProof`, `answerOk` | The PROTOCOL §1.1 vector (same bytes as `proof_vector` in signal.rs); an uppercase, wrong-length or non-string `mac`, or an answer without a fingerprint, is refused |
| `pakeStart` | The PROTOCOL §1.2 vector with x fixed (same bytes as `pake_vector` in signal.rs): X, and the key from the host's Y (compared by the MAC it makes); a Y that isn't a group element is refused |
| `codeOf` | A session code is 16 hex digits with or without the UI's spaces or dashes, normalized to lowercase; 15 digits or a phrase is a password |
| `serverUrl` (http rule) | Plain `http://` only to localhost, private, link-local, 100.64/10, ULA or one-word hosts; `http://connect.example.com` and public IPs are refused |
| `connect()` with a fake `RTCPeerConnection` | The URL carries `token=v3.<64 hex>` (or `pw2.<sid>.<64 hex>`), never the code; a code typed in groups still works; a resume token is proven like a code; an account member's `ac1.` token and the host's signed answer match the vectors in `signal.rs`; against a stand-in host checking them, the member gets in with no code, another account, a revoked device key or another ID is `auth`, a host answering with a key the account didn't certify, for another ID, or one the viewer revoked is `intercepted`, and a resume token wins over the account login; an answer with no `mac`, a `mac` over other fingerprints, or one made with another secret fails as `intercepted`; against a stand-in host doing the §1.2 handshake: the right password gets through, a wrong one is `auth`, a man in the middle without it (answering anyway) is `intercepted`, a bad Y is `intercepted`, an older host's 400 is `auth`; `drain()` rejects when the session closes (Chromium's `pc.close()` fires no channel `close`, so a file transfer hung in "Sending"); a second mouse button pressed and released mid-drag reaches the host (it arrives as `pointermove`, and left used to stay held); in fullscreen, a key's keyup is sent even when focus moved into our own UI meanwhile |

Not covered here: `toNorm`, `baseUrl` and `linkQuality` have no
assertions yet. See §4.

### 1.3 Rust engine

```powershell
# cargo and NASM must both be on PATH. NASM matters: without it OpenH264 builds without its SIMD
# assembly (about 4x slower encoding). winget installs NASM per user to %LOCALAPPDATA%\bin\NASM,
# and shells opened before an install don't see new PATH entries. Check with: cargo -V; nasm -v
$env:PATH = "$env:USERPROFILE\.cargo\bin;$env:LOCALAPPDATA\bin\NASM;$env:PATH"   # PowerShell
# export PATH="$HOME/.cargo/bin:$LOCALAPPDATA/bin/NASM:$PATH"                     # Git Bash

cargo test -p host --lib      # 31 tests, "test result: ok. 31 passed" (~25 s: PBKDF2 in debug builds)
```

The first build compiles OpenH264 from C++. That needs VS 2022 Build Tools with the C++ workload
and takes a while. Later runs take seconds.

One OpenH264 warning in the output is expected: `bitrate can't be controlled ... without enabling
skip frame`. The encoder is built with `skip_frames(false)` on purpose, choosing latency over exact
bitrate (`new_encoder` in `capture.rs`).

Before you commit, also run the format and lint checks CI runs:

```sh
cargo fmt --all -- --check                               # settings in the root rustfmt.toml (120 columns); `cargo fmt --all` fixes
cargo clippy --workspace --all-targets -- -D warnings    # any warning fails
```

To run one test: `cargo test -p host --lib resume_tokens`.

The secret checks live in `auth.rs`, but their tests stay in `signal.rs`, the module above: several
of them (`account_logins`, `password_logins`, …) go through `handle_offer`, the one caller, so they
test the decision and not just the arithmetic.

| Module | Test | What it covers |
|---|---|---|
| `signal.rs` | `secret_and_rate_limit` | Query decoding (`+`, `%2B`, `%27`); `validate_options` refuses a password under 12 characters or shaped like a session code, maps an empty one to none, and accepts plain `http://` servers only on this network (private, loopback, link-local, 100.64/10, ULA, one-word names); lockout after the 5th failure, lasting exactly 60 s from it; other IPs unaffected; failures spread over more than 60 s don't add up; an IPv6 /64 shares one budget |
| `signal.rs` | `proof_vector` | The PROTOCOL §1.1 vector, byte for byte the same as `rtc.test.ts`: fingerprint normalisation, proof and answer `mac`; a proof fails for another name, other fingerprints, another secret, the raw secret, a truncated or non-ASCII proof. Why: the two sides must derive identical bytes, and a relay must not be able to swap fingerprints or rename the viewer |
| `signal.rs` | `pake_vector` | The PROTOCOL §1.2 vector with x and y fixed, byte for byte the same as `rtc.test.ts`: M and N from their labels, X, Y, the key; a wrong password gets another key; a bad or non-point X is refused |
| `signal.rs` | `password_logins` | Whole two-step logins through `handle_offer`: the right password gets through, a wrong one or an unknown handshake is 401, a PBKDF2 (`v3.`) proof of the password is refused, a handshake works once, no password set still answers step 1 and then fails; handshakes expire after 60 s and at most 64 are kept; one IP holds at most 4 open handshakes and only pushes out its own |
| `signal.rs` | `account_logins` | ring verifies the certificate and token made with Node's Ed25519; no account login works before the host has an ID; a certified device key's token for this ID gets through with `require_approval` on and nothing to approve it (so it never asked); another account's, a token for another of our IDs, a truncated one or a revoked key is 401, while another of our PCs still gets in; signed out, it stops working; the signed answer equals the vector; `validate_options` lowercases keys and rejects bad tokens, bad hex, a certificate for another device key and a revoked list over 500; `Debug` hides the login |
| `signal.rs` | `new_code_retires_the_old_one` | After `new_code()` the old code gets 401 and the new one (16 hex digits) works |
| `signal.rs` | `password_guessing_from_many_ips_pauses_passwords` | 20 wrong password logins from 20 IPs: then the right password gets 429 too (no oracle) while the session code still works; the host user is told once at 5 and once at 20 (`WrongSecrets`) |
| `signal.rs` | `http_withstands_idle_slow_and_big_clients` | Raw sockets on 127.0.0.1: connection caps, 408 for idle and slow clients, 413 / 431 / 411, and GET /, OPTIONS, 401 and `100-continue` still work |
| `signal.rs` | `resume_tokens` | Proved with the token's key: valid while live; an offer alone doesn't use it up; `consume` makes it single-use; a second `consume` fails; expired 60 s after its session ended; revoked; still valid within the grace; `clear`; `drop_invalid` drops the tokens of a revoked device key, of another account key (password changed) and, once signed out, of every account login |
| `signal.rs` | `port_fallback` | Port 18100 held → binds one of the next 9 |
| `lib.rs` | `stop_frees_the_port` | Start and drop a `Host` twice on the same port; the port is free after each drop (the tiny_http loopback workaround) |
| `lib.rs` | `clean_strips_controls_and_bidi` | Control, bidi and zero-width characters removed; non-Latin text kept; `max` counts kept characters; the device name is cleaned in `validate_options` |
| `state.rs` | `clip_fits_serialized` | `clip_msg` checks the serialized size, including quote escaping, at exact boundaries |
| `state.rs` | `stale_offers_are_not_admitted` | An accepted offer doesn't connect once someone else did, its code was replaced, Disconnect was clicked or its password changed |
| `state.rs` | `changed_password_ends_its_session` | Removing the password ends the session it let in and its resume token; a session let in by a code stays |
| `channel.rs` | `cursor_changes` | Cursor messages only on change; a monitor switch resends; off-monitor gives `v:false`; normalization |
| `channel.rs` | `chat_is_cleaned` | Chat from the viewer loses escape sequences and bidi overrides but keeps line breaks (the CLI host prints it) |
| `channel.rs` | `only_the_current_session_routes` | A replaced or disconnecting session's input is ignored |
| `state.rs` | `outgoing_queue_is_bounded` | The host→viewer queue stops at 256 messages, cursor updates dropped first |
| `channel.rs` | `routing_survives_bad_input` | 14 malformed messages and an orphan binary chunk are ignored and inject nothing; input is forwarded only while `control` is on; `release_all` always gets through; `file_start` is refused when files are off |
| `relay.rs` | `urls` | `ws_url` (`https`→`wss`, path kept, `/host` added); server URL validation, accepted and rejected |
| `relay.rs` | `identity_round_trip` | Save and load per server; forgetting one keeps the others; no `.tmp` file left behind; the key is sealed on disk |
| `relay.rs` | `plain_identity_is_read` | A file from before keys were sealed still works |
| `relay.rs` | `another_id_is_refused` | A server that answers with another ID than the saved one: not online, the saved identity stays |
| `relay.rs` | `ice_mapping` | `urls` as a string or an array; TURN without credentials, non-ICE URLs and junk are dropped |
| `relay.rs` | `relay_registers_and_answers` | Against a stand-in WebSocket server: `register` with null/null, `registered` saves the identity and goes `online`; a wrong-proof offer answers 401 and a bad-IP offer answers 400, each with its `sid` |
| `vault.rs` | `seal_round_trip` | DPAPI, or the key file on Linux: a sealed password doesn't contain it, seals differently each time, unseals back; plain text passes through; damaged or tampered blobs are refused |
| `files.rs` | `filenames` | Path traversal, Windows-illegal characters, reserved names (also `COM¹`), dots and spaces, control and bidi characters; `create_unique` gives `a (1).txt`, `a (2).txt`, and `.env (1)`; `.lnk`/`.url`/`desktop.ini` get `.txt`; the Mark-of-the-Web stream; the 1 GiB free-space rule |
| `files.rs` | `hostile_names_stay_plain_files_in_dir` | ~36 hostile names (`../x`, `C:\Windows\x.dll`, `\\?\C:\x`, `CON`, `a::$DATA`, RLO, 300×`é`…) each end up as a plain file directly in the target folder; a long name keeps its extension (Linux allows 255 bytes, not characters) |
| `discovery.rs` | `discovery_reply` | Parses a reply; rejects the probe itself and an out-of-range port |
| `discovery.rs` | `responder_answers_only_lan_probes_and_rate_limits` | Probes from internet addresses get nothing (no UDP reflection); at most 20 replies a second |
| `capture.rs` | `first_frame_is_annexb_idr_with_baseline_sps` | First encoded frame is Annex-B, contains an IDR, and its SPS is constrained baseline |
| `capture.rs` | `set_bitrate_shrinks_output_mid_stream` | Lowering a running encoder from 6 Mbps to 300 kbps shrinks scrolling-pattern frames over 3× |
| `capture.rs` | `bwe_backs_off_on_loss` | Loss over 10 % backs off in proportion, 2–10 % holds, under 2 % climbs 8 %; never below `MIN_BPS` or above the preset |
| `input.rs` | `mapping_and_math` | Scan-code and virtual-key mapping, unknown codes, `to_px` clamping and NaN, message parsing, fractional wheel notches to `WHEEL_DELTA` units (clamped, NaN → 0) and, for Linux, saved up into whole ones; the Linux keycode of every key |
| `x11.rs` (Linux) | `xwayland_positions` | Xwayland's pointer position counts only where the pointer really is, at any scaling |
| `mac.rs` (macOS) | `clicks_on_our_window` | Which window a click reaches: ours in front, covered by another, beside it, invisible; see-through overlays don't count |
| `mac.rs` (macOS) | `marks_files` | A received file carries the quarantine mark |
| `mac.rs` (macOS) | `screen_and_input` (ignored: needs both permissions, moves the pointer; CI runs it) | A real picture in the monitor's size, the pointer where it was sent, Shift down and up |
| `portal.rs` (Linux) | `copies_padded_bgr_lines` | PipeWire pictures with padded lines and BGR colours become RGBA; one that doesn't fit its buffer is refused |
| `input.rs` | `own_windows` | Our own window and a child inside it count as ours; the desktop doesn't |
| `channel.rs` | `routing_survives_bad_input` | Also typed text: passed on only while control is allowed, refused over `MAX_TEXT` |

Not covered by unit tests: `handle_offer` end to end (approval wait, 403 on a second pending
request), `stream_session` (replacement, kick, token consume on connect), `poll_host` against a real
clipboard, `Host::set_permissions` and `disconnect_viewer`. These are in the §2 checklist.

The Tauri shell (`apps/desktop/src-tauri`) has no tests. `cargo build -p desktop` (or
`pnpm tauri dev`) at least type-checks it against the engine's API.

### 1.4 Contract drift check (manual, about 1 minute)

The limits in `apps/desktop/src/lib/api.ts` are copied by hand from PROTOCOL.md and the Rust engine.
After changing either side, compare:

- `MAX_MSG`, `MAX_CHAT`, `FILE_CHUNK`, `APPROVAL_S`, `DEFAULT_PORT` and `QUALITIES` in `lib/api.ts`
  against PROTOCOL §1 and §3 and against the constants in `host/src/`;
- `ANSWER_STATUSES` in `server/src/signaling.js` against PROTOCOL §5.1;
- the `Failure` mapping in `rtc.ts` (`connect()`) against the status tables in PROTOCOL §1 and
  §5.2.

---

## 2. Manual test checklist

On a Linux host, go through §2.1–2.5 once on Wayland and once on Xorg (the gear on the login screen). Extra on Wayland:

| Steps | Expected |
|---|---|
| Turn on sharing the first time | The desktop's own window asks. Cancel: "You didn't allow screen sharing…". Share with "Allow Remote Interaction" off: an error says to turn it on, and the next start asks again. With it on: sharing starts, and later starts don't ask. |
| Viewer types `é`, `€`, `日本` from a phone | They appear in the app on the host; the host's clipboard is what it was before |
| Click the desktop's own Stop button, or lock the screen | The viewer is disconnected, RemoteDesk shows "Sharing stopped" and the switch is off |
| A viewer let in by a session code clicks in RemoteDesk's own window | Nothing happens |

On a Mac host, go through §2.1–2.5 too. Extra:

| Steps | Expected |
|---|---|
| Turn on sharing the first time | macOS asks for Screen Recording and Accessibility; RemoteDesk says which are missing. After allowing both and reopening it, sharing starts |
| From Windows: Ctrl+C, Ctrl+V, right Ctrl+C in Terminal | Copies, pastes, stops the running command |
| Click a button by tapping it on a phone | The click lands where you tapped, not where the pointer was |
| Drag a window; double-click a word; scroll slowly on a touchpad | The window follows; the word is selected; it scrolls smoothly |
| Close RemoteDesk's window while sharing, then click its Dock icon | The window comes back |
| A viewer let in by a session code clicks in RemoteDesk's own window or its menu bar menu | Nothing happens |
| Two displays, one of them Retina | Both can be shown; the pointer and clicks are right on each |

### Setup

- Use two Windows PCs on the same network: **Host** (the shared PC) and **Viewer**.
- Run `pnpm tauri dev` (or the installer) on both.
- On the Host, allow the Windows Firewall prompt for private networks the first time you share.

Each row gives the steps and what you should see. The text in quotes is the exact UI text.

### 2.1 Sharing and LAN connect

| # | Steps | Expected |
|---|---|---|
| 1 | Host: Home, turn on **Share this PC** | Switch reads "Sharing on". A session code is shown in groups of 4. Addresses are listed with **Copy** and **Copy link**. "Your ID" shows "Off" or "Set up" if no server is set. |
| 2 | Viewer: **Connect** page | Within about 1–2 s the Host appears under "On your network" with its name and address. **Refresh** rescans. |
| 3 | Viewer: click **Connect** on the Host row, enter the code | Viewer shows "Connecting to …" and then "Waiting for … to accept…". The Host window comes to the front with "Connection request", the viewer's name, "On your network, from <ip>", and a 30 s countdown. Decline has focus. |
| 4 | Host: **Accept** | Viewer shows the Host's screen. Host shows the red banner "<viewer> is controlling this PC" with a timer, and a toast "<viewer> connected to this PC". History shows an Incoming row "In progress". |
| 5 | Viewer: paste a copied share link (`http://<ip>:8080/#token=…`) into "ID or address" | Address and code fields both fill in. |
| 6 | Any Chrome or Edge on the LAN: open the share link | The plain-browser viewer shows video and accepts mouse and keyboard (v1 subset). |

### 2.2 Approval

| # | Steps | Expected |
|---|---|---|
| 1 | Connect, then on the Host click **Decline** | Viewer: "<Host> didn't accept". No automatic retry. |
| 2 | Connect, then on the Host press **Esc** | Same as Decline. |
| 3 | Connect, then wait 30 s without answering | The Host's countdown reaches "Request expired" and the dialog closes. Viewer: "<Host> didn't accept". |
| 4 | While one request is pending, connect from a second viewer | The second viewer gets "didn't accept" (403) immediately. The first request is unaffected. |
| 5 | Viewer clicks **Cancel** while waiting | The Viewer returns to the app. **The Host's dialog stays** until someone answers it or the 30 s run out. This is documented in PROTOCOL §1: the host can't see a viewer that gives up. Until then, a new attempt gets "didn't accept" (403, one pending request at a time). If the Host clicks Accept on the stale request, nothing connects and nothing changes for any current viewer. |
| 6 | Host: Settings, turn off **Ask before accepting connections**, then connect with the code | Connects without a prompt. Home footer: "Anyone with the session code connects without asking." |

### 2.3 Password and lockout

| # | Steps | Expected |
|---|---|---|
| 1 | Host: Settings, set the password to `short` | Error under the field (the engine refuses fewer than 8 characters). Nothing is saved; "No password set." remains. |
| 2 | Set an 8+ character password | Toast "Unattended access password saved". Home footer: "Unattended access is on…". |
| 3 | Viewer: connect with the password | Connects with **no** prompt on the Host. |
| 4 | Viewer: connect with a wrong code | "Wrong code or password". No automatic retry. |
| 5 | Enter a wrong code 5 times within 60 s, then try a 6th time (even with the right code) | "Too many wrong attempts". |
| 6 | Wait 60 s and connect with the right code | Works again. |
| 7 | Stop and restart sharing | A new session code. The old code now gives "Wrong code or password". |

### 2.4 Internet: connect by ID

This needs a connection server. Use a deployed one ([DEPLOY.md](DEPLOY.md)) or a local one (§3).

| # | Steps | Expected |
|---|---|---|
| 1 | Both PCs: Settings, Internet, set the Connection server, **Save** | Toast "Connection server saved". A bad value such as `example.com` gives an error under the field and is not saved. |
| 2 | Host: sharing on | "Your ID" goes from "Connecting" to "Online" and shows `123 456 789`. The ID stays the same across restarts (stored in `identity.json`). |
| 3 | Viewer: enter the ID (with or without spaces) and the code | Same approval flow, but the Host's dialog says "Over the internet". The default quality is Fastest. |
| 4 | Viewer: enter a valid-looking ID that is not online | "That device isn't online". |
| 5 | Viewer: clear the server setting, then connect by ID | Form error: "Connecting by ID needs a connection server…". |
| 6 | Stop the server process, then connect by ID | "Can't reach the connection server". Host's chip shows "Connecting" (it keeps retrying with backoff). Restart the server: the Host goes back to "Online" with the same ID. |
| 7 | Register the same identity twice (copy `identity.json` to a second PC and share on both) | The first one gets state "Error" (`replaced`) and does not reconnect. |

### 2.5 Relay (TURN)

Requires a server with `TURN_URLS` and `TURN_SECRET` set (the `deploy/` setup).

| # | Steps | Expected |
|---|---|---|
| 1 | Connect by ID between two PCs on the same network | Stats menu → Route: "Direct". |
| 2 | Put the Viewer on a phone hotspot (mobile CGNAT usually blocks direct paths) and connect by ID | Connects. Route: "Relayed". The status-dot tooltip ends with ", relayed". |
| 3 | Same as row 2, but with a STUN-only server (no TURN configured) | Often fails with "Couldn't connect to … The request was accepted, but no video link could be set up." This is the case TURN exists for. |
| 4 | `curl https://<server>/ice` | JSON with a STUN entry and a TURN entry with `username` `<expiry>:<16 hex>` (DEPLOY.md §5). |

### 2.6 In-session features

| Feature | Steps | Expected |
|---|---|---|
| Multi-monitor | Host with 2 or more displays. Viewer: **Display** menu, pick another display. | The video switches to that display. Clicks land on the right display. The remote cursor overlay hides when the Host's pointer is on a display that isn't being streamed. |
| Remote cursor | Move the Host's mouse locally | An arrow follows it over the video, in both Fit and Original size. |
| Cursor shape | While controlling, hover text, a link and a window edge on the Host | Your pointer turns into an I-beam, a hand and a resize arrow, like on the Host. |
| Smooth scroll | While controlling, scroll a long page on the Host with a touchpad, then with a mouse wheel | Touchpad glides without jumps; the wheel scrolls about 3 lines per notch. |
| Fit / 1:1 | Display → Original size | 1:1 pixels; scroll to pan. Mouse input still lands correctly. |
| Quality | Quality → Best quality / Balanced / Fastest | Stats → Bitrate settles around 12 / 6 / 2.5 Mbps on a busy screen. Best quality and Balanced reach up to 60 fps on a moving screen (as far as the host's CPU allows); Fastest up to 30. |
| Auto-downgrade | Add more than 5 % packet loss for 3 s or more (for example with [clumsy](https://jagt.github.io/clumsy/) on the Viewer, "Drop" set to 10 %) | Toast "Switched to Balanced" (or Fastest): "The link to … is losing packets." It never goes below Fastest. |
| View only | Input → View only | Mouse and keyboard no longer affect the Host. The wheel scrolls the local 1:1 view. Keys menu is disabled. |
| Host blocks control | Host banner: click **Mouse & keyboard** off | Viewer toast "<Host> turned off remote control". Input shows View only, and Control is disabled with the reason. |
| Special keys | Keys → Switch windows (Alt+Tab), Task Manager | The shortcut happens on the Host. |
| Keys stay local | Type in the Viewer's chat box | Nothing is typed on the Host. |
| Stuck keys | Hold Shift on the Viewer and Alt+Tab away from the window | Shift is not stuck on the Host (`release_all`). |
| Clipboard, Viewer → Host | Copy text on the Viewer, wait about 1 s, paste on the Host | The text arrives. |
| Clipboard, Host → Viewer | Copy on the Host, paste on the Viewer | The text arrives and is **not** echoed back. |
| Clipboard baseline | Have text on the Viewer's clipboard *before* connecting | It is **not** pushed to the Host on connect. |
| Clipboard off | Host banner: Clipboard off | Viewer toast "turned off clipboard sync"; the Clipboard button is disabled with the reason. |
| Clipboard too big | Copy about 300 KB of text on the Viewer | Toast "Clipboard not synced: The copied text is too large to send." |
| Chat | Send messages both ways | Messages appear on both sides. With the panel closed, there is an unread badge and a toast with **Reply**. Over 4 KB: "Too long to send…", and Send is disabled. Chat history survives an auto-reconnect on the Viewer. |
| Screenshot | Viewer: Screenshot | A flash, then the toast "Screenshot saved" with the path in `Pictures\RemoteDesk\`, and **Open folder**. The PNG has the streamed video's full resolution, not the window size. |
| Stats | Stats menu | Frame rate, resolution, bitrate, round trip, packets lost, Route. "Statistics appear once connected." before that. |

### 2.7 Files

| # | Steps | Expected |
|---|---|---|
| 1 | Files → Choose files (several) | The files are queued and sent one at a time with % and speed. Then "Saving on the other PC", then "Sent". Host toast "Received <name> (<size>)" with **Show in folder** → `Downloads\RemoteDesk\`. |
| 2 | Drag files onto the video | "Drop to send to …" overlay; the files are queued and the Files panel opens. |
| 3 | Send the same file twice | The Host has `a.txt` and `a (1).txt`. |
| 4 | Send a file named with path characters (for example created as `..\x.txt` from a script) | Saved as a plain file name inside `Downloads\RemoteDesk`, never outside it. |
| 5 | Cancel during "Sending" | "Cancelled". The partial file is removed on the Host. **Retry** re-sends it from scratch. |
| 6 | Host: turn **File transfer** off | Viewer: the Files button reason reads "<Host> has turned off file transfer."; dropping shows the blocked overlay. A transfer already running stops and shows "Failed. Connection lost" (the misleading text is a known quirk: `useFiles` gets a null session). The Host deletes the partial file (on the next chunk it receives, or when the session ends). |
| 7 | Oversized file (bigger than the Host's limit) | "Failed. file too large (max 4 GB)" right after the start, with nothing written. |
| 8 | Unplug the network during a large transfer | During "Connection interrupted" the transfer waits. If the session is lost it shows "Failed. Connection lost", and **Retry** works after reconnecting. |

### 2.8 Disconnect, reconnect, resume

| # | Steps | Expected |
|---|---|---|
| 1 | Viewer: **Disconnect** | Viewer returns to the app. Host: banner gone, toast "Remote session ended", History row gets a duration. |
| 2 | Host: banner **Disconnect** | Viewer: "Session ended: <Host> ended the session, or another device connected to it." **No** automatic retry. |
| 3 | A second viewer connects and is accepted | The first viewer gets "Session ended". The Host now shows the second viewer. |
| 4 | Disable the Viewer's network adapter for about 3 s, then enable it | Banner "Connection interrupted. Trying to recover…". It recovers by itself without a new session. |
| 5 | Disable the Viewer's network for about 10 s, then enable it | After 5 s: "Connection lost / Reconnecting to …, attempt 1 of 4…" with **Reconnect now** / **Stop**. When the network is back, it reconnects **without an approval prompt on the Host** (resume token). |
| 6 | As row 5, but keep the network off for more than about 20 s | The Viewer gives up after 4 attempts (1 + 2 + 4 + 8 s of backoff), well before the host's 60 s resume grace. So the "expired token, fall back to the code" path is reached in practice only through row 7. |
| 7 | As row 5, but the Host clicks Disconnect during the outage | The token is revoked. The retry falls back to the code and needs approval again. |
| 8 | Viewer: toolbar **Reconnect** during a session | A new connection using the code. The Host is asked again (if approval is on). |
| 9 | Retries exhausted (row 6) | The cover shows the last failure (for example "Connection lost" or "Can't reach …") with **Reconnect** (uses the code) and **Back**. |

### 2.9 Tray and stop sharing

| # | Steps | Expected |
|---|---|---|
| 1 | Host sharing: close the window | The window hides; sharing continues; the tray icon stays. A viewer can still connect, and the window comes back for the approval request. |
| 2 | Tray → Show RemoteDesk | The window comes back. |
| 3 | Tray → Stop sharing | Sharing stops; the UI shows "Not sharing" (`stopped` event). A connected viewer's session ends. |
| 4 | Home → turn the sharing switch off during a session | Viewer: "Session ended" (the Host closed the channel, kind `ended`), with no automatic retry. Reconnecting gives "Can't reach …" because the Host isn't listening. |
| 5 | Tray → Quit | The app exits; viewers' sessions end. |
| 6 | Settings: **Start sharing when RemoteDesk opens** on, then restart the app | Sharing starts on its own. |

---

## 3. Testing the internet path locally

You don't need a VPS to test connect-by-ID.

### 3.1 Run the server

```powershell
cd server
pnpm install
node src/index.js     # "RemoteDesk connection server on :8090, db ./data/remotedesk.db, STUN only (...)"
```

- **One PC.** Set **Connection server** to `http://127.0.0.1:8090` in Settings. Plain `http://` is
  accepted for testing. A PC can connect to its own ID: you'll see your own screen inside itself,
  but every step of the protocol is exercised.
- **Two PCs on one LAN.** Use `http://<server PC's LAN IP>:8090` on both, and allow port 8090 in
  the server PC's firewall.
- **Check it from a shell:**
  - `curl http://127.0.0.1:8090/health` should print `ok`.
  - `curl http://127.0.0.1:8090/ice` returns STUN only unless you set `TURN_URLS` and `TURN_SECRET`.
- **Server log.** It prints `host <id> online from <ip>` when the Host registers, and `offline` when
  it leaves.

To use a fresh database, delete `server/data/`. Hosts then get new IDs: the old identity gets
`bad_key`, and the Host re-registers by itself.

### 3.2 Force a real NAT

Both PCs on one LAN find a direct path through host candidates, so that tests the signaling but not
NAT traversal. To test NAT traversal:

- Put the Viewer on a **phone hotspot**, or a different network, while the Host stays on the home
  network.
- The server must then be reachable from both networks. A `127.0.0.1` or LAN-IP server is not.
  Use a deployed server, or expose the local one through a tunnel that supports WebSockets, then set
  that public `https://` URL on both PCs.
- With a STUN-only server, many mobile carriers' NAT (CGNAT) blocks the direct path. That is the
  expected failure, and it is why TURN exists. With TURN, the connection should succeed through the
  relay.

### 3.3 Confirm relayed vs direct

- **In the app:** Stats → **Route** shows "Direct" or "Relayed". It comes from the selected ICE
  candidate pair in `getStats()` (`routeOf()` in `rtc.ts`), the same data `webrtc-internals` shows.
- **In a browser (LAN path, plain-browser viewer):** open `chrome://webrtc-internals` (or
  `edge://webrtc-internals`) before connecting. Under the peer connection, find the
  candidate pair with `state: succeeded` and `nominated: true`. A `local-candidate` or
  `remote-candidate` of type `relay` means TURN. `host`, `srflx` and `prflx` mean direct.
- **In the app's WebView2:** `webrtc-internals` in a separate Edge window does not show the app's
  connections. Use the Stats menu, or start the app with
  `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=--remote-debugging-port=9223` and inspect it from
  `edge://inspect`. That remote-debugging route is untested here.
- **On the server:** coturn's log (`docker compose logs coturn`) shows allocations for relayed
  sessions.

---

## 4. Not automated yet

| Area | Gap | How it is checked today |
|---|---|---|
| End-to-end session | No automated test drives a real WebRTC connection between the UI and the engine. An earlier run used ad-hoc CDP scripts (WebView2 remote debugging plus headless Edge); they are not in the repo. The v3 proof was checked the same way: the host CLI plus headless Edge on its own page, where the right code streams video and a wrong code gets 401. | The §2 checklist |
| React components | No component or DOM tests: Viewer phases, cover cards, reconnect logic in `onPhase`, `useFiles`, the clipboard echo guard. | §2.6–2.8 |
| `rtc.ts` helpers | `toNorm`, `baseUrl`, `linkQuality` have no assertions. They are pure and easy to add to `rtc.test.ts`. | Mouse mapping in §2.6 |
| Tauri shell | No tests: commands, events, tray, window behavior. | §2.9 |
| Engine against the real server | `relay_registers_and_answers` uses a stand-in server, and `server.test.js` uses fake hosts. Nothing runs the real engine against the real `server/`. | §2.4 and §3 |
| Deploy | Caddy, the coturn configuration, `--denied-peer-ip`, cert renewal. | DEPLOY.md §5 `curl` checks, §2.5 |
| Contract drift | Constants duplicated across `lib/api.ts`, `host/` and `server/`. | §1.4, by hand |
| Performance | Encode time, latency, CPU. | Stats menu and `chrome://webrtc-internals` |
| CI | Nothing runs the suites automatically. | Run §1 before committing |

