// RemoteDesk connection server: device-ID registry, SDP offer/answer relay, TURN credentials.
// Contract: docs/PROTOCOL.md §5.
import http from 'node:http';
import { mkdirSync } from 'node:fs';
import { dirname } from 'node:path';
import { createHash, createHmac, randomBytes, randomInt, timingSafeEqual } from 'node:crypto';
import { DatabaseSync } from 'node:sqlite';
import { WebSocketServer } from 'ws';

const ID_RE = /^[1-9]\d{8}$/;
const OFFER_PATH_RE = /^\/d\/([^/]+)\/offer$/;
const ANSWER_STATUSES = new Set([200, 400, 401, 403, 413, 429, 500]); // PROTOCOL §5.1
const MAX_BODY = 64 * 1024;
const MAX_WS_PAYLOAD = 128 * 1024;
const MAX_PARAM = 256; // token / name query params and the register key
const WS_PER_IP = 200; // open /host sockets per IP (generous: an office NAT can hide many hosts)
const TURN_TTL_S = 24 * 3600;
const SQLITE_CONSTRAINT_PRIMARYKEY = 1555;

const list = (s) => (s ?? '').split(',').map((x) => x.trim()).filter(Boolean);

export function configFromEnv(env = process.env) {
  // Refuse the placeholder from .env.example: a known secret means anyone can mint TURN credentials.
  if (env.TURN_SECRET === 'change-me') throw new Error('TURN_SECRET is still the .env.example placeholder');
  return {
    port: Number(env.PORT) || 8090,
    dbPath: env.DB_PATH || './data/remotedesk.db',
    stunUrls: list(env.STUN_URLS ?? 'stun:stun.l.google.com:19302'),
    turnUrls: list(env.TURN_URLS),
    turnSecret: env.TURN_SECRET || '',
    trustProxy: env.TRUST_PROXY === '1',
    offerTimeoutMs: Number(env.OFFER_TIMEOUT_MS) || 45_000,
    registerTimeoutMs: Number(env.REGISTER_TIMEOUT_MS) || 10_000,
    pingMs: Number(env.PING_MS) || 30_000,
    // Per-IP abuse limits. Generous because an office NAT can put many hosts behind one IP, and they
    // all reconnect at once after a server restart; minting IDs (DB rows) is limited much harder.
    wsPerMin: Number(env.WS_PER_MIN) || 60,
    newIdsPerHour: Number(env.NEW_IDS_PER_HOUR) || 30,
  };
}

const sha256 = (s) => createHash('sha256').update(s).digest();

function openDb(path) {
  if (path !== ':memory:') mkdirSync(dirname(path), { recursive: true });
  const db = new DatabaseSync(path);
  db.exec('PRAGMA journal_mode = WAL');
  // NORMAL is crash-safe with WAL and avoids an fsync per insert on the (single) event-loop thread.
  db.exec('PRAGMA synchronous = NORMAL');
  // A briefly locked DB (an operator's sqlite3 shell, a backup) waits instead of failing at once.
  db.exec('PRAGMA busy_timeout = 1000');
  // Reads are PK lookups only; nothing is written after an ID is created, so a reconnect wave after
  // a restart costs one indexed SELECT per host.
  db.exec('CREATE TABLE IF NOT EXISTS devices (id TEXT PRIMARY KEY, key_hash TEXT NOT NULL, created_at INTEGER NOT NULL)');
  const get = db.prepare('SELECT key_hash FROM devices WHERE id = ?');
  const insert = db.prepare('INSERT INTO devices (id, key_hash, created_at) VALUES (?, ?, ?)');
  return {
    close: () => db.close(),
    /** New random ID + key. Retries on the (rare) PK collision. */
    create() {
      const key = randomBytes(32).toString('base64url');
      const hash = sha256(key).toString('hex');
      for (let i = 0; i < 20; i++) {
        const id = String(randomInt(100_000_000, 1_000_000_000));
        try {
          insert.run(id, hash, Date.now());
          return { id, key };
        } catch (e) {
          if (e.errcode !== SQLITE_CONSTRAINT_PRIMARYKEY) throw e;
        }
      }
      throw new Error('could not allocate a device ID');
    },
    /** True if `key` owns `id`. */
    verify(id, key) {
      const row = get.get(id);
      return !!row && timingSafeEqual(sha256(key), Buffer.from(row.key_hash, 'hex'));
    },
  };
}

