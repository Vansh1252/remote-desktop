// Host registry and SDP relay: hosts hold a WebSocket on /host (register, then answer offers);
// viewers POST an offer and wait on that HTTP request for the host's answer. PROTOCOL §5.1–5.2.
import { randomBytes } from 'node:crypto';
import { WebSocketServer } from 'ws';
import { deviceLabel } from './accounts.js';
import { readBody, reply } from './http.js';
import { ipKey, limiter } from './limits.js';
import { iceServers } from './turn.js';

const ID_RE = /^[1-9]\d{8}$/;
const ANSWER_STATUSES = new Set([200, 400, 401, 403, 413, 429, 500]); // PROTOCOL §5.1
const MAX_WS_PAYLOAD = 128 * 1024;
const MAX_HOST_BUFFER = 1024 * 1024; // unsent offers queued for one host (~16 max-size offers)
const MAX_PARAM = 256; // the name query param and the register key
const MAX_TOKEN = 512; // the token query param: an account login's (`ac1.`, §5.3) is 324 characters
const WS_PER_IP = 200; // open /host sockets per IP (generous: an office NAT can hide many hosts)
// Wrong passwords (a `pw2.` offer the host answered 401) per device ID per minute, from all IPs together. The
// host's own lockout is per viewer IP, which a botnet spreads thin; this caps guesses at an unattended password.
// Codes, resume tokens and account logins can't be guessed, so they neither count nor stop: otherwise anyone could
// keep a PC unreachable with junk offers.
const FAILS_PER_ID = 10;

