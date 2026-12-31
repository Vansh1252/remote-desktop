import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createHash, createHmac } from 'node:crypto';
import { once } from 'node:events';
import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import WebSocket from 'ws';
import { configFromEnv, createServer, ipKey } from '../src/app.js';
import { openDb } from '../src/db.js';

const SDP = { type: 'offer', sdp: 'v=0\r\n' };

/** Real server on a random port with an in-memory DB; closed when the test ends. */
async function start(t, env = {}) {
  const { server, close } = createServer(configFromEnv({ DB_PATH: ':memory:', ...env }));
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  t.after(close);
  const base = `http://127.0.0.1:${server.address().port}`;
  return { base, wsUrl: base.replace('http', 'ws') + '/host' };
}

/** Fake host: a ws client with a message queue. */
async function host(wsUrl) {
  const ws = new WebSocket(wsUrl);
  const queue = [];
  const waiters = [];
  ws.on('message', (d) => {
    const m = JSON.parse(d);
    waiters.length ? waiters.shift()(m) : queue.push(m);
  });
  await once(ws, 'open');
  ws.next = () => (queue.length ? Promise.resolve(queue.shift()) : new Promise((r) => waiters.push(r)));
  ws.json = (m) => ws.send(JSON.stringify(m));
  ws.closed = once(ws, 'close');
  return ws;
}

async function registered(wsUrl, id = null, key = null) {
  const ws = await host(wsUrl);
  ws.json({ t: 'register', v: 1, id, key });
  const m = await ws.next();
  assert.equal(m.t, 'registered');
  return Object.assign(ws, { id: m.id, key: m.key });
}

const postOffer = (base, id, { token = 'secret', name = 'Viewer', body = JSON.stringify(SDP), xff } = {}) =>
  fetch(`${base}/d/${id}/offer?token=${encodeURIComponent(token)}&name=${encodeURIComponent(name)}`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', ...(xff && { 'X-Forwarded-For': xff }) },
    body,
  });

test('register new, then reuse the same identity', async (t) => {
  const { wsUrl } = await start(t);
  const a = await registered(wsUrl);
  assert.match(a.id, /^[1-9]\d{8}$/);
  assert.match(a.key, /^[A-Za-z0-9_-]{43}$/);
  a.close();
  await a.closed;
  const b = await registered(wsUrl, a.id, a.key);
  assert.equal(b.id, a.id);
  assert.equal(b.key, a.key);
  b.close();
});

test('bad_key for a wrong key and for an unknown ID', async (t) => {
  const { wsUrl } = await start(t);
  const a = await registered(wsUrl);
  a.close();
  for (const [id, key] of [[a.id, 'x'.repeat(43)], ['123456789', a.key]]) {
    const ws = await host(wsUrl);
    ws.json({ t: 'register', v: 1, id, key });
    assert.deepEqual(await ws.next(), { t: 'error', code: 'bad_key' });
    await ws.closed;
  }
});

test('bad_request for malformed register', async (t) => {
  const { wsUrl } = await start(t);
  const ws = await host(wsUrl);
  ws.json({ t: 'register', v: 1, id: '123456789', key: null });
  assert.deepEqual(await ws.next(), { t: 'error', code: 'bad_request' });
  await ws.closed;
});

test('a second registration of the same ID replaces the first', async (t) => {
  const { base, wsUrl } = await start(t);
  const a = await registered(wsUrl);
  const b = await registered(wsUrl, a.id, a.key);
  assert.deepEqual(await a.next(), { t: 'error', code: 'replaced' });
  await a.closed;
  // Offers now go to b.
  const res = postOffer(base, a.id);
  const offer = await b.next();
  b.json({ t: 'answer', sid: offer.sid, status: 401, body: 'bad token' });
  assert.equal((await res).status, 401);
  b.close();
});

test('offer is relayed and the 200 answer body passed through', async (t) => {
  const { base, wsUrl } = await start(t);
  const h = await registered(wsUrl);
  const res = postOffer(base, h.id, { token: 'tok 1', name: 'Bob PC' });
  const offer = await h.next();
  assert.equal(offer.t, 'offer');
  assert.match(offer.sid, /^[0-9a-f]{32}$/);
  assert.equal(offer.token, 'tok 1');
  assert.equal(offer.name, 'Bob PC');
  assert.equal(offer.ip, '127.0.0.1');
  assert.deepEqual(offer.sdp, SDP);
  assert.ok(Array.isArray(offer.ice));
  const answer = JSON.stringify({ type: 'answer', sdp: 'v=0\r\nanswer' });
  h.json({ t: 'answer', sid: offer.sid, status: 200, body: answer });
  const r = await res;
  assert.equal(r.status, 200);
  assert.equal(r.headers.get('access-control-allow-origin'), '*');
  assert.match(r.headers.get('content-type'), /application\/json/);
  assert.equal(await r.text(), answer);
  h.close();
});

test('401 from the host passes through', async (t) => {
  const { base, wsUrl } = await start(t);
  const h = await registered(wsUrl);
  const res = postOffer(base, h.id, { token: 'wrong' });
  const offer = await h.next();
  h.json({ t: 'answer', sid: offer.sid, status: 401, body: 'bad token' });
  const r = await res;
  assert.equal(r.status, 401);
  assert.equal(await r.text(), 'bad token');
  h.close();
});

test('404 offline for an unknown ID and for a host that drops mid-offer', async (t) => {
  const { base, wsUrl } = await start(t);
  const r1 = await postOffer(base, '987654321');
  assert.equal(r1.status, 404);
  assert.equal(await r1.text(), 'offline');
  assert.equal((await postOffer(base, 'nonsense')).status, 404);

  const h = await registered(wsUrl);
  const res = postOffer(base, h.id);
  await h.next();
  h.terminate();
  const r2 = await res;
  assert.equal(r2.status, 404);
  assert.equal(await r2.text(), 'offline');
});

test('504 when the host never answers', async (t) => {
  const { base, wsUrl } = await start(t, { OFFER_TIMEOUT_MS: '150' });
  const h = await registered(wsUrl);
  const res = postOffer(base, h.id);
  await h.next();
  const r = await res;
  assert.equal(r.status, 504);
  assert.equal(await r.text(), 'timeout');
  h.close();
});

