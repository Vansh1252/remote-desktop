// Accounts (docs/PROTOCOL.md §5.3): sign in on each PC, and your PCs connect to each other without a code.
// The password gives two things: `auth` (the server checks it) and the account key (Ed25519, never sent). The
// account key certifies each PC's own device key at login, and signs the list of revoked device keys: only
// someone who types the password can add a PC or lock one out. The server never sees the password.
// '.ts' extensions: account.test.ts runs this file directly in node.
import { ed25519 } from '@noble/curves/ed25519.js';
import { certMsg, hex, readCapped, unhex } from '../remote-session/rtc.ts';

const enc = new TextEncoder();
const ITERATIONS = 600_000; // OWASP's PBKDF2-SHA256 figure: a leaked server DB costs this much per guess
const TIMEOUT_MS = 15_000;
const MAX_REPLY = 256 * 1024; // the device list: up to 500 revoked keys, 100 logged-in PCs, and the sharing ones
export const MIN_ACCOUNT_PASSWORD = 12;

/** The server compares emails the same way: case and surrounding spaces don't matter. */
export const normEmail = (s: string) => s.trim().toLowerCase();

/** `auth` goes to the server; `signSeed` (the account key) never leaves this PC. Both from PBKDF2(password, email). */
export async function deriveLogin(email: string, password: string): Promise<{ auth: string; signSeed: Uint8Array }> {
  // NFC: the same password typed on another keyboard/IME must give the same bytes.
  const base = await crypto.subtle.importKey('raw', enc.encode(password.normalize('NFC')), 'PBKDF2', false, ['deriveBits']);
  const salt = enc.encode(`remotedesk-account|${normEmail(email)}`);
  const master = await crypto.subtle.deriveBits({ name: 'PBKDF2', hash: 'SHA-256', salt, iterations: ITERATIONS }, base, 256);
  const mk = await crypto.subtle.importKey('raw', master, { name: 'HMAC', hash: 'SHA-256' }, false, ['sign']);
  const sub = async (label: string) => new Uint8Array(await crypto.subtle.sign('HMAC', mk, enc.encode(label)));
  return { auth: hex(await sub('rd-account|auth')), signSeed: await sub('rd-account|sign') };
}

/** The account's public key (hex): every PC keeps it to check certificates and revoked lists with. */
export const accountPubOf = (signSeed: Uint8Array) => hex(ed25519.getPublicKey(signSeed));

/** A fresh device key for this PC, certified by the account key. Its seed stays on this PC (sealed). */
function newDevice(signSeed: Uint8Array) {
  const seed = crypto.getRandomValues(new Uint8Array(32)), device = hex(ed25519.getPublicKey(seed));
  return { deviceSeed: hex(seed), device, cert: hex(ed25519.sign(enc.encode(certMsg(device)), signSeed)) };
}

/** The account's revoked device keys, as its account key signed them (v counts up with each change). */
export type Revoked = { v: number; revoked: string[]; sig: string };
const HEX32 = /^[0-9a-f]{64}$/;
export const MAX_REVOKED = 500; // host/src/auth.rs MAX_REVOKED
const revokedMsg = (v: number, revoked: string[]) => `rd-account|revoked|${v}|${revoked.join(',')}`;

/** `r` is a revoked list signed by `accountPub`: keys unique and sorted (one message to sign). Untrusted input. */
export function revokedOk(accountPub: string, r: unknown): r is Revoked {
  if (!isRec(r) || !Number.isSafeInteger(r.v) || (r.v as number) < 1 || typeof r.sig !== 'string' || !/^[0-9a-f]{128}$/.test(r.sig)) return false;
  const list = r.revoked;
  if (!Array.isArray(list) || list.length > MAX_REVOKED) return false;
  if (!list.every((k, i) => typeof k === 'string' && HEX32.test(k) && (i === 0 || k > list[i - 1]))) return false;
  try {
    return ed25519.verify(unhex(r.sig), enc.encode(revokedMsg(r.v as number, list)), unhex(accountPub));
  } catch {
    return false;
  }
}

