# RemoteDesk protocol v2

The contract between the host engine (`host/`), the Tauri shell (`apps/desktop/src-tauri`) and the
React UI (`apps/desktop/src`). The browser viewer `host/static/index.html` speaks the v1 subset
(input messages only) and must keep working.

## 1. Signaling (HTTP on the host, port 8080, or the first free port in 8080–8089)

`POST /offer?token=<secret>&name=<viewer device name, url-encoded, optional>`, body = SDP offer JSON `{type, sdp}`.

`<secret>` is either the **session code** (random, shown on the host screen, new on every start) or
the host's **unattended password** (optional, set in the host's settings), or a **resume token**
(see `hello.resume` in §3).

| Status | Body | Meaning |
|---|---|---|
| 200 | SDP answer JSON | Accepted. |
| 401 | `bad token` | Wrong code/password. |
| 403 | `declined` | Host user clicked Decline, or didn't answer within 30 s. |
| 429 | `too many attempts` | 5 wrong secrets from one IP within 60 s locks that IP out for 60 s. |

Approval rule: a valid **password** is accepted without asking. A valid **session code** asks the host
user (Accept / Decline) when `require_approval` is on (default), else is accepted directly. Only one
request can wait for approval at a time; a second one gets 403 while the first is pending.
A valid **resume token** is accepted without asking. It is valid while its session is live and for
60 s after it ends, so an auto-reconnect after a network drop doesn't need a new approval. It is
consumed only when a session started with it actually connects (an attempt whose ICE fails doesn't
burn it); that new session's `hello` carries a fresh one. A secret that matches nothing (including an
expired or used resume token) counts toward the lockout like any wrong secret.
It is revoked when the host user clicks Disconnect, when a newer viewer replaces that session, and
when sharing stops. A viewer whose session was ended by the host (data channel closed while ICE was
fine) treats it as final and doesn't auto-reconnect; a viewer forgets its token when it disconnects.
`request_closed` (§4) fires on answer, timeout or stop; the host can't see a viewer that gives up
while waiting.
A new viewer replaces the current one (one viewer at a time) only once its connection is actually
established; a newcomer whose ICE fails leaves the current session alone.
When a session connects it also cancels any other offer still setting up (first to connect wins).