test('a late answer after 504 is ignored and the host stays connected', async (t) => {
  const { base, wsUrl } = await start(t, { OFFER_TIMEOUT_MS: '100' });
  const h = await registered(wsUrl);
  const res = postOffer(base, h.id);
  const { sid } = await h.next();
  assert.equal((await res).status, 504);
  h.json({ t: 'answer', sid, status: 200, body: '{}' });
  // Still registered: the next offer is relayed to it.
  const res2 = postOffer(base, h.id);
  const o2 = await h.next();
  h.json({ t: 'answer', sid: o2.sid, status: 401, body: 'bad token' });
  assert.equal((await res2).status, 401);
  h.close();
});

test("a replaced host's pending offers get 404", async (t) => {
  const { base, wsUrl } = await start(t);
  const a = await registered(wsUrl);
  const res = postOffer(base, a.id);
  await a.next();
  const b = await registered(wsUrl, a.id, a.key);
  assert.equal((await res).status, 404);
  b.close();
});

test('a DB error costs one connection, not the process', async (t) => {
  const dir = mkdtempSync(join(tmpdir(), 'rd-test-'));
  const dbPath = join(dir, 'rd.db');
  const { wsUrl, base } = await start(t, { DB_PATH: dbPath });
  // Another connection holds the write lock longer than busy_timeout: the insert must fail.
  const locker = new DatabaseSync(dbPath);
  locker.exec('BEGIN IMMEDIATE');
  t.after(() => {
    locker.close();
    rmSync(dir, { recursive: true, force: true });
  });
  const ws = await host(wsUrl);
  ws.json({ t: 'register', v: 1, id: null, key: null });
  await ws.closed;
  assert.equal((await fetch(`${base}/health`)).status, 200);
  locker.exec('ROLLBACK');
  (await registered(wsUrl)).close();
});

test('identities persist in a file DB across restarts', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'rd-test-'));
  const env = configFromEnv({ DB_PATH: join(dir, 'sub', 'rd.db') });
  const run = async (fn) => {
    const { server, close } = createServer(env);
    server.listen(0, '127.0.0.1');
    await once(server, 'listening');
    try {
      return await fn(`ws://127.0.0.1:${server.address().port}/host`);
    } finally {
      await close();
    }
  };
  const a = await run(async (u) => { const h = await registered(u); h.close(); return h; });
  await run(async (u) => { const h = await registered(u, a.id, a.key); assert.equal(h.id, a.id); h.close(); });
  rmSync(dir, { recursive: true, force: true });
});

test('one IP cannot open unlimited /host connections', async (t) => {
  const { wsUrl } = await start(t, { WS_PER_MIN: '3' });
  const socks = [];
  for (let i = 0; i < 3; i++) socks.push(await host(wsUrl));
  const ws = new WebSocket(wsUrl);
  ws.on('error', () => {});
  const [code] = await once(ws, 'close');
  assert.equal(code, 1006); // terminated without a handshake reply
  for (const s of socks) s.close();
});

test('one IP cannot mint unlimited device IDs', async (t) => {
  const { wsUrl } = await start(t, { NEW_IDS_PER_HOUR: '2' });
  const a = await registered(wsUrl);
  const b = await registered(wsUrl);
  const c = await host(wsUrl);
  c.json({ t: 'register', v: 1, id: null, key: null });
  await c.closed;
  // Known identities still get in.
  a.close();
  await a.closed;
  (await registered(wsUrl, a.id, a.key)).close();
  b.close();
});

test('the .env.example TURN secret is refused', () => {
  assert.throws(() => configFromEnv({ TURN_SECRET: 'change-me' }), /placeholder/);
});

test('a malformed URL is a 400, not a 500', async (t) => {
  const { base } = await start(t);
  const { request } = await import('node:http');
  const u = new URL(base);
  const status = await new Promise((resolve, reject) => {
    const req = request({ host: u.hostname, port: u.port, path: '//[', method: 'GET' }, (r) => { r.resume(); resolve(r.statusCode); });
    req.on('error', reject);
    req.end();
  });
  assert.equal(status, 400);
});

test("a host cannot answer another host's offer", async (t) => {
  const { base, wsUrl } = await start(t, { OFFER_TIMEOUT_MS: '300' });
  const victim = await registered(wsUrl);
  const evil = await registered(wsUrl);
  const res = postOffer(base, victim.id);
  const offer = await victim.next();
  evil.json({ t: 'answer', sid: offer.sid, status: 200, body: '{"type":"answer","sdp":"evil"}' });
  // The forged answer is ignored; the real host's answer still counts.
  await new Promise((r) => setTimeout(r, 50));
  victim.json({ t: 'answer', sid: offer.sid, status: 403, body: 'declined' });
  const r = await res;
  assert.equal(r.status, 403);
  assert.equal(await r.text(), 'declined');
  victim.close();
  evil.close();
});

test('400 for a body that is not an SDP offer', async (t) => {
  const { base, wsUrl } = await start(t);
  const h = await registered(wsUrl);
  assert.equal((await postOffer(base, h.id, { body: 'not json' })).status, 400);
  assert.equal((await postOffer(base, h.id, { token: 'x'.repeat(513) })).status, 400);
  h.close();
});

test('413 for a body over 64 KB', async (t) => {
  const { base } = await start(t);
  const r = await postOffer(base, '123456789', { body: 'x'.repeat(64 * 1024 + 1) });
  assert.equal(r.status, 413);
  assert.equal(r.headers.get('access-control-allow-origin'), '*');
});

test('429 after 20 offers per minute from one IP', async (t) => {
  const { base } = await start(t);
  for (let i = 0; i < 20; i++) assert.equal((await postOffer(base, '123456789')).status, 404);
  const r = await postOffer(base, '123456789');
  assert.equal(r.status, 429);
});

test('429 after 30 /ice per minute from one IP', async (t) => {
  const { base } = await start(t);
  for (let i = 0; i < 30; i++) assert.equal((await fetch(`${base}/ice`)).status, 200);
  assert.equal((await fetch(`${base}/ice`)).status, 429);
});

test('X-Forwarded-For is used only with TRUST_PROXY=1', async (t) => {
  for (const [trust, want] of [['1', '203.0.113.9'], ['', '127.0.0.1']]) {
    const { base, wsUrl } = await start(t, { TRUST_PROXY: trust });
    const h = await registered(wsUrl);
    const res = fetch(`${base}/d/${h.id}/offer?token=t`, {
      method: 'POST',
      headers: { 'X-Forwarded-For': '6.6.6.6, 203.0.113.9' },
      body: JSON.stringify(SDP),
    });
    const offer = await h.next();
    assert.equal(offer.ip, want);
    h.json({ t: 'answer', sid: offer.sid, status: 401, body: 'bad token' });
    await res;
    h.close();
  }
});