/** The next list: `cur` plus `device`, signed. Needs the account key, so the password. */
export function revokeNext(signSeed: Uint8Array, cur: Revoked | null, device: string): Revoked {
  const v = (cur?.v ?? 0) + 1, revoked = [...new Set([...(cur?.revoked ?? []), device])].sort();
  return { v, revoked, sig: hex(ed25519.sign(enc.encode(revokedMsg(v, revoked)), signSeed)) };
}

// ---- server calls ----

/** A login, in the clear: `deviceSeed` (and `token`) get sealed before they're stored. */
export type Login = { token: string; accountPub: string; deviceSeed: string; cert: string; revoked: Revoked | null };
/** `device`: the device key it logged in with (null: logged in before device keys existed). */
export type MyDevice = { id: string; name: string; online: boolean; device: string | null };
/** Another PC that logged in (`since`: unix ms) but isn't a MyDevice: it never shared, or it logged out. Its key still opens our PCs. */
export type MyKey = { device: string; name: string; since: number; signedIn: boolean };
/** `signedOut`: the server no longer knows this login (logged out elsewhere, or a different server). */
export class AccountError extends Error {
  signedOut: boolean;
  constructor(msg: string, signedOut = false) { super(msg); this.signedOut = signedOut; }
}

async function call(server: string, method: string, path: string, opts: { token?: string; body?: object } = {}) {
  let r: Response, text: string;
  try {
    r = await fetch(server + path, {
      method,
      headers: { ...(opts.body && { 'Content-Type': 'application/json' }), ...(opts.token && { Authorization: `Bearer ${opts.token}` }) },
      body: opts.body && JSON.stringify(opts.body),
      signal: AbortSignal.timeout(TIMEOUT_MS),
    });
    text = await readCapped(r, MAX_REPLY);
  } catch {
    throw new AccountError("Couldn't reach the connection server. Check your internet connection and the server in Settings.");
  }
  if (r.status === 429) throw new AccountError('Too many attempts. Wait a minute and try again.');
  if (r.status === 401 && opts.token) throw new AccountError('You were signed out on the connection server. Log in again.', true);
  return { status: r.status, json: () => { try { return JSON.parse(text) as unknown; } catch { return null; } } };
}

const bad = () => new AccountError('The connection server sent a reply this version of RemoteDesk does not understand.');
const isRec = (v: unknown): v is Record<string, unknown> => !!v && typeof v === 'object' && !Array.isArray(v);

/** New account. This PC is its first, certified right away. `name`: this PC's, for the account's device list. */
export async function signUp(server: string, email: string, password: string, name: string): Promise<Login> {
  if (password.length < MIN_ACCOUNT_PASSWORD) throw new AccountError(`Use at least ${MIN_ACCOUNT_PASSWORD} characters.`);
  const { auth, signSeed } = await deriveLogin(email, password);
  const accountPub = accountPubOf(signSeed), d = newDevice(signSeed);
  const r = await call(server, 'POST', '/account/signup', { body: { email: normEmail(email), auth, pub: accountPub, device: d.device, name } });
  if (r.status === 409) throw new AccountError('An account with this email already exists. Log in instead.');
  if (r.status === 400) throw new AccountError("That doesn't look like an email address.");
  const v = r.json();
  if (r.status !== 200 || !isRec(v) || typeof v.token !== 'string') throw bad();
  return { token: v.token, accountPub, deviceSeed: d.deviceSeed, cert: d.cert, revoked: null };
}

/** Log in: this PC gets a new device key, certified here (the account key never leaves this PC). */
export async function logIn(server: string, email: string, password: string, name: string): Promise<Login> {
  const { auth, signSeed } = await deriveLogin(email, password);
  const accountPub = accountPubOf(signSeed), d = newDevice(signSeed);
  const r = await call(server, 'POST', '/account/login', { body: { email: normEmail(email), auth, pub: accountPub, device: d.device, name } });
  if (r.status === 401 || r.status === 400) throw new AccountError('Wrong email or password.');
  const v = r.json();
  // The server can't forge a revoked list: only the password's key signs one.
  if (r.status !== 200 || !isRec(v) || typeof v.token !== 'string' || !(v.revoked === null || revokedOk(accountPub, v.revoked))) throw bad();
  return { token: v.token, accountPub, deviceSeed: d.deviceSeed, cert: d.cert, revoked: v.revoked };
}