Every response carries the CORS headers (the app's webview is a different origin).

## 2. LAN discovery (UDP port 8081)

Viewer broadcasts the ASCII datagram `REMOTEDESK?` to port 8081 (limited broadcast and each local
/24 directed broadcast). A host that is sharing replies (unicast, to the sender) with
`{"name":"HOST-PC","port":<actual port>,"v":2}`. Viewer collects replies for ~1.2 s.

## 3. Data channel (label `input`, ordered, reliable)

All control messages are JSON text with a `t` field. Unknown `t` values are ignored by both sides.
Binary messages are only file chunks (see below).
Every message must fit in 256 KB **as serialized UTF-8** (`MAX_MSG = 262144`; the host answers with
`a=max-message-size:262144`; Chrome throws on larger `send()`s). Senders check the serialized size, not
the raw text size: JSON escaping can grow text a lot.

### Viewer → host
| Message | Notes |
|---|---|
| `{"t":"move","x":0..1,"y":0..1}` | Normalized to the **currently streamed monitor**. |
| `{"t":"btn","b":0\|1\|2,"down":bool}` | DOM button numbers (0 left, 1 middle, 2 right). |
| `{"t":"wheel","dx":int,"dy":int}` | Notches, clamped ±50. |
| `{"t":"key","code":"KeyA","down":bool}` | DOM `KeyboardEvent.code`. |
| `{"t":"release_all"}` | |
| `{"t":"clip","text":"..."}` | Set host clipboard. Not sent if the serialized message exceeds `MAX_MSG` (the user is told). Ignored if `perms.clipboard` is off. |
| `{"t":"chat","text":"..."}` | Max 4096 bytes of UTF-8 text. |
| `{"t":"monitor","i":n}` | Switch streamed monitor (index into `hello.monitors`). |
| `{"t":"quality","q":"quality"\|"balanced"\|"speed"}` | quality = 12 Mbps/30 fps, balanced = 6 Mbps/30 fps, speed = 2.5 Mbps/20 fps. |
| `{"t":"file_start","id":n,"name":"a.txt","size":bytes}` | Then binary chunks (≤ 16 KB each), then `file_end`. One file at a time. |
| `{"t":"file_end","id":n}` | Host answers with `file_done`. |
| `{"t":"file_cancel","id":n}` | Host deletes the partial file. |

Input messages (`move`, `btn`, `wheel`, `key`) are ignored while `perms.control` is off.
Files are ignored (and answered `file_done ok:false`) while `perms.files` is off.

### Host → viewer
| Message | Notes |
|---|---|
| `{"t":"hello","v":2,"name":"HOST-PC","monitors":[{"i":0,"name":"Display 1","w":1920,"h":1080,"primary":true}],"monitor":0,"quality":"balanced","perms":{"control":true,"clipboard":true,"files":true},"resume":"<32 hex>"}` | Sent when the channel opens. `resume`: see §1; the viewer keeps it for reconnects. |
| `{"t":"perms","perms":{...}}` | Host user changed what the viewer may do. |
| `{"t":"monitor","i":n}` | Streaming monitor `n` now. |
| `{"t":"cursor","x":0..1,"y":0..1,"v":bool}` | Host pointer, normalized to the streamed monitor, ≤ 30/s, only when it moved. `v:false` = pointer is on another monitor. |
| `{"t":"clip","text":"..."}` | Host clipboard changed (text only; not sent if the serialized message exceeds `MAX_MSG`). |
| `{"t":"chat","text":"..."}` | |
| `{"t":"file_done","id":n,"ok":bool,"error":"..."?}` | |

Received files are saved to `Downloads\RemoteDesk\` with the name sanitized (no path parts) and
de-duplicated (`a (1).txt`). A file that sends more bytes than its declared `size` is aborted.

## 4. Tauri commands (src-tauri ↔ React; wrappers in `apps/desktop/src/api.ts`)

| Command | Args | Returns |
|---|---|---|
| `start_hosting` | `opts: HostOptions` | `HostStatus` (idempotent; if already hosting, applies opts) |
| `update_host_options` | `opts: HostOptions` | `()`. Validates (error string on invalid) and returns Ok even when not sharing, so the UI can validate settings before saving them. |
| `stop_hosting` | | `()` |
| `host_status` | | `HostStatus` |
| `disconnect_viewer` | | `()` |
| `respond_request` | `accept: bool` | `()` |
| `set_permissions` | `perms: Perms` | `()` (applies to the current and later sessions; sent to the viewer) |
| `send_chat` | `text: string` | `()` (host user → viewer) |
| `discover` | | `Peer[]` (~1.2 s) |
| `device_name` | | `string` |
| `clipboard_read` | `since: number \| null` | `{ seq: number, text: string \| null }`. `text` is null when the clipboard's change counter still equals `since` (cheap to poll) or it holds no text. |
| `clipboard_write` | `text: string` | `()` |
| `save_screenshot` | raw PNG bytes as the invoke body (`invoke('save_screenshot', bytes)`) | `string` (saved path, in `Pictures\RemoteDesk\`) |
| `open_folder` | `which: "received" \| "screenshots"` | `()` |

Types (serde field names exactly as below):
```
HostOptions { device_name: string, password: string | null, require_approval: bool,
              server: string | null }            // connection server base URL (§5); null/"" = internet off
Perms       { control: bool, clipboard: bool, files: bool }
Via         "lan" | "internet"
Online      { state: "off" | "connecting" | "online" | "error", id: string | null, error: string | null }
HostStatus  { hosting: bool, token: string, addresses: string[], port: number, device_name: string,
              online: Online,
              pending: { name: string, ip: string, via: Via, expires_ms: number } | null,  // unix ms
              session: { name: string, ip: string, via: Via, since_ms: number, perms: Perms } | null }
Peer        { name: string, address: string, port: number }
```
`password` shorter than 8 characters is rejected by `start_hosting`/`update_host_options` with an error string.
`server` must be an `http://` or `https://` URL (trailing `/` stripped) or it is rejected the same way.

Event `host-event` (emitted by the shell, payload tagged by `kind`):
```
{ kind: "request", name, ip, via, expires_ms }  someone is waiting for approval (shell also shows + focuses the window)
{ kind: "request_closed" }          the pending request ended (answered, timed out, or the viewer gave up)
{ kind: "stopped" }                 sharing stopped outside the UI (tray menu)
{ kind: "connected", name, ip, via }
{ kind: "disconnected" }
{ kind: "chat", text }              viewer → host user
{ kind: "file", name, path, size }  a file arrived
{ kind: "online", state, id, error } internet registration changed (same shape as Online)
```

## 5. Internet: connection server (`server/`)

One small Node service lets a viewer reach a host anywhere by its **device ID**, and hands out
STUN/TURN credentials so WebRTC gets through NATs. Media never passes through this server; it only
relays the SDP offer/answer. When a direct path is impossible, media goes through the TURN server
(coturn), encrypted end to end by DTLS-SRTP as always.

Base URL: e.g. `https://connect.example.com` (plain `http://` is fine for local dev). The host's
WebSocket URL is the same with `http`→`ws` / `https`→`wss` and path `/host`.

**Device ID**: 9 decimal digits, first digit not 0, allocated by the server, shown as `123 456 789`.
The viewer accepts it with or without spaces.

### 5.1 Host ⇄ server (WebSocket `/host`, JSON text frames with `t`, each ≤ 128 KB)

The host connects while sharing and `server` is set. The **first** message must arrive within 10 s:

| Direction | Message | Notes |
|---|---|---|
| H→S | `{"t":"register","v":1,"id":"123456789"\|null,"key":"…"\|null}` | `null`/`null` = give me a new ID. |
| S→H | `{"t":"registered","id":"123456789","key":"…"}` | `key` (43-char base64url, 256-bit) is the proof of owning the ID. The host stores `{id,key}` per server URL in `<config dir>/RemoteDesk/identity.json` and reuses them forever. |
| S→H | `{"t":"error","code":"bad_key"\|"bad_request"\|"replaced"}` then close | `bad_key`: host forgets that identity and registers again with `null`/`null`. `replaced`: the same ID registered from another connection; host shows state `error` and does **not** reconnect. |
| S→H | `{"t":"offer","sid":"…","token":"…","name":"…","ip":"203.0.113.9","sdp":{"type":"offer","sdp":"…"},"ice":[RTCIceServer…]}` | A viewer wants in. `ip` is the viewer's public IP (host rate-limits on it exactly like §1). `ice` = STUN/TURN servers the host must use for this session. |
| H→S | `{"t":"answer","sid":"…","status":200\|400\|401\|403\|413\|429\|500,"body":"…"}` | Exactly the §1 response: `body` is the SDP answer JSON string on 200, else the error text. 400 = the offer's `ip`/`sdp` is malformed, 413 = `sdp` over 64 KB (only a misbehaving server sends either). |

Only one connection per ID: a new registration closes the old one with `replaced`. The server pings
every 30 s and drops hosts that don't pong. The host reconnects after any other disconnect with
backoff 1 s, 2 s, 4 s … max 30 s (± 20 % jitter), and reports its state via the `online` event.
Offers to an ID the server doesn't know or that is offline never reach any host.
The server may also close a connection without any reply when one IP opens too many host connections
(default 60/min, 200 open) or mints too many new IDs (default 30/hour), or when its database fails;
the host treats that like any other disconnect (backoff, then retry).
After `registered`, unknown `t` values are ignored, an `answer` whose `sid` wasn't sent to this
connection (stale, or the viewer gave up) is ignored, and an unparseable or malformed message gets
`bad_request` and close.

### 5.2 Viewer → server (HTTP, CORS `*`)

| Request | Response |
|---|---|
| `GET /ice` | `{"iceServers":[RTCIceServer…]}`: STUN plus TURN with short-lived credentials (coturn `use-auth-secret`: username `<unix expiry>:rd`, credential `base64(HMAC-SHA1(secret, username))`, 24 h). 429 if > 30/min from one IP. |
| `POST /d/<id>/offer?token=&name=` (body = SDP offer, ≤ 64 KB) | Same table as §1, plus **404** `offline` (unknown or offline ID), **504** `timeout` (host gave no answer in 45 s), **429** also when one IP sends > 20 offers/min to the server, 413 body too big, 400 `bad request` (body isn't `{"type":"offer","sdp":"…"}` JSON, or `token`/`name` > 256 chars). If the host disconnects while the viewer's offer to it is pending, the viewer gets **404** `offline`. |
| `GET /health` | 200 `ok` |

The viewer calls `GET /ice` first and builds its `RTCPeerConnection` with those `iceServers`
(non-trickle: wait for gathering, then POST the offer, like §1). LAN connects (§1) use no ICE servers.

Server config (env): `PORT` (8090), `DB_PATH` (`./data/remotedesk.db`), `TURN_URLS` (comma list, e.g.
`turn:turn.example.com:3478?transport=udp,turns:turn.example.com:5349?transport=tcp`), `TURN_SECRET`,
`STUN_URLS` (default `stun:stun.l.google.com:19302`), `TRUST_PROXY` (`1` = take the client IP from
`X-Forwarded-For`, only behind your own reverse proxy).

Closing the window while sharing hides it to the tray (tray menu: Show RemoteDesk / Stop sharing / Quit).