test('/ice returns TURN credentials with a valid coturn HMAC', async (t) => {
  const secret = 's3cret-s3cret-s3cret';
  const { base } = await start(t, {
    TURN_URLS: 'turn:turn.example.com:3478?transport=udp, turns:turn.example.com:5349?transport=tcp',
    TURN_SECRET: secret,
    STUN_URLS: 'stun:turn.example.com:3478',
  });
  const r = await fetch(`${base}/ice`);
  assert.equal(r.headers.get('access-control-allow-origin'), '*');
  const { iceServers } = await r.json();
  assert.deepEqual(iceServers[0], { urls: ['stun:turn.example.com:3478'] });
  const turn = iceServers[1];
  assert.deepEqual(turn.urls, ['turn:turn.example.com:3478?transport=udp', 'turns:turn.example.com:5349?transport=tcp']);
  const [expiry, suffix] = turn.username.split(':');
  assert.match(suffix, /^[0-9a-f]{16}$/);
  const ttl = Number(expiry) - Date.now() / 1000;
  assert.ok(ttl > 86400 - 10 && ttl <= 86400, `ttl ${ttl}`);
  assert.equal(turn.credential, createHmac('sha1', secret).update(turn.username).digest('base64'));
});

test('TURN usernames are per client, so coturn counts each client against its own quota', async (t) => {
  const { base, wsUrl } = await start(t, { TURN_URLS: 'turn:t.example.com', TURN_SECRET: 's3cret-s3cret-s3cret', TRUST_PROXY: '1' });
  const user = (servers) => servers.find((s) => s.username).username.split(':')[1]; // what coturn counts by
  const ice = async (xff) => user((await (await fetch(`${base}/ice`, { headers: { 'X-Forwarded-For': xff } })).json()).iceServers);
  const a = await ice('10.0.0.1');
  assert.equal(await ice('10.0.0.1'), a, 'asking again gives no new quota');
  assert.notEqual(await ice('10.0.0.2'), a);
  assert.equal(await ice('2001:db8:1:1::1'), await ice('2001:db8:1:2::1'), 'one IPv6 /48 is one client');

  // The host's credentials come with the offer: its own, not the viewer's.
  const ws = await registered(wsUrl);
  const res = postOffer(base, ws.id, { xff: '10.0.0.1' });
  assert.notEqual(user((await ws.next()).ice), a);
  ws.close();
  await res;
});

test('/ice is STUN only when TURN is not configured', async (t) => {
  const { base } = await start(t, { TURN_SECRET: 'only-secret-no-turn-urls' });
  const { iceServers } = await (await fetch(`${base}/ice`)).json();
  assert.deepEqual(iceServers, [{ urls: ['stun:stun.l.google.com:19302'] }]);
});

test('/health, CORS preflight, unknown route', async (t) => {
  const { base } = await start(t);
  const h = await fetch(`${base}/health`);
  assert.equal(h.status, 200);
  assert.equal(await h.text(), 'ok');
  const p = await fetch(`${base}/d/123456789/offer`, {
    method: 'OPTIONS',
    headers: { Origin: 'http://tauri.localhost', 'Access-Control-Request-Method': 'POST' },
  });
  assert.equal(p.status, 204);
  assert.equal(p.headers.get('access-control-allow-origin'), '*');
  assert.match(p.headers.get('access-control-allow-methods'), /POST/);
  assert.equal((await fetch(`${base}/nope`)).status, 404);
});

test('a host that does not register in time is closed', async (t) => {
  const { wsUrl } = await start(t, { REGISTER_TIMEOUT_MS: '100' });
  const ws = await host(wsUrl);
  const started = Date.now();
  await ws.closed;
  assert.ok(Date.now() - started < 2000);
});

test('close() drops hosts and answers pending viewers 404', async () => {
  const { server, close } = createServer(configFromEnv({ DB_PATH: ':memory:' }));
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  const base = `http://127.0.0.1:${server.address().port}`;
  const h = await registered(base.replace('http', 'ws') + '/host');
  const res = postOffer(base, h.id);
  await h.next();
  await close();
  assert.equal((await res).status, 404);
  await h.closed;
});

/** Raw TCP upgrade to /host with `extra` bytes in the same write as the request headers. */
async function rawUpgrade(base, extra) {
  const { connect } = await import('node:net');
  const u = new URL(base);
  const s = connect(Number(u.port), u.hostname);
  s.on('error', () => {});
  await once(s, 'connect');
  const head =
    'GET /host HTTP/1.1\r\nHost: x\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n' +
    'Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n';
  s.write(Buffer.concat([Buffer.from(head), extra]));
  return s;
}

test('a rate-limited socket with a pipelined bad frame does not crash the server', async (t) => {
  const { base, wsUrl } = await start(t, { WS_PER_MIN: '1' });
  const ok = await host(wsUrl);
  // Over the limit, so terminate()d; ws then parses the pipelined (unmasked = invalid) frame and
  // emits 'error' on a socket nobody listens to: an uncaught exception that killed the process.
  const s = await rawUpgrade(base, Buffer.from([0x81, 0x01, 0x41]));
  await new Promise((r) => setTimeout(r, 200));
  s.destroy();
  assert.equal((await fetch(`${base}/health`)).status, 200);
  ok.close();
});

test('hostile /host frames get bad_request or a close, never a crash', async (t) => {
  const { base, wsUrl } = await start(t, { WS_PER_MIN: '1000' });
  const frames = [
    'not json', 'null', '5', '"register"', '[]', '{}', '{"t":5}', '{"t":null}',
    '{"__proto__":{"t":"register"},"v":1,"id":null,"key":null}',
    '{"t":"register","v":"1","id":null,"key":null}',
    '{"t":"register","v":1,"id":123456789,"key":"k"}',
    '{"t":"register","v":1,"id":["123456789"],"key":"k"}',
    '{"t":"register","v":1,"id":"023456789","key":"k"}',
    `{"t":"register","v":1,"id":"123456789","key":"${'k'.repeat(257)}"}`,
    '{"t":"register","v":1,"id":"123456789","key":{"length":1}}',
    '{"t":"answer","sid":"x","status":200,"body":"{}"}',
  ];
  for (const f of frames) {
    const ws = await host(wsUrl);
    ws.send(f);
    assert.deepEqual(await ws.next(), { t: 'error', code: 'bad_request' }, f);
    await ws.closed;
  }
  for (const send of [(ws) => ws.send(Buffer.from('{"t":"register"}')), (ws) => ws.send('x'.repeat(128 * 1024 + 1))]) {
    const ws = new WebSocket(wsUrl);
    ws.on('error', () => {});
    await once(ws, 'open');
    send(ws);
    await once(ws, 'close');
  }
  // A registered host sending junk answers is dropped; unknown types are ignored.
  const h = await registered(wsUrl);
  h.json({ t: 'whatever' });
  for (const a of [{ sid: 1, status: 200, body: '' }, { sid: 'x', status: '200', body: '' }, { sid: 'x', status: 302, body: '' }, { sid: 'x', status: 200, body: {} }]) {
    const r = await registered(wsUrl);
    r.json({ t: 'answer', ...a });
    assert.deepEqual(await r.next(), { t: 'error', code: 'bad_request' }, JSON.stringify(a));
    await r.closed;
  }
  assert.equal((await fetch(`${base}/health`)).status, 200);
  h.close();
});

