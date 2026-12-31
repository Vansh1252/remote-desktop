// Account checks, against the real connection server. Run: node --experimental-strip-types src/features/authentication/account.test.ts (from apps/desktop)
import { ed25519 } from '@noble/curves/ed25519.js';
import {
  AccountError, accountPubOf, changePassword, deleteAccount, deriveLogin, logIn, logOut, myDevices, removeDevice, revokeDevices, revokedOk, revokeNext, signUp,
} from './account.ts';
import { certMsg, hex, unhex } from '../remote-session/rtc.ts';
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
const enc = new TextEncoder();

// The vectors pin the derivation (checked with Node's crypto): changing it would lock every account out.
const a = await deriveLogin('Me@Example.com ', 'correct horse battery');
eq(a.auth, '70e2376676eb51235bc97f9e6521ee8785d3daf666829d31c53bd1136727d731', 'auth vector');
eq(accountPubOf(a.signSeed), '0d1e57f066cef0080bb2ee234b52235b53558471fcaacbc8b02512cebc791317', 'account key vector');
eq((await deriveLogin(' me@example.COM', 'correct horse battery')).auth, a.auth, 'email case and spaces');
eq((await deriveLogin('me@example.com', 'caf\u00e9 au lait 123')).auth, (await deriveLogin('me@example.com', 'cafe\u0301 au lait 123')).auth, 'NFC');
const b = await deriveLogin('me@example.com', 'correct horse batterz');
if (b.auth === a.auth || hex(b.signSeed) === hex(a.signSeed)) throw new Error('another password must give other keys');
if (a.auth === hex(a.signSeed)) throw new Error('auth (sent to the server) must not be the account key');

// Revoked lists: only the account key signs one; anything malformed or re-signed by another key is refused.
const pub = accountPubOf(a.signSeed), K1 = 'aa'.repeat(32), K2 = '11'.repeat(32);
const l1 = revokeNext(a.signSeed, null, K1), l2 = revokeNext(a.signSeed, l1, K2);
eq([l1.v, l1.revoked, l2.v, l2.revoked], [1, [K1], 2, [K2, K1]], 'versions count up; keys stay sorted');
eq(revokeNext(a.signSeed, l2, K1).revoked, [K2, K1], 'no duplicates');
if (!revokedOk(pub, l1) || !revokedOk(pub, l2)) throw new Error('signed lists check');
for (const [bad, what] of [
  [revokeNext(b.signSeed, null, K1), 'another account key'], [{ ...l2, v: 3 }, 'version changed'], [{ ...l2, revoked: [K1, K2] }, 'unsorted'],
  [{ ...l1, revoked: [] }, 'key dropped'], [{ ...l1, revoked: ['x'] }, 'malformed key'], [{ ...l1, sig: 'zz' }, 'malformed sig'],
  [{ ...l1, v: 0 }, 'v 0'], [null, 'null'], [{ ...l1, revoked: Array(501).fill(K1) }, 'too long'],
] as const) if (revokedOk(pub, bad)) throw new Error(`accepted: ${what}`);

