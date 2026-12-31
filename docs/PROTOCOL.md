# RemoteDesk protocol v4

The contract between the host engine (`host/`), the Tauri shell (`apps/desktop/src-tauri`) and the
React UI (`apps/desktop/src`). The browser viewer `host/static/index.html` speaks the v1 subset
(input messages only) plus the §1.1 proof for the session code, which it computes in plain JS
(crypto.subtle needs HTTPS). It has no password login (§1.2).

## 1. Signaling (HTTP on the host, port 8080, or the first free port in 8080–8089)

`POST /offer?token=<proof>&name=<viewer device name, url-encoded, optional>`, body = SDP offer JSON `{type, sdp}`.

The secret is either the **session code** (64 random bits as 16 hex digits, shown on the host screen;
a new one on every start and after every session it let in), or the host's **unattended password**
(optional, set in the host's settings, at least 12 characters, never shaped like a session code), or a
**resume token** (see `hello.resume` in §3). It never goes on the wire: `<proof>` proves it (§1.1).
When both PCs are signed in to the same account, the viewer proves membership instead (`ac1.`, §5.3).
A password login takes two requests to `/offer` (§1.2); the first one's `token` is `pw1.<X>`.

| Status | Body | Meaning |
|---|---|---|
| 200 | `{type: "answer", sdp, mac}` | Accepted. The viewer checks `mac` (§1.1) before using the answer. |
| 200 | `{type: "pake", pake, sid}` | Reply to a password login's first step (`token=pw1.…`, §1.2). |
| 400 | e.g. `offer without a DTLS fingerprint`, `bad pake` | Body isn't an offer the proof can cover, or `pw1.` carries no valid point. Not counted as a wrong secret. |
| 401 | `bad token` | The proof matches no secret. |
| 403 | `declined` | Host user clicked Decline, or didn't answer within 30 s. |
| 408 / 411 / 413 / 431 | | Request not complete within 10 s / chunked body / body over 64 KB / headers over 8 KB. |
| 429 | `too many attempts` | 5 wrong secrets from one IP (one IPv6 /64) within 60 s locks it out for 60 s. Also: after 20 wrong secrets from all IPs within 60 s, password logins (right or wrong, either step) get 429 until the minute is up; codes and resume tokens still work. |

The host answers only this network (private, link-local, loopback and 100.64/10 addresses) and closes connections from
anywhere else unanswered. It closes the connection after every response, holds at most 32 connections (4 per IP), and
tells its user at 5 wrong secrets a minute and again when passwords pause (`wrong_secrets`, §4).

### 1.1 Proof of the secret

Why: the code or password used to travel as `?token=`. Whoever relays the offer (anyone on the LAN
path for plain http, the connection server and any proxy in front of it) could read it, and, since
the SDP carries the DTLS fingerprints that WebRTC's encryption trusts, swap them and sit in the
middle of the session: see the screen and type into it. Binding the fingerprints to the secret
closes both: a relay that doesn't know the secret can't make a valid proof for its own fingerprint.

```
K      = session code or resume token: PBKDF2-HMAC-SHA256(secret, salt "remotedesk-v3", 100 000 rounds, 32 bytes)
         password: the handshake key (§1.2)
fp(sdp) = every "a=fingerprint:" value (prefix case-insensitive), trimmed, lowercased,
          sorted, deduplicated, joined with "\n". An SDP with none is refused.
proof  = prefix + hex(HMAC-SHA256(K, "rd3|offer|"  + fp(offer) + "|" + name))   // name exactly as sent, "" if none
         prefix "v3." for a code or resume token, "pw2.<sid>." for a password (account logins: §5.3)
mac    =          hex(HMAC-SHA256(K, "rd3|answer|" + fp(offer) + "|" + fp(answer)))
```

- `v3.`: the host tries the session code's key, then each live resume token's; `pw2.<sid>.`: the key of
  handshake `sid`. The one that verifies decides the approval rule below and signs the answer.
  Verification is constant-time. A `v3.` proof made with the password is refused: see §1.2.
- The viewer tells a code from a password by its shape: 16 hex digits once spaces and dashes are
  removed (the UI shows codes in groups of 4) is a code, normalized to lowercase; anything else is a
  password. The host refuses to save a password of that shape.
- The viewer refuses an answer whose `mac` is missing or wrong ("Connection not trusted") and never
  falls back to sending the secret, or a man in the middle would simply strip the `mac`.
- The name is covered so a relay can't rename the viewer in the approval prompt. The viewer IP the
  connection server reports (§5.1) is still the server's word.
- A session code (64 random bits) or resume token (128) can't be guessed back from a recorded proof,
  PBKDF2 or not. Keys are derived once per secret.
- Test vector (both sides assert it: `host/src/signal.rs` `proof_vector`,
  `apps/desktop/src/features/remote-session/rtc.test.ts`): secret `correct horse`, name `Bob's PC`,
  offer fingerprints `sha-256 ab:cd:01` + `sha-512 ff:00`
  → proof `v3.7073396370b14b984b6db88b70f29edda7db5d01d88ecd2ce8106f6d5dc016b1`; answer fingerprint
  `sha-256 12:34` → mac `e1f7193416224d12a7775f2fa6beb0ec0ea0d489fd248f31b6968e5b26ce3909`.
- Older viewers and hosts get 401 / "Connection not trusted" / "Wrong code or password" from v4 ones:
  update both PCs. (v3 differed only in password logins, which used a PBKDF2 key.)

### 1.2 Password login (SPAKE2)

Why: a password is chosen by a person. With a PBKDF2 key, anyone who records one login (the connection
server, anyone on the LAN path for plain http) can try passwords offline, as fast as their hardware
hashes, and the 100k rounds only slow that down. With a PAKE the recording is useless: each guess needs
a live login, which the host counts (§1 lockouts). SPAKE2 (RFC 9382) over ristretto255:

```
M, N  = ristretto255 from_uniform_bytes(SHA-512("remotedesk spake2 M")), …("remotedesk spake2 N")
        M = fca7e0ccdff66d025046d06c7608fcaaa8a20d172d3b0f94ea1a1e97cc1cb92e
        N = f0767ddecfc82f7330dc7326ee0aa17c97155f2e5cd49c88f3b450a474e5cf51
w     = SHA-512("rd4|pw|" + password) as a little-endian integer mod the group order
viewer: x random, X = x·B + w·M  →  POST /offer?token=pw1.<hex X>, body {"type":"offer","sdp":""}
host:   y random, Y = y·B + w·N, Z = y·(X − w·M)  →  200 {"type":"pake","pake":"<hex Y>","sid":"<16 hex>"}
viewer: Z = x·(Y − w·N)
both:   K = SHA-256("rd4|key|" ‖ X ‖ Y ‖ Z ‖ w as 32 bytes LE)   (all fields 32 bytes)
then:   the offer, with token = "pw2.<sid>." + proof under K (§1.1); the answer's mac under K
```

- Step 1 is checked against the lockouts but never counted: it proves nothing either way. Step 2 is
  an ordinary offer; a wrong proof counts as a wrong secret. Only the host knowing w gets the viewer's K,
  and Y reveals nothing without the guess being tried in a step 2.
- With no password set the host still answers step 1 (with a random w), so it doesn't say whether
  unattended access is on.
- A handshake is single-use, lasts 60 s, and the host keeps at most 64 (the oldest gives way). A
  password change drops them all. Z = identity gets a random key (only a peer knowing w can cause it).
- The viewer refuses a step-1 reply without a valid point (`sid` must be 16 hex) as "Connection not
  trusted", and a 400 to step 1 (a host older than v4) as "Wrong code or password".
- Through the connection server step 1 is relayed like any offer (§5.2), so the server needs no change.
- Test vector (`host/src/signal.rs` `pake_vector`, `apps/desktop/src/features/remote-session/rtc.test.ts`):
  password `correct horse`, x and y = SHA-512("x") / SHA-512("y") mod order →
  X `c4555806ed24d2f2431b51d130850c1cd097c85dd84d66c4a56da14f3eecea6e`,
  Y `04f5a84163f517535a5ba4ee3acaad75ac9c46b78be91594550dd345def8fe42`,
  K `2fb0cd6e8d77329a9d2345fedf32d84d179635ae93688ffcebabe20972c5bad7`.
- Libraries: `curve25519-dalek` on the host, `@noble/curves` in the app. The browser page
  (`host/static/index.html`) takes only the session code from its link and doesn't do this.

Approval rule: a valid **password** or **account login** is accepted without asking (an account login even
with `require_approval` on: it's your own PC, §5.3), and neither spends the session code. A valid **session code** asks the host
user (Accept / Decline) when `require_approval` is on (default), else is accepted directly. Once a
session it let in connects, the code is replaced (`HostStatus.token` changes; the CLI prints the new
one): a code seen over someone's shoulder or left in a chat is spent. That viewer's reconnects use its
resume token. Only one
request can wait for approval at a time; a second one gets 403 while the first is pending.
A valid **resume token** is accepted without asking. It is valid while its session is live and for
60 s after it ends, so an auto-reconnect after a network drop doesn't need a new approval. It is
consumed only when a session started with it actually connects (an attempt whose ICE fails doesn't
burn it); that new session's `hello` carries a fresh one. A secret that matches nothing (including an
expired or used resume token) counts toward the lockout like any wrong secret.
It is revoked when the host user clicks Disconnect, when a newer viewer replaces that session,
when sharing stops, and when the password or account login that first let the viewer in is changed or gone (which also
ends the session). An offer is checked again when its viewer connects: if the code was replaced, or anyone connected or
was disconnected in between, it is dropped. A viewer whose session was ended by the host (data channel closed while ICE was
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
| `{"t":"wheel","dx":num,"dy":num}` | Notches, fractions allowed (the viewer sends 120ths, Windows' `WHEEL_DELTA`), clamped ±50. Positive = down / right. Hosts before 0.1.x truncated to whole notches. |
| `{"t":"key","code":"KeyA","down":bool}` | DOM `KeyboardEvent.code`. |
| `{"t":"text","text":"..."}` | Typed text, whatever the host's keyboard layout; for phones, whose keyboards have no key codes. Max 4096 bytes; control characters are dropped (Enter, Tab and Backspace go as `key`). Only for hosts whose `hello` has `text: true`. |
| `{"t":"release_all"}` | |
| `{"t":"clip","text":"..."}` | Set host clipboard. Not sent if the serialized message exceeds `MAX_MSG` (the user is told). Ignored if `perms.clipboard` is off. |
| `{"t":"chat","text":"..."}` | Max 4096 bytes of UTF-8 text. |
| `{"t":"monitor","i":n}` | Switch streamed monitor (index into `hello.monitors`). |
| `{"t":"quality","q":"quality"\|"balanced"\|"speed"}` | quality = 12 Mbps/60 fps, balanced = 6 Mbps/60 fps, speed = 2.5 Mbps/30 fps (maximums: frames are only sent when the screen changes). |
| `{"t":"file_start","id":n,"name":"a.txt","size":bytes}` | Then binary chunks (≤ 16 KB each), then `file_end`. One file at a time. |
| `{"t":"file_end","id":n}` | Host answers with `file_done`. |
| `{"t":"file_cancel","id":n}` | Host deletes the partial file. |

Input messages (`move`, `btn`, `wheel`, `key`, `text`) are ignored while `perms.control` is off.
Files are ignored (and answered `file_done ok:false`) while `perms.files` is off.

### Host → viewer
| Message | Notes |
|---|---|
| `{"t":"hello","v":2,"name":"HOST-PC","monitors":[{"i":0,"name":"Display 1","w":1920,"h":1080,"primary":true}],"monitor":0,"quality":"balanced","perms":{"control":true,"clipboard":true,"files":true},"resume":"<32 hex>","text":true,"os":"windows"}` | Sent when the channel opens. `resume`: see §1; the viewer keeps it for reconnects. `os`: `windows`, `linux` or `macos` (older hosts omit it); for `macos` a viewer on another system sends the left Ctrl as `MetaLeft` and the Windows key as `ControlLeft`. |
| `{"t":"perms","perms":{...}}` | Host user changed what the viewer may do. |
| `{"t":"monitor","i":n}` | Streaming monitor `n` now: the answer to every `monitor` request, valid or not (switches at most every 250 ms). |
| `{"t":"cursor","x":0..1,"y":0..1,"v":bool,"s":str}` | Host pointer, normalized to the streamed monitor, ≤ 30/s, only when it moved or changed shape. `v:false` = pointer is on another monitor. `s` = shape as a CSS cursor name (`default`, `text`, `pointer`, `wait`, `progress`, `crosshair`, `not-allowed`, `help`, `move`, `ew-resize`, `ns-resize`, `nwse-resize`, `nesw-resize`); older hosts omit it. |
| `{"t":"clip","text":"..."}` | Host clipboard changed (text only; not sent if the serialized message exceeds `MAX_MSG`). |
| `{"t":"chat","text":"..."}` | |
| `{"t":"file_done","id":n,"ok":bool,"error":"..."?}` | |

The viewer drops any host message with a missing field or a wrong type (`parseHostMsg` in
`features/remote-session/rtc.ts`), and a chat longer than `MAX_CHAT` characters.

Received files are saved to `Downloads\RemoteDesk\` with the name sanitized (no path parts) and
de-duplicated (`a (1).txt`). A file that sends more bytes than its declared `size` is aborted.

## 4. Tauri commands (src-tauri ↔ React; wrappers in `apps/desktop/src/lib/api.ts`)

| Command | Args | Returns |
|---|---|---|
| `start_hosting` | `opts: HostOptions` | `HostStatus` (idempotent; if already hosting, applies opts) |
| `update_host_options` | `opts: HostOptions` | `()`. Validates (error string on invalid) and returns Ok even when not sharing, so the UI can validate settings before saving them. |
| `stop_hosting` | | `()` |
| `host_status` | | `HostStatus` |
| `disconnect_viewer` | | `()` |
| `respond_request` | `id: number, accept: bool` | `()`: answers request `id` only, so a click can't land on a newer request that replaced it |
| `set_permissions` | `perms: Perms` | `()` (applies to the current and later sessions; sent to the viewer) |
| `send_chat` | `text: string` | `()` (host user → viewer) |
| `discover` | | `Peer[]` (~1.2 s) |
| `device_name` | | `string` |
| `seal` | `text: string` | `string`: `"dpapi:" + hex`, the text sealed with Windows DPAPI for this Windows account; on Linux `"sealed:" + hex`, encrypted with this account's key file. The UI saves passwords (unattended, address book) only in this form. |
| `unseal` | `text: string` | `string`: what `seal` sealed; text without the prefix comes back unchanged (one just typed, or saved in plain text by an older version). Error if another account or PC sealed it. |
| `clipboard_read` | `since: number \| null` | `{ seq: number, text: string \| null }`. `text` is null when the clipboard's change counter still equals `since` (cheap to poll) or it holds no text. |
| `clipboard_write` | `text: string` | `()` |
| `save_screenshot` | raw PNG bytes as the invoke body (`invoke('save_screenshot', bytes)`) | `string` (saved path, in `Pictures\RemoteDesk\`) |
| `open_folder` | `which: "received" \| "screenshots"` | `()` |

Types (serde field names exactly as below):
```
HostOptions { device_name: string, password: string | null, require_approval: bool,
              server: string | null,             // connection server base URL (§5); null/"" = internet off
              account: { token: string, account_pub: string, device_seed: string, cert: string,
                         revoked: string[] } | null }   // §5.3; absent = null (signed out)
Perms       { control: bool, clipboard: bool, files: bool }
Via         "lan" | "internet"
Online      { state: "off" | "connecting" | "online" | "error", id: string | null, error: string | null }
HostStatus  { hosting: bool, token: string, addresses: string[], port: number, device_name: string,
              online: Online,
              pending: { id: number, name: string, ip: string, via: Via, expires_ms: number } | null,  // unix ms
              session: { name: string, ip: string, via: Via, since_ms: number, perms: Perms } | null }
Peer        { name: string, address: string, port: number }
```
`password`, `account.token` and `account.device_seed` may be sealed (`seal`); the shell unseals them before
the engine sees them. `account.token` must be 1–256 printable ASCII characters; `account_pub` and
`device_seed` 64 hex digits, `cert` 128 and each of the (at most 500) `revoked` keys 64 (any case); and
`cert` must be `account_pub`'s signature on this `device_seed`'s public key; or it is rejected. Changing `account` or `device_name` while `server` is set makes
the host register again (§5.1), so the account's device list follows. One shorter than 12
characters, or shaped like a session code (§1.1), is rejected by `start_hosting`/`update_host_options`
with an error string.
`server` must be an `https://` URL, or `http://` to this network only (localhost, private, link-local or
100.64/10 addresses, or a one-word name), trailing `/` stripped, or it is rejected the same way: plain
http across the internet would show the device key to anyone on the path.

Event `host-event` (emitted by the shell, payload tagged by `kind`):
```
{ kind: "request", id, name, ip, via, expires_ms }  someone is waiting for approval (shell also shows + focuses the window)
{ kind: "request_closed" }          the pending request ended (answered, timed out, or the viewer gave up)
{ kind: "stopped" }                 sharing stopped outside the UI (tray menu, or the Linux desktop's own Stop button)
{ kind: "connected", name, ip, via }
{ kind: "disconnected" }
{ kind: "chat", text }              viewer → host user
{ kind: "file", name, path, size }  a file arrived
{ kind: "online", state, id, error } internet registration changed (same shape as Online)
{ kind: "wrong_secrets", count, passwords_paused }  5 wrong codes/passwords in a minute, then again at 20 (passwords paused)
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
| H→S | `{"t":"register","v":1,"id":"123456789"\|null,"key":"…"\|null,"account":"…"\|null,"name":"…"}` | `null`/`null` = give me a new ID. `account`: the host's login token (§5.3), which lists the device in that account as `name` (control characters dropped, ≤ 64 characters); `null`, absent (older hosts) or a token the server no longer knows takes it out of any account. `account`/`name` over 256 characters: `bad_request`. |
| S→H | `{"t":"registered","id":"123456789","key":"…"}` | `key` (43-char base64url, 256-bit) is the proof of owning the ID. The host stores `{id,key}` per server URL in `<config dir>/RemoteDesk/identity.json` (`key` sealed, §4) and reuses them forever. If it sent an ID and gets a different one, it disconnects and retries. |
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
| `GET /ice` | `{"iceServers":[RTCIceServer…]}`: STUN plus TURN with short-lived credentials (coturn `use-auth-secret`: username `<unix expiry>:<16 hex: keyed hash of the client's IP, IPv6 /48>`, which is what coturn counts its per-user quota by; credential `base64(HMAC-SHA1(secret, username))`, 24 h). 429 if > 30/min from one IP. |
| `POST /d/<id>/offer?token=<proof>&name=` (body = SDP offer, ≤ 64 KB; a password login's step 1 is one of these too, §1.2) | Same table as §1, plus **404** `offline` (unknown or offline ID), **504** `timeout` (host gave no answer in 45 s), **429** also when one IP (one IPv6 /64) sends > 20 offers/min to the server, or, for a password login (`pw1.`/`pw2.`), when one device ID got > 10 wrong passwords in the last minute from any IPs (so a botnet can't guess a password through the server; codes, resume tokens and account logins neither count nor stop), 413 body too big, 400 `bad request` (body isn't `{"type":"offer","sdp":"…"}` JSON, or `token` > 512 or `name` > 256 chars), **401** `revoked` (an `ac1.` login whose device key never logged in to the device's account, or is revoked there, §5.3). If the host disconnects while the viewer's offer to it is pending, the viewer gets **404** `offline`. |
| `GET /health` | 200 `ok` |

### 5.3 Accounts

Why: typing a code or password for your own PCs every time is friction. Sign in to the same account
on each PC, and they list each other and connect in one click, without asking.

The server must not be able to let anyone in: whoever runs or breaks into it would then control every
signed-in PC. And a lost or stolen PC must be lockable out of the others. So nothing the PCs share lets
anyone in. The password gives an **account key** (Ed25519) that never leaves the PC it's typed on; each
PC gets its own **device key** (Ed25519), which the account key certifies at login:

```
email   = trim + lowercase
master  = PBKDF2-HMAC-SHA256(NFC(password), "remotedesk-account|" + email, 600 000 rounds, 32 bytes)
auth    = hex(HMAC-SHA256(master, "rd-account|auth"))   // sent; the server stores SHA-256(auth)
account = Ed25519 key from seed HMAC-SHA256(master, "rd-account|sign")   // public half: account_pub
device  = Ed25519 key from 32 random bytes, new at each login            // seed DPAPI-sealed on that PC
cert    = Sign(account, "rd-account|cert|" + hex(device public key))
```

Logging in to one of the account's PCs (always by device ID, over the server: §5.1):

```
token = "ac1." + hex(viewer device public key) + cert + hex(Sign(viewer device, "rd4|offer|" + fp(offer) + "|" + name + "|" + host ID))
mac   =          hex(host device public key)   + cert + hex(Sign(host device,   "rd4|answer|" + fp(offer) + "|" + fp(answer) + "|" + host ID))
```

`fp` and `name` as in §1.1. Hex is lowercase only (the host refuses any other spelling, so a key has one
form for the revoked checks below). Each side checks the other's `cert` against its own `account_pub`, that the
device key isn't revoked, and the signature; the host also needs its own ID to be the one signed (it has
none until it registered, so account logins only work over the server). Signing the ID stops a server
from sending a login meant for one of your PCs to another. The viewer also refuses an answer from a different device
key than the device list showed, and tells its user when an ID's key changed since the last connect. No approval prompt, no session code spent.

Certificates never expire, and logging out doesn't revoke: whoever copied a device key can still use it. So the server
remembers every device key that logged in, and the app offers "Remove" for each, sharing or not.

**Revoking** (the "Remove" button, which asks for the password): the app re-derives the account key,
checks it against `account_pub`, and signs the next list:

```
revoked = { v, revoked: [device public keys, hex, ascending, unique, ≤ 500], sig }
sig     = Sign(account, "rd-account|revoked|" + v + "|" + revoked joined with ",")   // v counts up from 1
```

The server checks `sig` with the account's stored public key, ends every login of those device keys (so
their PCs leave the list and their tokens stop working), and hands the list to every PC: in the device
list and at login. Apps check `sig` and keep the newest; the engine gets the keys (`HostOptions.account.revoked`)
and refuses them as viewers, and the app refuses them as hosts. A new list also ends the session of a
revoked device key on the host, and drops that session's resume tokens (they remember the device key
that first let the viewer in), so a PC that was connected when it got locked out can't stay or come
back. Signing out and a password change end account-login sessions the same way. The server's offer relay also
refuses an `ac1.` token (lowercased first) unless its device key logged in to the account the target device is in now
and isn't revoked, covering a host that hasn't heard of a revocation or a password change yet. Only the password can sign a list, so neither the server nor a stolen PC can
lift a revocation or make new members. A stolen PC whose thief also knows the password can log in again:
change the password.