/**
 * New password, so a new account key: it certifies only this PC, whose new login this returns. The server ends every
 * other login; those PCs log in again. Throws "Wrong password." if `old` is wrong.
 */
export async function changePassword(server: string, email: string, old: string, next: string, name: string): Promise<Login> {
  if (next.length < MIN_ACCOUNT_PASSWORD) throw new AccountError(`Use at least ${MIN_ACCOUNT_PASSWORD} characters.`);
  const [cur, { auth, signSeed }] = await Promise.all([deriveLogin(email, old), deriveLogin(email, next)]);
  const accountPub = accountPubOf(signSeed), d = newDevice(signSeed);
  const r = await call(server, 'POST', '/account/password',
    { body: { email: normEmail(email), auth: cur.auth, new_auth: auth, pub: accountPub, device: d.device, name } });
  if (r.status === 401) throw new AccountError('Wrong password.');
  if (r.status === 409) throw new AccountError("That's already your password. Choose a different one.");
  if (r.status === 404) throw new AccountError('The connection server is too old for this. Update it first.');
  const v = r.json();
  if (r.status !== 200 || !isRec(v) || typeof v.token !== 'string') throw bad();
  return { token: v.token, accountPub, deviceSeed: d.deviceSeed, cert: d.cert, revoked: null };
}

/** Deletes the account: every PC is logged out, and the email is free again. */
export async function deleteAccount(server: string, email: string, password: string): Promise<void> {
  const { auth } = await deriveLogin(email, password);
  const r = await call(server, 'POST', '/account/delete', { body: { email: normEmail(email), auth } });
  if (r.status === 401) throw new AccountError('Wrong password.');
  if (r.status === 404) throw new AccountError('The connection server is too old for this. Update it first.');
  if (r.status !== 204) throw bad();
}

/** Best effort: signing out here never waits on (or fails because of) the server. */
export const logOut = (server: string, token: string) => call(server, 'POST', '/account/logout', { token }).then(() => {}, () => {});

const ID_RE = /^[1-9]\d{8}$/;
/** The account's PCs, its other logged-in PCs (`keys`), and its revoked list if the account key signed it (checked against `accountPub`). */
export async function myDevices(server: string, token: string, accountPub: string): Promise<{ devices: MyDevice[]; keys: MyKey[]; revoked: Revoked | null }> {
  const r = await call(server, 'GET', '/account/devices', { token });
  const v = r.json();
  if (r.status !== 200 || !isRec(v) || !Array.isArray(v.devices) || !(v.revoked === null || revokedOk(accountPub, v.revoked))) throw bad();
  // Untrusted input: keep only well-formed entries.
  const devices = v.devices.filter((d): d is MyDevice => isRec(d) && typeof d.id === 'string' && ID_RE.test(d.id)
    && typeof d.name === 'string' && typeof d.online === 'boolean' && (d.device === null || (typeof d.device === 'string' && HEX32.test(d.device))))
    .map(d => ({ id: d.id, name: d.name.slice(0, 64), online: d.online, device: d.device }));
  // An older server sends no `keys`.
  const keys = (Array.isArray(v.keys) ? v.keys : []).filter((k): k is MyKey => isRec(k) && typeof k.device === 'string' && HEX32.test(k.device)
    && typeof k.name === 'string' && Number.isSafeInteger(k.since) && typeof k.signedIn === 'boolean')
    .map(k => ({ device: k.device, name: k.name.slice(0, 64), since: k.since, signedIn: k.signedIn }));
  return { devices, keys, revoked: v.revoked };
}

/** Publishes a newer revoked list (revokeNext): the server ends those PCs' logins and tells hosts. */
export async function revokeDevices(server: string, token: string, list: Revoked): Promise<void> {
  const r = await call(server, 'POST', '/account/revoke', { token, body: list });
  if (r.status === 409) throw new AccountError('Your devices changed on another PC meanwhile. Try again.');
  if (r.status !== 204) throw bad();
}

/** For a PC that logged in before device keys: takes it off the list (it has no key to revoke). */
export async function removeDevice(server: string, token: string, id: string): Promise<void> {
  const r = await call(server, 'DELETE', `/account/devices/${id}`, { token });
  if (r.status !== 204 && r.status !== 404) throw bad();
}