/** Per-IP fixed-window counter. */
function limiter(max, windowMs = 60_000) {
  const hits = new Map(); // ip -> { n, reset }
  return {
    allow(ip, now = Date.now()) {
      let e = hits.get(ip);
      if (!e || now >= e.reset) hits.set(ip, (e = { n: 0, reset: now + windowMs }));
      return ++e.n <= max;
    },
    prune(now = Date.now()) {
      for (const [ip, e] of hits) if (now >= e.reset) hits.delete(ip);
    },
  };
}

// coturn `use-auth-secret` (TURN REST API): the TURN server recomputes the HMAC, so no shared state.
function iceServers(cfg) {
  const out = [];
  if (cfg.stunUrls.length) out.push({ urls: cfg.stunUrls });
  if (cfg.turnUrls.length && cfg.turnSecret) {
    const username = `${Math.floor(Date.now() / 1000) + TURN_TTL_S}:rd`;
    const credential = createHmac('sha1', cfg.turnSecret).update(username).digest('base64');
    out.push({ urls: cfg.turnUrls, username, credential });
  }
  return out;
}

function reply(res, status, body, type = 'text/plain; charset=utf-8') {
  if (res.writableEnded || res.destroyed) return;
  res.writeHead(status, { 'Content-Type': type });
  res.end(body);
}

class HttpError extends Error {
  constructor(status, body) {
    super(body);
    this.status = status;
  }
}

function readBody(req) {
  if (Number(req.headers['content-length']) > MAX_BODY) return Promise.reject(new HttpError(413, 'too big'));
  return new Promise((resolve, reject) => {
    const chunks = [];
    let size = 0;
    req.on('data', (c) => {
      size += c.length;
      if (size > MAX_BODY) {
        req.pause();
        reject(new HttpError(413, 'too big'));
      } else chunks.push(c);
    });
    req.on('end', () => resolve(Buffer.concat(chunks).toString('utf8')));
    req.on('error', () => reject(new HttpError(400, 'aborted'))); // viewer went away mid-upload: not a server error
  });
}

