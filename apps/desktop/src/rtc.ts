// Framework-free WebRTC viewer: video in, input + control messages over the 'input' data channel.
// Wire protocol: docs/PROTOCOL.md §1 and §3; internet (by device ID) via the connection server, §5. v1 hosts (no `hello`) still get video + input.
import type { Perms, Quality } from './api';

export type Stats = {
  width: number; height: number; fps: number; kbps: number;
  lost: number; lossPct: number; rtt: number | null; route: Route;
};
// '' = no selected candidate pair yet.
export type Route = 'direct' | 'relayed' | '';
// Where to connect: a host on the LAN (§1), or a device ID behind a connection server (§5).
export type Endpoint = { kind: 'lan'; address: string } | { kind: 'id'; id: string; server: string };
export type Monitor = { i: number; name: string; w: number; h: number; primary: boolean };
export type Hello = { t: 'hello'; v: number; name: string; monitors: Monitor[]; monitor: number; quality: Quality; perms: Perms };
export type HostMsg =
  | Hello
  | { t: 'perms'; perms: Perms }
  | { t: 'monitor'; i: number }
  | { t: 'cursor'; x: number; y: number; v: boolean }
  | { t: 'clip'; text: string }
  | { t: 'chat'; text: string }
  | { t: 'file_done'; id: number; ok: boolean; error?: string };