**Changing the password** makes a new account key, so nothing the old one certified counts anymore: the server ends every
login, forgets every device key and the revoked list, and logs in the PC that made the change with a new device key. Every
other PC has to log in again. The current password is refused as the new one: its key would certify the revoked PCs
again. (Going back to an even older password has the same flaw; only the relay's check stops those PCs then.)

Endpoints (JSON bodies; `Authorization: Bearer <token>` where marked; every one 429s past 600 requests
a minute from one IP, which leaves room for an office NAT full of PCs polling their device lists):

| Request | Response |
|---|---|
| `POST /account/signup` `{email, auth, pub, device, name?}` | 200 `{token}`; `name`: this PC's, for the device list (cut to 64 characters); 409 email taken; 400 malformed (`auth`, `pub` (account_pub) and `device` (this PC's device public key) 64 lowercase hex each, email `x@y` ≤ 254). 429 past 10 new accounts an hour from one IP (IPv6 /48). |
| `POST /account/login` `{email, auth, pub, device, name?}` | 200 `{token, revoked}` (`revoked`: the signed list, or null); accounts made before `pub` existed store the first one sent; 401 wrong email or password (same reply for both); 429 past 10 attempts a minute from one IP, or 100 wrong passwords a minute for that email from any IPs (then the right one gets 429 too until the minute is up; high, so one IP can't lock the owner out). |
| `POST /account/password` `{email, auth, new_auth, pub, device, name?}` | 200 `{token}`: password changed (`auth`: the current one; `new_auth`, `pub`, `device`: from the new one), every other login ended. 401 wrong email or password, 409 `same password`, 400 malformed, 429 as for login. |
| `POST /account/delete` `{email, auth}` | 204: the account, its logins and device keys are gone, its PCs unlinked, the email free. 401, 400, 429 as above. |
| `POST /account/logout` (Bearer) | 204 always. Ends that login and takes the device it linked out of the account. |
| `GET /account/devices` (Bearer) | 200 `{devices: [{id, name, online, device}], keys: [{device, name, since, signedIn}], revoked}`; `device`: the device public key of the login that linked it (null for logins from before device keys). `keys`: the other device keys that ever logged in (`since`: unix ms) and aren't in `devices`, the caller's own or revoked, i.e. PCs that never shared or logged out (`signedIn: false`); the newest 100, so revoking some shows older ones. 401 unknown login. |
| `POST /account/revoke` (Bearer) `{v, revoked, sig}` | 204: stored, those device keys' logins ended. 400 malformed (unsorted, duplicates, > 500, bad hex), 403 `bad signature` (not the account key's, or the account has no `pub`), 409 `not newer` (v not above the stored one: reload and sign again). |
| `DELETE /account/devices/<id>` (Bearer) | 204; 404 if it isn't in this account. Also ends the login that linked it, so its next register can't add it back. For PCs without a device key (logged in before revocation existed); one with a device key other than the caller's own is refused (409): revoking it takes the password. |