export function createServer(cfg) {
  const db = openDb(cfg.dbPath);
  // ponytail: single process holds every host socket and pending offer in memory. To scale out,
  // move `online` + offer routing to a shared registry/pub-sub (e.g. Redis) keyed by device ID.
  const online = new Map(); // id -> ws
  const pending = new Map(); // sid -> { res, timer, ws }
  const iceLimit = limiter(30);
  const offerLimit = limiter(20);
  const wsLimit = limiter(cfg.wsPerMin);
  const idLimit = limiter(cfg.newIdsPerHour, 3600_000);
  const socketsPerIp = new Map(); // ip -> open /host sockets
  let closing = false;

  const clientIp = (req) => {
    // Only the last hop is ours: earlier X-Forwarded-For entries are client-controlled.
    const xff = cfg.trustProxy && req.headers['x-forwarded-for'];
    const ip = xff ? xff.split(',').at(-1).trim() : req.socket.remoteAddress ?? '';
    return ip.replace(/^::ffff:/, '');
  };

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
    if (!offerLimit.allow(ip)) return reply(res, 429, 'too many attempts');
    const raw = await readBody(req);
    const token = url.searchParams.get('token') ?? '';
    const name = url.searchParams.get('name') ?? '';
    let sdp;
    try {
      sdp = JSON.parse(raw);
    } catch {}
    if (sdp?.type !== 'offer' || typeof sdp.sdp !== 'string' || token.length > MAX_PARAM || name.length > MAX_PARAM) {
      return reply(res, 400, 'bad request');
    }
    const host = ID_RE.test(rawId) && online.get(rawId);
    if (!host) return reply(res, 404, 'offline');

    const sid = randomBytes(16).toString('hex');
    const timer = setTimeout(() => settle(sid, 504, 'timeout'), cfg.offerTimeoutMs);
    pending.set(sid, { res, timer, ws: host });
    host.sids.add(sid);
    res.on('close', () => take(sid)); // viewer gave up; a late answer is then ignored
    const msg = { t: 'offer', sid, token, name, ip, sdp: { type: 'offer', sdp: sdp.sdp }, ice: iceServers(cfg) };
    host.send(JSON.stringify(msg));
  }

  // Short timeouts so slow-body clients can't hold sockets for Node's default 5 min. requestTimeout
  // covers receiving the request only, not the up-to-45 s wait for the host's answer.
  const server = http.createServer({ requestTimeout: 15_000, headersTimeout: 10_000 }, async (req, res) => {
    // The viewer runs in the app's webview, a different origin; the token is the access control.
    res.setHeader('Access-Control-Allow-Origin', '*');
    res.setHeader('Access-Control-Allow-Methods', 'GET, POST, OPTIONS');
    res.setHeader('Access-Control-Allow-Headers', 'Content-Type');
    res.setHeader('Access-Control-Max-Age', '86400');
    try {
      let url;
      try {
        url = new URL(req.url, 'http://x');
      } catch {
        throw new HttpError(400, 'bad request'); // e.g. "GET //["
      }
      const m = url.pathname.match(OFFER_PATH_RE);
      if (req.method === 'OPTIONS') {
        res.writeHead(204).end();
      } else if (req.method === 'GET' && url.pathname === '/health') {
        reply(res, 200, 'ok');
      } else if (req.method === 'GET' && url.pathname === '/ice') {
        if (!iceLimit.allow(clientIp(req))) return reply(res, 429, 'too many attempts');
        reply(res, 200, JSON.stringify({ iceServers: iceServers(cfg) }), 'application/json');
      } else if (req.method === 'POST' && m) {
        await offer(req, res, m[1], url);
      } else {
        reply(res, 404, 'not found');
      }
    } catch (e) {
      if (!(e instanceof HttpError)) console.error('request failed:', e);
      // Connection: close so we don't have to drain an oversized body for keep-alive.
      if (!res.headersSent) res.setHeader('Connection', 'close');
      reply(res, e.status ?? 500, e.status ? e.message : 'internal error');
    }
  });

  const wss = new WebSocketServer({ server, path: '/host', maxPayload: MAX_WS_PAYLOAD });

  const fail = (ws, code) => {
    ws.send(JSON.stringify({ t: 'error', code }));
    ws.close();
  };

  function register(ws, m) {
    const { v, id, key } = m;
    const ok =
      v === 1 &&
      ((id === null && key === null) ||
        (typeof id === 'string' && ID_RE.test(id) && typeof key === 'string' && key.length <= MAX_PARAM));
    if (!ok) return fail(ws, 'bad_request');
    if (id === null && !idLimit.allow(ws.ip)) return ws.terminate(); // host retries with backoff
    const ident = id === null ? db.create() : db.verify(id, key) ? { id, key } : null;
    if (!ident) return fail(ws, 'bad_key');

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
    settle(sid, status, body, status === 200 ? 'application/json' : undefined);
  }

  wss.on('connection', (ws, req) => {
    ws.ip = clientIp(req);
    // Without these, one IP could open sockets / mint device IDs without bound (DB + memory growth).
    const open = (socketsPerIp.get(ws.ip) ?? 0) + 1;
    if (!wsLimit.allow(ws.ip) || open > WS_PER_IP) return ws.terminate();
    socketsPerIp.set(ws.ip, open);
    ws.sids = new Set();
    ws.alive = true;
    ws.regTimer = setTimeout(() => ws.terminate(), cfg.registerTimeoutMs);
    ws.on('pong', () => (ws.alive = true));
    ws.on('error', () => {}); // e.g. maxPayload exceeded; 'close' follows and cleans up
    ws.on('message', (data, isBinary) => {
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
      const n = socketsPerIp.get(ws.ip) - 1;
      n > 0 ? socketsPerIp.set(ws.ip, n) : socketsPerIp.delete(ws.ip);
      for (const sid of [...ws.sids]) settle(sid, 404, 'offline');
      if (ws.id && online.get(ws.id) === ws) {
        online.delete(ws.id);
        console.log(`host ${ws.id} offline`);
      }
    });
  });

  // One timer for both chores: heartbeat (drop hosts that missed a pong) and rate-limit pruning.
  const tick = setInterval(() => {
    for (const ws of wss.clients) {
      if (!ws.alive) ws.terminate();
      else {
        ws.alive = false;
        ws.ping();
      }
    }
    iceLimit.prune();
    offerLimit.prune();
    wsLimit.prune();
    idLimit.prune();
  }, cfg.pingMs);

  async function close() {
    closing = true;
    clearInterval(tick);
    for (const ws of wss.clients) ws.terminate(); // their 'close' answers pending viewers 404
    wss.close();
    await new Promise((r) => {
      server.close(r);
      server.closeIdleConnections();
      // A stalled upload would keep close() pending forever (then Docker SIGKILLs us before db.close()).
      // The delay lets the 404s to pending viewers go out first.
      setTimeout(() => server.closeAllConnections(), 2000).unref();
    });
    db.close();
  }

  return { server, close };
}