export function createSignaling({ cfg, db, server, clientIp }) {
  // ponytail: single process holds every host socket and pending offer in memory. To scale out,
  // move `online` + offer routing to a shared registry/pub-sub (e.g. Redis) keyed by device ID.
  const online = new Map(); // id -> ws
  const pending = new Map(); // sid -> { res, timer, ws, pw }
  const offerLimit = limiter(20);
  const wsLimit = limiter(cfg.wsPerMin);
  const idLimit = limiter(cfg.newIdsPerHour, 3600_000);
  const failLimit = limiter(FAILS_PER_ID);
  // Limits key on ipKey(ip); the full address is still what's logged and passed to hosts.
  const socketsPerIp = new Map(); // ipKey -> open /host sockets
  let closing = false;

  /** Remove a pending offer and return its response object (or undefined if already gone). */
  const take = (sid) => {
    const p = pending.get(sid);
    if (!p) return;
    pending.delete(sid);
    clearTimeout(p.timer);
    p.ws.sids.delete(sid);
    return p.res;
  };
  const settle = (sid, status, body, type) => {
    const res = take(sid);
    if (!res) return;
    if (closing) res.setHeader('Connection', 'close'); // else keep-alive holds server.close() open
    reply(res, status, body, type);
  };

  async function offer(req, res, rawId, url) {
    const ip = clientIp(req);
    // Counted before the lookup so 404s also cost: this is what makes ID enumeration slow.
    if (!offerLimit.allow(ipKey(ip))) return reply(res, 429, 'too many attempts');
    const raw = await readBody(req);
    const token = url.searchParams.get('token') ?? '';
    const name = url.searchParams.get('name') ?? '';
    let sdp;
    try {
      sdp = JSON.parse(raw);
    } catch {}
    if (sdp?.type !== 'offer' || typeof sdp.sdp !== 'string' || token.length > MAX_TOKEN || name.length > MAX_PARAM) {
      return reply(res, 400, 'bad request');
    }
    const host = ID_RE.test(rawId) && online.get(rawId);
    if (!host) return reply(res, 404, 'offline');
    if (/^pw[12]\./.test(token) && failLimit.over(rawId)) return reply(res, 429, 'too many attempts');
    // Only a device key of the host's own account, not revoked (§5.3), gets further. The host checks too, but may not
    // have heard yet of a revocation or a password change. Hosts take only lowercase hex, so `HEX` can't dodge this.
    if (token.startsWith('ac1.') && !db.isMember(rawId, token.slice(4, 68).toLowerCase())) {
      return reply(res, 401, 'revoked');
    }

    const sid = randomBytes(16).toString('hex');
    const timer = setTimeout(() => settle(sid, 504, 'timeout'), cfg.offerTimeoutMs);
    pending.set(sid, { res, timer, ws: host, pw: token.startsWith('pw2.') });
    host.sids.add(sid);
    res.on('close', () => take(sid)); // viewer gave up; a late answer is then ignored
    const msg = { t: 'offer', sid, token, name, ip, sdp: { type: 'offer', sdp: sdp.sdp }, ice: iceServers(cfg, host.ip) };
    host.send(JSON.stringify(msg));
    // A host that stops reading (it can still pong) would make us buffer every offer for it forever.
    // Dropping it answers its pending viewers 404, like any disconnect.
    if (host.bufferedAmount > MAX_HOST_BUFFER) host.terminate();
  }

  const wss = new WebSocketServer({ server, path: '/host', maxPayload: MAX_WS_PAYLOAD });

  const fail = (ws, code) => {
    ws.send(JSON.stringify({ t: 'error', code }));
    ws.close();
  };

  function register(ws, m) {
    const { v, id, key, account = null, name = '' } = m;
    const ok =
      v === 1 &&
      ((id === null && key === null) ||
        (typeof id === 'string' && ID_RE.test(id) && typeof key === 'string' && key.length <= MAX_PARAM)) &&
      (account === null || (typeof account === 'string' && account.length <= MAX_PARAM)) &&
      typeof name === 'string' && name.length <= MAX_PARAM;
    if (!ok) return fail(ws, 'bad_request');
    // Keyed on the /48 for IPv6: IDs are DB rows, and one customer commonly holds a whole /48.
    if (id === null && !idLimit.allow(ipKey(ws.ip, 3))) return ws.terminate(); // host retries with backoff
    const ident = id === null ? db.create() : db.verify(id, key) ? { id, key } : null;
    if (!ident) return fail(ws, 'bad_key');
    // Joins the device to the account of its login token; no token, or a stale one, leaves every account.
    db.link(ident.id, (account && db.session(account)) || null, deviceLabel(name));

    const old = online.get(ident.id);
    if (old) fail(old, 'replaced');
    clearTimeout(ws.regTimer);
    ws.id = ident.id;
    online.set(ws.id, ws);
    ws.send(JSON.stringify({ t: 'registered', id: ident.id, key: ident.key }));
    console.log(`host ${ws.id} online from ${ws.ip}${old ? ' (replaced old connection)' : ''}`);
  }

  function answer(ws, m) {
    const { sid, status, body } = m;
    if (typeof sid !== 'string' || !ANSWER_STATUSES.has(status) || typeof body !== 'string') {
      return fail(ws, 'bad_request');
    }
    if (!ws.sids.has(sid)) return; // stale, or another host's offer: never let one host answer for another
    if (status === 401 && pending.get(sid)?.pw) failLimit.allow(ws.id);
    settle(sid, status, body, status === 200 ? 'application/json' : undefined);
  }

  wss.on('connection', (ws, req) => {
    // First, before any terminate(): frames pipelined with the upgrade are still parsed after it,
    // and an 'error' (e.g. maxPayload exceeded, unmasked frame) with no listener crashes the process.
    // 'close' follows and cleans up.
    ws.on('error', () => {});
    ws.ip = clientIp(req);
    ws.rateKey = ipKey(ws.ip);
    // Without these, one IP could open sockets / mint device IDs without bound (DB + memory growth).
    const open = (socketsPerIp.get(ws.rateKey) ?? 0) + 1;
    if (!wsLimit.allow(ws.rateKey) || open > WS_PER_IP) return ws.terminate();
    socketsPerIp.set(ws.rateKey, open);
    ws.sids = new Set();
    ws.alive = true;
    ws.regTimer = setTimeout(() => ws.terminate(), cfg.registerTimeoutMs);
    ws.on('pong', () => (ws.alive = true));
    ws.on('message', (data, isBinary) => {
      // ws still delivers frames that were already in flight after we close() or terminate(). For an
      // unregistered socket that would mean unlimited register attempts on one connection. (A closing
      // registered host may still answer its own pending offers.)
      if (!ws.id && ws.readyState !== ws.OPEN) return;
      let m;
      try {
        m = isBinary ? null : JSON.parse(data);
      } catch {}
      if (typeof m?.t !== 'string') return fail(ws, 'bad_request');
      // An exception here (e.g. SQLite busy/full/IO error) would otherwise crash the whole process
      // and drop every host; costing one connection is the right blast radius.
      try {
        if (!ws.id) return m.t === 'register' ? register(ws, m) : fail(ws, 'bad_request');
        if (m.t === 'answer') answer(ws, m); // other types ignored, like §3
      } catch (e) {
        console.error('host message failed:', e.message);
        ws.terminate();
      }
    });
    ws.on('close', () => {
      clearTimeout(ws.regTimer);
      const n = socketsPerIp.get(ws.rateKey) - 1;
      n > 0 ? socketsPerIp.set(ws.rateKey, n) : socketsPerIp.delete(ws.rateKey);
      for (const sid of [...ws.sids]) settle(sid, 404, 'offline');
      if (ws.id && online.get(ws.id) === ws) {
        online.delete(ws.id);
        console.log(`host ${ws.id} offline`);
      }
    });
  });

  /** Drop hosts that missed a pong since the last call, ping the rest. */
  const heartbeat = () => {
    for (const ws of wss.clients) {
      if (!ws.alive) ws.terminate();
      else {
        ws.alive = false;
        ws.ping();
      }
    }
  };

  const close = () => {
    closing = true;
    for (const ws of wss.clients) ws.terminate(); // their 'close' answers pending viewers 404
    wss.close();
  };

  return { online, offer, heartbeat, close, limiters: [offerLimit, wsLimit, idLimit, failLimit] };
}