- A login token is 32 random bytes (base64url); the server stores its SHA-256. Each account keeps its
  50 newest logins (older ones stop working); logins unused for `DEVICE_TTL_DAYS` are pruned. Either way the PC the
  login linked leaves the list.
- One login is one PC: when it registers another device ID, the earlier one leaves the account.
- The email is a name, not verified: there is no mail. There is no password reset: the account
  key comes from the password. A forgotten password means a new account and logging in again on each PC.
- The server can still withhold a revocation from a PC, or show a device key next to the wrong PC's name;
  it can't let anyone in.
- Logins from before revocation (they held a shared account key) are dropped by the app: log in again.
- The app logs out when the connection server setting changes (a login belongs to one server), and
  connects to an own PC only while it shows online. A viewer refused with 401 there sees "isn't signed in
  to your account anymore, or this PC was locked out".
- Test vectors (checked against Node's `crypto`): email `Me@Example.com `, password `correct horse battery`
  → auth `70e2376676eb51235bc97f9e6521ee8785d3daf666829d31c53bd1136727d731`, account_pub
  `0d1e57f066cef0080bb2ee234b52235b53558471fcaacbc8b02512cebc791317` (`account.test.ts`). Certificates,
  `ac1.` tokens, answers and lists from fixed seeds are pinned alike in `host/src/signal.rs`
  (`account_logins`), `rtc.test.ts` and `server/test/server.test.js`.

The viewer calls `GET /ice` first and builds its `RTCPeerConnection` with those `iceServers`
(non-trickle: wait for gathering, then POST the offer, like §1). LAN connects (§1) use no ICE servers.

Server config (env): `PORT` (8090), `DB_PATH` (`./data/remotedesk.db`), `TURN_URLS` (comma list, e.g.
`turn:turn.example.com:3478?transport=udp,turns:turn.example.com:5349?transport=tcp`), `TURN_SECRET`,
`STUN_URLS` (default `stun:stun.l.google.com:19302`), `TRUST_PROXY` (`1` = take the client IP from
`X-Forwarded-For`, only behind your own reverse proxy).

Closing the window while sharing hides it to the tray (tray menu: Show RemoteDesk / Stop sharing / Quit).