// ---- against the server ----
const { server: http, close } = createServer(configFromEnv({ DB_PATH: ':memory:' }));
await new Promise<void>(r => http.listen(0, '127.0.0.1', r));
const server = `http://127.0.0.1:${http.address().port}`;
try {
  await rejects(signUp(server, 'me@example.com', 'short', 'PC'), /at least 12/, 'short password');
  const first = await signUp(server, 'Me@Example.com', 'correct horse battery', 'Home PC');
  eq([first.accountPub, first.revoked], [pub, null], 'account key');
  await rejects(signUp(server, 'me@example.com', 'another password!', 'PC'), /already exists/, 'taken');

  // Another PC: the same account key, its own device key, certified by the account key.
  const second = await logIn(server, ' me@example.com', 'correct horse battery', 'Office PC');
  const devicePub = (s: string) => hex(ed25519.getPublicKey(unhex(s)));
  eq(second.accountPub, first.accountPub, 'same account on every PC');
  if (second.token === first.token || second.deviceSeed === first.deviceSeed) throw new Error('each PC gets its own login and device key');
  if (!ed25519.verify(unhex(second.cert), enc.encode(certMsg(devicePub(second.deviceSeed))), unhex(pub))) throw new Error('cert');
  await rejects(logIn(server, 'me@example.com', 'correct horse batterz', 'PC'), /Wrong email or password/, 'wrong password');
  await rejects(logIn(server, 'nobody@example.com', 'correct horse battery', 'PC'), /Wrong email or password/, 'unknown email');

  // A sharing PC registers with its login: it shows in the account, under its name and device key.
  const ws = new WebSocket(server.replace('http', 'ws') + '/host');
  const reg = await new Promise<{ id: string }>((res, rej) => {
    ws.onopen = () => ws.send(JSON.stringify({ t: 'register', v: 1, id: null, key: null, account: second.token, name: 'Office PC' }));
    ws.onmessage = e => res(JSON.parse(e.data));
    ws.onerror = rej;
  });
  const office = { id: reg.id, name: 'Office PC' }, officeKey = devicePub(second.deviceSeed);
  eq(await myDevices(server, first.token, pub), { devices: [{ ...office, online: true, device: officeKey }], keys: [], revoked: null }, 'listed');
  ws.close();
  await new Promise(r => setTimeout(r, 100));
  eq((await myDevices(server, first.token, pub)).devices, [{ ...office, online: false, device: officeKey }], 'offline');

  // A laptop that only logged in (never shared) is listed too, and stays after logging out: it can be locked out.
  const laptop = await logIn(server, 'me@example.com', 'correct horse battery', 'Laptop'), laptopKey = devicePub(laptop.deviceSeed);
  const keys = async () => (await myDevices(server, first.token, pub)).keys.map(({ device, name, signedIn }) => ({ device, name, signedIn }));
  eq(await keys(), [{ device: laptopKey, name: 'Laptop', signedIn: true }], 'logged in, not sharing');
  await logOut(server, laptop.token);
  eq(await keys(), [{ device: laptopKey, name: 'Laptop', signedIn: false }], 'logged out');

  // The office PC is stolen: revoke its device key. Its login ends and it leaves the list; every PC now gets the
  // list, and a later login does too.
  const list = revokeNext(a.signSeed, revokeNext(a.signSeed, null, laptopKey), officeKey);
  await revokeDevices(server, first.token, list);
  await rejects(revokeDevices(server, first.token, list), /changed on another PC/, 'not newer');
  eq(await myDevices(server, first.token, pub), { devices: [], keys: [], revoked: list }, 'revoked');
  await rejects(myDevices(server, second.token, pub), /signed out/, 'its login is over');
  eq((await logIn(server, 'me@example.com', 'correct horse battery', 'PC')).revoked, list, 'given at login');
  await rejects(myDevices(server, first.token, 'ab'.repeat(32)), /does not understand/, 'a list not signed by our account key');

  // Legacy: a device without a device key can only be taken off the list.
  await removeDevice(server, first.token, reg.id);

  await logOut(server, first.token);
  const e = await rejects(myDevices(server, first.token, pub), /signed out/, 'after logout');
  if (!(e instanceof AccountError) || !e.signedOut) throw new Error('signedOut flag');
  await logOut('http://127.0.0.1:1', first.token); // unreachable: still resolves
  await rejects(myDevices('http://127.0.0.1:1', first.token, pub), /Couldn't reach/, 'unreachable');
} finally {
  await close();
}
// ---- password change and deletion: a server of their own (10 logins a minute from one IP) ----
const { server: http2, close: close2 } = createServer(configFromEnv({ DB_PATH: ':memory:' }));
await new Promise<void>(r => http2.listen(0, '127.0.0.1', r));
try {
  const server = `http://127.0.0.1:${http2.address().port}`;
  await signUp(server, 'me@example.com', 'correct horse battery', 'Home PC');
  // A new password: this PC gets a new login under a new account key; every other one is over, and so is the old password.
  const NEW = 'staple battery horse';
  await rejects(changePassword(server, 'me@example.com', 'correct horse batterz', NEW, 'Home PC'), /Wrong password/, 'wrong current password');
  await rejects(changePassword(server, 'me@example.com', 'correct horse battery', 'short', 'Home PC'), /at least 12/, 'short new password');
  await rejects(changePassword(server, 'me@example.com', 'correct horse battery', 'correct horse battery', 'Home PC'), /already your password/, 'same');
  const third = await logIn(server, 'me@example.com', 'correct horse battery', 'Third');
  const now = await changePassword(server, 'Me@example.com', 'correct horse battery', NEW, 'Home PC');
  if (now.accountPub === pub) throw new Error('a new password makes a new account key');
  if (!ed25519.verify(unhex(now.cert), enc.encode(certMsg(hex(ed25519.getPublicKey(unhex(now.deviceSeed))))), unhex(now.accountPub))) throw new Error('new cert');
  eq(await myDevices(server, now.token, now.accountPub), { devices: [], keys: [], revoked: null }, 'nothing left of the old key');
  await rejects(myDevices(server, third.token, pub), /signed out/, 'other PCs are logged out');
  await rejects(logIn(server, 'me@example.com', 'correct horse battery', 'PC'), /Wrong email or password/, 'old password');

  await rejects(deleteAccount(server, 'me@example.com', 'correct horse battery'), /Wrong password/, 'delete needs the password');
  const last = await logIn(server, 'me@example.com', NEW, 'PC');
  await deleteAccount(server, 'me@example.com', NEW);
  await rejects(myDevices(server, last.token, last.accountPub), /signed out/, 'deleted');
  await rejects(logIn(server, 'me@example.com', NEW, 'PC'), /Wrong email or password/, 'no such account');
} finally {
  await close2();
}
console.log('account.test: ok');
process.exit(0); // the server's timers would keep node alive
