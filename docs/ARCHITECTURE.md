# RemoteDesk architecture

This document explains where each piece of RemoteDesk lives, why it is built the way it is, and how
it handles errors. The wire contract is [PROTOCOL.md](PROTOCOL.md); this file explains the reasons
behind it. [TESTING.md](TESTING.md) covers how to check each part. [DEPLOY.md](DEPLOY.md) covers
running the connection server.

When this document and the code disagree, the code is right and this document has a bug. File and
function names below are real; search for them.

## Contents

1. [The big picture](#1-the-big-picture)
2. [Repository layout](#2-repository-layout)
3. [Key decisions](#3-key-decisions)
4. [How errors are handled](#4-how-errors-are-handled)
5. [Connection server: `server/`](#5-connection-server-server)
6. [Deployment: `deploy/`](#6-deployment-deploy)
7. [React UI: `apps/desktop/src/`](#7-react-ui-appsdesktopsrc)
8. [Host engine: `host/`](#8-host-engine-host)
9. [Tauri shell: `apps/desktop/src-tauri/`](#9-tauri-shell-appsdesktopsrc-tauri)
10. [Security model](#10-security-model)
11. [Scaling](#11-scaling)

---

## 1. The big picture

There are four programs:

- **Host engine** (`host/`, Rust). Runs on the PC being controlled. It captures the screen, encodes
  H.264, injects mouse and keyboard input, and answers WebRTC offers.
- **Desktop app** (`apps/desktop/`, Tauri 2 + React). The same app does both jobs. On the shared PC,
  the Tauri shell runs the host engine in-process and the React UI shows the code, the approval
  prompt and the red "being controlled" banner. On the viewing PC, the React UI is the WebRTC
  viewer (`features/remote-session/`: `rtc.ts` + `Viewer.tsx`).
- **Connection server** (`server/`, Node). Needed only for connecting over the internet by device
  ID. It hands out device IDs, relays the SDP offer and answer, and signs TURN credentials. It never
  carries video or input.
- **TURN relay** (coturn, configured in `deploy/`). It carries encrypted media only when the two PCs
  can't reach each other directly.

```mermaid
flowchart LR
  subgraph V["Viewer PC"]
    VUI["React UI<br/>Viewer.tsx"] --> RTC["rtc.ts<br/>RTCPeerConnection"]
  end
  subgraph H["Host PC"]
    HUI["React UI<br/>app/App.tsx, features/hosting/"] -- "invoke / host-event" --> SHELL["Tauri shell<br/>src-tauri"]
    SHELL --> ENG["host engine<br/>host/src"]
  end
  subgraph S["VPS (deploy/)"]
    CADDY["Caddy<br/>HTTPS :443"] --> SRV["server/<br/>Node :8090"]
    TURN["coturn<br/>:3478 / :5349"]
  end

  RTC -- "LAN: UDP 8081 discovery,<br/>POST /offer over HTTP :8080" --> ENG
  RTC -- "Internet: GET /ice,<br/>POST /d/&lt;id&gt;/offer" --> CADDY
  ENG -- "WebSocket /host<br/>(register, offer, answer)" --> CADDY
  RTC <-. "video + data channel<br/>(DTLS-SRTP), direct" .-> ENG
  RTC <-. "relayed only if no<br/>direct path" .-> TURN
  TURN <-.-> ENG
```

Solid arrows are signaling: small, one-off messages. Dotted arrows are the media and data channel:
WebRTC traffic encrypted end to end between the two PCs.

### LAN path

```mermaid
sequenceDiagram
  participant V as Viewer (rtc.ts)
  participant H as Host engine
  V->>H: UDP broadcast "REMOTEDESK?" to port 8081 (optional; Connect page)
  H-->>V: {"name","port","v":2}
  Note over V: createOffer, wait for ICE gathering (max 2 s), no ICE servers
  V->>H: POST http://host:8080/offer?token=<proof of code or password>&name=<viewer>
  Note over H: check secret, maybe ask the host user (up to 30 s)
  H-->>V: 200 SDP answer (or 401 / 403 / 429)
  V-->>H: WebRTC connects directly; data channel "input" opens
  H-->>V: {"t":"hello", monitors, perms, resume, ...}
```

### Internet path

```mermaid
sequenceDiagram
  participant V as Viewer (rtc.ts)
  participant S as Connection server
  participant H as Host engine
  H->>S: WebSocket /host, {"t":"register","id","key"}
  S-->>H: {"t":"registered","id","key"}
  V->>S: GET /ice
  S-->>V: STUN + TURN (24 h HMAC credentials)
  Note over V: createOffer with those ICE servers, gather (max 5 s)
  V->>S: POST /d/<id>/offer?token=<proof>&name= (held open up to 45 s)
  S->>H: {"t":"offer","sid","token","name","ip","sdp","ice"}
  Note over H: same handler as the LAN POST /offer
  H->>S: {"t":"answer","sid","status","body"}
  S-->>V: HTTP <status> <body>, the host's exact reply
  V-->>H: WebRTC: direct if NAT allows, else through coturn
```

The two paths differ only in how the offer reaches the host and which ICE servers are used. What
happens after the offer arrives (authentication, approval, lockout, the answer, the session) is the
same code on the host.

---

## 2. Repository layout

| Path | What | Why it lives here |
|---|---|---|
| `docs/PROTOCOL.md` | The contract between every pair of components | One place to change first. Every component's file header points to its section. |
| `host/` | Rust engine: a library plus a small CLI (`main.rs`) | A library so the Tauri app and the CLI share one engine. The CLI lets you test hosting without building the UI. |
| `host/static/index.html` | Plain-browser viewer served by the host | Lets any Chrome or Edge on the LAN view without installing anything. Speaks only the v1 subset (video and input). |
| `apps/desktop/src-tauri/` | Tauri shell: commands, events, tray, window | Thin glue between the engine and the UI. It is a Cargo workspace member (root `Cargo.toml`) so it builds against `host` directly. |
| `apps/desktop/src/` | React UI, both the host screens and the viewer | One app for both roles, like AnyDesk. |
| `server/` | Node connection server | A separate deployable. It runs on a VPS, not on users' PCs. |
| `deploy/` | docker-compose for server, coturn and Caddy | Infrastructure config kept apart from app code. |
| `.github/workflows/ci.yml`, `rustfmt.toml` | CI on Windows and Linux runners, and the Rust format settings | CI runs the "run before you commit" list in TESTING.md §1 on every push and PR; the Rust part on both, since much of the engine is written per system. |

The root `Cargo.toml` builds OpenH264 with `opt-level = 3` even in debug builds, because the
unoptimized C++ encoder is too slow to use.

---

## 3. Key decisions

Each entry gives the decision, the reason, the alternative that was rejected, and where to see it
in the code.

### 3.1 The viewer always makes the offer, in one HTTP request

**Decision.** The viewer creates the `RTCPeerConnection` with a receive-only video transceiver and
the `input` data channel, and POSTs the offer. The host only answers (`connect()` in
`apps/desktop/src/features/remote-session/rtc.ts`).

**Why.** The viewer always knows how to reach the host (an address, or an ID on a server), but the
host has no way to reach the viewer. A POST that returns the answer needs no extra channel. On the
LAN, the host's tiny HTTP server is enough, and the plain-browser viewer can use it from its own
origin.

**Rejected.** A WebSocket signaling channel on the LAN. It would add a protocol, a state machine on
both sides and reconnect handling, all to carry two messages.

### 3.2 Non-trickle ICE

**Decision.** The viewer waits for ICE gathering to finish (or for `GATHER_MS`: 2 s on the LAN,
5 s by ID) and then sends one offer that already contains every candidate. The host does the same
before it answers (PROTOCOL §5.2: "non-trickle: wait for gathering, then POST the offer").

**Why.** With trickle ICE, each candidate is sent as it is found, which needs a two-way message
channel for the whole setup. Non-trickle keeps signaling to one request and one response, and that
is what makes §3.1 and §3.3 possible. The cost is up to a few seconds of gathering before the POST.
That is why `GATHER_MS.id` is longer: TURN allocations take a few round trips.

**Rejected.** Trickle ICE. It connects a bit faster but needs a persistent channel in both paths.

**Error handling.** Gathering has a timeout, not a requirement to complete. A slow or dead STUN or
TURN server costs at most the timeout, and the offer goes out with whatever was gathered.

### 3.3 One offer path for LAN and internet

**Decision.** The connection server forwards the viewer's token, name, IP and SDP to the host over
its WebSocket. The host feeds them into the same offer handler that `POST /offer` uses. You can
check this: both `host/src/signal.rs` (HTTP) and `host/src/relay.rs` (WebSocket) call
`handle_offer(...)`; only the `Via::Lan` / `Via::Internet` tag and the ICE server list differ.

**Why.** Authentication, approval, the lockout, resume tokens and "one viewer at a time" are
security logic. Two copies would drift apart, and a security fix made in one would be missing from
the other. The host's answer is passed back unchanged (§3.10), so the viewer handles both paths with
the same code. In `rtc.ts` the only differences are the URL, the `/ice` fetch and two extra status
codes (404, 504).

**Rejected.** Having the server check the session code. That would give the server the host's
secret-checking job and its state, and it would make internet sessions follow different rules from
LAN sessions.

### 3.4 The server never sees media

**Decision.** The server relays SDP only. Video and input travel over WebRTC: directly between the
PCs, or through coturn when no direct path exists. Either way they are encrypted with DTLS-SRTP
(data channel: DTLS/SCTP) using keys only the two PCs have.

**Why.**
- **Cost and scale.** One small VPS can serve thousands of hosts because each one costs a socket and
  a few messages per session (DEPLOY.md, "Scaling").
- **Privacy.** A compromised server can't record sessions passively.
- **Latency.** A direct path has no extra hop.

**Rejected.** A media relay inside the server, like VNC-style proxies. Every session would go
through the VPS and the VPS would see plaintext.

**Limit.** The server relays the SDP, which carries the DTLS fingerprints. A malicious server could
rewrite both sides' SDP and sit in the middle. The server is therefore trusted for the integrity of
signaling. See [§10](#10-security-model).

### 3.5 coturn REST credentials (`use-auth-secret`)

**Decision.** `iceServers()` in `server/src/turn.js` builds a TURN username
`<unix expiry>:<hash of the client's IP>` and a credential `base64(HMAC-SHA1(TURN_SECRET, username))`, valid for 24 h (`TURN_TTL_S`). coturn is
started with `--use-auth-secret` and the same secret (in its config file, not on its command line) and recomputes the same HMAC.

**Why.** The two services share no state, only the secret. There is no user database in coturn, no
provisioning call and nothing to clean up. A leaked credential expires by itself.

**Rejected.**
- Static TURN users in `turnserver.conf`: a leaked password works forever.
- coturn's database backend: another stateful service to run.

**Error handling.**
- `configFromEnv()` throws if `TURN_SECRET` is still the `.env.example` placeholder `change-me`.
  The server refuses to start instead of handing out credentials anyone could forge.
- If `TURN_URLS` or `TURN_SECRET` is missing, `/ice` returns STUN only. That is enough on a LAN and
  for most home networks.
- coturn drops the expiry and counts `--user-quota` by the rest of the username. With one fixed name
  there, all clients would share a single quota; the hash (keyed, IPv6 by /48) gives each its own.
- Because `/ice` gives credentials to anyone, coturn limits what one client can do:
  `--user-quota=48` (high enough for an office or a mobile carrier behind one IP), `--max-bps=2000000`, `--no-tcp-relay`, and `--denied-peer-ip` for every
  private range (`deploy/docker-compose.yml`).

### 3.6 SQLite, primary-key queries only, no writes on reconnect

**Decision.** `openDb()` uses the built-in `node:sqlite` with one table:
`devices(id PRIMARY KEY, key_hash, created_at)`. There are only two statements:

- `SELECT key_hash FROM devices WHERE id = ?`
- `INSERT` of a new ID.

A host that reconnects only runs the SELECT. Nothing (no "last seen", no counters) is written after
an ID is created.

**Why.**
- The state is tiny and rarely written. An embedded DB means no DB server to deploy.
- `node:sqlite` needs no native npm module, so the Docker image is `node:24-alpine` plus `ws` and
  nothing else.
- The dangerous moment is a server restart: every host reconnects within about 30 s. With PK reads
  only, that wave costs one indexed lookup per host and no write-lock contention.
- WAL mode with `synchronous = NORMAL` avoids an fsync per insert on the single event-loop thread.
- `busy_timeout = 1000` makes a briefly locked DB (an operator's `sqlite3` shell, a backup) wait
  instead of failing.

**Keys.** The 256-bit key is stored as SHA-256, not bcrypt. It is random, not a human password, so
a slow hash adds nothing. The comparison uses `timingSafeEqual`.

**Rejected.**
- Postgres, which was in the original plan: a second service for one table.
- Storing presence in the DB: presence lives in memory (`online` map), where it belongs.

**Error handling.**
- An ID collision (`SQLITE_CONSTRAINT_PRIMARYKEY`, errcode 1555) retries with a new random ID, up to
  20 times.
- Any other DB error is thrown. The WebSocket handler's try/catch turns it into one terminated
  connection (§4.3).

### 3.7 Per-IP limits

**Decision.** `limiter(max, windowMs)` is a fixed-window counter per IP. These limits are applied:

| Limit | Value | Where | Stops |
|---|---|---|---|
| `GET /ice` | 30/min | `iceLimit` | Mass TURN-credential minting |
| `POST /d/<id>/offer` | 20/min, counted **before** the ID lookup | `offerLimit` in `offer()` | ID enumeration (a 404 costs the same as a hit) and code guessing through the server |
| New `/host` sockets | `WS_PER_MIN` (60/min) | `wsLimit` | Socket floods |
| Open `/host` sockets | 200 per IP | `WS_PER_IP`, `socketsPerIp` | Memory growth |
| New device IDs | `NEW_IDS_PER_HOUR` (30/h) | `idLimit` in `register()` | DB growth |
| Wrong secrets on the host | 5 in 60 s, then 60 s lockout | `Limiter` in `host/src/auth.rs` | Guessing codes or passwords |

**Why these numbers.** They are generous for sockets because an office NAT can put many hosts
behind one IP, and they all reconnect together after a server restart. Minting IDs creates DB rows,
so it is limited much harder. A known ID re-registering is never limited by `idLimit`; the test
"one IP cannot mint unlimited device IDs" checks that.

**Which IP.** The client IP is `req.socket.remoteAddress`, or the **last** `X-Forwarded-For` entry
when `TRUST_PROXY=1`. Earlier entries are written by the client, so they could be faked. Caddy
puts the real client address last. DEPLOY.md tells you not to publish an AAAA record, because a single IPv6
client controls a /64 and per-IP limits would mean nothing.

**Rejected.** A shared rate-limit store such as Redis. It isn't needed for one process (§3.8).

**Note.** When over the limit, `/host` sockets are `terminate()`d without a reply. The host treats
that like any other disconnect and backs off, which is what you want under abuse.

### 3.8 One process holds all live state

**Decision.** `online` (ID → socket) and `pending` (sid → waiting HTTP response) are in-memory `Map`s
in `createSignaling()`. The spot is marked `ponytail:` in `server/src/signaling.js`.

**Why.** An offer must reach the socket of the host it is addressed to. With one process, that is a
map lookup. With several, you need a shared registry and pub/sub. For the expected load, one
instance is enough (§11), and it keeps `signaling.js` at about 190 lines.

**Rejected.** Redis from day one.

**Consequence.** Restarting the server drops every host connection. `close()` handles this
gracefully: it terminates sockets, answers pending viewers `404 offline`, and force-closes stalled
connections after 2 s. Hosts reconnect on their own with backoff.

### 3.9 Events over polling

**Decision.** The engine pushes changes to the UI as `host-event` events (PROTOCOL §4):
`request`, `connected`, `chat`, `online`, and so on. The UI re-reads `host_status` when an event
says something changed (`onEvent` in `features/hosting/useHosting.ts`). Polling is used only where no event exists or as a
safety net:

- `STATUS_POLL_MS = 15000` in `useHosting.ts`, only while sharing, "only catches one that got lost".
- The clipboard poll in `Viewer.tsx` (`CLIP_POLL_MS = 1000`). The webview has no clipboard-change
  event. The poll is cheap because `clipboard_read(since)` returns `text: null` until the OS
  clipboard sequence number changes, so no clipboard text is copied while nothing changed.

**Why.**
- A request prompt or "connected" banner must appear at once, not on the next poll tick.
- The red banner exists so the user knows someone is in control. It can't lag.

**Order matters.** `useHosting.ts` subscribes to events first and then calls `refresh()`, so a change
that happens between the two isn't missed. That is the comment "after subscribing, so a change in
between isn't missed".

The approval countdown in `RequestModal` (`features/hosting/Host.tsx`) counts down to the host's own deadline
(`expires_ms`, computed by `secondsLeft()`), not to a local 30 s timer. The UI can never show
"Accept" for a request the host has already expired.

### 3.10 Status codes mirrored end to end

**Decision.** The host's HTTP status is the error vocabulary everywhere:

| Status | Meaning |
|---|---|
| 200 | Accepted |
| 401 | Bad secret |
| 403 | Declined, timed out, or another request is pending |
| 429 | Locked out |

Over the internet, the host sends `{"t":"answer","status","body"}`. `answer()` in `server/src/signaling.js`
checks the status against `ANSWER_STATUSES` and `settle()` writes it to the viewer's HTTP response
unchanged. The server adds only its own codes:

| Status | Meaning |
|---|---|
| 404 `offline` | Unknown or offline ID |
| 504 `timeout` | The host didn't answer in 45 s |
| 400 / 413 | Malformed or oversized request |
| 429 | Server-side rate limit |

`rtc.ts` maps the codes to a `Failure` kind:

| Status | `Failure` kind |
|---|---|
| 401 | `auth` |
| 403 | `declined` |
| 429 | `locked` |
| 404 (internet only) | `offline` |
| 504 (internet only) | `timeout` |
| fetch threw | `unreachable` |
| anything else | `other` |

`failText()` in `Viewer.tsx` turns each kind into a sentence.

**Why.** The viewer gives the same message for a wrong code on the LAN and over the internet, and
nobody has to translate errors between layers. The server can't invent host decisions: an `answer`
with a status outside the allowed set is `bad_request` and the socket is closed.

### 3.11 Message size is checked as serialized UTF-8

**Decision.** Every data-channel message must fit in `MAX_MSG = 262144` bytes **after**
`JSON.stringify` and UTF-8 encoding. The check is `fitsMsg()` in `lib/api.ts`. The host advertises
`a=max-message-size:262144`.

**Why.** Chrome's `RTCDataChannel.send()` throws on messages over the negotiated maximum. JSON
escaping can make text much bigger than its length:

| Character | Serialized size |
|---|---|
| `"` | 2 bytes |
| a control character | 6 bytes (`\u0001`) |
| `é` | 2 UTF-8 bytes |

A check on `text.length` would pass, and then `send()` would throw. `rtc.test.ts` pins the exact
boundaries, for example 131 061 `é` fit and 131 062 don't.

**Where it matters.**
- **Clipboard.** Too-large text isn't sent, and the user gets a "Clipboard not synced" toast.
- **Chat.** Chat has its own smaller limit, `MAX_CHAT = 4096` bytes, checked in `ChatPanel`.
- **Files.** Files are sent as binary 16 KB chunks (`FILE_CHUNK`), so they never hit the limit.

### 3.12 Resume tokens

**Decision.** `hello.resume` gives the viewer a single-use 32-hex-character token. If the session
drops, an automatic reconnect sends the token instead of the session code. The host accepts it
without asking its user, while the session is live and for 60 s after it ends (PROTOCOL §1).

**Why.** Without it, a Wi-Fi blip in an attended session means the host user has to click Accept
again, and they may not be at the PC. With it, the reconnect is silent. The rules keep it safe:

- **Single-use.** The token is consumed only when a session started with it actually connects. An
  attempt whose ICE fails doesn't burn it, so a retry can still use it.
- **Short-lived.** 60 s after the session ends.
- **Revoked** when the host user clicks Disconnect, when a newer viewer replaces that session,
  when sharing stops, and when the password or account login that first let the viewer in is changed or gone.
- **Locked out like any secret.** A wrong or expired token counts toward the lockout.

**Viewer side** (`Viewer.tsx`):
- `resume.current` holds the latest token from `hello`.
- The auto-retry and "Reconnect now" use it: `setAttempt(a => ({ ..., resume: resume.current }))`.
- If an attempt with a token fails with `auth` (expired or revoked), `onPhase` falls back to the
  session code or password. A code may ask the host user again, and works only if no session has
  connected with it since: the host replaces the code after each session it let in.
- The manual **Reconnect** button tries the token first too, for the same reason.
- `connect({ resume: true })` proves a token like a session code (PBKDF2 key, `v3.`), whatever its
  shape; without the flag a 32-hex token would be taken for a password.

**Rejected.**
- Reusing the session code silently: that would ask the host user again every time.
- A long-lived "trusted viewer" credential: a much bigger thing to steal.

**Host side** (`host/src/auth.rs`, `Resumes`; see §8):
- A session's token is registered only once it connects (`add`).
- A session that drops by itself starts the 60 s grace (`ended`, from `Guard::drop`).
- A session that is kicked has its token revoked (`revoke`).
- Disconnect clears every token (`clear`).
- `consume` at connect time is what makes a token single-use even when two attempts race.

### 3.13 The contract is written first and mirrored by hand

**Decision.** `docs/PROTOCOL.md` is the source of truth. `apps/desktop/src/lib/api.ts` mirrors its
types and limits by hand:

- `HostOptions`, `HostStatus`, `HostEvent`;
- `MAX_MSG`, `MAX_CHAT`, `FILE_CHUNK`, `APPROVAL_S`, `DEFAULT_PORT`;
- `QUALITIES`.

The file says "host/ has the same numbers: change both together". The server's limits are in the
constants at the top of `server/src/signaling.js` and `accounts.js`, and the tunable ones in
`config.js`.

**Why.** Three languages (Rust, TypeScript, JavaScript) share one small protocol. Code generation
would add a build step for about 20 types.

**Cost.** The numbers can drift. TESTING.md lists the checks that catch this.

### 3.14 RTP timestamps come from encode time, and both ends log where frame time goes

**Decision.** The host packetizes H.264 itself (`TrackLocalStaticRTP` plus
`rtc::rtp::packetizer::new_packetizer` in `session.rs`). Each frame's RTP timestamp is
`random start + (encoded_at − session start) × 90 kHz`, wrapping as RTP does.

**Why.** We used to call `TrackLocalStaticSample::write_sample` with the time since the last
frame. Inside webrtc-rs, the packetizer stamps a frame with its running total *before* adding
that frame's duration (rtc-rtp 0.21.3, `packetizer/mod.rs`). So every frame carried the
previous frame's time. Capture delivers frames only when the screen changes, so the gaps are
uneven. Shifted by one frame, they look like network jitter, and the viewer's jitter buffer grows
to cover it.

We tried `prev_dropped_packets` and rejected it: it also skips sequence numbers, which the viewer
reads as packet loss.

**Measured** (6–12 min soak on one laptop: 1080p, motion 5 s on / 3 s off, viewer on the same
machine):

| | Old build | Fixed build |
|---|---|---|
| Jitter buffer, per frame | 120–240 ms (peaks 3.6 s) | 7–22 ms |
| Dropped frames | 603 | 3 |
| Keyframe requests (PLI) | 9 | 0 |
| Viewer decode | 1–187 ms | about 1 ms |
| Viewer fps in motion | 1–20 | 25–26 |

Host memory stayed flat at 84–100 MB, with 21–23 threads and about 271 handles. We saw no leak
in either build.

**How to verify.**

- **Host.** The host logs one line every 10 s (`STATS_EVERY` in `capture.rs`):
  `video: fps | rgba->yuv ms | encode ms (max) | send wait ms | kbps | IDR`.
  - A nonzero `send wait` means the 8-frame queue is full: the network side is the bottleneck.
  - A high `encode` value at low fps means the CPU encoder is the bottleneck.
- **Viewer.** The Stats menu shows Decode, Jitter buffer, Dropped frames and Keyframe requests,
  read from `getStats()` in `rtc.ts`.
  - On a LAN, the jitter buffer should stay in the low tens of ms.
  - A jitter buffer in the hundreds of ms with no packet loss points to timestamps again.
- **Ignore `freezeCount`.** A static screen counts as a freeze there, so it isn't shown.

**Cost.** We own about 15 lines of packetizing that the sample track used to do for us.

### 3.15 The host adapts its bitrate to the viewer's packet loss

**Decision.** The encoder's bitrate follows `Bwe` in `capture.rs`, up to the quality preset's
bitrate. `Bwe` is the loss-based half of Google Congestion Control (draft-ietf-rmcat-gcc §6), fed
by the RTCP receiver reports the viewer's browser sends about once a second:

- Over 10% lost: cut by half the loss fraction (20% lost means 10% lower).
- Under 2% lost: climb 8% a report.
- In between: hold.
- **Bounds.** The result stays between `MIN_BPS` (300 kbps) and the preset. Capture applies it to
  the running encoder (`set_bitrate`, openh264's `ENCODER_OPTION_BITRATE`), from the next frame.

**Why.**

- **The fixed bitrate overran weak links.** Before this, the host sent at the preset whatever the
  link could take. On a slow uplink, queues filled, latency grew by seconds, then packets dropped
  and the picture broke.
- **The viewer's `adaptQuality` was too coarse.** It only steps down one preset after 3 s of loss
  and never steps back up.
- **Why the browser measures.** webrtc-rs 0.21 has a congestion-control framework but no estimator
  (only a constant-bitrate example). The browser already counts what it loses.
- **Why not REMB (the browser's delay-based estimate).** The first version also capped the bitrate
  whenever REMB fell. Measured over 75 s on localhost, REMB read 9 kbps rising to 62 kbps while the
  host was really sending up to 2.2 Mbps with no loss: it had nothing to do with the link. The
  browser's receive-side estimator needs the `abs-send-time` RTP header extension, which we don't
  send. Following such a number, any small dip (62 → 60 kbps) would have cut the bitrate to the
  300 kbps floor, and climbing back takes 30 s or more, which looks like heavy blur and lag after
  the screen was idle. So `goog-remb` is no longer negotiated.

**Measured.**

| Check | Result |
|---|---|
| Unit test: bitrate change mid-stream | Output dropped from 182 KB to 22 KB per 20 frames (about 260 kbps against a 300 kbps target), from the first frame after the change |
| Local link (no congestion) | Receiver reports arrive, loss stays 0%, target stays at the preset |

**How to verify.**

- **The feedback arrives.** The host logs `bandwidth: viewer sends receiver reports, loss N%` once.
  If it's missing, adaptation is blind.
- **Backoff happens.** Every 10 s the `video:` line ends `N kbps of T target`. `bandwidth: down to
  N kbps` marks each backoff of more than 10%.
- **On a real weak link** (far from the Wi-Fi router, or a phone hotspot), the target should drop
  within a few seconds once packets are lost. The Stats bitrate should then climb back over about
  20 s once the link clears.

**Cost and limits.**

- **Loss only.** A link whose router buffers a lot shows rising delay well before loss, and we only
  react at the loss. ponytail: add `abs-send-time` and use REMB again if that lag shows up.
- **IDR bursts can trigger a backoff.** A 2 s IDR arrives as one burst; on a lossy link its packets
  are the ones that drop. Climbing back takes about 20–30 s (8% a second). ponytail: no pacing.
- **Frame rate stays at the preset.** At very low bitrates the picture gets blurrier, not choppier.

### 3.16 Sliced encoding and 60 fps

**Decision.** The encoder cuts each frame into slices of at most `SLICE_BYTES` (16 KB,
`max_slice_len`), with openh264's automatic thread count. Best quality and Balanced allow up to
60 fps, Fastest up to 30.

**Why.**

- **One slice uses one core.** openh264 parallelizes by slice. With the old single slice, a moving
  1080p frame took 23 ms on one core whatever the thread count, so 30 fps was the ceiling and
  heavy scenes dropped below it.
- **Why 16 KB, not packet-sized.** 1100-byte slices would each fit one RTP packet, so a lost packet
  would only damage a strip. But that is 25+ slices a frame, and the viewer's browser then decoded
  far slower (table below), so the picture lagged by most of a second. With 16 KB a frame has a
  handful of slices, which is enough for the encoder's threads and costs the browser nothing.
- **60 fps is what the host's own screen does.** Frames are still sent only when the screen
  changes, so a still screen costs nothing more.

**Measured** (1920×1080, a detailed pattern moving every frame, i7-10610U, 4 cores / 8 threads):

| Encoder setup | Encode per frame | Size per frame |
|---|---|---|
| One slice, automatic threads (before) | 23 ms | 26 KB |
| One slice, 4 threads | 23–32 ms | 26 KB |
| 1200-byte slices, 1 thread | 25 ms | 27 KB |
| 1200-byte slices, 4 threads | 10–12 ms | 27 KB |
| 1100-byte slices, automatic threads (now) | 11 ms | 27 KB |

With RGBA→YUV at about 3.5 ms, a frame takes about 15 ms, inside the 16.7 ms a 60 fps frame allows.

End to end, host and headless Edge viewer on the same laptop, the soak motion window (5 s moving,
3 s still), 10 s averages:

| Host build | Viewer fps | Viewer decode | Jitter buffer | Dropped frames |
|---|---|---|---|---|
| One slice, 60 fps cap | 10–19 | 0.8 ms | 7–10 ms | 0 |
| 1100-byte slices | 5–18 (26 received) | 5–67 ms | 330–750 ms | 634 |
| 16 KB slices (now) | 31–40 (about 60 while moving) | 0.9 ms | 9–11 ms | 0 |

Host encode in the last run: 11.6–12.0 ms per frame.

**How to verify.** Move a window around on the host with Stats open on the viewer: Frame rate
should go well past 30, with Decode around 1 ms and Dropped frames not climbing. The host's
`video:` log line shows the fps reached and the encode time.

**Cost and limits.**

- **More CPU.** Twice the frames on a busy screen, spread over all cores.
- **Weaker CPUs or 4K** won't reach 60; the capture channel keeps only the newest frame, so the
  frame rate degrades to what the CPU manages, never into a growing delay.
- ponytail: the next step is the GPU encoder (Intel Quick Sync, NVIDIA NVENC, AMD AMF, all through
  Windows Media Foundation): a few ms per frame at any resolution, and no GPU→CPU copy.

### 3.17 Accounts: the server lists devices, certified device keys let you in, revoked ones don't

**Decision.** Signing in to the same account on several PCs lists them to each other (Home, "Your
devices") and connects in one click, with no code and no Accept prompt. The server stores which device
IDs belong to which account. What opens a PC is a **device key** of the viewer's own that the account
certified; the account key that certifies comes from the password and never leaves the PC it's typed
on. "Remove" (with the password) revokes a PC's device key, and every other PC refuses it from then on
(PROTOCOL §5.3).

**Why this design.**
- **A server that could let people in would be the weakest point.** Whoever runs it, or breaks into
  it, would control every signed-in PC. Hosts check certificates themselves; the server can't make one.
- **Revocation needs a secret the stolen PC doesn't have.** The first version gave every PC one shared
  random key, so a stolen PC held exactly what the others held: no check could tell them apart. The
  password is the one thing the thief lacks, so it signs both certificates and the revoked list.
- **Not "replace the shared key".** Rotating a shared key after a theft means getting the new key to
  every remaining PC. Unattended PCs have nobody to type the password, and handing the key out through
  the server would trust the server or need per-PC keys anyway. Per-PC keys plus a signed list need no
  key distribution at all.
- **Signatures, not MACs.** Hosts and viewers only need to check certificates, so they keep the account's
  public key: nothing a PC stores lets it certify anyone.
- **The device ID is signed**, so the server can't send a login meant for one of your PCs to another.
- **The list is versioned and signed as one message**, so the server (or a stolen PC's still-valid
  login, before it's revoked) can't roll it back or trim it. The server checks the signature too, so a
  garbage list can't replace a real one for PCs that log in later.
- **Every device key that logged in stays listed until it's revoked**, also after logging out and for PCs that
  never share. Certificates don't expire, so a key the owner can't see is one they can't lock out.
- **The relay refuses revoked keys too.** A host that was off during a revocation starts with its old
  list; until its app loads the new one, the server's check covers the internet path.
- **Linking rides on `register`.** A sharing PC already holds its device ID key and its WebSocket;
  sending the login token there proves both at once, and a register with no token unlinks, so the
  list can't drift from what each PC says.

**Trade-off.** The account's public key (in every certificate) lets whoever has one guess the password
offline, at 600 000 PBKDF2 rounds a guess: the same cost, and in practice the same parties (whoever runs
or breaks into the server), as the `auth` hash the server already stores. Hence the 12-character minimum.

**Where.**
- Server: `openDb()` in `db.js` (`accounts.pub/revoked`, `sessions.device`, `device_keys`, `revoke()`), `/account/*` in
  `accounts.js` (`/account/revoke` checks the signature with `node:crypto`), `register()` linking and the
  `ac1.` check in `signaling.js`. Tests: the account tests in `server.test.js`, ending with
  `revoking a device key ends its logins…`.
- Host: `auth.rs` (`account_offer_ok`, `account_answer`, `cert_matches`, `MAX_REVOKED`); `handle_offer`
  in `signal.rs` (`ac1.` → `Auth::Account`: no prompt, code not spent; the answer is signed, `Proof::Account`);
  `validate_options` in `types.rs`. `Account`'s `Debug` prints nothing. Test: `account_logins` (vectors from
  Node's Ed25519).
- App: `features/authentication/account.ts` (derivation, certificates, `revokedOk`, `revokeNext`, server
  calls), `useAccount.ts` (`signIn`, `openMine`, `revokeMine`, storing newer lists), `MyDevices.tsx`
  (the list, `LockOut`), `rtc.ts` (`memberProof`, `memberAnswerOk`). Tests: `account.test.ts` (vectors,
  lists, against the real server), `rtc.test.ts` (a stand-in host speaking `ac1.`).

**Rejected.**
- The server vouching for "same account" in the offer: simplest, but the server becomes a master key.
- One shared random account key (the first version): can't revoke a stolen PC.
- OPAQUE for the password login: a vetted PAKE would stop the server from testing guesses against
  `auth`, but the account public key in every certificate gives the same test anyway; not worth a new
  dependency on both sides until that changes.
- Password reset: impossible without giving the server the account key. Recovery is a new account.

### 3.18 One app, also in the browser

**Decision.** Phones, tablets, Linux and Macs use the same React app as the Windows app, served by Caddy next to the
connection server. `lib/api.ts` is the only place that knows: `inApp` is false in a browser, and `lib/web.ts` stands in for
the Rust side (device name, downloads). Screens hide what a browser can't do: sharing, LAN discovery, folders.

**Why.** One web page covers every system at once, with no app store and no separate code to maintain.

- **Touch** (`touch.ts`): a small state machine turns fingers into the existing mouse messages, so hosts need nothing new. A
  gesture keeps its meaning until all fingers are up. Pinching zooms only the picture on the phone.
- **Typing** (`Keyboard.tsx`): phone keyboards send no key codes, they edit a text field. We send the difference after each
  edit as `text` messages and backspaces, which also gets autocorrect right.
- **Only by ID:** the page is https, and browsers block plain http requests to a PC on the network from there. Video still goes
  directly between the two devices when it can.

**The price.** The page comes from the server, so for the web app "the server can't read your password" holds only as long as
nobody tampers with the server. The Caddyfile's Content-Security-Policy allows only its own scripts and no framing.

**Rejected.** Native Android and iOS apps: two more builds, and an Apple developer account, for the same screens.

### 3.19 Linux hosts: ask the desktop on Wayland, just do it on X11

**Decision.** `linux.rs` picks one of two ways when `WAYLAND_DISPLAY` is set or not: `portal.rs` (the
`org.freedesktop.portal.RemoteDesktop` portal, with the picture over PipeWire) or `x11.rs` (x11rb). Both give `capture.rs`
the same `Screen` as Windows does; everything above it is the same code.

**Why.** Wayland lets no program see the screen or type by itself, and current GNOME has nothing but Wayland. The portal is
the one interface GNOME and KDE both offer for it.

- **`Host::start` waits for the user's answer.** So "sharing is on" always means the screen can be seen, and a refusal is an
  error in the place where the user just clicked. The portal's restore token is kept (sealed), so it asks once.
- **Without permission to control, starting fails** and says why. GNOME's switch for it is off by default; a PC that can be
  watched but ignores the mouse would look like a bug.
- **When the desktop ends the sharing** (its Stop button, a locked screen), the host stops too and doesn't ask again by itself:
  that button must mean stop.
- **The pointer** comes as data beside the picture, so the viewer draws it as with Windows hosts. Its shape isn't known.
- **Text the keyboard layout doesn't have is pasted** (Shift+Insert), because GNOME silently drops such characters. The clipboard
  is held meanwhile, so nothing is sent to the viewer, and put back after.
- **X11 pictures are taken only when the server reports damage**, at most `fps` times a second, and once a second anyway.
- **RemoteDesk's own window is an X11 window even on Wayland** (`GDK_BACKEND=x11`). Wayland tells nobody whose window is under
  the pointer; Xwayland does for its own, which is what keeps guests out of our window (§10).

**Rejected.** xcap on Linux: on Wayland it asks at every start and has no input; on X11 it copies the screen in a loop, changed
or not, into a queue without a limit. `uinput` for input: needs root or a udev rule.

### 3.20 Mac hosts: xcap and enigo, with the edges in `mac.rs`

**Decision.** Pictures come from xcap (ScreenCaptureKit) and input goes through enigo (CGEvent), as on Windows. `mac.rs` has
what they don't: permissions, whose window is under the pointer, the clipboard's counter.

- **`Host::start` fails until both permissions are there** (Screen Recording, Accessibility), as with GNOME's portal: a host
  that shows only the wallpaper or ignores the mouse would look broken. The first try makes macOS ask.
- **Everything is in points**, the unit of the pointer and of window positions. Retina screens are captured at that size too
  (`OutputSize::Logical`): OpenH264 can't take 5K, and four times the pixels would cost the frame rate.
- **A click waits for the pointer** (`Injector::arrive`, at most 20 ms). enigo clicks where macOS says the pointer is, which is
  the old place for a moment after a move, and viewers send the two together.
- **Ctrl becomes Command in the viewer**, not here: only it knows which keyboard its user has (`macKey` in `rtc.ts`). The right
  Ctrl stays Control, because a terminal needs Ctrl+C.
- **Our own window** (§10): `CGWindowList` gives the windows front to back with their owners. See-through ones over the whole
  screen (the Dock's) are skipped, or none of ours would ever be found.
- **App Nap is off once sharing has started**, so a hidden window doesn't make the host slow to answer.
- **The app is signed ad hoc** (`signingIdentity: "-"`): Apple Silicon runs nothing unsigned. macOS ties permissions to the
  signature, so without a real certificate a new build has to be allowed again.

**Rejected.** The login keychain for `vault.rs`: every new ad-hoc build would ask for the keychain password.

## 4. How errors are handled

The rules below apply to every component. The per-file sections show where each one is used.

### 4.1 Fail closed at trust boundaries

Anything that comes from the network is checked, and anything unexpected is refused, not guessed
at.

**Server, host socket.**
- The first message must be a valid `register` within `REGISTER_TIMEOUT_MS` (10 s), or the socket
  is terminated.
- Malformed JSON, a non-string `t`, or a malformed `register` or `answer` gets
  `{"t":"error","code":"bad_request"}` and a close.
- An `answer` for a `sid` that wasn't sent to *this* socket is ignored:
  `if (!ws.sids.has(sid)) return`. One host can never answer for another. The test "a host cannot
  answer another host's offer" checks this.

**Server, viewer side.**
- The offer body must parse as `{"type":"offer","sdp":string}`.
- `token` and `name` must be at most 256 characters (`MAX_PARAM`).
- The body must be at most 64 KB (`MAX_BODY`). This is checked twice: against `Content-Length`, and
  while streaming in `readBody()`.
- A malformed URL is a 400, not a crash.

**Server config.** The `.env.example` TURN secret is refused at start-up. `TRUST_PROXY` must be
exactly `"1"`.

**Host** (PROTOCOL §1). A secret that matches nothing counts toward the lockout. This includes an
expired resume token. Only one approval request can be pending, and a second one gets 403. Input
messages are ignored while `perms.control` is off. Files are refused while `perms.files` is off.

**UI.**
- **Host settings are validated by the engine before they are saved.** `updateSettings()` in
  `features/settings/useSettings.ts` awaits `updateHostOptions(...)` and calls `setSettings` only if it resolves. A setting
  the engine would reject (a password shorter than 12 characters, a bad server URL) never reaches
  localStorage, so the next "Start sharing" can't fail on it.
- **Bad server data is treated as unreachable.** `rtc.ts` treats a `/ice` response whose
  `iceServers` isn't an array the same as an unreachable server.

**coturn.** It refuses to relay to private, loopback, link-local, CGNAT, multicast and IPv6-mapped
ranges (`--denied-peer-ip`). This stops a TURN client from using the VPS to reach its own internal
network.

### 4.2 First failure wins (`rtc.ts`)

One connection attempt can fail in several ways at nearly the same time. For example, the fetch
aborts, ICE fails, and the data channel closes. `connect()` reports only the first:

```ts
const fail = (f: Failure) => {
  if (signal.aborted || finished) return;
  finished = true;
  clearInterval(statsTimer); clearTimeout(dropTimer);
  o.onState('failed', f);
};
```

`state()` is guarded the same way, so a late `connected` event can't revive a session that was
already reported as failed. `close()` aborts `signal`, so nothing at all is reported after the UI
has let go of a session.

**Why.** The Viewer acts on the failure kind: it may retry, or fall back from a resume token to the
code. Two different failures for one attempt would schedule two retries, or show the wrong message.

The async setup in `connect()` throws `Failure` objects (`throw { kind: 'auth' } satisfies
Failure`), and one `catch` at the bottom routes them to `fail()`. Anything else (an exception from
`setRemoteDescription`, invalid JSON) becomes `{ kind: 'other', detail }`.

**ICE states.**
- `disconnected` shows `interrupted` and starts a 5 s timer (`ICE_RECOVER_MS`), because ICE often
  recovers by itself. Only if it doesn't recover is that a `network` failure.
- `failed` is immediate.
- If the data channel closes while ICE still says `connected`, the host closed the session. That is
  reported as `ended`, which is never retried.

### 4.3 Contain the blast radius

**One bad message costs one connection, not the process.** The WebSocket `message` handler in
`server/src/signaling.js` wraps `register` and `answer` in try/catch and terminates only that socket:

```js
// An exception here (e.g. SQLite busy/full/IO error) would otherwise crash the whole process
// and drop every host; costing one connection is the right blast radius.
```

An uncaught exception in a `ws` event handler would kill Node and disconnect every host in the
world. The test "a DB error costs one connection, not the process" holds a write lock longer than
`busy_timeout`. It checks that the register fails, `/health` still answers, and registration works
again afterwards.

**Other examples:**
- `ws.on('error', () => {})`: errors such as `maxPayload` exceeded are followed by `close`, which
  does the cleanup. Without a listener, `ws` would throw.
- **HTTP handler.** `HttpError` marks expected client errors (400, 413), which are answered and not
  logged. Anything else is logged as `request failed:` and answered with a 500. Both set
  `Connection: close`, so an oversized body doesn't have to be drained.
- **React.** `main.tsx` wraps the app in an error boundary (`Boundary`). A render crash shows "Something
  went wrong" with a Reload button instead of a blank window. A blank window would also hide the
  "being controlled" banner. Hosting runs in Rust, so reloading the UI doesn't end a session.

### 4.4 Idempotent cleanup

Several events race to finish one pending offer: the host's answer, the 45 s timer, the viewer
closing the request, and the host disconnecting.

- `take(sid)` removes the entry, clears the timer and unlinks it from the host's `sids`. It returns
  nothing if the entry is already gone.
- `settle()` replies only if `take()` returned a response.
- `reply()` does nothing if the response has already ended.

So every path can call `settle()` freely, and exactly one reply goes out. A late answer after a 504
is ignored and the host stays connected; there is a test for this.

### 4.5 Errors are shown where they happen, in plain words

**Kinds of UI error:**
- **Form errors** appear under the field, for example `pwErr` and `serverErr` in `Settings.tsx`,
  and `connect()` in `useConnect.ts` returning a string.
- **Session failures** appear on the viewer cover with an action (`failText()`, Reconnect or Back).
- **Background failures** become an error toast (`fail` in `app/App.tsx`).

**Ignored on purpose:**
- `clipboardWrite(...).catch(() => {})` in `onHostMsg`: the clipboard may be locked by another app,
  and the next change will sync.
- `catch { /* clipboard busy, or not running inside Tauri */ }` in the clipboard poll.
- `un.catch(() => {})` for `onHostEvent` when the UI runs in a plain browser during development.

### 4.6 Retry only what can succeed

`Viewer.tsx` retries automatically only when all of these hold:

- the session had been established (`since !== null`);
- the failure is in `TRANSIENT` (`network`, `unreachable`, `other`, `offline`, `timeout`);
- fewer than `MAX_RETRIES = 4` attempts have been made.

The waits are 1, 2, 4 and 8 s.

It never retries `auth`, `declined`, `locked` or `ended`. Retrying a wrong code just walks into the
lockout, and retrying after the host user clicked Disconnect would undo their decision. `offline`
and `timeout` are retried because a host whose internet blipped re-registers within seconds.

Hosts reconnect to the server with backoff of 1 s doubling to 30 s with ±20 % jitter (PROTOCOL
§5.1), so a server restart doesn't bring every host back in the same millisecond. They don't
reconnect after `replaced`: another copy of this identity is online, and fighting over the ID would
loop forever.

---

## 5. Connection server: `server/`

### `server/src/`: one module per domain

| File | What |
|---|---|
| `app.js` (~110 lines) | `createServer(cfg)`, which returns `{ server, close }`: wires the modules together, owns the HTTP router (`/health`, `/ice`, `/d/<id>/offer`, `/account/*`), CORS, the one timer, and `close()`. Re-exports `configFromEnv`, `ipKey` and `normEmail` for `index.js` and the tests. |
| `config.js` | `configFromEnv()`: env → config object, refusing unsafe values (§4.1). |
| `db.js` | `openDb()`: tables, migrations, and the device, account and session queries. |
| `limits.js` | `limiter()` (§3.7) and `ipKey()`. |
| `http.js` | `reply()`, `HttpError`, `readBody()`, `MAX_BODY`. |
| `signaling.js` (~190 lines) | `createSignaling()`: the host WebSocket registry (`online`), `register()`, `answer()`, and the offer relay (`offer()`, `pending`, `take()`, `settle()`). |
| `accounts.js` | `createAccounts()`: the `/account/*` routes and their limits; `normEmail()`. |
| `turn.js` | `iceServers()` and `TURN_TTL_S` (§3.5). |
| `index.js` | Entry point (below). |

**Why split by domain, and why a factory.** Each file is one thing you would change on its own:
TURN credentials, the account routes, the live host registry. `createServer` takes a config object
and returns the server without listening. The tests start real servers on port 0 with an in-memory
DB (`DB_PATH: ':memory:'`) and short timeouts (`OFFER_TIMEOUT_MS`, `REGISTER_TIMEOUT_MS`), with no
mocking. They import only `app.js` (hence its re-exports), so the modules behind it can move freely.

**Why `ws` plus `node:http`, with no framework.** There are a handful of HTTP routes and one
WebSocket path. Express would add a dependency and middleware ordering for no benefit. The only npm dependency
is `ws`.

**How an offer flows** (`signaling.js`):

1. **Rate limit.** `offer()` checks the per-IP rate limit first.
2. **Validation.** It reads and validates the body.
3. **Lookup.** It looks up the ID in `online`. If the ID is missing, the viewer gets `404 offline`.
4. **Pending entry.** It creates a random 128-bit `sid` and stores `{res, timer, ws}` in `pending`.
   It adds the `sid` to that host socket's `sids` set.
5. **Forward.** It sends the offer to the host, with fresh ICE servers for the host to use.
6. **Wait.** The HTTP response stays open until one of these settles it:
   - `answer` from that host;
   - the 45 s timer (504);
   - the host's socket closing (404);
   - the viewer giving up (`res.on('close')` → `take()`).

**Timeouts.**
- `requestTimeout: 15_000` and `headersTimeout: 10_000` stop slow-body clients from holding sockets
  for Node's default 5 minutes.
- `requestTimeout` covers receiving the request only. It does not cover the up-to-45 s wait for the
  answer.

**Heartbeat.**
- One `setInterval` in `app.js` (`PING_MS`, 30 s) calls `signaling.heartbeat()`, which pings every
  socket and terminates those that missed the last pong, and prunes the rate-limit maps (and, hourly,
  devices unseen for `DEVICE_TTL_DAYS`).
- The host side also has an idle timeout and reconnects if the server goes quiet. That is engine
  internals; see §8.

**CORS.** `Access-Control-Allow-Origin: *` on every response, including errors. The viewer runs in
the app's webview, which is a different origin. The token is the access control, and the server
uses no cookies or ambient credentials, so `*` exposes nothing.

**Logs.**
- `host <id> online from <ip>` and `host <id> offline`.
- Unexpected errors.
- Never keys or tokens.

### `server/src/index.js`

**What.**
- Reads the env and listens.
- Logs whether TURN is on.
- On the first `SIGTERM` or `SIGINT`, it runs `close()` and exits. The `stopping` flag ignores a
  second signal.

**Why it is separate.** The tests import `app.js` without starting a listener or installing signal
handlers.

### `server/Dockerfile`

`node:24-alpine`, production dependencies only, runs as the unprivileged `node` user. `/data` is
created and given to `node`, so the named volume inherits that ownership and the DB is writable.
`node:sqlite` needs Node 24 (`"engines": {"node": ">=24"}`).

### `server/test/server.test.js`

The tests are integration tests against a real server and real WebSocket clients. TESTING.md lists
what each one covers.

---

## 6. Deployment: `deploy/`

`deploy/docker-compose.yml` runs three containers. DEPLOY.md is the operator guide. This section
explains the choices.

### Caddy

Caddy terminates TLS with an automatic Let's Encrypt certificate, using a one-line `caddy
reverse-proxy` command. It proxies HTTP and WebSocket to `server:8090` and appends
`X-Forwarded-For`.

**Why Caddy.** Automatic certificates without certbot and cron. HTTPS also matters because:
- the host's WebSocket carries viewers' tokens;
- the viewer POSTs the session code in a query string.

### `server` service

The server has no published port, so only Caddy can reach it. That is why `TRUST_PROXY: "1"` is
safe here, and only here.

### coturn

| Setting | Why |
|---|---|
| `network_mode: host` | Publishing 16 000 relay ports through Docker's proxy is slow. |
| `user: "0:0"` | Root only to read Caddy's 0600 certificate. coturn drops to `nobody` after start-up (`--proc-user`). |
| `--min-port=49152 --max-port=65535` | Every ICE agent allocates a relay per TURN URL while gathering, so a small range runs out fast. |
| `--no-tcp-relay`, `--max-bps`, `--user-quota=48`, `--no-multicast-peers`, `--denied-peer-ip=...` | Anyone can get a credential from `/ice`, so each client must be harmless (§3.5). |
| TLS on 5349 with Caddy's certificate | Gets through networks that allow only TLS. coturn reads the certificate only at start-up, hence the weekly restart cron job in DEPLOY.md. |

### Logging

Docker's json-file log driver never rotates logs by default. The `x-logging` anchor caps every
container at 3 × 10 MB.

---

## 7. React UI: `apps/desktop/src/`

### Layout

| Folder | What |
|---|---|
| `main.tsx`, `App.css` | Entry point (§4.3) and the one stylesheet for the app screens. |
| `app/App.tsx` (~165 lines) | The shell: navigation, toasts, and the host-side banner, chat and approval modal. It calls the feature hooks and passes their results down. |
| `components/ui.tsx` | Shared widgets with no feature logic. |
| `lib/` | `api.ts` (the Tauri contract), `settings.ts` (`Settings`, `Account`, `DEFAULT_SETTINGS`, `hostOpts`), `utils.ts` (`useStored`, `addMsg`, formatters, `uid`, shared data types). |
| `features/remote-session/` | The viewer: `rtc.ts`, `Viewer.tsx`, `Chat.tsx`, `Files.tsx`, `Menu.tsx`; the Connect page and `useConnect.ts` (`connect()`, the current target, recents). |
| `features/hosting/` | `Home.tsx`, `Host.tsx` (banner and approval modal), `useHosting.ts` (status, events, the safety poll, incoming chat). |
| `features/authentication/` | `account.ts`, `AccountSettings.tsx`, `useAccount.ts` (§3.17). |
| `features/devices/` | `MyDevices.tsx` ("Your devices"). |
| `features/settings/` | `Settings.tsx`, `useSettings.ts` (`updateSettings()`, the theme). |
| `features/address-book/`, `features/history/` | `Book.tsx`, `History.tsx`. |

**Why folders by feature.** A change to one feature (the viewer, accounts, hosting) touches one
folder, and its state lives in that folder's hook rather than in one big `App.tsx`. Only what two
features share goes in `lib/` or `components/`. A feature imports another feature's file only where
it uses that feature's logic (`account.ts` reuses `hex` and `readCapped` from `rtc.ts`).

### Principles

**Plain modules for non-React logic.** `rtc.ts` is framework-free, and pure helpers are exported
from it. `rtc.test.ts` imports them and runs directly in Node with `--experimental-strip-types`.
That is why `rtc.ts`, `lib/utils.ts` and `account.ts` (run by `account.test.ts`) import with the `.ts`
extension. A comment in each says so.

**Effects are rare, by design.** There are 27 `useEffect` calls in about 3 000 lines. Every one
synchronizes with something outside React:

- an `RTCPeerConnection`;
- a timer;
- a DOM or window listener;
- a Tauri event subscription;
- `localStorage`;
- the native `<dialog>`.

**Nothing else needs an effect:**
- **Derived values are computed during render.** For example `live`, `controlling`, `clipReason`,
  `filesReason` and `chatReason` in `Viewer.tsx`, and `next` in `useFiles`.
- **User actions do their work in the event handler.** For example `connect()` in `useConnect.ts`,
  `updateSettings()` in `useSettings.ts`, `toggleSharing()` in `app/App.tsx`, and `saveServer()` in
  `Settings.tsx`.

**Why.** An effect that copies props into state, or reacts to state to do an action, renders twice,
can loop, and hides cause and effect. `eslint-plugin-react-hooks` v7 with the React Compiler rules
(`eslint.config.js`) flags most of these patterns, and `pnpm lint` runs it with `--max-warnings 0`.

**`useEffectEvent` for callbacks from long-lived subscriptions.** The session effect in
`Viewer.tsx` depends only on what defines a connection:

```ts
}, [address, byId, server, code, myName, attempt]);
```

But its callbacks need the *current* `quality`, `perms`, `hello`, `since`, `clipOn` and
`attempt.resume`. If they were listed as dependencies, changing the quality would tear down the
WebRTC session and reconnect. `onPhase`, `onHostMsg` and `onStats` are wrapped in `useEffectEvent`,
so they always see the latest render's values and aren't dependencies. The same pattern appears in:

- `onEvent` in `useHosting.ts`, which reads `chatOpen` without re-subscribing to `host-event`;
- `firstRun` in `app/App.tsx`, which reads the settings once at mount;
- `loginEnded` in `useAccount.ts`, which runs when the device list says the server ended this login;
- `receive` in `Chat.tsx`, which reads `open`.

**Rejected.** `useRef` mirrors of state, kept in sync by hand. It is the same idea, but easy to
forget to update.

### `lib/api.ts`

**What.** The typed mirror of PROTOCOL §4: the Tauri commands as one-line `invoke` wrappers, the
`HostEvent` union, and the limits and presets from §1 and §3 (`MAX_MSG`, `MAX_CHAT`, `FILE_CHUNK`,
`APPROVAL_S`, `DEFAULT_PORT`, `QUALITIES`). It also defines `utf8Len` and `fitsMsg` (§3.11).

**Why here.** It is the one file where the UI meets the contract. If the Rust shell renames a field,
`tsc` errors appear at every caller.

**Errors.**
- `invoke` promises reject with the engine's error string. `errText()` turns any rejection into a
  display string.
- `saveScreenshot` passes raw PNG bytes as the invoke body, so there is no base64 or JSON overhead.

### `features/remote-session/rtc.ts`

**What.** The viewer:

- `connect(opts)` returns a `Session` with `send`, `sendBinary`, `drain`, `onMessage`, `setInput`,
  `keys` and `close`.
- Pure helpers: `toNorm` and `fromNorm` (letterbox math), `linkQuality`, `adaptQuality`, `baseUrl`,
  `classify` (device ID vs address), `fmtId`, `serverUrl`, `routeOf` and `parseLink`.

**Why framework-free.** WebRTC objects and DOM listeners have their own lifetimes. Keeping them out
of React means:

- one `connect()` call owns one attempt;
- one `close()` frees everything: an `AbortController` removes every listener (`{ signal }` on each
  `addEventListener`), and `close()` also closes the peer connection and clears the timers.

The Viewer holds a `Session` and nothing else.

**Notable choices:**

**Low latency.** `jitterBufferTarget = 0` on the video receiver.

**Batched mouse moves.** Pointer moves are combined with `requestAnimationFrame`, so at most one
`move` is sent per frame.

**Clicks.**
- `pointerdown` sends a `move` before the `btn` so the click lands exactly where it was made.
- Moves over the black letterbox bars are ignored, except during a drag (then they are clamped).

**Wheel.** Deltas are added up and sent in 120ths of a notch (Windows' `WHEEL_DELTA`; 100 px = one
notch), as fractional notches. `deltaMode` lines and pages are converted to pixels first.
- **Why fractions.** Whole notches made touchpad scrolling jumpy: small swipes sent nothing until
  they added up to 100 px, then jumped 3 lines at once. Windows itself takes partial notches (that's
  how precision touchpads scroll smoothly), so the host injects exactly what the viewer saw.
- **How to verify.** Scroll a long web page on the host with a touchpad from the viewer: it glides
  instead of stepping. A mouse wheel still scrolls 3 lines per notch.
- **Older hosts** truncate the fractions, so only whole notches reach them.

**Keyboard.** Keys go to the host only when the stage has focus, or in fullscreen, unless the key is
aimed at our own UI (`isLocal()`: inputs, buttons, `.rv-local`). Text typed into the chat box never
reaches the remote PC.

**Releasing held keys.** `release_all` is sent on window blur, stage blur, a hidden tab, `pagehide`
and `beforeunload`. Otherwise a key held down while focus left would stay down on the host.

**Phases and timers.**
- `waiting` is shown if the answer takes longer than 800 ms (`WAITING_AFTER_MS`), because that
  means the host user is being asked.
- The answer timeout is 45 s on the LAN and 50 s by ID. Both are above the host's 30 s approval
  window, and 50 s is also above the server's 45 s, so the viewer sees the server's `504`, not its
  own abort.
- `/ice` has its own 10 s timeout (`ICE_FETCH_TIMEOUT_MS`), so a hung server can't hang
  "Connecting…" forever.

**Stats.**
- `updateStats()` runs every second. It computes bitrate and loss over that interval.
- The route (direct or relayed) comes from the selected candidate pair's local and remote candidate
  types (`routeOf`): `relay` on either side means relayed.

**Error handling.** See §4.2.

**`send()` returns false instead of throwing** when the channel isn't open. Callers decide: chat
keeps the draft, files fail with "Connection lost".

### `Viewer.tsx`

**What.** The session screen:

- the toolbar (Display, Quality, Input, Keys, Clipboard, Chat, Files, Screenshot, Stats,
  fullscreen, Reconnect, Disconnect);
- the cover cards for connecting, waiting and failed;
- the remote-cursor overlay;
- drag-and-drop;
- the auto-reconnect.

**Effects, each for one external system:**

| Effect | Syncs with |
|---|---|
| Session | `connect()` and `close()`, keyed on `attempt` |
| Auto-reconnect timer | `setTimeout` |
| Input mode | `session.setInput(controlling)` |
| Clipboard poll | `clipboard_read` every second |
| Video geometry | the video `resize` event and a `ResizeObserver` |
| Fullscreen and keyboard lock | `fullscreenchange` |
| Menus | outside click and Escape |

**Clipboard sync without echo.**
- The first read after connecting is a baseline and is never pushed. Connecting must not send
  whatever was already on your clipboard.
- Host text written locally is remembered in `lastClip`, so the next poll doesn't send it back.
- `clipGen` detects a host write that raced with a read in flight. That read is discarded and
  re-done from the old sequence number.
- `same()` ignores CRLF vs LF differences.

**Remote cursor.**
- The host sends `cursor` messages.
- `placeCursor()` maps them back with `fromNorm()` onto the same box the video fills, and moves an
  SVG with `transform`. It does this outside React state, so a 30 Hz cursor doesn't re-render the
  toolbar.
- `v:false`, meaning the pointer is on another monitor, hides the SVG.
- **Shape.** `s` is the host pointer's shape as a CSS cursor name (`text` over text, `pointer` over
  links, the resize arrows on window edges...). While you control, your own pointer stands in for the
  remote one, so `s` goes into the `--host-cursor` CSS variable that `.rv-screen.is-control` uses as
  its `cursor`. Only names in `HOST_CURSORS` are applied: a host could otherwise send `url(...)` and
  make the viewer fetch it. In View only the overlay stays an arrow.

**Automatic quality.**
- `onStats` feeds `adaptQuality()`.
- After 3 one-second ticks in a row with more than 5 % loss, the viewer steps down one preset, sends
  `quality`, and shows a toast. It never steps below Fastest.
- The `'auto'` default starts at Balanced on the LAN and Fastest by ID.

**Older hosts.** A v1 host sends no `hello`. Control is allowed (`perms?.control ?? true`), and
every v2 feature is disabled with the reason "runs an older RemoteDesk that doesn't support this".

**Screenshots.** The current frame is drawn to a canvas at native resolution. `toBlob` encodes it
off the main thread, and the bytes go to `save_screenshot`.

### `Chat.tsx`, `Files.tsx`, `Menu.tsx`

**`useChat`.**
- Lives in the Viewer, not per session, so chat history survives a reconnect.
- Subscribes with `session.onMessage`.
- Adds a sent message to the history only if `send()` returned true.

**`useFiles`.** Sends one file at a time:

1. `file_start`.
2. 1 MB disk reads, sent as `FILE_CHUNK` (16 KB) binary slices.
3. `file_end`.
4. Wait for `file_done`.

Details:

- **Backpressure.** Before each chunk, `await s.drain(HIGH_WATER)` waits until the channel's send
  buffer is at most 1 MB. Without that, a fast disk would grow `bufferedAmount` without bound.
- **Listens from the start.** It listens for `file_done` before sending anything, because the host
  can refuse early (transfers off, too big). Then it stops sending.
- **Cancel.** Cancel aborts with the reason `CANCEL` and sends `file_cancel`, so the host deletes
  the partial file. Cancel isn't offered while "Saving on the other PC": the host already has the
  whole file and ignores `file_cancel` then.
- **Session loss.** Losing the session aborts with "Connection lost" and marks the item `failed`.
  **Retry** re-queues the file under a new id, because the host has discarded the old one.

**`Menu.tsx`.** `Menu` (toolbar popover) and `Option`. The open-menu id lives in the Viewer, so
only one menu is open at a time.

### `app/App.tsx` and the feature hooks

**What `App.tsx` holds.**
- The address book and history (`useStored`), navigation and toasts (`fail` turns any rejection
  into an error toast).
- The host-side red banner and chat, and the approval modal.
- The wiring: it calls `useHosting`, `useSettings`, `useConnect` and `useAccount` and passes what
  they return to the pages.

**Why the banner and modal are here.** They are outside the page switch and outside the Viewer, so
they show on every screen. The Viewer can't hide the "being controlled" banner or the approval
dialog.

**`useHosting`** (`features/hosting/useHosting.ts`): the host status, the event subscription and
the safety poll (§3.9), and incoming chat with its unread count.

**`useSettings`** (`features/settings/useSettings.ts`): the stored settings and the theme. Settings
flow (§4.1): `updateSettings()` asks the engine first and saves only accepted values. The host keys
are listed in `HOST_KEYS`.

**`useConnect`** (`features/remote-session/useConnect.ts`), `connect()`:
- Validates before anything is recorded: by ID needs a server; an address must parse with
  `baseUrl()`; the code can't be empty.
- Returns an error string for the form, or null.
- **Recent entries never store the code.** `scrubRecent` also removes codes saved by older versions.
  A stale code replayed from Recent would only count toward the host's lockout.

**`RequestModal` key.** The modal is keyed by the request's `id`, so a new request remounts it and
restarts its state.

### The other screens and shared files

| File | What | Notes |
|---|---|---|
| `lib/utils.ts` | Shared data types, `useStored` (localStorage-backed state), `useNow`, `addMsg`, formatters, `secondsLeft`, `uid` | `useStored` survives corrupt JSON by falling back to the default. Passwords in it are stored sealed (`seal`, DPAPI); `App.tsx` seals older plain-text ones on the first start. |
| `lib/settings.ts` | `Settings`, `Account`, `DEFAULT_SETTINGS`, `hostOpts` | `hostOpts` turns the settings into the engine's `HostOptions`. |
| `features/hosting/Host.tsx` | `ControlBanner` (live permission toggles, chat, Disconnect) and `RequestModal` | Decline has focus by default, so Enter or Space can't accept by accident. Escape (`onCancel`) declines. Accept is disabled once the countdown reaches 0. "On your network" vs "Over the internet" comes from `via`. |
| `features/hosting/Home.tsx` | Sharing switch, Your ID (online state), session code, addresses with copy-link | The online chip mirrors `HostStatus.online`. |
| `features/remote-session/Connect.tsx` | `ConnectForm` (pasting a share link fills both fields), LAN discovery list, recents | Discovery results from a page you already left are dropped (`stale` flag). |
| `features/address-book/Book.tsx`, `features/history/History.tsx` | Address book (optional saved secret for one-click connect) and session history | History is capped at 200 entries, recents at 8. |
| `features/devices/MyDevices.tsx` | `useMyDevices` (polls the device list every 15 s), `MyDevices` (Home) | A list fetched for an earlier login is never shown for a new one. Own PCs connect only while online; offline ones can be removed. PCs that only logged in, or logged out, are listed below with Remove. |
| `features/authentication/` | `AccountSettings` (Settings), `useAccount` (`signIn`, `signOut`, `openMine`, `removeMine`, `loginEnded`), `account.ts` | Sign-up asks for the password twice: there's no reset. |
| `features/settings/Settings.tsx` | Device, security, internet server, viewing, folders | `serverUrl()` normalizes the URL before it is sent to the engine. Errors show under the field. |
| `components/ui.tsx` | Icons, `Copy`, `Switch`, `SecretInput`, `ConfirmButton`, `Toasts`, `ChatPanel` | `ChatPanel` enforces `MAX_CHAT` in UTF-8 bytes. Error toasts and toasts with a button stay 10 s, others 6 s. At most 4 toasts are shown. |

### `main.tsx` and `eslint.config.js`

- `main.tsx` mounts the app in `StrictMode` inside the error `Boundary` (§4.3).
- `eslint.config.js` uses `typescript-eslint` recommended plus `reactHooks.configs.flat.recommended`,
  and ignores `src-tauri`.

---

## 8. Host engine: `host/`

The engine is a Rust library (`host/src/lib.rs` and its modules) plus a small CLI (`main.rs`). The
Tauri shell and the CLI both drive it through one type, `Host`.

**Why modules, not crates.** Each file is one responsibility (types, shared state, the WebRTC
session, the data channel, signaling, secret checks, capture, input, …), so a change is read and
reviewed in one place. They stay modules of one crate: they share `pub(crate)` state (`Shared`,
`Live`) and constants, and separate crates would turn that into public API and slower builds with no
boundary that needs it yet. Split a crate out when something real needs one, such as a second
consumer or a platform-specific backend.

### Threads and the runtime, and why both

The engine mixes plain threads with a tokio runtime on purpose:

- **Blocking libraries.** `tiny_http`, `enigo`, `arboard`, `xcap` (`x11rb`, PipeWire) and OpenH264 are blocking APIs.
  They run on plain threads.
- **Async library.** webrtc-rs is async, so it runs on the runtime.
- **The approval wait.** It blocks for up to 30 s, so `handle_offer` must never run on an async
  worker. The HTTP path gives each request its own thread, and the relay path uses
  `spawn_blocking`. Both call `rt.block_on(answer(...))`.

`Host::start` creates these threads and tasks:

| What | Started by | Notes |
|---|---|---|
| HTTP server thread | `signal::serve` | One extra thread per request. |
| Discovery responder | UDP 8081 | If the port is taken, it logs `LAN discovery off` and sharing continues without discovery. |
| Input thread | | Owns the `input::Injector` and receives `(Msg, Rect)` over a channel. All injection is serialized on one thread. |
| tokio runtime | | Runs sessions and the relay. |
| Relay task | `restart_relay` | Only when `server` is set. |

Each connected session adds:

| What | Kind | Does |
|---|---|---|
| `capture::stream` | Thread | Captures and encodes the screen. |
| `poll_host` | Thread | Watches the host's cursor and clipboard. |
| Keyframe-request task | Task | Turns viewer keyframe requests into `want_idr`. |
| Data-channel task and its sender task | Tasks | Read the viewer's messages; send the host's. |

### `lib.rs`

**What.** The module list, the constants several modules share (`MAX_MSG`, `MAX_CHAT`,
`GATHER_TIMEOUT`, `OUT_QUEUE`, …), small helpers (`clean`, `now_ms`, `new_token`), and `Host`, the
public API. Everything else is a module by responsibility, below.

**`clean()`.** Strips control characters and invisible bidi/format characters from any name shown
to a person: the device name, the viewer name, discovered names and file names. Without it, a
viewer named `invoice\u{202E}fdp.exe` would display as `invoiceexe.pdf`.

**`Host`** (the public API):

- `update_options` restarts the relay only when `server` changed, and ends a session whose password or account login
  no longer holds (`Shared::drop_invalid`). A session let in by a code stays.
- `set_permissions` releases held input when control is turned off, and tells the viewer.
- `respond` answers the pending request.
- `disconnect_viewer` clears **all** resume tokens and kicks the live session and any session still
  connecting, those whose offer is only being answered included (`Shared::epoch`).

**`Drop for Host`** shuts everything down in order:

1. Declines the pending request.
2. Stops discovery, kicks sessions, unblocks and joins the HTTP thread.
3. **Frees the port.** It pokes the port over loopback until it is free. tiny_http on Windows can't
   wake its accept thread by connecting to `0.0.0.0`, so without this the port stays bound and
   "Stop sharing" → "Start sharing" would fail. The test `stop_frees_the_port` covers this.
4. Aborts the relay.
5. Shuts the runtime down on a plain thread, because tokio panics if a runtime is dropped inside
   async code.

### `types.rs`

**Public types.** `HostOptions`, `Account`, `Perms`, `Via`, `OnlineState`, `Online`,
`ApprovalRequest`, `SessionInfo`, `Peer` and `HostEvent` are the PROTOCOL §4 serde shapes. The shell
serializes them as they are, so the field names are the contract.

**`validate_options()`.** The single validator. It is used by `Host::start`,
`Host::update_options`, and the shell's `update_host_options` when not sharing. It does three
things:

- **Normalizes:** an empty password or server becomes none, the trailing `/` is stripped, and a
  blank name becomes the PC's name.
- **Rejects:** passwords under 12 characters (`MIN_PASSWORD`) or shaped like a session code
  (`looks_like_code()`, 16 hex digits: the viewer would prove it as a code, §10), plain `http://`
  servers outside this network, and servers that aren't `http(s)://` or that contain whitespace, `?`
  or `#`. A query or fragment would end up inside the derived `/host` WebSocket URL.
- **Cleans the device name** with `clean()`.

### `state.rs`

**`Shared`.** The state every thread sees. Each field has its own `Mutex`:

- options;
- permissions;
- the pending approval;
- the live session;
- the lockout `Limiter`;
- the resume-token store `Resumes`;
- the online state.

It also holds a `kick: Notify` and the `on_event` callback. **`Live`** holds one viewer's session:
its outgoing queue, monitor, quality, monitor rect, `stop` flag, `want_idr`, clipboard echo guard,
its own resume token, and the token it was accepted with.

**`clip_msg()`** builds a `clip` message and returns `None` if it would be over `MAX_MSG` once
serialized (the test `clip_fits_serialized`).

**`Guard`.** Its `Drop` does the cleanup on every exit path:

- sets `stop`, which ends capture and `poll_host`;
- calls `release_all()` so no key or button stays held;
- starts the resume token's 60 s grace (`Resumes::ended`);
- clears `Shared::session` *only if it is still this session*;
- emits `Disconnected`.

Doing this in `Drop` means an early `return`, or a panic, can't skip it.

### `session.rs`

**`ice_servers()`.** Converts the browser-style `RTCIceServer[]` JSON from the server into
webrtc-rs servers. It drops entries webrtc-rs would reject, such as a bad URL or TURN without
credentials. One bad entry would otherwise fail the whole peer connection. The rule is: degrade to
fewer ICE servers rather than fail the session.

**`answer()`.** Builds one peer connection per offer:

- **Codec.** H.264 constrained baseline, `profile-level-id=42e01f`, `packetization-mode=1`, payload
  type 102. The code comment calls it "browser-decodable"; constrained baseline is the profile
  every WebRTC browser must support.
- **RTCP feedback.** None beyond the defaults. `goog-remb` was tried and dropped (§3.15).
- **Interceptors.** The default ones (NACK, and RTCP feedback so the viewer sends PLIs), plus
  `ViewerFeedback` at `FEEDBACK_SLOT`.
- **Data channel limit.** `SctpMaxMessageSize::Unbounded`, which is 256 KB in webrtc-rs and matches
  `MAX_MSG`.
- **ICE servers.** Those from the relay, or none on the LAN.

It then sets the remote description, creates the answer, and waits up to `GATHER_TIMEOUT` (5 s) for
gathering. It spawns `stream_session` and returns the local description as JSON. Any error becomes
a 500 with the error text, logged as `offer failed`.

**`stream_session()`.** The life of one session:

1. **Wait for connection.** It waits until ICE reports `Connected`, or until a kick. If it gets
   `Failed`, `Closed` or a kick first, it closes and returns. The current viewer is untouched:
   "a newcomer whose ICE fails leaves the current session alone".
2. **Check again** (`Shared::admit`), since the offer was accepted seconds ago. It closes if its resume token is gone
   (otherwise it's used up now), its password or account login no longer holds, its session code was replaced, or
   someone else connected or was disconnected meanwhile. So a code that was just used can't let in a second viewer.
3. **Take over.** `kick.notify_waiters()` replaces the current session. Then it arms its own
   `kicked` future *before any `.await`*, sets itself as `Shared::session`, registers its new resume
   token, creates the `Guard`, and emits `Connected`. The order matters: a Disconnect click must
   reach either the old session or this one, never land in between.
4. **Stream.** It spawns the capture thread, `poll_host` and the feedback task, then loops. The
   feedback task turns keyframe requests into `want_idr`, and reports into `net_bps` (§3.15). Each
   encoded frame is packetized and written as RTP, stamped with its encode time (§3.14). The loop
   ends when:
   - the capture thread ends;
   - ICE fails or closes, or the data channel closes;
   - the session is kicked.
5. **End.** If kicked (replaced, or Disconnect clicked), its resume token is revoked: "this viewer
   must not come back on its own". The peer connection is closed and the `Guard` is dropped.

`Disconnected` is deliberately ignored in `on_connection_state_change`. It is often a short blip,
and webrtc-rs moves on to `Failed` by itself if it doesn't recover.

### `feedback.rs`

**`ViewerFeedback`** is an RTCP interceptor. webrtc-rs swallows inbound RTCP at the end of the
interceptor chain unless one marks it `DeliverToApplication`. This interceptor sits last and marks
only the packets the session acts on:

- **PLI and FIR.** Without them the viewer's keyframe requests never reach the encoder, and after
  packet loss the picture would stay broken until the next timed keyframe.
- **Receiver reports.** Bandwidth adaptation reads loss from them (§3.15).

### `channel.rs`

**`channel_task()`.** Owns the data channel:

- Its sender drains the outgoing queue in a separate task, so no send is ever cancelled half-way.
- It sends `hello` when the channel opens.
- It passes each message to `route()`.
- When the channel closes, it releases held input and tells the session to end now instead of
  waiting for ICE to time out.

**`route()`.** The trust boundary for everything the viewer sends. Anything that doesn't parse,
has the wrong type, or has an unknown `t` returns `None` and is ignored. It never panics or closes
the channel; the test `routing_survives_bad_input` feeds it 14 kinds of junk. It gates on
permissions:

- **Input** (`move`, `btn`, `wheel`, `key`) only while `perms.control` is on. `release_all` is
  always allowed. A `move` is ignored until capture has published the monitor rect, so it can't
  land at (0,0).
- **`clip`** only while `perms.clipboard` is on, and at most `MAX_MSG`.
- **`chat`** at most 4096 bytes, otherwise dropped.
- **`monitor`** only for an index that exists. **`quality`** only for a known preset name.
- **Files:**
  - `file_start` is refused when transfers are off or the size is over `MAX_FILE` (4 GB). It also
    abandons a previous unfinished file.
  - A chunk that would go past the declared size aborts the file.
  - `file_end` is checked against the byte count, and the file is flushed before it is reported
    done.
  - `file_cancel` drops the file, which deletes it.

**`poll_host()`.** One thread per session:

- **Cursor.** Every 33 ms it reads the host pointer and its shape (`cursor_shape()`). It sends
  `cursor` only when the `(position-on-streamed-monitor, monitor rect)` key or the shape changes, so
  switching monitors sends an update even if the pointer stands still. When the pointer is off the
  streamed monitor, it sends `v:false`.
- **Shape.** On X11, `cursor_shape()` takes the cursor's name from XFixes; on Wayland it is always `default`. On Windows it asks for the current cursor handle (`GetCursorInfo`) and
  compares it with the standard system cursors (`LoadCursorW(NULL, IDC_*)`), which are shared handles.
  A match becomes its CSS twin (`IDC_IBEAM` → `text`, `IDC_HAND` → `pointer`...); an app's own cursor
  image becomes `default`. A hidden pointer also reads `default`: Windows hides it on a PC with no
  mouse plugged in, and the viewer must not lose its pointer then. Sending custom cursor bitmaps is
  left for later.
- **Clipboard.** Every 15 ticks (about 500 ms), and only while clipboard sync is allowed, it checks
  `clipboard_seq()` (Windows `GetClipboardSequenceNumber`) and reads the text only if that changed.
  Text equal to `last_clip` (what the viewer last set) isn't echoed back. Text over `MAX_MSG` once
  serialized (`clip_msg()`) is logged and skipped.

### `platform.rs`

`device_name()`, `clipboard_text()`, `clipboard_seq()`, `cursor_shape()` and `set_clipboard_text()`:
the system calls outside capture and input, per system. One `Clipboard` stays open for the whole run: on Linux the program
that copied serves the text for as long as it can be pasted. They are public because the Tauri shell uses some of
them too (`device_name`, the clipboard commands).

### `signal.rs`

**What.** HTTP signaling, and `handle_offer`: the one place that decides whether an offer gets in. The
secret checks it calls are in `auth.rs`; every test of the two stays here, because they drive
`handle_offer`.

**`bind_http()`** tries ports 8080–8089 and reports which one it got. **`serve()`** handles each
request on its own thread, because an offer can wait 30 s for approval. This is marked `ponytail:`:
fine on a LAN, but a pool would be needed if this were exposed more widely.

**`respond_http()`** has these routes:

| Route | Response |
|---|---|
| `GET /` | `static/index.html`, embedded at compile time with `include_str!` |
| `OPTIONS /offer` | 204 |
| `POST /offer` | The offer result |
| Anything else | 404 |

Every response gets the CORS headers plus `Access-Control-Allow-Private-Network: true`. The body is
read capped at `MAX_BODY + 1` (64 KB + 1), so an oversized body is detected without reading all of
it.

**`handle_offer()`** is the one offer path for both transports. The order is deliberate:

1. **Clean the viewer's name.** An empty name becomes "Unknown device".
2. **Check the lockout.** A locked-out IP gets 429 *before* its secret is looked at, so the right
   secret doesn't help while locked out.
3. **Check the secret.** `v3.` proofs: the session code's key, then each resume token's
   (`Resumes::valid`). `pw2.<sid>.` proofs: the key of password handshake `sid` (`Pakes::take`,
   single-use). HMAC verification is constant-time. No match → the failure is counted and the
   viewer gets 401.
4. **Check the SDP size.** Over 64 KB → 413, before the fingerprints the proof covers are read.

A `pw1.` token (step 1 of a password login, PROTOCOL §1.2) returns early, before step 3: it is checked
against the lockouts (blocked IP, or passwords paused), answered with Y and a `sid`, and never counted
or approved, since it proves nothing.
5. **Ask for approval** when the secret was the session code and `require_approval` is on. Declined
   or timed out → 403.
6. **Answer.** `answer()` builds the reply. An error there → 500.

**`approve()`.**
- Allows one pending request at a time. A second one gets `false` immediately, which the caller
  turns into 403.
- Emits `Request`, waits up to 30 s, clears only *its own* pending entry, and emits `RequestClosed`.
- It can't tell that a viewer has given up: tiny_http and the relay give no signal for that.
  PROTOCOL §1 states this.

### `auth.rs`

**What.** Everything that checks a secret, with no I/O: the proofs (`auth_key`, `fingerprints`,
`proves`, `device_key`, `answer_mac`; PROTOCOL §1.1), the SPAKE2 password handshake (`pw_scalar`,
`pake_key`, `pake_respond`; §1.2), and the three stores below with their limits (`MAX_FAILS`,
`GLOBAL_FAILS`, `LOCKOUT`, `RESUME_GRACE`, `MAX_PAKES`, `PAKE_TTL`). `handle_offer` in `signal.rs`
makes the decision with them.

**`Pakes`.** Password handshakes between step 1 and step 2: at most `MAX_PAKES` (64), 4 of them per IP (so one
client can only push out its own), each for
`PAKE_TTL` (60 s); `take` is single-use, and a password change clears them all.

**`Limiter`.** Per-IP `(count, window start)`. The 5th failure restarts the clock as a 60 s
lockout. Entries older than 60 s are pruned on each new failure, so the map can't grow without
bound.

**`Credential`.** What let a viewer in, if not a session code: the account and device key, or the password. Its session
and resume tokens end when it no longer `holds`.

**`Resumes`.** A list of `(token, when its session ended, its credential)`:

| Method | When | Effect |
|---|---|---|
| `add` | A session connects | The token is live. |
| `ended` | A session drops by itself | Starts the token's 60 s grace. |
| `revoke` | A session is kicked | Removes the token. |
| `clear` | Disconnect clicked | Removes all tokens. |
| `drop_invalid` | The options changed | Removes the tokens whose credential no longer holds. |
| `valid` | Checking an offer | Prunes expired tokens, then checks. |
| `consume` | A session started with the token connects | Removes it. Returns false if it was already gone, which makes the token single-use even when two attempts race. |

The test `resume_tokens` walks through every rule.

### `relay.rs`

**What.** The host's side of PROTOCOL §5.1: a WebSocket to the connection server.

**`run()`.** The reconnect loop:

- It reports `connecting`, with the ID saved for this server, and runs one `session()`.
- `Ok(())` means `replaced`. It reports `error` ("this ID was registered from another connection")
  and **stops**.
- `Err` means any other disconnect. It waits with backoff (1 s doubling to 30 s, ±20 % jitter) and
  tries again. A successful `registered` resets the backoff to 1 s.

**`set()`** reports state only if this relay's server is still the configured one. Without that, a
relay aborted by a server change could overwrite its successor's status.

**`session()`**:

1. **Connect.** 10 s connect timeout, and a 128 KB message and frame limit.
2. **Register** with the saved `{id, key}`, or `null`/`null` if there is none.
3. **Loop.** Serve answers from offer handlers and incoming messages. 75 s of silence (`IDLE`) means
   the link is dead without a FIN, because the server pings every 30 s.
4. **Handle messages:**
   - `registered` → save the identity. If we sent an ID and got another one, refuse and disconnect: account logins
     are signed for our ID, so a server that could swap it could send us logins meant for another PC.
   - `error` → `replaced` ends the relay; `bad_key` forgets the saved identity so the next attempt
     gets a fresh ID.
   - `offer` → runs `relayed_offer` on a blocking thread, then sends `answer` with the same `sid`
     and the exact status and body.
   - Unparseable or unknown messages are ignored.

**`relayed_offer()`** refuses an offer whose `ip` doesn't parse, or whose `sdp` isn't an object,
with 400. An offer it can't place must not share a lockout bucket with other viewers. Then it calls
`handle_offer` with `Via::Internet` and the offer's ICE servers.

**Identity file.** `{id, key}` per server URL in `<config dir>/RemoteDesk/identity.json`. Other
servers' entries are kept, and the key is sealed (`vault.rs`). The file is written to a `.tmp` file and then renamed, so a crash
mid-write can't lose the ID people use to reach this PC. If saving fails, the host stays online and
only gets a new ID next time.

### `discovery.rs`

- **`discovery_responder()`** answers `REMOTEDESK?` with `{"name","port","v":2}` (the real bound
  port). It wakes every 200 ms to check whether the host stopped.
- **`discover()`** sends the probe to `255.255.255.255` and to each local `/24` broadcast address,
  then collects replies until the deadline:
  - Replies are de-duplicated by address.
  - `parse_reply` cleans names and rejects malformed JSON or bad ports.
  - The `/24` assumption is marked `ponytail:`.
- **`local_ipv4()`** lists this PC's IPv4 addresses by resolving its own hostname, without a crate.
  These are also the addresses shown on the Home screen.

### `files.rs`

- **`received_dir()`**: `Downloads\RemoteDesk`.
- **`Incoming`**: a file being received, with a 1 MB `BufWriter` so 16 KB chunks don't each hit the
  disk. Its `Drop` deletes the partial file unless `done` is set. It closes the handle first, which
  Windows requires. Every abort path (cancel, overrun, transfers turned off, a new `file_start`, the
  session ending) cleans up just by dropping it.
- **`sanitize()`**:
  - keeps the last path component only;
  - removes characters Windows rejects, plus control and bidi characters;
  - trims trailing dots and spaces;
  - prefixes reserved device names (`CON`, `LPT1`, …) with `_`;
  - caps the length at 200;
  - falls back to `file`.
- **`create_unique()`** opens with `create_new`, so finding a free name (`a (1).txt`) is race-free.
  It tries up to 1000 names.

### `capture.rs`

**Per system.** `Screen::open` and `next` give pictures: with `xcap` on Windows (below) and macOS (§3.20), `x11.rs` or
`portal.rs` on Linux (§3.19).

**`monitors()`, `primary_index()`.** The monitor list as `xcap`, RandR or the portal gives it. The index is what the
viewer sends; a hot-plug that reorders monitors is marked `ponytail:`.

**`stream()`** has two loops:

**Outer loop:** once for each (monitor, quality) pair. Changing either restarts capture and the
encoder, which produces a new keyframe. On each pass it:

- publishes the monitor's rect for input mapping;
- starts an xcap DXGI recorder at the preset's fps with a `FrameBufferPool` of 3 reused frame
  buffers (8 MB at 1080p, 33 MB at 4K);
- seeds with one screenshot, because DXGI delivers nothing while the screen is static.

**Inner loop:**
- Waits up to 100 ms (`FRAME_WAIT`) for a frame, so it can still notice `stop` and switches.
- Encodes when there is a new frame, or a keyframe is due: the viewer asked (`want_idr`), or
  `KEYFRAME_EVERY` (2 s) passed. Otherwise it sends nothing. **A static screen costs almost
  nothing.**
- Crops odd sizes to even dimensions.
- Makes a new encoder when the dimensions change, because OpenH264's reinit can't grow. The
  `YUVBuffer` is reused.

**`new_encoder()`:**
- Bitrate rate control.
- **Camera usage type, not screen content.** Measured: 25 ms vs 63 ms per moving 1080p frame with
  NASM. Screen mode only wins on static frames, which DXGI never sends.
- Constrained baseline, low complexity.
- `skip_frames(false)`: latency is preferred over exact bitrate.

**Errors.**
- Any capture or encode error returns `Err`, which is logged as `capture stopped`.
- The frame channel then closes and `stream_session` ends the session. The viewer sees the channel
  close.
- `FRAME_QUEUE` (8) bounds the encoded frames waiting for the network. When it is full,
  `blocking_send` blocks capture, so a slow network drops frames at the source instead of building
  latency.

### `input.rs`

- **`Msg`** is the serde-tagged input message, parsed once in `route()`.
- **Keys.** `phys_key()` maps `KeyboardEvent.code` to a Windows key:
  - Most keys use set-1 **scan codes**, which are layout-independent, so the host's keyboard layout
    decides the character, as with a physical keyboard.
  - E0-extended keys (arrows, Insert, Delete, right Ctrl/Alt, Win) and the numpad use **virtual
    keys**. enigo 0.6's `raw()` gets the extended flag wrong for exactly those keys.
  - Unmapped codes are logged and ignored.
- **`to_px()`** clamps normalized coordinates to `[0, size-1]`. NaN becomes 0.
- **`Injector`** remembers every key and button it pressed. `release_all()` releases them; it runs
  on `release_all`, on channel close, on session end and in `Drop`. Injection failures are logged,
  never fatal.
- **DPI awareness.** `Host::start` makes the process DPI-aware, so capture rects, the cursor position
  and `SendInput` agree at 125 % or 150 % scaling.
- **Multi-monitor moves.** These rely on enigo's absolute move. This is marked `ponytail:` (could be
  a pixel off on some layouts).
- **Linux.** `x_keycode()` turns the same keys into Linux's numbers. `desktop()` gives what to send them to: enigo on X11, the
  portal on Wayland. Fractions of a wheel notch are saved up until they make a whole one.
- **macOS.** `mac_keycode()` does the same for Macs. The wheel scrolls by pixels.

### `main.rs` (CLI)

- **`host [--server <url>]`.** It starts a host with `require_approval: false`: anyone with the
  printed link controls the PC.
- **Output.** It prints a link for each address and the session code, then logs events.
- **Logging.** The logger writes to stderr: this crate's logs from Info, libraries' from Warn
  (webrtc-rs is chatty).

### `static/index.html`

The browser viewer served at `GET /`. It speaks the v1 subset (video, mouse, keyboard,
`release_all`) and must keep working (PROTOCOL header).

---

## 9. Tauri shell: `apps/desktop/src-tauri/`

**What.** `src/lib.rs` is about 380 lines. It holds the commands from PROTOCOL §4, the tray, window
behavior and logging. `main.rs` only calls `desktop_lib::run()`.

**`AppState`.** `host: Mutex<Option<Host>>` plus `perms: Mutex<Perms>`. Permissions live here, not
in the `Host`, so they survive stop and start ("applies to the current and later sessions").

**Off the UI thread.** Tauri runs sync commands on the UI thread. Anything that binds sockets, joins
threads, or touches the disk or clipboard goes through `blocking()` (`spawn_blocking`) so the
window doesn't freeze. That covers `start_hosting`, `stop_hosting`, `clipboard_read`,
`save_screenshot` and `discover`. The tray's Stop and Quit also run on a blocking thread.

**`start_hosting`.**
- Idempotent: if already hosting, it applies the options and returns the status.
- Otherwise it starts the `Host` *without* holding the state lock (binding ports takes a while), so
  status polls and the close button never wait.
- If a concurrent start won, the loser is dropped outside the lock.
- It applies the latest permissions, because changes made while it was starting reached nobody.
- The event callback shows and focuses the window on `Request`, and emits every event as
  `host-event`.

**`update_host_options`** validates with `host::validate_options` when not sharing. This is what lets
the UI save only settings the engine accepts.

**`stop()`** takes the `Host` out of the lock and drops it outside, because dropping joins threads.

**Other commands.**

| Command | Notes |
|---|---|
| `clipboard_read(since)` | Reads the text only if the sequence number changed. |
| `save_screenshot` | Takes the raw invoke body, rejects anything not starting with the PNG signature, writes `Pictures\RemoteDesk\screenshot-<unix ms>.png` and returns the path. |
| `open_folder` | Accepts only `"received"` or `"screenshots"`, never a path from the UI, and opens it in Explorer. |

**Tray and window.**
- Tray menu: Show RemoteDesk, Stop sharing (emits `Stopped` if sharing was on), and Quit. Quit
  stops sharing first, so held keys are released and capture ends before exit.
- A left click on the tray icon shows the window.
- Closing the window while sharing hides it instead (`prevent_close`).

**Logging.** `tauri-plugin-log`. The level is Warn globally and Info for the `host` crate. Files
rotate at 1 MB and 3 are kept. They are in the app's log directory, which the code comment gives as
`%LOCALAPPDATA%\com.remotedesktop.app\logs`. The release build has no console, so this file is
where engine errors go.

**Errors.** Every fallible command returns `Result<_, String>`. The string is the engine's message
(for example "password must be at least 12 characters"). It reaches the UI as the rejection of the
`invoke` promise and is shown by `errText()`.

**`tauri.conf.json`.**
- **CSP.** `default-src 'self'`. `connect-src` allows `http: https: ws: wss:`, because the viewer
  POSTs to any LAN host or connection server. `media-src` allows `blob:` and `mediastream:`. No
  remote scripts.
- **Drag and drop.** `dragDropEnabled: false`, so HTML5 drag-and-drop of files onto the video
  reaches the page.
- **Capabilities.** `capabilities/default.json` grants only `core:default`.
- **Linux.** `tauri.linux.conf.json` is merged in on Linux: the program is `remotedesk` there, not `desktop`, and the
  packages depend on PipeWire.
- **macOS.** `tauri.macos.conf.json` likewise: the oldest macOS with ScreenCaptureKit, and ad-hoc signing. `Info.plist` lets the
  webview use plain http to addresses on the network, and says why macOS asks about it.

---

## 10. Security model

### What is trusted

| Party | Trusted for | Not trusted for |
|---|---|---|
| Host PC and its user | Everything on that PC | |
| Viewer PC | Nothing until it proves a secret. After that, only what `perms` allows. | Message contents: sizes are checked, file names sanitized, unknown `t` values ignored, chat cleaned of control/bidi characters. |
| Connection server | Routing offers to the right ID. Passing the viewer's IP for the lockout. Availability. | Secrets: it only sees proofs (PROTOCOL §1.1). SDP integrity: both sides check the fingerprints against the secret. Media: it never has it. Deciding who may connect: the host does that. |
| coturn | Forwarding encrypted packets | Content: DTLS-SRTP is end to end. |
| The remote host (from the viewer's side) | Showing its screen | Anything it sends: `parseHostMsg` drops malformed messages; clipboard sync only runs while the viewer window has focus. |
| The network (LAN or internet) | Nothing. | |

### What protects a host

**Who can connect.**
- A secret is required: a session code (64 random bits, new on every start and after every session
  it let in), a password (12+ characters), or a single-use resume token (128 bits).
- **The session code is single-use.** Once a session it let in connects, `new_code()` replaces it,
  before the `connected` event, so the UI shows the new one at once. Why: a code seen over someone's
  shoulder, left in a chat or kept by a past viewer used to work until sharing stopped. The viewer
  who got in keeps reconnecting with its resume token. Test: `new_code_retires_the_old_one`.
- **Passwords are proven by a PAKE** (SPAKE2 over ristretto255, PROTOCOL §1.2), not a PBKDF2 key.
  Why: with a key derived from the password alone, anyone who recorded one login (the connection
  server, a LAN sniffer for plain http) could test guesses offline as fast as they can hash. With the
  PAKE a recording gives nothing to test against, and every guess is a live login the lockouts count.
  Codes and resume tokens keep the PBKDF2 proof: they are random, so offline guessing is hopeless
  anyway, and it costs one round trip less. The viewer tells a code (16 hex digits) from a password
  by shape, so the host refuses passwords of that shape. Tests: `pake_vector` (the same bytes in
  signal.rs and rtc.test.ts), `password_logins` (a PBKDF2 proof of the password is refused,
  handshakes are single-use, expire and are capped), the rtc.test runs against an honest and a
  man-in-the-middle stand-in host.
- **The secret never travels.** The viewer sends an HMAC over its DTLS fingerprints made with a key
  derived from the secret, and the host answers with an HMAC over both sides' fingerprints
  (PROTOCOL §1.1). Why: the old `?token=` gave the code or password to anyone relaying the offer (the
  LAN for plain http, the connection server, proxy logs), and nothing stopped a relay from swapping
  the fingerprints to sit in the middle. Now a relay without the secret can neither connect nor
  intercept: the viewer refuses an unsigned answer and never falls back. Verified by the shared test
  vector (`proof_vector` in signal.rs and rtc.test.ts), the rtc.test cases that strip or forge the
  `mac`, and an end-to-end run of the host with headless Edge (right code: video; wrong code: 401).
- By default a person must click Accept, and Decline is the default button. Accept answers exactly
  the request on screen (`respond_request(id)`), not a newer one that replaced it.
- Lockouts: 5 wrong secrets per IP (per IPv6 /64) per 60 s; after 20 wrong secrets from all IPs in
  60 s, password logins pause for the rest of the minute (codes and resume tokens keep working, so a
  flood can only pause unattended access); the host user gets a toast at 5 and at 20. On the internet
  path the server adds 20 offers/min per IP and 10 wrong passwords/min per device ID (codes, resume tokens and account
  logins aren't capped per ID, or junk offers could keep a PC unreachable).

**The HTTP endpoint.** A small HTTP/1.1 server of our own (`signal.rs`), not tiny_http, which has no
socket timeouts: at most 32 connections (4 per IP), 10 s for a whole request, 8 KB of headers, a 64 KB
body refused from the Content-Length header before it is read, and every response closes the
connection. Like discovery it answers only this network (`lan_source`), so on a PC with a public address the port
doesn't face the internet. Why: idle or slow connections used to pin a thread each, forever. Test:
`http_withstands_idle_slow_and_big_clients`.

**What the viewer can do.**
- One viewer at a time. Its messages are acted on only while its session is the current one: a
  replaced, disconnecting or not-yet-connected viewer is ignored.
- Permission toggles (control, clipboard, files) that apply immediately, checked on every message.
- Disconnect, which revokes resume tokens.
- A viewer let in by a session code can't click or type in RemoteDesk's own window or tray menu
  (`Injector::on_own_window`), so it can't turn its permissions back on or set a password for later. The
  owner's logins (password, account) can, since they may need to change settings from afar. A hurdle, not a wall: see
  "Known limits".
- Bounded resources: the outgoing queue (256 messages, cursor updates dropped first), the data channel
  send buffer (4 MiB), monitor switches (one per 250 ms), key codes (32 bytes). An answered offer that
  hasn't connected after 60 s is closed.

**Received files.** Marked as from the internet (`:Zone.Identifier`, ZoneId=3), so SmartScreen and
Office Protected View treat them as downloads. Files Explorer acts on just by showing the folder
(`.lnk .url .scf .library-ms .searchconnector-ms .website`, `desktop.ini`) get `.txt` appended, since
they can leak the user's NTLM hash. A file that would leave less than 1 GiB free is refused. Names go
through `sanitize` (no paths, no device names such as `CON` or `COM¹`).

**Discovery.** Replies only to private, link-local, loopback or CGNAT senders, at most 20 per second,
so the host can't be used to reflect traffic at internet addresses.

**Visibility.** A red banner while controlled, which is shown on every screen and kept visible after
a UI crash.

**Accounts** (§3.17, PROTOCOL §5.3).
- Only a device key the account certified, and didn't revoke, gets in; only the password signs either.
  The server can't let anyone in; it can withhold a revocation or mislabel which key is which PC. The viewer refuses
  an answer from another device key than the listed one, and says so when an ID's key changed since last time.
- The server stores SHA-256 of `auth` and of login tokens, never the tokens themselves.
- Login guesses: 10 a minute per IP, 100 wrong a minute per email from all IPs (so one IP can't lock the
  owner out); sign-ups 10 an hour per IP (/48). An account sees and revokes only its own devices.
- An account login is bound to the device ID dialled, so the server can't redirect it to another of
  the account's PCs.
- Anyone with the account password can control every signed-in, sharing PC without a prompt, and can
  certify new PCs. The app says so at sign-up and asks for at least 12 characters.

**Identity on the server.**
- Device IDs are proven by a 256-bit key that is stored only hashed on the server.
- A stolen ID without the key gets `bad_key`.
- A second registration with the key replaces the first (`replaced`), and the replaced host stops
  instead of fighting over the ID.
- An internet server must be `https://`; plain `http://` is accepted only for this network
  (`validate_options`, `serverUrl`), because the key would otherwise cross the internet in clear text.

**The app itself.** Webview capabilities are only `core:event:default`; the CSP blocks objects,
frames, `<base>` and forms; files or links dropped outside the Viewer can't navigate the webview away;
signaling replies are read with a 64 KB cap under the answer timeout.

### Known limits

**The connection server still vouches for the viewer IP** shown in the approval prompt and used by
the lockout, and it sees metadata (who connects to which ID, when).

**The viewer doesn't authenticate the host beyond the secret.** Whoever holds the secret can answer.
An impostor host that registered a stolen ID (from `identity.json`) gets one online guess per login
at a password, like anyone, and nothing it can take offline. It can't impersonate the real host to
other viewers.

**The browser page has no password login.** `host/static/index.html` takes the session code from its
link; doing the PAKE there would mean shipping elliptic-curve code in plain JS (no crypto.subtle on
http). Use the app for passwords.

**Discovery can be spoofed.** A rogue PC can answer with another PC's name. Since the proof binds the
secret, it gains nothing usable from a viewer that connects to it with a session code.

**One LAN attacker with 8+ IPs** can keep the host's 32 HTTP slots busy in 10 s bursts and block LAN
connects. Internet connects are not affected.

**On Linux a guest can reach the tray menu.** The panel draws it, not RemoteDesk, so clicks there aren't refused. It can stop
sharing or show the window, not change permissions.

**On Linux the key sits next to what it seals.** `vault.rs` encrypts with a random key in `~/.config/RemoteDesk/secret.key`,
readable only by that account. The app's saved data alone is useless, but a backup of the whole home folder has both.

**Saved passwords are sealed with DPAPI, not hidden from this user.** The unattended password and
address-book passwords sit in the webview's localStorage only as `seal()` output (`host/src/vault.rs`:
CryptProtectData, tied to the Windows account, with an app-specific entropy), so the profile folder,
a backup or another account's admin copy of the disk yields nothing. Malware running as the same
user can still call `unseal`, as with any per-user secret store. Older plain-text values are sealed on
the first start. The address book never shows a saved password again: it can only be kept, replaced
or forgotten. Test: `seal_round_trip`.

**Accounts have no email check or password reset.** The email is just a name, so someone can
take yours first. Changing the password changes the account key, so every other PC has to log in again. If a thief
also knows the password, revoking their PC isn't enough (they can log in again): change the password, before
they do. A dishonest server can delay or withhold a revocation; it can't undo one a PC has
seen.

**`identity.json` is sealed like the saved passwords.** A copy of the file is useless on another PC or account; malware
running as the same user can still unseal it and register as that ID. A file from an older version stays in plain text
until the host next goes online.

**Whoever controls the mouse and keyboard controls the PC.** The permission toggles and the ban on touching RemoteDesk's
own window stop a guest from clicking, not one who starts a program that does it for them. Only accept people you trust.

**Sign-up shows whether an email is taken** (409, 10 tries an hour per IP). Hiding that takes a confirmation mail, and
there is no mail service. Fine for a private server; a public one should add mail first.

**Installers aren't signed and there is no updater**: see "Releasing" in the README.

**CORS is `*`** on the host and the server. This is deliberate: the proof is the only access
control, and neither uses cookies.

**No elevation.** The host runs as the logged-in user, so UAC prompts and the secure desktop
(Ctrl+Alt+Del) can't be seen or controlled.

**TURN credentials are public.** Anyone can get a 24 h credential from `/ice` (30/min per IP).
coturn's per-client and total quotas and denied private ranges are what make that safe (§3.5).

---

## 11. Scaling

### What one server instance costs

**Per online host:**
- One WebSocket, an entry in `online`, and a small entry in `socketsPerIp`.
- A ping every 30 s.

**Per connection attempt:**
- One `/ice` request.
- One offer held open for up to 45 s (an entry in `pending` and an open HTTP response).
- Two WebSocket messages.

**Per session after connecting:** nothing. Media never touches the server.

**DB:** one PK SELECT per host registration, and one INSERT per new device.

### What breaks first

1. **The reconnect wave after a restart.** Every host re-registers within about 30 s (their backoff
   starts at 1 s with jitter). Each one costs a TLS handshake at Caddy, a WebSocket upgrade, and one
   SELECT, with no writes. DEPLOY.md estimates this becomes the limit at around 100k hosts.
2. **The heartbeat pass.** It is one loop over all sockets every 30 s, which is O(n) on the single
   event-loop thread.
3. **coturn bandwidth.** It is used only by sessions that can't connect directly. Each session is
   capped at about 16 Mbit/s (`--max-bps=2000000` bytes/s). This is the real cost driver and it
   grows with relayed sessions, not with hosts.

### Scaling out

The server runs as a single instance on purpose (§3.8). To run several:

- Move `online` and offer routing to a shared registry with pub/sub (for example Redis), keyed by
  device ID.
- An offer arriving at instance A for a host connected to instance B must be published to B, and
  B's answer published back to A.
- Move the rate limiters to the shared store, or accept per-instance limits.
- SQLite would then need to become a shared DB. The schema is one table with PK lookups, so any DB
  works.

coturn scales separately. Add more TURN servers to `TURN_URLS` with the same `TURN_SECRET`.

### Scaling the host

The host serves one viewer at a time (a `ponytail:` note in the engine). Encoding is software H.264,
up to 60 fps (§3.16). Multi-viewer support would need a session map in the engine and an encoder that is
shared or run once per viewer.

### Host performance notes

- **Static screen.** Frames arrive only when the screen changes, so a static screen sends only the
  2 s keyframe.
- **Encode time.** About 11–17 ms per moving 1080p frame in camera mode with NASM, measured on an
  Intel laptop, with one slice; sliced encoding halves that (§3.16). Spikes reach 100+ ms, and the encode time can rise to about 45 ms when the CPU is
  shared or clocked down. The host's `video:` log line shows it (§3.14). Without NASM, OpenH264 is
  about 4× slower.
- **Copying.** Each frame is still copied from the GPU to the CPU (`ponytail:` in `capture.rs`).
  Zero-copy would need a GPU encoder.
- **Buffers.** Frame buffers (`FrameBufferPool`) and the YUV buffer are reused, not allocated per
  frame.
- **Backpressure.** At most 8 encoded frames wait for the network (`FRAME_QUEUE`), then capture
  blocks.