test('messages pipelined after a rejection are ignored (one register attempt per connection)', async (t) => {
  const { wsUrl } = await start(t, { NEW_IDS_PER_HOUR: '1' });
  const ws = await host(wsUrl);
  ws.send('junk'); // -> bad_request and close...
  ws.json({ t: 'register', v: 1, id: null, key: null }); // ...so this must not mint an ID (and use up the quota)
  await ws.closed;
  const c = await host(wsUrl);
  c.json({ t: 'register', v: 1, id: null, key: null });
  const m = await Promise.race([c.next(), c.closed.then(() => ({ t: 'closed' }))]);
  assert.equal(m.t, 'registered');
  c.close();
});

test('a host that stops reading is dropped instead of buffering offers without bound', async (t) => {
  const { base, wsUrl } = await start(t, { TRUST_PROXY: '1' });
  const h = await registered(wsUrl);
  h._socket.pause(); // never reads again (a malicious host can still keep its pongs going)
  const body = JSON.stringify({ type: 'offer', sdp: 'x'.repeat(60 * 1024) });
  // Distinct IPs (as an attacker with many addresses would have), so the per-IP offer limit never kicks in.
  const results = await Promise.all(
    Array.from({ length: 150 }, (_, i) =>
      fetch(`${base}/d/${h.id}/offer?token=t`, {
        method: 'POST',
        headers: { 'X-Forwarded-For': `198.51.${i >> 8}.${i & 255}` },
        body,
      }).then((r) => r.status),
    ),
  );
  // 150 x 60 KB = 9 MB: the server must have given up on the host (404s) rather than queue it all.
  assert.ok(results.includes(404), `statuses: ${[...new Set(results)]}`);
  h.terminate();
});

test('IPv6 clients are rate-limited per /64, and hosts still see the full address', async (t) => {
  assert.equal(ipKey('203.0.113.9'), '203.0.113.9');
  assert.equal(ipKey('2001:DB8:0000:0001:aaaa::1'), '2001:db8:0:1::/64');
  assert.equal(ipKey('2001:db8::1'), '2001:db8:0:0::/64');
  assert.equal(ipKey('::1'), '0:0:0:0::/64');
  assert.equal(ipKey('fe80::1%eth0'), 'fe80:0:0:0::/64');
  assert.equal(ipKey('2001:db8:1:2:3:4:5:6', 3), '2001:db8:1::/48');
  const { base, wsUrl } = await start(t, { TRUST_PROXY: '1' });
  const h = await registered(wsUrl);
  const res = postOffer(base, h.id, { xff: '2001:db8:1:2::abcd' });
  const offer = await h.next();
  assert.equal(offer.ip, '2001:db8:1:2::abcd');
  h.json({ t: 'answer', sid: offer.sid, status: 403, body: 'declined' });
  await res;
  // 19 more from other addresses in the same /64 use up its 20/min...
  for (let i = 1; i < 20; i++) assert.equal((await postOffer(base, '123456789', { xff: `2001:db8:1:2::${i}` })).status, 404);
  assert.equal((await postOffer(base, '123456789', { xff: '2001:db8:1:2:ffff::1' })).status, 429);
  // ...but not the next /64's.
  assert.equal((await postOffer(base, '123456789', { xff: '2001:db8:1:3::1' })).status, 404);
  h.close();
});

test('numeric env is validated instead of misbehaving', () => {
  for (const env of [{ PING_MS: '-5' }, { PING_MS: '1' }, { OFFER_TIMEOUT_MS: '3000000000' }, { PORT: '70000' }, { WS_PER_MIN: 'abc' }, { NEW_IDS_PER_HOUR: '0' }, { DEVICE_TTL_DAYS: '1.5' }]) {
    assert.throws(() => configFromEnv(env), /must be an integer/, JSON.stringify(env));
  }
  const c = configFromEnv({ PING_MS: '', OFFER_TIMEOUT_MS: '500', DEVICE_TTL_DAYS: '0' });
  assert.equal(c.pingMs, 30_000);
  assert.equal(c.offerTimeoutMs, 500);
  assert.equal(c.deviceTtlDays, 0);
  assert.throws(() => configFromEnv({ TURN_SECRET: 'short' }), /at least 16/);
});

test('IDs unseen for DEVICE_TTL_DAYS are pruned; old DBs are migrated without losing IDs', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'rd-test-'));
  const path = join(dir, 'rd.db');
  const hash = (k) => createHash('sha256').update(k).digest('hex');
  const old = new DatabaseSync(path); // schema from before last_seen
  old.exec('CREATE TABLE devices (id TEXT PRIMARY KEY, key_hash TEXT NOT NULL, created_at INTEGER NOT NULL)');
  old.prepare('INSERT INTO devices VALUES (?, ?, 0)').run('111111111', hash('kept-key'));
  old.prepare('INSERT INTO devices VALUES (?, ?, 0)').run('222222222', hash('stale-key'));
  old.close();
  const run = async (fn) => {
    const { server, close } = createServer(configFromEnv({ DB_PATH: path }));
    server.listen(0, '127.0.0.1');
    await once(server, 'listening');
    try {
      return await fn(`ws://127.0.0.1:${server.address().port}/host`);
    } finally {
      await close();
    }
  };
  // Migration: created_at 0 is ancient, but both rows survive (their clock starts now).
  await run(async (u) => { (await registered(u, '222222222', 'stale-key')).close(); });
  const db = new DatabaseSync(path);
  db.prepare('UPDATE devices SET last_seen = ? WHERE id = ?').run(Date.now() - 366 * 86_400_000, '222222222');
  db.close();
  await run(async (u) => {
    (await registered(u, '111111111', 'kept-key')).close();
    const ws = await host(u);
    ws.json({ t: 'register', v: 1, id: '222222222', key: 'stale-key' });
    assert.deepEqual(await ws.next(), { t: 'error', code: 'bad_key' });
  });
  rmSync(dir, { recursive: true, force: true });
});

