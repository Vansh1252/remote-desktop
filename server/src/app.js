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
const MAX_HOST_BUFFER = 1024 * 1024; // unsent offers queued for one host (~16 max-size offers)
const MAX_PARAM = 256; // token / name query params and the register key
const WS_PER_IP = 200; // open /host sockets per IP (generous: an office NAT can hide many hosts)
// Not shorter: coturn ends a relayed session when its credential expires, and remote sessions run
// for hours. Anyone can fetch fresh credentials, so a short TTL wouldn't stop relay abuse anyway;
// coturn's quotas (deploy/docker-compose.yml) are what bound it.
const TURN_TTL_S = 24 * 3600;
// Wrong secrets (host answered 401) per device ID per minute, from all IPs together. The host's own
// lockout is per viewer IP, which a botnet spreads thin; this caps guesses at an unattended password.
const FAILS_PER_ID = 10;
const SQLITE_CONSTRAINT_PRIMARYKEY = 1555;

const list = (s) => (s ?? '').split(',').map((x) => x.trim()).filter(Boolean);

/** Integer env var in [min, max] (default if unset). Max 2^31-1: larger setTimeout delays fire at once. */
function int(env, name, def, min, max = 2 ** 31 - 1) {
  const s = env[name];
  if (s === undefined || s === '') return def;
  const n = Number(s);
  if (!Number.isInteger(n) || n < min || n > max) throw new Error(`${name} must be an integer in ${min}..${max}`);
  return n;
}

export function configFromEnv(env = process.env) {
  // Refuse the placeholder from .env.example: a known secret means anyone can mint TURN credentials.
  if (env.TURN_SECRET === 'change-me') throw new Error('TURN_SECRET is still the .env.example placeholder');
  // A short secret can be brute-forced offline from one /ice response (HMAC-SHA1 of a known username).
  if (env.TURN_SECRET && env.TURN_SECRET.length < 16) throw new Error('TURN_SECRET must be at least 16 characters');
  return {
    port: int(env, 'PORT', 8090, 0, 65535),
    dbPath: env.DB_PATH || './data/remotedesk.db',
    stunUrls: list(env.STUN_URLS ?? 'stun:stun.l.google.com:19302'),
    turnUrls: list(env.TURN_URLS),
    turnSecret: env.TURN_SECRET || '',
    trustProxy: env.TRUST_PROXY === '1',
    offerTimeoutMs: int(env, 'OFFER_TIMEOUT_MS', 45_000, 1),
    registerTimeoutMs: int(env, 'REGISTER_TIMEOUT_MS', 10_000, 1),
    pingMs: int(env, 'PING_MS', 30_000, 1000),
    // Per-IP abuse limits. Generous because an office NAT can put many hosts behind one IP, and they
    // all reconnect at once after a server restart; minting IDs (DB rows) is limited much harder.
    wsPerMin: int(env, 'WS_PER_MIN', 60, 1),
    newIdsPerHour: int(env, 'NEW_IDS_PER_HOUR', 30, 1),
    // IDs not seen for this long are deleted (abandoned installs, IDs minted by abusers). 0 = never.
    deviceTtlDays: int(env, 'DEVICE_TTL_DAYS', 365, 0),
  };
}

/**
 * Rate-limit key: IPv4 as is, IPv6 by prefix (/64 by default). One subscriber gets at least a /64
 * (often a /56 or /48), so keying on the full address would hand an attacker billions of buckets.
 */
export function ipKey(ip, hextets = 4) {
  if (!ip.includes(':')) return ip;
  const [head, tail = ''] = ip.split('%')[0].split('::');
  const h = head ? head.split(':') : [];
  const t = tail ? tail.split(':') : [];
  const all = [...h, ...Array(Math.max(0, 8 - h.length - t.length)).fill('0'), ...t];
  return all.slice(0, hextets).map((x) => parseInt(x, 16).toString(16)).join(':') + `::/${hextets * 16}`;
}

const sha256 = (s) => createHash('sha256').update(s).digest();

const DAY_MS = 86_400_000;

function openDb(path) {
  if (path !== ':memory:') mkdirSync(dirname(path), { recursive: true });
  const db = new DatabaseSync(path);
  db.exec('PRAGMA journal_mode = WAL');
  // NORMAL is crash-safe with WAL and avoids an fsync per insert on the (single) event-loop thread.
  db.exec('PRAGMA synchronous = NORMAL');
  // A briefly locked DB (an operator's sqlite3 shell, a backup) waits instead of failing at once.
  db.exec('PRAGMA busy_timeout = 1000');
  db.exec('CREATE TABLE IF NOT EXISTS devices (id TEXT PRIMARY KEY, key_hash TEXT NOT NULL, created_at INTEGER NOT NULL)');
  // Added later: DBs from before it start every existing ID's clock now, so nothing is pruned at once.
  if (!db.prepare('PRAGMA table_info(devices)').all().some((c) => c.name === 'last_seen')) {
    db.exec('ALTER TABLE devices ADD COLUMN last_seen INTEGER');
    db.prepare('UPDATE devices SET last_seen = ?').run(Date.now());
  }
  const get = db.prepare('SELECT key_hash FROM devices WHERE id = ?');
  const insert = db.prepare('INSERT INTO devices (id, key_hash, created_at, last_seen) VALUES (?, ?, ?, ?)');
  // At most one write per ID per day: a reconnect wave after a restart stays (almost) read-only.
  const seen = db.prepare('UPDATE devices SET last_seen = ? WHERE id = ? AND last_seen < ?');
  const stale = db.prepare('SELECT id FROM devices WHERE last_seen < ?');
  const del = db.prepare('DELETE FROM devices WHERE id = ?');
  return {
    close: () => db.close(),
    /** New random ID + key. Retries on the (rare) PK collision. */
    create() {
      const key = randomBytes(32).toString('base64url');
      const hash = sha256(key).toString('hex');
      for (let i = 0; i < 20; i++) {
        const id = String(randomInt(100_000_000, 1_000_000_000));
        try {
          const now = Date.now();
          insert.run(id, hash, now, now);
          return { id, key };
        } catch (e) {
          if (e.errcode !== SQLITE_CONSTRAINT_PRIMARYKEY) throw e;
        }
      }
      throw new Error('could not allocate a device ID');
    },
    /** True if `key` owns `id`; then also marks the ID as seen. */
    verify(id, key) {
      const row = get.get(id);
      const ok = !!row && timingSafeEqual(sha256(key), Buffer.from(row.key_hash, 'hex'));
      // Best effort: a locked DB (a backup) must not cost a host its connection.
      if (ok) try { seen.run(Date.now(), id, Date.now() - DAY_MS); } catch {}
      return ok;
    },
    /** Delete IDs unseen for `ttlDays`, except `keep(id)` (online now: their last_seen may be old). */
    prune(ttlDays, keep) {
      if (!ttlDays) return;
      db.exec('BEGIN');
      try {
        for (const { id } of stale.all(Date.now() - ttlDays * DAY_MS)) if (!keep(id)) del.run(id);
        db.exec('COMMIT');
      } catch (e) {
        db.exec('ROLLBACK');
        throw e;
      }
    },
  };
}

