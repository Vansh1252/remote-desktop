// Framework-free WebRTC viewer: video in, input + control messages over the 'input' data channel.
// Wire protocol: docs/PROTOCOL.md §1 and §3; internet (by device ID) via the connection server, §5. v1 hosts (no `hello`) still get video + input.
// '.ts' extension: rtc.test.ts runs this file directly in node.
import { ed25519, ristretto255 } from '@noble/curves/ed25519.js';
import { touchGestures, type Point } from './touch.ts';
import { DEFAULT_PORT, MAX_CHAT, QUALITIES, type Perms, type Quality } from '../../lib/api.ts';

const WAITING_AFTER_MS = 800; // an answer slower than this means the host user is being asked
const GATHER_MS = { lan: 2000, id: 5000 }; // non-trickle ICE gathering; TURN allocations take a few round trips
const ICE_RECOVER_MS = 5000; // 'disconnected' ICE often recovers by itself
const ICE_FETCH_TIMEOUT_MS = 10000; // a hung connection server must not hang "Connecting…"
// The host holds the POST up to APPROVAL_S while its user decides; the connection server gives up at 45 s with a 504.
const ANSWER_TIMEOUT_MS = { lan: 45000, id: 50000 };
// After the answer: ICE that never reaches 'connected' (or 'failed') would leave "Connecting…" up forever.
const ICE_CONNECT_MS = 30000;
// Signaling replies (an SDP answer, ICE servers, an error page) are a few KB; the other end can't make us buffer more.
const MAX_REPLY = 64 * 1024;
const STATS_MS = 1000;
const BUTTON_BIT = [1, 4, 2, 8, 16]; // MouseEvent.button -> its bit in MouseEvent.buttons
const TEXT_CHARS = 1000; // per `text` message: at most 4 bytes each, under the host's MAX_TEXT
const POOR_LOSS_PCT = 5; // above this the link is 'poor'
const DOWNGRADE_TICKS = 3; // stats ticks of poor loss in a row before stepping quality down

export type Stats = {
  width: number; height: number; fps: number; kbps: number;
  lost: number; lossPct: number; rtt: number | null; route: Route;
  // Where frames go missing or slow down on this side (docs/ARCHITECTURE.md §3.14): decode and jitter
  // buffer are per-frame averages over the last second; the rest are session totals.
  decodeMs: number; jitterMs: number; dropped: number; plis: number;
};
// '' = no selected candidate pair yet.
export type Route = 'direct' | 'relayed' | '';
// Where to connect: a host on the LAN (§1), or a device ID behind a connection server (§5).
export type Endpoint = { kind: 'lan'; address: string } | { kind: 'id'; id: string; server: string };
export type Monitor = { i: number; name: string; w: number; h: number; primary: boolean };
// resume: single-use token for reconnecting without a new approval (§1); absent on older hosts.
export type Hello = { t: 'hello'; v: number; name: string; monitors: Monitor[]; monitor: number; quality: Quality; perms: Perms; resume?: string;
  text?: boolean; // it takes `text` messages (typing from a phone); absent on older hosts
  os?: string }; // "windows", "linux", "macos"; absent on older hosts
export type HostMsg =
  | Hello
  | { t: 'perms'; perms: Perms }
  | { t: 'monitor'; i: number }
  | { t: 'cursor'; x: number; y: number; v: boolean; s?: string }
  | { t: 'clip'; text: string }
  | { t: 'chat'; text: string }
  | { t: 'file_done'; id: number; ok: boolean; error?: string };

export type Phase = 'connecting' | 'waiting' | 'connected' | 'interrupted' | 'failed';
// auth=401, intercepted=the answer didn't prove the secret (§1.1), declined=403, locked=429, offline=404 (ID not online), timeout=504 (host never answered),
// unreachable=fetch failed (host, or the connection server), network=ICE failed, ended=host closed the channel.
export type Failure = {
  kind: 'auth' | 'intercepted' | 'declined' | 'locked' | 'offline' | 'timeout' | 'unreachable' | 'network' | 'ended' | 'other'; detail?: string;
};

// Pure: maps a point in element coords to normalized coords of the object-fit:contain content rect.
// Returns null if video size unknown; otherwise {x, y, inside} with x/y clamped to [0,1].
export function toNorm(px: number, py: number, ew: number, eh: number, vw: number, vh: number) {
  if (!vw || !vh || !ew || !eh) return null;
  const s = Math.min(ew / vw, eh / vh), w = vw * s, h = vh * s;
  const x = (px - (ew - w) / 2) / w, y = (py - (eh - h) / 2) / h;
  const c = (n: number) => Math.min(1, Math.max(0, n));
  return { x: c(x), y: c(y), inside: x >= 0 && x <= 1 && y >= 0 && y <= 1 };
}

// Pure inverse of toNorm: normalized content coords -> element coords (object-fit:contain). x/y are clamped
// to [0,1] like toNorm's output: they come from the host.
export function fromNorm(x: number, y: number, ew: number, eh: number, vw: number, vh: number) {
  if (!vw || !vh || !ew || !eh) return null;
  const s = Math.min(ew / vw, eh / vh), w = vw * s, h = vh * s;
  const c = (n: number) => Math.min(1, Math.max(0, n));
  return { x: (ew - w) / 2 + c(x) * w, y: (eh - h) / 2 + c(y) * h };
}

