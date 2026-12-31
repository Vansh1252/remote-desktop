// /account/* routes (PROTOCOL §5.3): signup, login, logout, password change, deletion, the account's device list, revocation.
import { createPublicKey, verify } from 'node:crypto';
import { HttpError, readBody, reply } from './http.js';
import { ipKey, limiter } from './limits.js';

const DEVICE_PATH_RE = /^\/account\/devices\/([^/]+)$/;
// Accounts (PROTOCOL §5.3). The app derives `auth` and the account's public key from the password; we never
// see the password, check only `auth`, and store the public key to check revocation lists with.
const EMAIL_RE = /^[^\s@]+@[^\s@]+$/;
const HEX32_RE = /^[0-9a-f]{64}$/; // auth, and Ed25519 public keys
const SIG_RE = /^[0-9a-f]{128}$/;
const MAX_EMAIL = 254;
const MAX_REVOKED = 500; // the engine's auth::MAX_REVOKED
const MAX_DEVICE_NAME = 64;
// shortcut: the list shows only the newest 100 keys, so the app's reply cap holds; locking some out shows older ones.
const MAX_KEYS = 100;
// Wrong passwords per account per minute, from all IPs together. Well above the per-IP login limit (10),
// so one attacker can't lock the owner out, yet guessing from many IPs stays slow.
const LOGIN_FAILS_PER_EMAIL = 100;

// Ed25519 public key (32 raw bytes, hex) as a KeyObject: the fixed SPKI header + the key.
const SPKI_ED25519 = Buffer.from('302a300506032b6570032100', 'hex');
const edKey = (hex) => createPublicKey({ key: Buffer.concat([SPKI_ED25519, Buffer.from(hex, 'hex')]), format: 'der', type: 'spki' });
/** What the account key signs to revoke device keys: version, then the keys in ascending order. */
export const revokedMsg = (v, revoked) => `rd-account|revoked|${v}|${revoked.join(',')}`;
/** A well-formed list `{v, revoked, sig}`: keys unique and sorted, so there is one message to sign. */
const listOk = (l) => Number.isSafeInteger(l?.v) && l.v > 0 && Array.isArray(l.revoked) && l.revoked.length <= MAX_REVOKED
  && l.revoked.every((r, i) => typeof r === 'string' && HEX32_RE.test(r) && (i === 0 || r > l.revoked[i - 1]))
  && typeof l.sig === 'string' && SIG_RE.test(l.sig);

/** Account emails compare case-insensitively; the app salts with the same normalized form. */
export const normEmail = (s) => s.trim().toLowerCase();

/** A PC's name as the device list shows it. */
export const deviceLabel = (s) => (typeof s === 'string' ? s.replace(/[\x00-\x1f\x7f]/g, '').trim().slice(0, MAX_DEVICE_NAME) : '');

const json = (res, status, v) => reply(res, status, JSON.stringify(v), 'application/json');
/** The request's JSON object body, or a 400. */
const readJson = async (req) => {
  let v;
  try {
    v = JSON.parse(await readBody(req));
  } catch (e) {
    if (e instanceof HttpError) throw e;
  }
  if (typeof v !== 'object' || v === null || Array.isArray(v)) throw new HttpError(400, 'bad request');
  return v;
};
const email = (v) => (typeof v === 'string' && v.length <= MAX_EMAIL ? normEmail(v) : '');