export type Phase = 'connecting' | 'waiting' | 'connected' | 'interrupted' | 'failed';
// auth=401, declined=403, locked=429, offline=404 (ID not online), timeout=504 (host never answered),
// unreachable=fetch failed (host, or the connection server), network=ICE failed, ended=host closed the channel.
export type Failure = {
  kind: 'auth' | 'declined' | 'locked' | 'offline' | 'timeout' | 'unreachable' | 'network' | 'ended' | 'other'; detail?: string;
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

// Pure inverse of toNorm: normalized content coords -> element coords (object-fit:contain).
export function fromNorm(x: number, y: number, ew: number, eh: number, vw: number, vh: number) {
  if (!vw || !vh || !ew || !eh) return null;
  const s = Math.min(ew / vw, eh / vh), w = vw * s, h = vh * s;
  return { x: (ew - w) / 2 + x * w, y: (eh - h) / 2 + y * h };
}

// Pure: link health for the status dot. LAN is normally a few ms and ~0% loss.
export function linkQuality(s: Pick<Stats, 'rtt' | 'lossPct'>): 'good' | 'fair' | 'poor' {
  const rtt = s.rtt ?? 0;
  if (rtt > 250 || s.lossPct > 5) return 'poor';
  if (rtt > 100 || s.lossPct > 1) return 'fair';
  return 'good';
}

// "192.168.1.5", "pc.local:9000", "http://x:8080/..." -> "http://host:port" (port defaults to 8080). Throws on garbage.
export function baseUrl(address: string): string {
  let a = address.trim();
  if (!a) throw new Error('Enter an address');
  if (!/^https?:\/\//i.test(a)) a = 'http://' + (a.split(':').length > 2 && !a.includes('[') ? `[${a}]` : a);
  const u = new URL(a);
  if (!u.port) u.port = '8080';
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
  return (u.origin + u.pathname).replace(/\/+$/, '');
}

// Pure: from the selected pair's candidate types. Media through TURN on either side is relayed.
export function routeOf(local?: string, remote?: string): Route {
  if (local === 'relay' || remote === 'relay') return 'relayed';
  return local && remote ? 'direct' : '';
}

// A pasted share link "http://host:port/?token=abc" -> { address: "host:port", code: "abc" }, else null.
export function parseLink(text: string): { address: string; code: string } | null {
  const t = text.trim();
  if (!/[?&]token=/.test(t)) return null;
  try {
    const u = new URL(/^https?:\/\//i.test(t) ? t : 'http://' + t);
    const code = u.searchParams.get('token');
    return code ? { address: u.host, code } : null;
  } catch { return null; }
}

type Opts = {
  video: HTMLVideoElement;
  stage: HTMLElement;
  to: Endpoint;
  code: string;
  name: string;
  onState: (p: Phase, f?: Failure) => void;
  onStats: (s: Stats) => void;
};

export type Session = {
  send(m: object): boolean;
  sendBinary(b: ArrayBuffer): boolean;
  isOpen(): boolean;
  /** Resolves once the channel's send buffer is at or below `max` bytes; rejects if the channel closes. */
  drain(max: number): Promise<void>;
  onMessage(cb: (m: HostMsg) => void): () => void;
  /** false = view only: mouse/keyboard are not sent (and held keys are released). */
  setInput(on: boolean): void;
  /** Press codes in order, release in reverse — e.g. ['AltLeft','Tab']. */
  keys(codes: string[]): void;
  close(): void;
};

// Keys typed into our own UI (chat box, menus, toolbar) must never reach the remote.
const isLocal = (t: EventTarget | null) =>
  t instanceof Element && !!t.closest('input, textarea, select, [contenteditable="true"], .rv-local');

export function connect(o: Opts): Session {
  const { video, stage } = o;
  const ac = new AbortController(), signal = ac.signal;
  const pc = new RTCPeerConnection();
  pc.addTransceiver('video', { direction: 'recvonly' });
  const dc = pc.createDataChannel('input', { ordered: true });
  dc.binaryType = 'arraybuffer';
  dc.bufferedAmountLowThreshold = 256 * 1024;
  const subs = new Set<(m: HostMsg) => void>();
  let statsTimer = 0, dropTimer = 0, finished = false, input = true;
  let lastBytes = 0, lastTs = 0, lastLost = 0, lastRecv = 0;

  const send = (m: object) => { if (dc.readyState !== 'open') return false; dc.send(JSON.stringify(m)); return true; };
  const state = (p: Phase) => { if (!signal.aborted && !finished) o.onState(p); };
  // First failure wins; later events from this dead session are ignored.
  const fail = (f: Failure) => {
    if (signal.aborted || finished) return;
    finished = true;
    clearInterval(statsTimer); clearTimeout(dropTimer);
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
      state('connected');
      clearInterval(statsTimer);
      statsTimer = window.setInterval(updateStats, 1000);
    } else if (s === 'disconnected') {
      state('interrupted');
      dropTimer = window.setTimeout(() => fail({ kind: 'network' }), 5000); // ICE may recover by itself
    } else if (s === 'failed') fail({ kind: 'network' });
  };
  dc.onmessage = e => {
    if (typeof e.data !== 'string') return;
    let m: HostMsg;
    try { m = JSON.parse(e.data); } catch { return; }
    if (m && typeof m.t === 'string') subs.forEach(f => f(m));
  };
  // Remote pc.close() aborts SCTP right away while ICE still looks fine: that's the host ending the session.
  dc.onclose = () => { if (pc.connectionState === 'connected') fail({ kind: 'ended' }); };

  state('connecting');
  (async () => {
    try {
      const { to } = o, internet = to.kind === 'id';
      let url = (internet ? `${to.server}/d/${to.id}` : baseUrl(to.address)) + '/offer?token=' + encodeURIComponent(o.code);
      if (o.name) url += '&name=' + encodeURIComponent(o.name);
      if (internet) {
        // STUN/TURN credentials are short-lived, so fetch them per attempt. Gathering hasn't started yet
        // (no local description), so setConfiguration still applies to this connection.
        let iceServers: RTCIceServer[];
        try {
          const r = await fetch(`${to.server}/ice`, { signal: AbortSignal.timeout(10000) }); // a hung server must not hang "Connecting…"
          if (!r.ok) throw new Error();
          iceServers = (await r.json()).iceServers;
          if (!Array.isArray(iceServers)) throw new Error();
        } catch {
          throw { kind: 'unreachable' } satisfies Failure;
        }
        pc.setConfiguration({ iceServers });
      }
      await pc.setLocalDescription(await pc.createOffer());
      await new Promise<void>(res => {
        if (pc.iceGatheringState === 'complete') return res();
        // Non-trickle: wait for candidates. TURN allocations take a few round trips over the internet.
        const t = setTimeout(res, internet ? 5000 : 2000);
        pc.addEventListener('icegatheringstatechange', () => { if (pc.iceGatheringState === 'complete') { clearTimeout(t); res(); } });
      });
      if (signal.aborted) return;
      // The host holds the POST open (up to 30 s) while its user decides; a slow answer means "waiting".
      // The connection server gives up after 45 s with a 504, so let that arrive before aborting ourselves.
      const fc = new AbortController();
      signal.addEventListener('abort', () => fc.abort());
      const waitT = setTimeout(() => state('waiting'), 800), killT = setTimeout(() => fc.abort(), internet ? 50000 : 45000);
      let r: Response;
      try {
        r = await fetch(url, {
          method: 'POST', headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ type: 'offer', sdp: pc.localDescription!.sdp }), signal: fc.signal,
        });
      } catch {
        throw { kind: 'unreachable' } satisfies Failure;
      } finally { clearTimeout(waitT); clearTimeout(killT); }
      if (r.status === 401) throw { kind: 'auth' } satisfies Failure;
      if (r.status === 403) throw { kind: 'declined' } satisfies Failure;
      if (r.status === 429) throw { kind: 'locked' } satisfies Failure;
      if (internet && r.status === 404) throw { kind: 'offline' } satisfies Failure;
      if (internet && r.status === 504) throw { kind: 'timeout' } satisfies Failure;
      if (!r.ok) throw { kind: 'other', detail: `${r.status} ${r.statusText} ${await r.text().catch(() => '')}`.trim() } satisfies Failure;
      const ans = await r.json();
      if (signal.aborted) return;
      state('connecting');
      await pc.setRemoteDescription({ type: 'answer', sdp: ans.sdp });
    } catch (err) {
      fail(err && typeof err === 'object' && 'kind' in err ? (err as Failure) : { kind: 'other', detail: err instanceof Error ? err.message : String(err) });
    }
  })();

  async function updateStats() {
    const rep = await pc.getStats();
    let v: any = null, pair: any = null, selId: string | null = null;
    rep.forEach(s => {
      if (s.type === 'inbound-rtp' && s.kind === 'video') v = s;
      if (s.type === 'transport' && s.selectedCandidatePairId) selId = s.selectedCandidatePairId;
    });
    pair = selId ? rep.get(selId) : null;
    if (!pair) rep.forEach(s => { if (s.type === 'candidate-pair' && s.state === 'succeeded' && (s.nominated || !pair)) pair = s; });
    let kbps = 0, lossPct = 0;
    if (v) {
      const dl = (v.packetsLost || 0) - lastLost, dr = (v.packetsReceived || 0) - lastRecv;
      if (lastTs) {
        kbps = Math.round((v.bytesReceived - lastBytes) * 8 / (v.timestamp - lastTs));
        lossPct = dl + dr > 0 ? Math.max(0, dl) * 100 / (dl + dr) : 0;
      }
      lastBytes = v.bytesReceived; lastTs = v.timestamp; lastLost = v.packetsLost || 0; lastRecv = v.packetsReceived || 0;
    }
    if (signal.aborted) return;
    o.onStats({
      width: v?.frameWidth || 0, height: v?.frameHeight || 0, fps: Math.round(v?.framesPerSecond || 0), kbps,
      lost: v?.packetsLost || 0, lossPct,
      rtt: pair?.currentRoundTripTime != null ? Math.round(pair.currentRoundTripTime * 1000) : null,
      route: routeOf(pair && rep.get(pair.localCandidateId)?.candidateType, pair && rep.get(pair.remoteCandidateId)?.candidateType),
    });
  }

  // ---- mouse ----
  let pendingMove: object | null = null, rafId = 0, dragging = false;
  const on = { signal };
  const norm = (e: MouseEvent) => {
    const r = video.getBoundingClientRect();
    return toNorm(e.clientX - r.left, e.clientY - r.top, video.clientWidth, video.clientHeight, video.videoWidth, video.videoHeight);
  };
  const flushMove = () => { rafId = 0; if (pendingMove) { send(pendingMove); pendingMove = null; } };
  video.addEventListener('pointermove', e => {
    if (!input) return;
    const n = norm(e);
    if (!n || (!n.inside && !dragging)) return; // ignore black bars unless a drag is in progress (then clamp)
    pendingMove = { t: 'move', x: n.x, y: n.y };
    if (!rafId) rafId = requestAnimationFrame(flushMove);
  }, on);
  video.addEventListener('pointerdown', e => {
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
    if (!dragging) return;
    const n = norm(e);
    pendingMove = null;
    if (n) send({ t: 'move', x: n.x, y: n.y });
    send({ t: 'btn', b: e.button, down: false });
    dragging = e.buttons !== 0;
  }, on);
  video.addEventListener('contextmenu', e => e.preventDefault(), on);

  let accX = 0, accY = 0;
  video.addEventListener('wheel', e => {
    if (!input) return; // view only: let the wheel scroll the 1:1 view locally
    e.preventDefault();
    const k = e.deltaMode === 1 ? 40 : e.deltaMode === 2 ? 800 : 1;
    accX += e.deltaX * k; accY += e.deltaY * k;
    const dx = Math.trunc(accX / 100), dy = Math.trunc(accY / 100);
    if (dx || dy) { accX -= dx * 100; accY -= dy * 100; send({ t: 'wheel', dx, dy }); }
  }, { passive: false, signal });

  // ---- keyboard ----
  // Sent when the stage has focus, or in fullscreen unless the key is aimed at our own UI.
  const onKey = (e: KeyboardEvent) => {
    if (!input || !e.code) return;
    if (!(e.target === stage || (document.fullscreenElement && !isLocal(e.target)))) return;
    e.preventDefault();
    send({ t: 'key', code: e.code, down: e.type === 'keydown' });
  };
  window.addEventListener('keydown', onKey, on);
  window.addEventListener('keyup', onKey, on);

  // ---- release on focus loss / leave ----
  const releaseAll = () => { dragging = false; send({ t: 'release_all' }); };
  window.addEventListener('blur', releaseAll, on);
  stage.addEventListener('blur', releaseAll, on); // focus moved into our UI: keyups won't reach the remote
  document.addEventListener('visibilitychange', () => { if (document.visibilityState === 'hidden') releaseAll(); }, on);
  window.addEventListener('pagehide', releaseAll, on);
  window.addEventListener('beforeunload', releaseAll, on);

  return {
    send,
    sendBinary: b => { if (dc.readyState !== 'open') return false; dc.send(b); return true; },
    isOpen: () => dc.readyState === 'open',
    drain: max => new Promise<void>((res, rej) => {
      const check = () => {
        if (dc.readyState !== 'open') { done(); rej(new Error('Connection lost')); }
        else if (dc.bufferedAmount <= max) { done(); res(); }
      };
      const done = () => { dc.removeEventListener('bufferedamountlow', check); dc.removeEventListener('close', check); };
      dc.addEventListener('bufferedamountlow', check);
      dc.addEventListener('close', check);
      check();
    }),
    onMessage: cb => { subs.add(cb); return () => { subs.delete(cb); }; },
    setInput(v) { if (input && !v) releaseAll(); input = v; },
    keys(codes) {
      codes.forEach(code => send({ t: 'key', code, down: true }));
      [...codes].reverse().forEach(code => send({ t: 'key', code, down: false }));
    },
    close() {
      releaseAll();
      ac.abort();
      clearInterval(statsTimer); clearTimeout(dropTimer);
      cancelAnimationFrame(rafId);
      subs.clear();
      pc.close();
      video.srcObject = null;
    },
  };
}
