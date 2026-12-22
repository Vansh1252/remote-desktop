// Accounts (docs/PROTOCOL.md §5.3): sign in on each PC, and your PCs connect to each other without a code.
// The connection server never sees the password or the account key. It checks `auth` (derived from the
// password) and keeps the account key wrapped under `wrap` (also derived, never sent).
// '.ts' extensions: account.test.ts runs this file directly in node.
import { hex, readCapped, unhex } from '../remote-session/rtc.ts';

const enc = new TextEncoder();
const ITERATIONS = 600_000; // OWASP's PBKDF2-SHA256 figure: a leaked server DB costs this much per guess
const TIMEOUT_MS = 15_000;
const MAX_REPLY = 64 * 1024;
export const MIN_ACCOUNT_PASSWORD = 12;

/** The server compares emails the same way: case and surrounding spaces don't matter. */
export const normEmail = (s: string) => s.trim().toLowerCase();

/** `auth` goes to the server; `wrap` never leaves this PC. Both from PBKDF2(password, email). */
export async function deriveLogin(email: string, password: string): Promise<{ auth: string; wrap: Uint8Array }> {
  // NFC: the same password typed on another keyboard/IME must give the same bytes.
  const base = await crypto.subtle.importKey('raw', enc.encode(password.normalize('NFC')), 'PBKDF2', false, ['deriveBits']);
  const salt = enc.encode(`remotedesk-account|${normEmail(email)}`);
  const master = await crypto.subtle.deriveBits({ name: 'PBKDF2', hash: 'SHA-256', salt, iterations: ITERATIONS }, base, 256);
  const mk = await crypto.subtle.importKey('raw', master, { name: 'HMAC', hash: 'SHA-256' }, false, ['sign']);
  const sub = async (label: string) => new Uint8Array(await crypto.subtle.sign('HMAC', mk, enc.encode(label)));
  return { auth: hex(await sub('rd-account|auth')), wrap: await sub('rd-account|wrap') };
}

const aes = (k: Uint8Array, use: KeyUsage) => crypto.subtle.importKey('raw', k as BufferSource, 'AES-GCM', false, [use]);
// The email is bound in: a wrapped key copied into another account doesn't open there.
const gcm = (iv: Uint8Array, email: string) => ({ name: 'AES-GCM', iv: iv as BufferSource, additionalData: enc.encode(`rd-account|${normEmail(email)}`) });

/** IV ‖ AES-256-GCM(key), hex: what the server stores. */
export async function wrapKey(wrap: Uint8Array, key: Uint8Array, email: string): Promise<string> {
  const iv = crypto.getRandomValues(new Uint8Array(12));
  return hex(iv) + hex(await crypto.subtle.encrypt(gcm(iv, email), await aes(wrap, 'encrypt'), key as BufferSource));
}

/** The account key as 64 hex digits; throws if `wrapped` was changed or `wrap` is wrong. */
export async function unwrapKey(wrap: Uint8Array, wrapped: string, email: string): Promise<string> {
  if (!/^(?:[0-9a-f]{2}){40,128}$/.test(wrapped)) throw new Error('bad wrapped key');
  const b = unhex(wrapped);
  const key = new Uint8Array(await crypto.subtle.decrypt(gcm(b.slice(0, 12), email), await aes(wrap, 'decrypt'), b.slice(12)));
  if (key.length !== 32) throw new Error('bad account key');
  return hex(key);
}

// ---- server calls ----

export type Login = { token: string; key: string }; // key: 64 hex digits
export type MyDevice = { id: string; name: string; online: boolean };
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

/** New account: a fresh random account key, wrapped under the password. */
export async function signUp(server: string, email: string, password: string): Promise<Login> {
  if (password.length < MIN_ACCOUNT_PASSWORD) throw new AccountError(`Use at least ${MIN_ACCOUNT_PASSWORD} characters.`);
  const key = crypto.getRandomValues(new Uint8Array(32));
  const { auth, wrap } = await deriveLogin(email, password);
  const r = await call(server, 'POST', '/account/signup', { body: { email: normEmail(email), auth, wrapped: await wrapKey(wrap, key, email) } });
  if (r.status === 409) throw new AccountError('An account with this email already exists. Log in instead.');
  if (r.status === 400) throw new AccountError("That doesn't look like an email address.");
  const v = r.json();
  if (r.status !== 200 || !isRec(v) || typeof v.token !== 'string') throw bad();
  return { token: v.token, key: hex(key) };
}

export async function logIn(server: string, email: string, password: string): Promise<Login> {
  const { auth, wrap } = await deriveLogin(email, password);
  const r = await call(server, 'POST', '/account/login', { body: { email: normEmail(email), auth } });
  if (r.status === 401 || r.status === 400) throw new AccountError('Wrong email or password.');
  const v = r.json();
  if (r.status !== 200 || !isRec(v) || typeof v.token !== 'string' || typeof v.wrapped !== 'string') throw bad();
  // The server can't forge this: only the password opens it.
  const key = await unwrapKey(wrap, v.wrapped, email).catch(() => { throw new AccountError("The account key from the server doesn't open with this password."); });
  return { token: v.token, key };
}

/** Best effort: signing out here never waits on (or fails because of) the server. */
export const logOut = (server: string, token: string) => call(server, 'POST', '/account/logout', { token }).then(() => {}, () => {});

const ID_RE = /^[1-9]\d{8}$/;
export async function myDevices(server: string, token: string): Promise<MyDevice[]> {
  const r = await call(server, 'GET', '/account/devices', { token });
  const v = r.json();
  if (r.status !== 200 || !isRec(v) || !Array.isArray(v.devices)) throw bad();
  // Untrusted input: keep only well-formed entries.
  return v.devices.filter((d): d is MyDevice => isRec(d) && typeof d.id === 'string' && ID_RE.test(d.id)
    && typeof d.name === 'string' && typeof d.online === 'boolean')
    .map(d => ({ id: d.id, name: d.name.slice(0, 64), online: d.online }));
}

export async function removeDevice(server: string, token: string, id: string): Promise<void> {
  const r = await call(server, 'DELETE', `/account/devices/${id}`, { token });
  if (r.status !== 204 && r.status !== 404) throw bad();
}