/** `online`: device ID -> host socket, for the device list's online flag. */
export function createAccounts({ db, online, clientIp }) {
  // Every /account request, per IP. High: an office NAT hides many PCs, each polling its device list.
  const accountLimit = limiter(600);
  const loginLimit = limiter(10); // login attempts per IP
  const loginFails = limiter(LOGIN_FAILS_PER_EMAIL); // wrong passwords per email
  const signupLimit = limiter(10, 3600_000); // new accounts per IP (/48) per hour

  /** The account of the request's `Authorization: Bearer <token>`, or a 401. */
  const signedIn = (req) => {
    const m = /^Bearer ([A-Za-z0-9_-]{1,256})$/.exec(req.headers.authorization ?? '');
    const sess = m && db.session(m[1]);
    if (!sess) throw new HttpError(401, 'signed out');
    return sess;
  };

  /** Runs `check` (a db call that tests the password) within the guess limits. Falsy: the error reply is sent. */
  const withPassword = (res, ip, e, check) => {
    if (!loginLimit.allow(ip) || loginFails.over(e)) return void reply(res, 429, 'too many attempts');
    const ok = check();
    if (!ok) {
      loginFails.allow(e);
      reply(res, 401, 'wrong email or password');
    }
    return ok;
  };

  // PROTOCOL §5.3. Every route is rate-limited per IP first; login also per email, so a botnet can't
  // spread its guesses at one password across many addresses.
  async function account(req, res, path) {
    const ip = ipKey(clientIp(req));
    if (!accountLimit.allow(ip)) return reply(res, 429, 'too many attempts');
    const dev = path.match(DEVICE_PATH_RE);
    if (req.method === 'POST' && path === '/account/signup') {
      const b = await readJson(req);
      const e = email(b.email);
      if (!EMAIL_RE.test(e) || ![b.auth, b.pub, b.device].every((x) => HEX32_RE.test(x))) return reply(res, 400, 'bad request');
      if (!signupLimit.allow(ipKey(clientIp(req), 3))) return reply(res, 429, 'too many attempts');
      const token = db.signup(e, b.auth, b.pub, b.device, deviceLabel(b.name));
      return token ? json(res, 200, { token }) : reply(res, 409, 'account exists');
    }
    if (req.method === 'POST' && path === '/account/login') {
      const b = await readJson(req);
      const e = email(b.email);
      if (!EMAIL_RE.test(e) || ![b.auth, b.pub, b.device].every((x) => HEX32_RE.test(x))) return reply(res, 400, 'bad request');
      const ok = withPassword(res, ip, e, () => db.login(e, b.auth, b.pub, b.device, deviceLabel(b.name)));
      return ok && json(res, 200, ok);
    }
    // These two take the password again, not a login token: a stolen PC's login must not be enough.
    if (req.method === 'POST' && path === '/account/password') {
      const b = await readJson(req);
      const e = email(b.email);
      if (!EMAIL_RE.test(e) || ![b.auth, b.new_auth, b.pub, b.device].every((x) => HEX32_RE.test(x))) return reply(res, 400, 'bad request');
      const next = { auth: b.new_auth, pub: b.pub, device: b.device, name: deviceLabel(b.name) };
      const ok = withPassword(res, ip, e, () => db.changePassword(e, b.auth, next));
      return ok && (ok.same ? reply(res, 409, 'same password') : json(res, 200, ok));
    }
    if (req.method === 'POST' && path === '/account/delete') {
      const b = await readJson(req);
      const e = email(b.email);
      if (!EMAIL_RE.test(e) || !HEX32_RE.test(b.auth)) return reply(res, 400, 'bad request');
      return withPassword(res, ip, e, () => db.deleteAccount(e, b.auth)) && reply(res, 204, '');
    }
    if (req.method === 'POST' && path === '/account/logout') {
      const m = /^Bearer (.{1,256})$/.exec(req.headers.authorization ?? '');
      if (m) db.logout(m[1]);
      return reply(res, 204, '');
    }
    if (req.method === 'GET' && path === '/account/devices') {
      const { account, device: own } = signedIn(req);
      const devices = db.devices(account).map(({ id, name, device }) =>
        ({ id, name: name ?? '', online: online.has(id), device: device ?? null }));
      const { revoked } = db.keys(account);
      // The other PCs that hold a key but aren't in `devices` (never shared, or logged out): they can be locked out too.
      const shown = new Set([own, ...devices.map((d) => d.device), ...(revoked?.revoked ?? [])]);
      const keys = db.deviceKeys(account).filter((k) => !shown.has(k.device)).slice(0, MAX_KEYS);
      return json(res, 200, { devices, keys, revoked });
    }
    if (req.method === 'POST' && path === '/account/revoke') {
      const { account } = signedIn(req);
      const list = await readJson(req);
      if (!listOk(list)) return reply(res, 400, 'bad request');
      // Only the password's key can sign this: a stolen PC's login can't lift its own revocation.
      const { pub } = db.keys(account);
      const signed = pub && verify(null, Buffer.from(revokedMsg(list.v, list.revoked)), edKey(pub), Buffer.from(list.sig, 'hex'));
      if (!signed) return reply(res, 403, 'bad signature');
      const kept = { v: list.v, revoked: list.revoked, sig: list.sig };
      return db.revoke(account, kept) ? reply(res, 204, '') : reply(res, 409, 'not newer');
    }
    if (req.method === 'DELETE' && dev) {
      const { account, device: own } = signedIn(req);
      const r = db.unlink(account, dev[1], own);
      return r === 'ok' ? reply(res, 204, '') : r === 'none' ? reply(res, 404, 'not found') : reply(res, 409, 'revoke it instead');
    }
    reply(res, 404, 'not found');
  }

  return { account, limiters: [accountLimit, loginLimit, loginFails, signupLimit] };
}