// Pure: link health for the status dot. LAN is normally a few ms and ~0% loss.
export function linkQuality(s: Pick<Stats, 'rtt' | 'lossPct'>): 'good' | 'fair' | 'poor' {
  const rtt = s.rtt ?? 0;
  if (rtt > 250 || s.lossPct > POOR_LOSS_PCT) return 'poor';
  if (rtt > 100 || s.lossPct > 1) return 'fair';
  return 'good';
}

// Pure: auto-downgrade, fed one stats tick at a time. `streak` counts poor-loss ticks in a row; after
// DOWNGRADE_TICKS of them `down` is the next lower preset (null when already at the lowest).
export function adaptQuality(streak: number, lossPct: number, q: Quality): { streak: number; down: Quality | null } {
  if (lossPct <= POOR_LOSS_PCT) return { streak: 0, down: null };
  if (streak + 1 < DOWNGRADE_TICKS) return { streak: streak + 1, down: null };
  return { streak: 0, down: QUALITIES[QUALITIES.findIndex(x => x.q === q) + 1]?.q ?? null };
}

// "192.168.1.5", "pc.local:9000", "http://x:8080/..." -> "http://host:port" (port defaults to DEFAULT_PORT). Throws on garbage.
export function baseUrl(address: string): string {
  let a = address.trim();
  if (!a) throw new Error('Enter an address');
  if (!/^https?:\/\//i.test(a)) a = 'http://' + (a.split(':').length > 2 && !a.includes('[') ? `[${a}]` : a);
  const u = new URL(a);
  if (!u.port) u.port = String(DEFAULT_PORT);
  return u.origin;
}

// Device ID (§5): 9 digits, first not 0. Typed with or without spaces/dashes; stored as bare digits.
const ID_RE = /^[1-9]\d{8}$/;

// Pure: what was typed into the Connect box. `address` is normalized: bare digits for an ID, trimmed text otherwise.
export function classify(input: string): { kind: 'id' | 'lan'; address: string } {
  const t = input.trim(), digits = t.replace(/[\s-]/g, '');
  return ID_RE.test(digits) ? { kind: 'id', address: digits } : { kind: 'lan', address: t };
}

// Pure: "123456789" -> "123 456 789"; anything that isn't a stored ID is returned unchanged.
export const fmtId = (s: string) => (ID_RE.test(s) ? s.replace(/(\d{3})(?=\d)/g, '$1 ') : s);

// Pure: connection server URL from Settings -> normalized base ("" = internet off). Throws on anything else.
export function serverUrl(input: string): string {
  const t = input.trim();
  if (!t) return '';
  let u: URL | null = null;
  try { u = new URL(t); } catch { /* reported below */ }
  if (!u || !/^https?:$/.test(u.protocol) || u.search || u.hash || u.username)
    throw new Error('Enter a URL starting with https:// (or http:// for testing), like https://connect.example.com');
  if (u.protocol === 'http:' && !lanHost(u.hostname))
    throw new Error('A server on the internet needs https:// (plain http:// is only for this network).');
  return (u.origin + u.pathname).replace(/\/+$/, '');
}

// Same rule as the host's validate_options: localhost, private / link-local / CGNAT (Tailscale) IPs, or a one-word LAN name.
const lanHost = (h: string) => h === 'localhost' || (!h.includes('.') && !h.startsWith('['))
  || /^(127|10)\.|^192\.168\.|^169\.254\.|^172\.(1[6-9]|2\d|3[01])\.|^100\.(6[4-9]|[7-9]\d|1[01]\d|12[0-7])\./.test(h)
  || /^\[(::1\]|f[cd]|fe[89ab])/i.test(h);

// Pure: from the selected pair's candidate types. Media through TURN on either side is relayed.
export function routeOf(local?: string, remote?: string): Route {
  if (local === 'relay' || remote === 'relay') return 'relayed';
  return local && remote ? 'direct' : '';
}

const isNum = (v: unknown) => typeof v === 'number' && Number.isFinite(v);
const isStr = (v: unknown) => typeof v === 'string';
const isBool = (v: unknown) => typeof v === 'boolean';
const isObj = (v: unknown): v is Record<string, unknown> => !!v && typeof v === 'object';
const isPerms = (p: unknown) => isObj(p) && isBool(p.control) && isBool(p.clipboard) && isBool(p.files);
const isMonitor = (x: unknown) => isObj(x) && isNum(x.i) && isStr(x.name) && isNum(x.w) && isNum(x.h) && isBool(x.primary);

/** A PC keyboard's key for a Mac: the left Ctrl is Command (Ctrl+C copies), the Windows key is Control. The right Ctrl stays
 *  Control, for a terminal's Ctrl+C. */
export const macKey = (code: string) => code === 'ControlLeft' ? 'MetaLeft' : code === 'MetaLeft' ? 'ControlLeft' : code;

// Pure: a text message from the host -> HostMsg, or null if it isn't one. The host is untrusted: a wrong
// type here (monitors: "x", error: {}) would otherwise reach React state and crash a render.
export function parseHostMsg(data: string): HostMsg | null {
  let m: unknown;
  try { m = JSON.parse(data); } catch { return null; }
  if (!isObj(m)) return null;
  let ok = false;
  switch (m.t) {
    case 'hello': ok = Array.isArray(m.monitors) && m.monitors.every(isMonitor) && isNum(m.monitor) && isPerms(m.perms)
      && (m.resume === undefined || isStr(m.resume)) && (m.text === undefined || isBool(m.text)) && (m.os === undefined || isStr(m.os)); break;
    case 'perms': ok = isPerms(m.perms); break;
    case 'monitor': ok = isNum(m.i); break;
    case 'cursor': ok = isNum(m.x) && isNum(m.y) && isBool(m.v); break; // s: the Viewer only takes known names
    case 'clip': ok = isStr(m.text); break;
    case 'chat': ok = isStr(m.text) && (m.text as string).length <= MAX_CHAT; break; // chars <= bytes: never drops a legal one
    case 'file_done': ok = isNum(m.id) && isBool(m.ok) && (m.error === undefined || isStr(m.error)); break;
  }
  return ok ? (m as HostMsg) : null;
}

// The body of `r` as text, failing once it passes `max` bytes. The fetch's abort signal still ends a stalled read.
export async function readCapped(r: Response, max: number): Promise<string> {
  const rd = r.body?.getReader(), dec = new TextDecoder();
  let s = '', n = 0;
  for (;;) {
    const c = await rd?.read();
    if (!c || c.done) return s + dec.decode();
    if ((n += c.value.length) > max) { rd!.cancel().catch(() => {}); throw new Error('reply too large'); }
    s += dec.decode(c.value, { stream: true });
  }
}

// ---- Proof of the secret (docs/PROTOCOL.md §1.1) ----
// The code/password never goes on the wire: whoever relays the SDP (the LAN, the connection server) could read it
// and could swap the DTLS fingerprints to sit in the middle. Instead both sides MAC the fingerprints with a key
// that only holders of the secret get, so a swapped fingerprint or a missing secret fails the check.
// Session code: key = PBKDF2(code). Password: key from a PAKE (§1.2, below).
const enc = new TextEncoder();
export const hex = (b: ArrayBuffer | Uint8Array) => Array.from(new Uint8Array(b), x => x.toString(16).padStart(2, '0')).join('');
export const unhex = (h: string) => new Uint8Array((h.match(/../g) ?? []).map(x => parseInt(x, 16)));

// The Connect box takes a session code or a password. A code is 16 hex digits (shown in groups of 4); the host
// refuses passwords that look like one (validate_options). Returns the code normalized, or null for a password.
export function codeOf(s: string): string | null {
  const c = s.replace(/[\s-]/g, '').toLowerCase();
  return /^[0-9a-f]{16}$/.test(c) ? c : null;
}

// Every a=fingerprint value, lowercased, sorted, deduped, '\n'-joined. '' = none (refused by both sides).
export function fingerprints(sdp: string): string {
  const fps = sdp.split('\n').map(l => l.trim()).filter(l => /^a=fingerprint:/i.test(l)).map(l => l.slice(14).trim().toLowerCase());
  return [...new Set(fps)].sort().join('\n');
}

// PBKDF2 makes guessing a password from a recorded proof slow; a session code (64 random bits) needs no help.
export async function authKey(secret: string): Promise<CryptoKey> {
  const base = await crypto.subtle.importKey('raw', enc.encode(secret), 'PBKDF2', false, ['deriveKey']);
  return crypto.subtle.deriveKey({ name: 'PBKDF2', hash: 'SHA-256', salt: enc.encode('remotedesk-v3'), iterations: 100_000 },
    base, { name: 'HMAC', hash: 'SHA-256', length: 256 }, false, ['sign', 'verify']);
}

// ---- Account logins (§5.3): device keys certified by the account key. Mirrors host/src/auth.rs. ----
// No shared secret: each PC has its own Ed25519 device key, certified at login by the account key (which only
// the password opens). Revoking a device key locks that PC out: a stolen PC proves nothing the others don't refuse.

/** One of the account's PCs, as a viewer or host needs it (unsealed). Hex throughout. */
export type Member = {
  accountPub: string; deviceSeed: string; cert: string; revoked: string[];
  host?: string; // the device key of the PC to connect to, if known: another one's answer is refused
};
/** What the account key signs to make `device` (an Ed25519 public key, hex) one of the account's PCs. */
export const certMsg = (device: string) => `rd-account|cert|${device}`;

/** The `ac1.` token: our device key, its certificate, and our signature on the offer, the name and the ID dialled. */
export function memberProof(m: Member, offerSdp: string, name: string, id: string): string {
  const fp = fingerprints(offerSdp);
  if (!fp) throw new Error('the offer has no DTLS fingerprint');
  const seed = unhex(m.deviceSeed);
  return `ac1.${hex(ed25519.getPublicKey(seed))}${m.cert}${hex(ed25519.sign(enc.encode(`rd4|offer|${fp}|${name}|${id}`), seed))}`;
}

/** The answer came from one of our PCs (certified, not revoked; `m.host` if given) that is device `id` and saw our fingerprints. */
export function memberAnswerOk(m: Member, offerSdp: string, answer: { sdp?: unknown; mac?: unknown }, id: string): boolean {
  const { sdp, mac } = answer;
  if (typeof sdp !== 'string' || typeof mac !== 'string' || !/^[0-9a-f]{320}$/.test(mac) || !fingerprints(sdp)) return false;
  const [device, cert, sig] = [mac.slice(0, 64), mac.slice(64, 192), mac.slice(192)];
  if (m.host && device !== m.host) return false;
  const msg = `rd4|answer|${fingerprints(offerSdp)}|${fingerprints(sdp)}|${id}`;
  try {
    return ed25519.verify(unhex(cert), enc.encode(certMsg(device)), unhex(m.accountPub)) && !m.revoked.includes(device)
      && ed25519.verify(unhex(sig), enc.encode(msg), unhex(device));
  } catch {
    return false; // not a curve point
  }
}

// Sent as the `token` query param in place of the secret: `prefix` says which key (v3. = code / resume token).
export async function offerProof(k: CryptoKey, offerSdp: string, name: string, prefix = 'v3.'): Promise<string> {
  const fp = fingerprints(offerSdp);
  if (!fp) throw new Error('the offer has no DTLS fingerprint');
  return prefix + hex(await crypto.subtle.sign('HMAC', k, enc.encode(`rd3|offer|${fp}|${name}`)));
}

// What the host puts in the answer's `mac` (only the tests compute it here).
export async function answerMac(k: CryptoKey, offerSdp: string, answerSdp: string): Promise<string> {
  return hex(await crypto.subtle.sign('HMAC', k, enc.encode(`rd3|answer|${fingerprints(offerSdp)}|${fingerprints(answerSdp)}`)));
}

// The answer came from a host that knows the secret and saw our fingerprints. verify() is constant-time.
export async function answerOk(k: CryptoKey, offerSdp: string, answer: { sdp?: unknown; mac?: unknown }): Promise<boolean> {
  const { sdp, mac } = answer;
  if (typeof sdp !== 'string' || typeof mac !== 'string' || !/^[0-9a-f]{64}$/.test(mac) || !fingerprints(sdp)) return false;
  const sig = new Uint8Array(mac.match(/../g)!.map(h => parseInt(h, 16)));
  return crypto.subtle.verify('HMAC', k, sig, enc.encode(`rd3|answer|${fingerprints(offerSdp)}|${fingerprints(sdp)}`));
}

// ---- Password handshake (§1.2): SPAKE2 over ristretto255. Mirrors host/src/signal.rs. ----
// A password is human-chosen: a MAC keyed by PBKDF2(password) could be cracked from a recording, as fast as the
// recorder can hash. Here the key comes from a Diffie-Hellman exchange blinded by the password, so a recording gives
// nothing to test guesses against, and each guess costs a live attempt the host counts.
const RP = ristretto255.Point;
type RPoint = InstanceType<typeof RP>;
// M and N: from_uniform_bytes(SHA-512("remotedesk spake2 M" / "...N")); host test pake_vector checks the derivation.
export const SPAKE_M = RP.fromHex('fca7e0ccdff66d025046d06c7608fcaaa8a20d172d3b0f94ea1a1e97cc1cb92e');
export const SPAKE_N = RP.fromHex('f0767ddecfc82f7330dc7326ee0aa17c97155f2e5cd49c88f3b450a474e5cf51');
const le32 = (n: bigint) => Uint8Array.from({ length: 32 }, (_, i) => Number((n >> BigInt(8 * i)) & 255n));
const digest = async (alg: string, ...parts: Uint8Array[]) => {
  const all = new Uint8Array(parts.reduce((n, p) => n + p.length, 0));
  parts.reduce((at, p) => (all.set(p, at), at + p.length), 0);
  return new Uint8Array(await crypto.subtle.digest(alg, all));
};
// 64 bytes, little-endian, mod the group order (as Scalar::from_bytes_mod_order_wide).
export const wideScalar = (b: Uint8Array) => b.reduceRight((n, x) => (n << 8n) | BigInt(x), 0n) % RP.Fn.ORDER;
export const pwScalar = async (password: string) => wideScalar(await digest('SHA-512', enc.encode('rd4|pw|' + password)));

// The key both sides derive. Every field is 32 bytes, so plain concatenation is unambiguous.
export async function pakeKeyBytes(X: Uint8Array, Y: Uint8Array, Z: RPoint, w: bigint): Promise<Uint8Array> {
  if (Z.is0()) throw new Error('bad handshake');
  return digest('SHA-256', enc.encode('rd4|key|'), X, Y, Z.toBytes(), le32(w));
}

// Our half: X (hex) to send, then the HMAC key from the host's Y. `x` is random; tests fix it.
export async function pakeStart(password: string, x = wideScalar(crypto.getRandomValues(new Uint8Array(64)))) {
  const w = await pwScalar(password);
  const X = RP.BASE.multiply(x).add(SPAKE_M.multiply(w)).toBytes();
  return {
    X: hex(X),
    async finish(yHex: string): Promise<CryptoKey> {
      if (!/^[0-9a-f]{64}$/.test(yHex)) throw new Error('bad handshake');
      const Y = unhex(yHex), Z = RP.fromBytes(Y).subtract(SPAKE_N.multiply(w)).multiply(x); // fromBytes throws on a non-point
      const k = await pakeKeyBytes(X, Y, Z, w);
      return crypto.subtle.importKey('raw', k as Uint8Array<ArrayBuffer>, { name: 'HMAC', hash: 'SHA-256' }, false, ['sign', 'verify']);
    },
  };
}

// A pasted share link "http://host:port/#token=abc" (older hosts: ?token=) -> { address: "host:port", code: "abc" }, else null.
export function parseLink(text: string): { address: string; code: string } | null {
  const t = text.trim();
  if (!/[?&#]token=/.test(t)) return null;
  try {
    const u = new URL(/^https?:\/\//i.test(t) ? t : 'http://' + t);
    const code = new URLSearchParams(u.hash.slice(1)).get('token') ?? u.searchParams.get('token');
    return code ? { address: u.host, code } : null;
  } catch { return null; }
}

type Opts = {
  video: HTMLVideoElement;
  stage: HTMLElement;
  to: Endpoint;
  code: string;
  /** `code` is a resume token (hello.resume): proven like a session code, whatever its shape. */
  resume?: boolean;
  /** Our account login: connect to one of our own PCs by ID, no code (§5.3). A resume token still wins. */
  account?: Member;
  name: string;
  onState: (p: Phase, f?: Failure) => void;
  onStats: (s: Stats) => void;
  /** Two fingers zoom the picture (page coordinates): what was at `from` is now at `to`, `factor` times larger. */
  onPinch?: (from: Point, to: Point, factor: number) => void;
};

export type Session = {
  send(m: object): boolean;
  sendBinary(b: Uint8Array<ArrayBuffer>): boolean;
  isOpen(): boolean;
  /** Resolves once the channel's send buffer is at or below `max` bytes; rejects if the channel closes. */
  drain(max: number): Promise<void>;
  onMessage(cb: (m: HostMsg) => void): () => void;
  /** false = view only: mouse/keyboard are not sent (and held keys are released). */
  setInput(on: boolean): void;
  /** Press codes in order, release in reverse — e.g. ['AltLeft','Tab']. */
  keys(codes: string[]): void;
  /** Types on the host whatever its keyboard layout: `back` backspaces, then `text` (a line break = Enter). */
  type(back: number, text: string): void;
  close(): void;
};

// Keys typed into our own UI (chat box, toasts, menus, toolbar) must never reach the remote.
const isLocal = (t: EventTarget | null) =>
  t instanceof Element && !!t.closest('input, textarea, select, button, [contenteditable="true"], .rv-local');

export function connect(o: Opts): Session {
  const { video, stage } = o;
  const ac = new AbortController(), signal = ac.signal;
  const pc = new RTCPeerConnection();
  pc.addTransceiver('video', { direction: 'recvonly' });
  const dc = pc.createDataChannel('input', { ordered: true });
  dc.binaryType = 'arraybuffer';
  dc.bufferedAmountLowThreshold = 256 * 1024;
  const subs = new Set<(m: HostMsg) => void>();
  let statsTimer = 0, dropTimer = 0, connectTimer = 0, finished = false, input = true;
  let lastBytes = 0, lastTs = 0, lastLost = 0, lastRecv = 0, lastDec = 0, lastDecT = 0, lastJb = 0, lastJbN = 0;

  // dc.send throws when the channel isn't open or the message is over MAX_MSG (callers that can be that big check fitsMsg first).
  const trySend = (f: () => void) => { try { f(); return true; } catch { return false; } };
  const send = (m: object) => trySend(() => dc.send(JSON.stringify(m)));
  const state = (p: Phase) => { if (!signal.aborted && !finished) o.onState(p); };
  // Declared before fail(): it can run synchronously inside connect() (e.g. a bad address).
  let pendingMove: object | null = null, rafId = 0, dragging = false;
  const held = new Set<string>(); // key codes sent down: their keyup goes too, wherever focus moved meanwhile
  const releaseAll = () => { dragging = false; held.clear(); send({ t: 'release_all' }); };
  // Stops input, timers and the connection. A failed session must be fully dead: if ICE recovered
  // behind the failure cover, keystrokes would otherwise still reach the host.
  const teardown = () => {
    releaseAll();
    ac.abort(); // removes every input listener (they're registered with this signal)
    clearInterval(statsTimer); clearTimeout(dropTimer); clearTimeout(connectTimer);
    cancelAnimationFrame(rafId);
    pc.close();
  };
  // First failure wins; later events from this dead session are ignored.
  const fail = (f: Failure) => {
    if (signal.aborted || finished) return;
    finished = true;
    teardown();
    o.onState('failed', f);
  };

  pc.ontrack = e => {
    if ('jitterBufferTarget' in e.receiver) (e.receiver as { jitterBufferTarget: number | null }).jitterBufferTarget = 0;
    video.srcObject = e.streams[0] || new MediaStream([e.track]);
  };
  pc.onconnectionstatechange = () => {
    const s = pc.connectionState;
    clearTimeout(dropTimer);
    if (s === 'connected') {
      clearTimeout(connectTimer);
      state('connected');
      clearInterval(statsTimer);
      statsTimer = window.setInterval(updateStats, STATS_MS);
    } else if (s === 'disconnected') {
      state('interrupted');
      dropTimer = window.setTimeout(() => fail({ kind: 'network' }), ICE_RECOVER_MS);
    } else if (s === 'failed') fail({ kind: 'network' });
  };
  dc.onmessage = e => {
    const m = typeof e.data === 'string' ? parseHostMsg(e.data) : null;
    if (m) subs.forEach(f => f(m));
  };
  // Remote pc.close() aborts SCTP right away while ICE still looks fine: that's the host ending the session.
  dc.onclose = () => { if (pc.connectionState === 'connected') fail({ kind: 'ended' }); };

  const internet = o.to.kind === 'id';
  // POST to the host's /offer, directly or through the server: the reply's text, or the Failure its status means.
  // `waiting`: show "waiting for the host user" once it takes a while (an approval).
  const post = async (url: string, sdp: string, waiting: boolean): Promise<string> => {
    const fc = new AbortController();
    signal.addEventListener('abort', () => fc.abort());
    const waitT = waiting ? setTimeout(() => state('waiting'), WAITING_AFTER_MS) : undefined;
    const killT = setTimeout(() => fc.abort(), ANSWER_TIMEOUT_MS[o.to.kind]);
    let r: Response, body: string;
    try {
      r = await fetch(url, {
        method: 'POST', headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ type: 'offer', sdp }), signal: fc.signal,
      });
      body = await readCapped(r, MAX_REPLY); // still under killT: headers then a stalled body must not hang us
    } catch {
      throw { kind: 'unreachable' } satisfies Failure;
    } finally { clearTimeout(waitT); clearTimeout(killT); }
    if (r.status === 401) throw { kind: 'auth' } satisfies Failure;
    if (r.status === 403) throw { kind: 'declined' } satisfies Failure;
    if (r.status === 429) throw { kind: 'locked' } satisfies Failure;
    if (internet && r.status === 404) throw { kind: 'offline' } satisfies Failure;
    if (internet && r.status === 504) throw { kind: 'timeout' } satisfies Failure;
    if (!r.ok) throw { kind: 'other', detail: `${r.status} ${r.statusText} ${body.slice(0, 200)}`.trim() } satisfies Failure;
    return body;
  };
  // Password, step 1 (§1.2): swap X for the host's Y. The key it yields proves the offer like a code's key does.
  const pakeLogin = async (base: string) => {
    const p = await pakeStart(o.code);
    let r: unknown;
    try {
      r = JSON.parse(await post(`${base}/offer?token=pw1.${p.X}`, '', false));
    } catch (e) {
      // A host without the handshake (an older version) refuses step 1 as a bad offer.
      throw isObj(e) && e.kind === 'other' ? ({ kind: 'auth' } satisfies Failure) : e;
    }
    // Anything else here is someone in between: the real host always sends a valid Y.
    if (!isObj(r) || !isStr(r.pake) || !isStr(r.sid) || !/^[0-9a-f]{16}$/.test(r.sid)) throw { kind: 'intercepted' } satisfies Failure;
    const key = await p.finish(r.pake).catch(() => { throw { kind: 'intercepted' } satisfies Failure; });
    return { key, prefix: `pw2.${r.sid}.` };
  };

  state('connecting');
  (async () => {
    try {
      const { to } = o;
      const base = to.kind === 'id' ? `${to.server}/d/${to.id}` : baseUrl(to.address);
      // Runs while ICE gathers: a session code's PBKDF2, or a password's handshake step 1.
      const code = o.resume ? o.code : codeOf(o.code);
      const member = o.account && !o.resume && to.kind === 'id' ? { m: o.account, id: to.id } : null;
      const authP = member ? null : code ? authKey(code).then(key => ({ key, prefix: 'v3.' })) : pakeLogin(base);
      authP?.catch(() => {}); // awaited below; don't report it unhandled if we fail first
      if (to.kind === 'id') {
        // STUN/TURN credentials are short-lived, so fetch them per attempt. Gathering hasn't started yet
        // (no local description), so setConfiguration still applies to this connection.
        let iceServers: RTCIceServer[];
        try {
          const r = await fetch(`${to.server}/ice`, { signal: AbortSignal.timeout(ICE_FETCH_TIMEOUT_MS) });
          if (!r.ok) throw new Error();
          iceServers = JSON.parse(await readCapped(r, MAX_REPLY)).iceServers;
          if (!Array.isArray(iceServers)) throw new Error();
        } catch {
          throw { kind: 'unreachable' } satisfies Failure;
        }
        pc.setConfiguration({ iceServers });
      }
      await pc.setLocalDescription(await pc.createOffer());
      await new Promise<void>(res => {
        if (pc.iceGatheringState === 'complete') return res();
        const t = setTimeout(res, GATHER_MS[to.kind]);
        pc.addEventListener('icegatheringstatechange', () => { if (pc.iceGatheringState === 'complete') { clearTimeout(t); res(); } });
      });
      if (signal.aborted) return;
      const offerSdp = pc.localDescription!.sdp, auth = await authP;
      const token = member ? memberProof(member.m, offerSdp, o.name, member.id) : await offerProof(auth!.key, offerSdp, o.name, auth!.prefix);
      let url = base + '/offer?token=' + encodeURIComponent(token);
      if (o.name) url += '&name=' + encodeURIComponent(o.name);
      if (signal.aborted) return;
      const ans = JSON.parse(await post(url, offerSdp, true));
      // Never fall back to an unproven answer: a man in the middle would simply leave the mac out.
      const proven = isObj(ans) && (member ? memberAnswerOk(member.m, offerSdp, ans, member.id) : await answerOk(auth!.key, offerSdp, ans));
      if (!proven) throw { kind: 'intercepted' } satisfies Failure;
      if (signal.aborted) return;
      state('connecting');
      // Armed before ICE can start, so the 'connected' that clears it can't come first.
      connectTimer = window.setTimeout(() => fail({ kind: 'network' }), ICE_CONNECT_MS);
      await pc.setRemoteDescription({ type: 'answer', sdp: ans.sdp as string });
    } catch (err) {
      fail(err && typeof err === 'object' && 'kind' in err ? (err as Failure) : { kind: 'other', detail: err instanceof Error ? err.message : String(err) });
    }
  })();

  async function updateStats() {
    const rep = await pc.getStats();
    // Casts keep TS from narrowing these to `null`: it can't see the assignments inside forEach.
    let v = null as RTCInboundRtpStreamStats | null, pair = null as RTCIceCandidatePairStats | null, selId = null as string | null;
    rep.forEach(s => {
      if (s.type === 'inbound-rtp' && s.kind === 'video') v = s;
      if (s.type === 'transport' && s.selectedCandidatePairId) selId = s.selectedCandidatePairId;
    });
    pair = selId ? rep.get(selId) : null;
    if (!pair) rep.forEach(s => { if (s.type === 'candidate-pair' && s.state === 'succeeded' && (s.nominated || !pair)) pair = s; });
    let kbps = 0, lossPct = 0, decodeMs = 0, jitterMs = 0;
    if (v) {
      // Not in TS's lib.dom yet: the per-frame counters behind decode time and jitter buffer delay.
      const x = v as RTCInboundRtpStreamStats & { totalDecodeTime?: number; jitterBufferDelay?: number; jitterBufferEmittedCount?: number };
      const dec = x.framesDecoded ?? 0, decT = x.totalDecodeTime ?? 0, jb = x.jitterBufferDelay ?? 0, jbN = x.jitterBufferEmittedCount ?? 0;
      if (dec > lastDec) decodeMs = Math.round((decT - lastDecT) * 1000 / (dec - lastDec));
      if (jbN > lastJbN) jitterMs = Math.round((jb - lastJb) * 1000 / (jbN - lastJbN));
      lastDec = dec; lastDecT = decT; lastJb = jb; lastJbN = jbN;
      const bytes = v.bytesReceived ?? 0, lost = v.packetsLost ?? 0, recv = v.packetsReceived ?? 0;
      const dl = lost - lastLost, dr = recv - lastRecv;
      if (lastTs) {
        kbps = Math.round((bytes - lastBytes) * 8 / (v.timestamp - lastTs));
        lossPct = dl + dr > 0 ? Math.max(0, dl) * 100 / (dl + dr) : 0;
      }
      lastBytes = bytes; lastTs = v.timestamp; lastLost = lost; lastRecv = recv;
    }
    if (signal.aborted) return;
    o.onStats({
      width: v?.frameWidth || 0, height: v?.frameHeight || 0, fps: Math.round(v?.framesPerSecond || 0), kbps,
      lost: v?.packetsLost || 0, lossPct,
      rtt: pair?.currentRoundTripTime != null ? Math.round(pair.currentRoundTripTime * 1000) : null,
      decodeMs, jitterMs, dropped: v?.framesDropped ?? 0, plis: v?.pliCount ?? 0,
      route: routeOf(pair && rep.get(pair.localCandidateId)?.candidateType, pair && rep.get(pair.remoteCandidateId)?.candidateType),
    });
  }

  // ---- mouse ----
  const on = { signal };
  const normAt = (x: number, y: number) => {
    const r = video.getBoundingClientRect(); // its size on screen: zoomed in, that's not clientWidth
    return toNorm(x - r.left, y - r.top, r.width, r.height, video.videoWidth, video.videoHeight);
  };
  const norm = (e: MouseEvent) => normAt(e.clientX, e.clientY);
  const flushMove = () => { rafId = 0; if (pendingMove) { send(pendingMove); pendingMove = null; } };
  const queueMove = (n: Point) => {
    pendingMove = { t: 'move', x: n.x, y: n.y };
    if (!rafId) rafId = requestAnimationFrame(flushMove);
  };
  const isTouch = (e: PointerEvent) => e.pointerType === 'touch';
  video.addEventListener('pointermove', e => {
    if (isTouch(e)) return gestures.move(e.pointerId, { x: e.clientX, y: e.clientY });
    if (!input) return;
    const n = norm(e);
    // Another button pressed/released mid-drag ("chorded") comes as a pointermove, never pointerdown/up.
    if (dragging && e.button >= 0) {
      pendingMove = null;
      if (n) send({ t: 'move', x: n.x, y: n.y });
      send({ t: 'btn', b: e.button, down: (e.buttons & BUTTON_BIT[e.button]) !== 0 });
      return;
    }
    if (!n || (!n.inside && !dragging)) return; // ignore black bars unless a drag is in progress (then clamp)
    queueMove(n);
  }, on);
  video.addEventListener('pointerdown', e => {
    if (isTouch(e)) return gestures.down(e.pointerId, { x: e.clientX, y: e.clientY });
    stage.focus({ preventScroll: true });
    if (!input) return;
    const n = norm(e);
    if (!n || !n.inside) return;
    e.preventDefault();
    video.setPointerCapture(e.pointerId);
    dragging = true;
    pendingMove = null;
    send({ t: 'move', x: n.x, y: n.y });
    send({ t: 'btn', b: e.button, down: true });
  }, on);
  video.addEventListener('pointerup', e => {
    if (isTouch(e)) return gestures.up(e.pointerId, e.timeStamp);
    if (!dragging) return;
    const n = norm(e);
    pendingMove = null;
    if (n) send({ t: 'move', x: n.x, y: n.y });
    send({ t: 'btn', b: e.button, down: false });
    dragging = e.buttons !== 0;
  }, on);
  video.addEventListener('contextmenu', e => e.preventDefault(), on);

  // Sent in 120ths of a notch (Windows' WHEEL_DELTA; 100 px = 1 notch), so a touchpad's small steps scroll
  // smoothly instead of waiting for a whole notch. Older hosts drop the fractions and only see whole notches.
  let accX = 0, accY = 0;
  const scrollBy = (dx: number, dy: number) => {
    accX += dx * 1.2; accY += dy * 1.2;
    const ux = Math.trunc(accX), uy = Math.trunc(accY);
    if (ux || uy) { accX -= ux; accY -= uy; send({ t: 'wheel', dx: ux / 120, dy: uy / 120 }); }
  };
  video.addEventListener('wheel', e => {
    if (!input) return; // view only: let the wheel scroll the 1:1 view locally
    e.preventDefault();
    const k = e.deltaMode === 1 ? 40 : e.deltaMode === 2 ? 800 : 1;
    scrollBy(e.deltaX * k, e.deltaY * k);
  }, { passive: false, signal });

  // ---- touch ----
  /** Puts the pointer at `p`; false if that isn't on the picture, or we're only watching. */
  const pointAt = (p: Point) => {
    const n = input ? normAt(p.x, p.y) : null;
    if (!n?.inside) return false;
    pendingMove = null;
    return send({ t: 'move', x: n.x, y: n.y });
  };
  let scrolling = false;
  const gestures = touchGestures({
    click(p, b) {
      if (!pointAt(p)) return;
      send({ t: 'btn', b, down: true });
      send({ t: 'btn', b, down: false });
    },
    dragStart(p) { if ((dragging = pointAt(p))) send({ t: 'btn', b: 0, down: true }); },
    drag(p) { const n = dragging && normAt(p.x, p.y); if (n) queueMove(n); },
    dragEnd(p) {
      if (!dragging) return;
      const n = normAt(p.x, p.y);
      pendingMove = null;
      if (n) send({ t: 'move', x: n.x, y: n.y });
      send({ t: 'btn', b: 0, down: false });
      dragging = false;
    },
    scrollStart(p) { scrolling = pointAt(p); },
    scroll(dx, dy) { if (scrolling && input) scrollBy(-dx, -dy); },
    pinch(from, to, factor) { o.onPinch?.(from, to, factor); },
  });
  video.addEventListener('pointercancel', e => { if (isTouch(e)) gestures.cancel(); }, on);
  signal.addEventListener('abort', gestures.cancel);
  // No mouse events after a touch: they'd move the focus, which closes the phone's keyboard on every tap.
  video.addEventListener('touchstart', e => e.preventDefault(), { passive: false, signal });

  // ---- keyboard ----
  let toMac = false;
  subs.add(m => { if (m.t === 'hello') toMac = m.os === 'macos'; });
  const fromMac = /Mac|iPhone|iPad/.test(navigator.userAgent);
  // Sent when the stage has focus, or in fullscreen unless the key is aimed at our own UI.
  const onKey = (e: KeyboardEvent) => {
    if (!input || !e.code) return;
    const down = e.type === 'keydown';
    const release = !down && held.delete(e.code); // a key we pressed: its keyup goes wherever focus is now
    if (!release && !(e.target === stage || (document.fullscreenElement && !isLocal(e.target)))) return;
    e.preventDefault();
    if (down) held.add(e.code);
    // A Mac tells nobody that a key was let go while Command is down.
    else if (e.key === 'Meta') held.forEach(c => { if (!/^(Shift|Control|Alt|Meta)/.test(c) && held.delete(c)) send({ t: 'key', code: c, down: false }); });
    send({ t: 'key', code: toMac && !fromMac ? macKey(e.code) : e.code, down });
  };
  window.addEventListener('keydown', onKey, on);
  window.addEventListener('keyup', onKey, on);

  // ---- release on focus loss / leave ----
  window.addEventListener('blur', releaseAll, on);
  stage.addEventListener('blur', releaseAll, on); // focus moved into our UI: keyups won't reach the remote
  document.addEventListener('visibilitychange', () => { if (document.visibilityState === 'hidden') releaseAll(); }, on);
  window.addEventListener('pagehide', releaseAll, on);
  window.addEventListener('beforeunload', releaseAll, on);

  const keys = (combo: string[]) => {
    const codes = toMac ? combo.map(c => c === 'ControlLeft' ? 'MetaLeft' : c) : combo; // Ctrl+C is Command+C there
    codes.forEach(code => send({ t: 'key', code, down: true }));
    [...codes].reverse().forEach(code => send({ t: 'key', code, down: false }));
  };
  return {
    send,
    sendBinary: b => trySend(() => dc.send(b)),
    isOpen: () => dc.readyState === 'open',
    drain: max => new Promise<void>((res, rej) => {
      // Also on our own teardown: pc.close() closes the channel without a 'close' event.
      const check = () => {
        if (signal.aborted || dc.readyState !== 'open') { done(); rej(new Error('Connection lost')); }
        else if (dc.bufferedAmount <= max) { done(); res(); }
      };
      const done = () => {
        dc.removeEventListener('bufferedamountlow', check); dc.removeEventListener('close', check); signal.removeEventListener('abort', check);
      };
      dc.addEventListener('bufferedamountlow', check);
      dc.addEventListener('close', check);
      signal.addEventListener('abort', check);
      check();
    }),
    onMessage: cb => { subs.add(cb); return () => { subs.delete(cb); }; },
    setInput(v) { if (input && !v) releaseAll(); input = v; },
    keys,
    type(back, text) {
      if (!input) return;
      for (let i = 0; i < back; i++) keys(['Backspace']);
      text.split('\n').forEach((line, i) => {
        if (i) keys(['Enter']);
        const chars = [...line];
        for (let at = 0; at < chars.length; at += TEXT_CHARS) send({ t: 'text', text: chars.slice(at, at + TEXT_CHARS).join('') });
      });
    },
    close() {
      teardown();
      subs.clear();
      video.srcObject = null;
    },
  };
}
