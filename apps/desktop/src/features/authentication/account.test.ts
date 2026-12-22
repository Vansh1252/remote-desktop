// Account checks, against the real connection server. Run: node --experimental-strip-types src/features/authentication/account.test.ts (from apps/desktop)
import { AccountError, deriveLogin, logIn, logOut, myDevices, removeDevice, signUp, unwrapKey, wrapKey } from './account.ts';
import { hex } from '../remote-session/rtc.ts';
// @ts-expect-error plain JS, no types (and the server's own node_modules)
import { configFromEnv, createServer } from '../../../../../server/src/app.js';

declare const process: { exit(code: number): never }; // no @types/node here

const eq = (got: unknown, want: unknown, what = '') => {
  if (JSON.stringify(got) !== JSON.stringify(want)) throw new Error(`${what}: got ${JSON.stringify(got)}, want ${JSON.stringify(want)}`);
};
const rejects = async (p: Promise<unknown>, msg: RegExp, what: string) => {
  try { await p; } catch (e) { if (msg.test(String((e as Error).message))) return e; throw new Error(`${what}: ${e}`); }
  throw new Error(`${what}: expected a rejection`);
};

// The vector pins the derivation (checked with Python's hashlib): changing it would lock every account out.
const a = await deriveLogin('Me@Example.com ', 'correct horse battery');
eq(a.auth, '70e2376676eb51235bc97f9e6521ee8785d3daf666829d31c53bd1136727d731', 'auth vector');
eq((await deriveLogin(' me@example.COM', 'correct horse battery')).auth, a.auth, 'email case and spaces');
eq((await deriveLogin('me@example.com', 'caf\u00e9 au lait 123')).auth, (await deriveLogin('me@example.com', 'cafe\u0301 au lait 123')).auth, 'NFC');
const b = await deriveLogin('me@example.com', 'correct horse batterz');
if (b.auth === a.auth || hex(b.wrap) === hex(a.wrap)) throw new Error('another password must give other keys');
if (a.auth === hex(a.wrap)) throw new Error('auth (sent to the server) must not be the wrap key');

const key = crypto.getRandomValues(new Uint8Array(32));
const w = await wrapKey(a.wrap, key, 'me@example.com');
eq(w.length, 120, 'IV + key + tag');
eq(await unwrapKey(a.wrap, w, 'ME@example.com'), hex(key), 'round trip');
await rejects(unwrapKey(b.wrap, w, 'me@example.com'), /./, 'wrong password');
await rejects(unwrapKey(a.wrap, w, 'other@example.com'), /./, 'moved to another account');
await rejects(unwrapKey(a.wrap, w.slice(0, -2) + (w.endsWith('00') ? '01' : '00'), 'me@example.com'), /./, 'tampered');
await rejects(unwrapKey(a.wrap, 'zz', 'me@example.com'), /bad wrapped/, 'garbage');

// ---- against the server ----
const { server: http, close } = createServer(configFromEnv({ DB_PATH: ':memory:' }));
await new Promise<void>(r => http.listen(0, '127.0.0.1', r));
const server = `http://127.0.0.1:${http.address().port}`;
try {
  await rejects(signUp(server, 'me@example.com', 'short'), /at least 12/, 'short password');
  const first = await signUp(server, 'Me@Example.com', 'correct horse battery');
  eq(first.key.length, 64, 'key');
  await rejects(signUp(server, 'me@example.com', 'another password!'), /already exists/, 'taken');

  // Another PC: the same key comes back, under a new login.
  const second = await logIn(server, ' me@example.com', 'correct horse battery');
  eq(second.key, first.key, 'same account key on every PC');
  if (second.token === first.token) throw new Error('each PC gets its own login');
  await rejects(logIn(server, 'me@example.com', 'correct horse batterz'), /Wrong email or password/, 'wrong password');
  await rejects(logIn(server, 'nobody@example.com', 'correct horse battery'), /Wrong email or password/, 'unknown email');

  // A sharing PC registers with its login: it shows in the account, under its name.
  const ws = new WebSocket(server.replace('http', 'ws') + '/host');
  const reg = await new Promise<{ id: string }>((res, rej) => {
    ws.onopen = () => ws.send(JSON.stringify({ t: 'register', v: 1, id: null, key: null, account: second.token, name: 'Office PC' }));
    ws.onmessage = e => res(JSON.parse(e.data));
    ws.onerror = rej;
  });
  eq(await myDevices(server, first.token), [{ id: reg.id, name: 'Office PC', online: true }], 'listed');
  ws.close();
  await new Promise(r => setTimeout(r, 100));
  eq(await myDevices(server, first.token), [{ id: reg.id, name: 'Office PC', online: false }], 'offline');
  await removeDevice(server, first.token, reg.id);
  eq(await myDevices(server, first.token), [], 'removed');

  await logOut(server, second.token);
  const e = await rejects(myDevices(server, second.token), /signed out/, 'after logout');
  if (!(e instanceof AccountError) || !e.signedOut) throw new Error('signedOut flag');
  eq(await myDevices(server, first.token), [], 'the other PC is still signed in');
  await logOut('http://127.0.0.1:1', first.token); // unreachable: still resolves
  await rejects(myDevices('http://127.0.0.1:1', first.token), /Couldn't reach/, 'unreachable');
} finally {
  await close();
}
console.log('account.test: ok');
process.exit(0); // the server's timers would keep node alive