test('wrong passwords for one ID are capped across all viewer IPs; nothing else is', async (t) => {
  const { base, wsUrl } = await start(t, { TRUST_PROXY: '1' });
  const h = await registered(wsUrl);
  const refused = async (token, xff) => {
    const res = postOffer(base, h.id, { token, xff });
    const offer = await h.next();
    h.json({ t: 'answer', sid: offer.sid, status: 401, body: 'bad token' });
    assert.equal((await res).status, 401, token);
  };
  // Junk that isn't a password can't use the cap up.
  for (let i = 0; i < 12; i++) await refused(`v3.junk${i}`, `198.51.101.${i}`);
  for (let i = 0; i < 10; i++) await refused(`pw2.guess${i}`, `198.51.100.${i}`);
  // The 11th guess, from a fresh IP, never reaches the host, nor does starting one.
  const r = await postOffer(base, h.id, { token: 'pw2.x', xff: '198.51.100.99' });
  assert.equal(r.status, 429);
  assert.equal(r.headers.get('x-content-type-options'), 'nosniff');
  assert.equal((await postOffer(base, h.id, { token: 'pw1.x', xff: '198.51.100.99' })).status, 429);
  await refused('v3.code', '198.51.100.99'); // a session code still reaches the host
  h.close();
});

// ---- accounts (PROTOCOL §5.3) ----

const AUTH = 'a'.repeat(64);
// Ed25519 vectors (§5.3), from Node's crypto (host/src/signal.rs and rtc.test.ts pin the same): seeds 0a×32
// (the account), 0d×32 (a PC), 0e×32 (another PC).
const A_PUB = '43a72e714401762df66b68c26dfbdf2682aaec9f2474eca4613e424a0fbafd3c';
const H_PUB = '91a28a0b74381593a4d9469579208926afc8ad82c8839b7644359b9eba9a4b3a';
const V_PUB = '0beef5a9e679e6a3e134fe27837bff32c7cb5f5d44ea09bcb0e542bad6a4c0cc';
/** The account key's signature on revoked list v1 = [V_PUB]. */
const REVOKE_V1 = '2fe235ac2b0ee035e08a43415bc1b0ee2580518518d62715a9828386a25f44d72936fe38b28ea4a748631e167e07897f0972ac38eb7ec98a6fc34e31ee97870d';
const KEYS = { pub: A_PUB, device: H_PUB };
const call = (base, method, path, { token, body, xff } = {}) =>
  fetch(base + path, {
    method,
    headers: {
      ...(body && { 'Content-Type': 'application/json' }),
      ...(token && { Authorization: `Bearer ${token}` }),
      ...(xff && { 'X-Forwarded-For': xff }),
    },
    body: body && JSON.stringify(body),
  });

async function signup(base, email = 'Me@Example.com', auth = AUTH) {
  const r = await call(base, 'POST', '/account/signup', { body: { email, auth, ...KEYS } });
  assert.equal(r.status, 200);
  return (await r.json()).token;
}

async function listDevices(base, token) {
  const r = await call(base, 'GET', '/account/devices', { token });
  assert.equal(r.status, 200);
  return (await r.json()).devices.map(({ id, name, online }) => ({ id, name, online }));
}

test('signup, login, logout', async (t) => {
  const { base } = await start(t);
  const token = await signup(base);
  assert.match(token, /^[A-Za-z0-9_-]{43}$/);
  // Same email in another case and with spaces: taken.
  let r = await call(base, 'POST', '/account/signup', { body: { email: ' me@EXAMPLE.com ', auth: AUTH, ...KEYS } });
  assert.equal(r.status, 409);

  r = await call(base, 'POST', '/account/login', { body: { email: 'ME@example.com', auth: AUTH, ...KEYS } });
  assert.equal(r.status, 200);
  const login = await r.json();
  assert.equal(login.revoked, null, 'nothing revoked yet');
  assert.notEqual(login.token, token);

  for (const body of [{ email: 'me@example.com', auth: 'c'.repeat(64), ...KEYS }, { email: 'nobody@example.com', auth: AUTH, ...KEYS }]) {
    r = await call(base, 'POST', '/account/login', { body });
    assert.equal(r.status, 401, JSON.stringify(body));
  }

  assert.deepEqual(await listDevices(base, login.token), []);
  r = await call(base, 'POST', '/account/logout', { token: login.token });
  assert.equal(r.status, 204);
  r = await call(base, 'GET', '/account/devices', { token: login.token });
  assert.equal(r.status, 401);
  assert.deepEqual(await listDevices(base, token), [], 'logging out one PC leaves the others signed in');
});

test('malformed account requests are 400s, unknown routes 404', async (t) => {
  const { base } = await start(t);
  const bad = [
    { email: 'no-at-sign', auth: AUTH, ...KEYS },
    { email: 'a@b', auth: 'A'.repeat(64), ...KEYS },
    { email: 'a@b', auth: AUTH, pub: 'abc', device: H_PUB },
    { email: 'a@b', auth: AUTH, pub: A_PUB, device: 'zz'.repeat(32) },
    { email: 'a@b', auth: AUTH, pub: A_PUB },
    { email: 'x'.repeat(300) + '@b', auth: AUTH, ...KEYS },
    { email: 5, auth: AUTH, ...KEYS },
  ];
  for (const body of bad) assert.equal((await call(base, 'POST', '/account/signup', { body })).status, 400, JSON.stringify(body));
  for (const raw of ['not json', '[]', 'null', '"s"']) {
    const r = await fetch(base + '/account/login', { method: 'POST', body: raw });
    assert.equal(r.status, 400, raw);
  }
  assert.equal((await call(base, 'GET', '/account/devices')).status, 401);
  assert.equal((await call(base, 'GET', '/account/devices', { token: 'nope' })).status, 401);
  assert.equal((await call(base, 'GET', '/account/nothing')).status, 404);
  assert.equal((await call(base, 'POST', '/account/logout')).status, 204);
});

