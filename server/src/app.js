// RemoteDesk connection server: device-ID registry, SDP offer/answer relay, TURN credentials.
// Contract: docs/PROTOCOL.md §5. This file wires the pieces together and owns the HTTP router.
import http from 'node:http';
import { createAccounts } from './accounts.js';
import { openDb } from './db.js';
import { HttpError, reply } from './http.js';
import { ipKey, limiter } from './limits.js';
import { createSignaling } from './signaling.js';
import { iceServers } from './turn.js';

// index.js and the tests import these from here.
export { configFromEnv } from './config.js';
export { ipKey } from './limits.js';
export { normEmail } from './accounts.js';

const OFFER_PATH_RE = /^\/d\/([^/]+)\/offer$/;

export function createServer(cfg) {
  const db = openDb(cfg.dbPath);
  const iceLimit = limiter(30);

  const clientIp = (req) => {
    // Only the last hop is ours: earlier X-Forwarded-For entries are client-controlled.
    const xff = cfg.trustProxy && req.headers['x-forwarded-for'];
    const ip = xff ? xff.split(',').at(-1).trim() : req.socket.remoteAddress ?? '';
    return ip.replace(/^::ffff:/, '');
  };

  // Short timeouts so slow-body clients can't hold sockets for Node's default 5 min. requestTimeout
  // covers receiving the request only, not the up-to-45 s wait for the host's answer. Node checks
  // them every connectionsCheckingInterval (default 30 s, so a slow client lived ~40 s).
  const timeouts = { requestTimeout: 15_000, headersTimeout: 10_000, connectionsCheckingInterval: 2_000 };
  const server = http.createServer(timeouts);
  const signaling = createSignaling({ cfg, db, server, clientIp });
  const accounts = createAccounts({ db, online: signaling.online, clientIp });

  const prune = () => {
    try {
      db.prune(cfg.deviceTtlDays, (id) => signaling.online.has(id));
    } catch (e) {
      console.error('prune failed:', e.message);
    }
  };
  prune();
  let lastPrune = Date.now();

  server.on('request', async (req, res) => {
    // The viewer runs in the app's webview, a different origin; the token is the access control.
    res.setHeader('Access-Control-Allow-Origin', '*');
    res.setHeader('Access-Control-Allow-Methods', 'GET, POST, DELETE, OPTIONS');
    res.setHeader('Access-Control-Allow-Headers', 'Content-Type, Authorization');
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
        reply(res, 200, JSON.stringify({ iceServers: iceServers(cfg, clientIp(req)) }), 'application/json');
      } else if (req.method === 'POST' && m) {
        await signaling.offer(req, res, m[1], url);
      } else if (url.pathname.startsWith('/account/')) {
        await accounts.account(req, res, url.pathname);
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

  // One timer for both chores: heartbeat (drop hosts that missed a pong) and rate-limit pruning.
  const tick = setInterval(() => {
    signaling.heartbeat();
    for (const l of [iceLimit, ...signaling.limiters, ...accounts.limiters]) l.prune();
    if (Date.now() - lastPrune > 3600_000) {
      lastPrune = Date.now();
      prune();
    }
  }, cfg.pingMs);

  async function close() {
    clearInterval(tick);
    signaling.close();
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
