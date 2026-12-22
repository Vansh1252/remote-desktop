// /account/* routes (PROTOCOL §5.3): signup, login, logout, the account's device list.
import { HttpError, readBody, reply } from './http.js';
import { ipKey, limiter } from './limits.js';

const DEVICE_PATH_RE = /^\/account\/devices\/([^/]+)$/;
// Accounts (PROTOCOL §5.3). The app derives `auth` and `wrapped` from the password; we never see the
// password or the account key, only check `auth` and hand `wrapped` back.
const EMAIL_RE = /^[^\s@]+@[^\s@]+$/;
const AUTH_RE = /^[0-9a-f]{64}$/;
const WRAPPED_RE = /^(?:[0-9a-f]{2}){40,128}$/; // 12-byte IV + 32-byte key + 16-byte tag = 60 bytes today
const MAX_EMAIL = 254;
const LOGIN_FAILS_PER_EMAIL = 10; // wrong passwords per account per minute, per IP
// From all IPs together: high, so one attacker can't lock the owner out, yet distributed guessing stays slow.
const LOGIN_FAILS_PER_EMAIL_ALL = 100;

/** Account emails compare case-insensitively; the app salts with the same normalized form. */
export const normEmail = (s) => s.trim().toLowerCase();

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
  const loginFails = limiter(LOGIN_FAILS_PER_EMAIL); // wrong passwords per (email, IP)
  const loginFailsAll = limiter(LOGIN_FAILS_PER_EMAIL_ALL); // wrong passwords per email
  const signupLimit = limiter(10, 3600_000); // new accounts per IP (/48) per hour

  /** The account of the request's `Authorization: Bearer <token>`, or a 401. */
  const signedIn = (req) => {
    const m = /^Bearer ([A-Za-z0-9_-]{1,256})$/.exec(req.headers.authorization ?? '');
    const sess = m && db.session(m[1]);
    if (!sess) throw new HttpError(401, 'signed out');
    return sess;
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
      if (!EMAIL_RE.test(e) || !AUTH_RE.test(b.auth) || !WRAPPED_RE.test(b.wrapped)) return reply(res, 400, 'bad request');
      if (!signupLimit.allow(ipKey(clientIp(req), 3))) return reply(res, 429, 'too many attempts');
      const token = db.signup(e, b.auth, b.wrapped);
      return token ? json(res, 200, { token }) : reply(res, 409, 'account exists');
    }
    if (req.method === 'POST' && path === '/account/login') {
      const b = await readJson(req);
      const e = email(b.email);
      if (!EMAIL_RE.test(e) || !AUTH_RE.test(b.auth)) return reply(res, 400, 'bad request');
      const pair = `${e}|${ipKey(ip)}`;
      if (!loginLimit.allow(ip) || loginFails.over(pair) || loginFailsAll.over(e)) return reply(res, 429, 'too many attempts');
      const ok = db.login(e, b.auth);
      if (!ok) {
        loginFails.allow(pair);
        loginFailsAll.allow(e);
        return reply(res, 401, 'wrong email or password');
      }
      return json(res, 200, ok);
    }
    if (req.method === 'POST' && path === '/account/logout') {
      const m = /^Bearer (.{1,256})$/.exec(req.headers.authorization ?? '');
      if (m) db.logout(m[1]);
      return reply(res, 204, '');
    }
    if (req.method === 'GET' && path === '/account/devices') {
      const { account } = signedIn(req);
      const devices = db.devices(account).map(({ id, name }) => ({ id, name: name ?? '', online: online.has(id) }));
      return json(res, 200, { devices });
    }
    if (req.method === 'DELETE' && dev) {
      const { account } = signedIn(req);
      return db.unlink(account, dev[1]) ? reply(res, 204, '') : reply(res, 404, 'not found');
    }
    reply(res, 404, 'not found');
  }

  return { account, limiters: [accountLimit, loginLimit, loginFails, loginFailsAll, signupLimit] };
}