test('a host registered with a login token shows in that account, online or not', async (t) => {
  const { base, wsUrl } = await start(t);
  const token = await signup(base);
  const other = await signup(base, 'other@example.com');
  const office = (await (await call(base, 'POST', '/account/login', { body: { email: 'me@example.com', auth: AUTH, ...KEYS } })).json()).token;

  const ws = await host(wsUrl);
  ws.json({ t: 'register', v: 1, id: null, key: null, account: office, name: ' Office\u0007 PC ' });
  const m = await ws.next();
  assert.equal(m.t, 'registered');
  assert.deepEqual(await listDevices(base, token), [{ id: m.id, name: 'Office PC', online: true }]);
  assert.deepEqual(await listDevices(base, other), [], "another account doesn't see it");

  ws.close();
  await ws.closed;
  // Our side closed; the server notices a moment later.
  for (let i = 0; i < 100 && (await listDevices(base, token))[0].online; i++) await new Promise((r) => setTimeout(r, 10));
  assert.deepEqual(await listDevices(base, token), [{ id: m.id, name: 'Office PC', online: false }]);

  // Logging out unlinks the PC that login linked, though it's offline and can't re-register.
  const ws2 = await host(wsUrl);
  ws2.json({ t: 'register', v: 1, id: null, key: null, account: token, name: 'Laptop' });
  const lap = await ws2.next();
  ws2.close();
  await ws2.closed;
  const second = (await (await call(base, 'POST', '/account/login', { body: { email: 'me@example.com', auth: AUTH, ...KEYS } })).json()).token;
  const ws3 = await host(wsUrl);
  ws3.json({ t: 'register', v: 1, id: lap.id, key: lap.key, account: second, name: 'Laptop' });
  await ws3.next();
  ws3.close();
  await ws3.closed;
  assert.equal((await listDevices(base, token)).length, 2);
  await call(base, 'POST', '/account/logout', { token: second });
  assert.deepEqual((await listDevices(base, token)).map((d) => d.name), ['Office PC']);

  // Another account can't remove it; the owner can, and that ends the PC's login: it can't link itself back.
  assert.equal((await call(base, 'DELETE', `/account/devices/${m.id}`, { token: other })).status, 404);
  assert.equal((await call(base, 'DELETE', `/account/devices/${m.id}`, { token })).status, 204);
  assert.deepEqual(await listDevices(base, token), []);
  assert.equal((await call(base, 'GET', '/account/devices', { token: office })).status, 401);
  const ws4 = await host(wsUrl);
  ws4.json({ t: 'register', v: 1, id: m.id, key: m.key, account: office, name: 'Office PC' });
  assert.equal((await ws4.next()).t, 'registered');
  assert.deepEqual(await listDevices(base, token), []);
  ws4.close();
  await ws4.closed;
});

test('registering without a token, or with a stale one, leaves the account', async (t) => {
  const { base, wsUrl } = await start(t);
  const token = await signup(base);
  let ws = await host(wsUrl);
  ws.json({ t: 'register', v: 1, id: null, key: null, account: token, name: 'PC' });
  const { id, key } = await ws.next();
  assert.equal((await listDevices(base, token)).length, 1);
  ws.close();
  await ws.closed;

  // Logged out on that PC: it registers with no token (an older host sends no field at all).
  ws = await registered(wsUrl, id, key);
  assert.deepEqual(await listDevices(base, token), []);
  ws.close();
  await ws.closed;

  // Signed in again, then that login is revoked: the next register unlinks it.
  const second = (await (await call(base, 'POST', '/account/login', { body: { email: 'me@example.com', auth: AUTH, ...KEYS } })).json()).token;
  ws = await host(wsUrl);
  ws.json({ t: 'register', v: 1, id, key, account: second, name: 'PC' });
  await ws.next();
  assert.equal((await listDevices(base, token)).length, 1);
  ws.close();
  await ws.closed;
  await call(base, 'POST', '/account/logout', { token: second });
  ws = await host(wsUrl);
  ws.json({ t: 'register', v: 1, id, key, account: second, name: 'PC' });
  assert.equal((await ws.next()).t, 'registered', 'a stale token still lets the PC register');
  assert.deepEqual(await listDevices(base, token), []);
  ws.close();
});

test('bad account fields in register are refused', async (t) => {
  const { wsUrl } = await start(t);
  for (const extra of [{ account: 5 }, { account: 'x'.repeat(300) }, { name: 7 }, { name: 'x'.repeat(300) }]) {
    const ws = await host(wsUrl);
    ws.json({ t: 'register', v: 1, id: null, key: null, ...extra });
    assert.deepEqual(await ws.next(), { t: 'error', code: 'bad_request' }, JSON.stringify(extra));
    await ws.closed;
  }
});

test('password guessing is capped per account across IPs, and per IP', async (t) => {
  const { base } = await start(t, { TRUST_PROXY: '1' });
  await signup(base);
  const login = (auth, xff) => call(base, 'POST', '/account/login', { body: { email: 'me@example.com', auth, ...KEYS }, xff });
  // One IP's 10 tries a minute can't lock the owner out...
  for (let i = 0; i < 10; i++) assert.equal((await login('c'.repeat(64), '10.0.0.1')).status, 401);
  assert.equal((await login(AUTH, '10.0.0.1')).status, 429, 'that IP is capped');
  assert.equal((await login(AUTH, '10.0.0.2')).status, 200, 'the owner, elsewhere, is not');
  // ...but 100 wrong passwords from many IPs pause the account: even the right one gets 429 (no oracle).
  for (let i = 0; i < 90; i++) assert.equal((await login('c'.repeat(64), `10.1.${i}.1`)).status, 401);
  assert.equal((await login(AUTH, '10.0.1.1')).status, 429);

  const other = await start(t, { TRUST_PROXY: '1' });
  for (let i = 0; i < 10; i++) {
    const r = await call(other.base, 'POST', '/account/login', { body: { email: `u${i}@example.com`, auth: AUTH, ...KEYS }, xff: '10.9.9.9' });
    assert.equal(r.status, 401);
  }
  const r = await call(other.base, 'POST', '/account/login', { body: { email: 'u99@example.com', auth: AUTH, ...KEYS }, xff: '10.9.9.9' });
  assert.equal(r.status, 429);
});