/** Fixed-window counter per key (an ipKey, or a device ID). */
function limiter(max, windowMs = 60_000) {
  const hits = new Map(); // key -> { n, reset }
  return {
    allow(ip, now = Date.now()) {
      let e = hits.get(ip);
      if (!e || now >= e.reset) hits.set(ip, (e = { n: 0, reset: now + windowMs }));
      return ++e.n <= max;
    },
    /** Already used up, without counting this call. */
    over(ip, now = Date.now()) {
      const e = hits.get(ip);
      return !!e && now < e.reset && e.n >= max;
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
  const failLimit = limiter(FAILS_PER_ID);
  // Limits key on ipKey(ip); the full address is still what's logged and passed to hosts.
  const socketsPerIp = new Map(); // ipKey -> open /host sockets
  let closing = false;

  const clientIp = (req) => {
    // Only the last hop is ours: earlier X-Forwarded-For entries are client-controlled.
    const xff = cfg.trustProxy && req.headers['x-forwarded-for'];
    const ip = xff ? xff.split(',').at(-1).trim() : req.socket.remoteAddress ?? '';
    return ip.replace(/^::ffff:/, '');
  };
  const prune = () => {
    try {
      db.prune(cfg.deviceTtlDays, (id) => online.has(id));
    } catch (e) {
      console.error('prune failed:', e.message);
    }
  };
  prune();
  let lastPrune = Date.now();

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
    if (sdp?.type !== 'offer' || typeof sdp.sdp !== 'string' || token.length > MAX_PARAM || name.length > MAX_PARAM) {
      return reply(res, 400, 'bad request');
    }
    const host = ID_RE.test(rawId) && online.get(rawId);
    if (!host) return reply(res, 404, 'offline');
    if (failLimit.over(rawId)) return reply(res, 429, 'too many attempts');

    const sid = randomBytes(16).toString('hex');
    const timer = setTimeout(() => settle(sid, 504, 'timeout'), cfg.offerTimeoutMs);
    pending.set(sid, { res, timer, ws: host });
    host.sids.add(sid);
    res.on('close', () => take(sid)); // viewer gave up; a late answer is then ignored
    const msg = { t: 'offer', sid, token, name, ip, sdp: { type: 'offer', sdp: sdp.sdp }, ice: iceServers(cfg) };
    host.send(JSON.stringify(msg));
    // A host that stops reading (it can still pong) would make us buffer every offer for it forever.
    // Dropping it answers its pending viewers 404, like any disconnect.
    if (host.bufferedAmount > MAX_HOST_BUFFER) host.terminate();
  }

  // Short timeouts so slow-body clients can't hold sockets for Node's default 5 min. requestTimeout
  // covers receiving the request only, not the up-to-45 s wait for the host's answer. Node checks
  // them every connectionsCheckingInterval (default 30 s, so a slow client lived ~40 s).
  const timeouts = { requestTimeout: 15_000, headersTimeout: 10_000, connectionsCheckingInterval: 2_000 };
  const server = http.createServer(timeouts, async (req, res) => {
    // The viewer runs in the app's webview, a different origin; the token is the access control.
    res.setHeader('Access-Control-Allow-Origin', '*');
    res.setHeader('Access-Control-Allow-Methods', 'GET, POST, OPTIONS');
    res.setHeader('Access-Control-Allow-Headers', 'Content-Type');
    res.setHeader('Access-Control-Max-Age', '86400');
    // A host chooses the answer body: never let a browser sniff it into HTML.
    res.setHeader('X-Content-Type-Options', 'nosniff');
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
        if (!iceLimit.allow(ipKey(clientIp(req)))) return reply(res, 429, 'too many attempts');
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
    // Keyed on the /48 for IPv6: IDs are DB rows, and one customer commonly holds a whole /48.
    if (id === null && !idLimit.allow(ipKey(ws.ip, 3))) return ws.terminate(); // host retries with backoff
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
    if (status === 401) failLimit.allow(ws.id);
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
    failLimit.prune();
    if (Date.now() - lastPrune > 3600_000) {
      lastPrune = Date.now();
      prune();
    }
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