test('accounts and links survive a restart; logins of one account are capped', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'rd-acct-'));
  const env = { DB_PATH: join(dir, 'db.sqlite'), TRUST_PROXY: '1' };
  try {
    let s = createServer(configFromEnv(env));
    s.server.listen(0, '127.0.0.1');
    await once(s.server, 'listening');
    let base = `http://127.0.0.1:${s.server.address().port}`;
    const first = await signup(base);
    // 60 logins from different IPs (the per-IP limit is 10/min): only the newest 50 stay valid.
    const tokens = [];
    for (let i = 0; i < 60; i++) {
      const r = await call(base, 'POST', '/account/login', { body: { email: 'me@example.com', auth: AUTH, ...KEYS }, xff: `10.1.${i}.1` });
      assert.equal(r.status, 200);
      tokens.push((await r.json()).token);
    }
    await s.close();

    s = createServer(configFromEnv(env));
    s.server.listen(0, '127.0.0.1');
    await once(s.server, 'listening');
    base = `http://127.0.0.1:${s.server.address().port}`;
    assert.equal((await call(base, 'GET', '/account/devices', { token: tokens.at(-1) })).status, 200);
    assert.equal((await call(base, 'GET', '/account/devices', { token: first })).status, 401, 'oldest login dropped');
    const r = await call(base, 'POST', '/account/login', { body: { email: 'me@example.com', auth: AUTH, ...KEYS }, xff: '10.2.0.1' });
    assert.equal(r.status, 200);
    await s.close();
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test('revoking a device key ends its logins; only the account key signs a revocation', async (t) => {
  const { base, wsUrl } = await start(t);
  const token = await signup(base); // this PC: device H_PUB
  const login = (device) => call(base, 'POST', '/account/login', { body: { email: 'me@example.com', auth: AUTH, pub: A_PUB, device } });
  const stolen = (await (await login(V_PUB)).json()).token;

  const reg = async (account, name) => {
    const ws = await host(wsUrl);
    ws.json({ t: 'register', v: 1, id: null, key: null, account, name });
    return { ws, ...(await ws.next()) };
  };
  const home = await reg(token, 'Home');
  const laptop = await reg(stolen, 'Laptop');
  const r0 = await (await call(base, 'GET', '/account/devices', { token })).json();
  assert.deepEqual(r0.devices.map((d) => [d.name, d.device]), [['Home', H_PUB], ['Laptop', V_PUB]], 'each PC with its device key');
  assert.equal(r0.revoked, null);

  const revoke = (body, tok = token) => call(base, 'POST', '/account/revoke', { token: tok, body });
  const v1 = { v: 1, revoked: [V_PUB], sig: REVOKE_V1 };
  for (const bad of [{ ...v1, v: 0 }, { ...v1, revoked: [H_PUB, V_PUB] }, { ...v1, revoked: [V_PUB, V_PUB] }, { ...v1, sig: 'ab' }, { ...v1, revoked: ['x'] }]) {
    assert.equal((await revoke(bad)).status, 400, JSON.stringify(bad)); // unsorted, duplicate, malformed
  }
  assert.equal((await revoke({ ...v1, sig: '00'.repeat(64) })).status, 403, 'not signed by the account key');
  assert.equal((await revoke({ ...v1, v: 2 })).status, 403, 'the signature covers the version');
  assert.equal((await revoke(v1, 'nope')).status, 401);
  assert.equal((await revoke(v1)).status, 204);
  assert.equal((await revoke(v1)).status, 409, 'not newer');

  // The stolen PC's login is over and its PC left the list; the list is published, also at login.
  assert.equal((await call(base, 'GET', '/account/devices', { token: stolen })).status, 401);
  const r1 = await (await call(base, 'GET', '/account/devices', { token })).json();
  assert.deepEqual(r1.devices.map((d) => d.name), ['Home']);
  assert.deepEqual(r1.revoked, v1);
  assert.deepEqual((await (await login(H_PUB)).json()).revoked, v1);

  // An account login with the revoked device key doesn't even reach the host.
  const offer = (token) => fetch(`${base}/d/${home.id}/offer?token=${token}`, { method: 'POST', body: JSON.stringify({ type: 'offer', sdp: 'v=0' }) });
  assert.equal((await offer(`ac1.${V_PUB}${'0'.repeat(256)}`)).status, 401);
  assert.equal((await offer(`ac1.${V_PUB.toUpperCase()}${'0'.repeat(256)}`)).status, 401, 'in any spelling');
  const got = home.ws.next();
  const ok = offer(`ac1.${H_PUB}${'0'.repeat(256)}`); // 324 characters: over the old 256 cap
  assert.equal((await got).t, 'offer', 'another device key is relayed');
  home.ws.close();
  assert.equal((await ok).status, 404);
  laptop.ws.close();
  await Promise.all([home.ws.closed, laptop.ws.closed]);
});

test('PCs that never shared or logged out are listed by device key, so they can be locked out', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'rd-keys-'));
  const path = join(dir, 'db.sqlite');
  const run = async (fn) => {
    const { server, close } = createServer(configFromEnv({ DB_PATH: path }));
    server.listen(0, '127.0.0.1');
    await once(server, 'listening');
    try {
      return await fn(`http://127.0.0.1:${server.address().port}`);
    } finally {
      await close();
    }
  };
  const list = async (base, token) => {
    const { keys } = await (await call(base, 'GET', '/account/devices', { token })).json();
    return keys.map(({ device, name, signedIn }) => ({ device, name, signedIn }));
  };
  const login = async (base, email, name) =>
    (await (await call(base, 'POST', '/account/login', { body: { email, auth: AUTH, pub: A_PUB, device: V_PUB, name } })).json()).token;
  try {
    let home, laptop, other;
    await run(async (base) => {
      home = await signup(base); // device H_PUB
      other = await signup(base, 'other@example.com');
      laptop = await login(base, 'me@example.com', ' Lap\u0007top ');
      assert.deepEqual(await list(base, home), [{ device: V_PUB, name: 'Laptop', signedIn: true }], 'never shared; own key left out');
      assert.deepEqual(await list(base, other), [], "another account doesn't see it");

      // Sharing: it's in `devices`, not twice. Its own login can't rename the key.
      const ws = await host(base.replace('http', 'ws') + '/host');
      ws.json({ t: 'register', v: 1, id: null, key: null, account: laptop, name: 'Printer' });
      await ws.next();
      assert.deepEqual(await list(base, home), []);
      ws.close();
      await ws.closed;
    });
    // A DB from before device_keys: filled from the logins on the next start, named after the PC they share.
    const db = new DatabaseSync(path);
    db.exec('DROP TABLE device_keys');
    db.close();
    await run(async (base) => {
      await call(base, 'POST', '/account/logout', { token: laptop });
      assert.deepEqual(await list(base, home), [{ device: V_PUB, name: 'Printer', signedIn: false }], 'still there after logging out');
      const revoked = { v: 1, revoked: [V_PUB], sig: REVOKE_V1 };
      assert.equal((await call(base, 'POST', '/account/revoke', { token: home, body: revoked })).status, 204);
      assert.deepEqual(await list(base, home), [], 'locked out');
    });
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("a PC with a device key can't be removed without the password, except by itself", async (t) => {
  const { base, wsUrl } = await start(t);
  const home = await signup(base); // device H_PUB
  const laptop = (await (await call(base, 'POST', '/account/login', { body: { email: 'me@example.com', auth: AUTH, pub: A_PUB, device: V_PUB } })).json()).token;
  const ws = await host(wsUrl);
  ws.json({ t: 'register', v: 1, id: null, key: null, account: home, name: 'Home' });
  const { id } = await ws.next();
  assert.equal((await call(base, 'DELETE', `/account/devices/${id}`, { token: laptop })).status, 409);
  assert.deepEqual(await listDevices(base, laptop), [{ id, name: 'Home', online: true }], 'still there');
  assert.equal((await call(base, 'GET', '/account/devices', { token: home })).status, 200, 'and still signed in');
  assert.equal((await call(base, 'DELETE', `/account/devices/${id}`, { token: home })).status, 204);
  ws.close();
  await ws.closed;
});

test("one login lists one device ID, so it can't fill the account's list", async (t) => {
  const { base, wsUrl } = await start(t);
  const token = await signup(base);
  let last;
  for (let i = 0; i < 3; i++) {
    const ws = await host(wsUrl);
    ws.json({ t: 'register', v: 1, id: null, key: null, account: token, name: `PC ${i}` });
    last = (await ws.next()).id;
    ws.close();
    await ws.closed;
  }
  assert.deepEqual((await listDevices(base, token)).map(({ id, name }) => ({ id, name })), [{ id: last, name: 'PC 2' }]);
});

test('logging out a made-up token writes nothing, and finds a login by index', () => {
  const dir = mkdtempSync(join(tmpdir(), 'rd-out-'));
  const path = join(dir, 'db.sqlite');
  const db = openDb(path);
  const other = new DatabaseSync(path);
  try {
    db.signup('me@example.com', AUTH, A_PUB, H_PUB, 'PC');
    // Another connection holds the write lock: a write would throw "database is locked" (after busy_timeout).
    other.exec('BEGIN IMMEDIATE');
    db.logout('nope');
    other.exec('ROLLBACK');
    const plan = other.prepare('EXPLAIN QUERY PLAN UPDATE devices SET account = NULL WHERE session = ?').all('x');
    assert.match(plan[0].detail, /USING INDEX devices_session/);
  } finally {
    other.close();
    db.close();
    rmSync(dir, { recursive: true, force: true });
  }
});

test('a dropped login takes its PC off the list, trimmed (50 newer ones) or unused for too long', () => {
  const dir = mkdtempSync(join(tmpdir(), 'rd-orphan-'));
  const path = join(dir, 'db.sqlite');
  const db = openDb(path);
  const other = new DatabaseSync(path);
  try {
    const { id } = db.create();
    const sess = db.session(db.signup('me@example.com', AUTH, A_PUB, H_PUB, 'PC'));
    db.link(id, sess, 'PC');
    const login = () => db.session(db.login('me@example.com', AUTH, A_PUB, V_PUB, 'Laptop').token);
    for (let i = 0; i < 49; i++) login();
    assert.equal(db.devices(sess.account).length, 1, '50 logins: none dropped yet');
    const last = login();
    assert.deepEqual(db.devices(sess.account), []);

    db.link(id, last, 'PC');
    db.prune(365, () => true);
    assert.equal(db.devices(sess.account).length, 1);
    other.prepare('UPDATE sessions SET last_seen = 0 WHERE hash = ?').run(last.hash);
    db.prune(365, () => true);
    assert.deepEqual(db.devices(sess.account), []);
    assert.equal(db.deviceKeys(sess.account).length, 2, 'the keys stay listed: they can still be revoked');
  } finally {
    other.close();
    db.close();
    rmSync(dir, { recursive: true, force: true });
  }
});

test('changing the password logs every other PC out; deleting the account frees the email', async (t) => {
  const { base, wsUrl } = await start(t);
  const email = 'me@example.com';
  const NEW = 'b'.repeat(64);
  const token = await signup(base); // device H_PUB
  const old = (await (await call(base, 'POST', '/account/login', { body: { email, auth: AUTH, pub: A_PUB, device: V_PUB } })).json()).token;
  const other = await signup(base, 'other@example.com');
  const ws = await host(wsUrl);
  ws.json({ t: 'register', v: 1, id: null, key: null, account: token, name: 'Home' });
  const { id } = await ws.next();
  const viewer = () => postOffer(base, id, { token: `ac1.${V_PUB}${'0'.repeat(256)}` });
  const relayed = viewer();
  const { sid } = await ws.next();
  ws.json({ t: 'answer', sid, status: 403, body: 'reached the host' });
  assert.equal((await relayed).status, 403);

  const change = (body) => call(base, 'POST', '/account/password', { body: { email, auth: AUTH, new_auth: NEW, pub: H_PUB, device: 'cd'.repeat(32), name: 'Home', ...body } });
  assert.equal((await change({ new_auth: 'x' })).status, 400);
  assert.equal((await change({ auth: 'c'.repeat(64) })).status, 401, 'needs the current password');
  assert.equal((await change({ pub: A_PUB })).status, 409, 'the same password would bring revoked PCs back');
  assert.equal((await call(base, 'GET', '/account/devices', { token: old })).status, 200, 'refused changes change nothing');
  const r = await change({});
  assert.equal(r.status, 200);
  const now = (await r.json()).token;

  for (const tok of [token, old]) assert.equal((await call(base, 'GET', '/account/devices', { token: tok })).status, 401);
  assert.deepEqual(await (await call(base, 'GET', '/account/devices', { token: now })).json(), { devices: [], keys: [], revoked: null });
  const login = (auth) => call(base, 'POST', '/account/login', { body: { email, auth, pub: H_PUB, device: 'ef'.repeat(32) } });
  assert.equal((await login(AUTH)).status, 401);
  assert.equal((await login(NEW)).status, 200);
  // The host hasn't noticed yet and would still take the old device key: the relay doesn't pass it on.
  assert.equal((await viewer()).status, 401);
  ws.close();
  await ws.closed;

  const del = (auth) => call(base, 'POST', '/account/delete', { body: { email, auth } });
  assert.equal((await del(AUTH)).status, 401);
  assert.equal((await del(NEW)).status, 204);
  assert.equal((await call(base, 'GET', '/account/devices', { token: now })).status, 401);
  assert.equal((await login(NEW)).status, 401);
  await signup(base, email);
  assert.equal((await call(base, 'GET', '/account/devices', { token: other })).status, 200, 'other accounts are untouched');
});
