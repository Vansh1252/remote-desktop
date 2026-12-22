// SQLite store: device IDs + key hashes, accounts, login sessions. Schema migrations run on open.
import { mkdirSync } from 'node:fs';
import { dirname } from 'node:path';
import { createHash, randomBytes, randomInt, timingSafeEqual } from 'node:crypto';
import { DatabaseSync } from 'node:sqlite';

const SESSIONS_PER_ACCOUNT = 50; // logins kept per account; the oldest is dropped past this
const SQLITE_CONSTRAINT_PRIMARYKEY = 1555;
const SQLITE_CONSTRAINT_UNIQUE = 2067;

const sha256 = (s) => createHash('sha256').update(s).digest();

const DAY_MS = 86_400_000;

export function openDb(path) {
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
  // Accounts, added later: a device row may belong to one (account, name: what the account's device list shows).
  db.exec(`CREATE TABLE IF NOT EXISTS accounts (id INTEGER PRIMARY KEY, email TEXT NOT NULL UNIQUE,
    auth_hash TEXT NOT NULL, wrapped TEXT NOT NULL, created_at INTEGER NOT NULL)`);
  db.exec(`CREATE TABLE IF NOT EXISTS sessions (hash TEXT PRIMARY KEY, account INTEGER NOT NULL REFERENCES accounts(id),
    last_seen INTEGER NOT NULL)`);
  db.exec('CREATE INDEX IF NOT EXISTS sessions_account ON sessions(account)');
  // Revocation, added later (PROTOCOL §5.3): the account's public key (it signs the revoked list), the list
  // as signed (JSON {v, revoked, sig}), and each login's device public key (what a revocation names).
  // `wrapped` (the old shared account key) is no longer written: new rows store ''.
  for (const [table, col] of [['accounts', 'pub'], ['accounts', 'revoked'], ['sessions', 'device']]) {
    if (!db.prepare(`PRAGMA table_info(${table})`).all().some((c) => c.name === col)) db.exec(`ALTER TABLE ${table} ADD COLUMN ${col} TEXT`);
  }
  // One column at a time: a crash between two ALTERs still migrates the rest on the next start.
  for (const [col, type] of [['account', 'INTEGER'], ['name', 'TEXT'], ['session', 'TEXT']]) { // session: the login that linked it
    if (!db.prepare('PRAGMA table_info(devices)').all().some((c) => c.name === col)) db.exec(`ALTER TABLE devices ADD COLUMN ${col} ${type}`);
  }
  db.exec('CREATE INDEX IF NOT EXISTS devices_account ON devices(account)');
  const get = db.prepare('SELECT key_hash FROM devices WHERE id = ?');
  const insert = db.prepare('INSERT INTO devices (id, key_hash, created_at, last_seen) VALUES (?, ?, ?, ?)');
  // At most one write per ID per day: a reconnect wave after a restart stays (almost) read-only.
  const seen = db.prepare('UPDATE devices SET last_seen = ? WHERE id = ? AND last_seen < ?');
  const stale = db.prepare('SELECT id FROM devices WHERE last_seen < ?');
  const del = db.prepare('DELETE FROM devices WHERE id = ?');
  const acctInsert = db.prepare("INSERT INTO accounts (email, auth_hash, wrapped, pub, created_at) VALUES (?, ?, '', ?, ?)");
  const acctGet = db.prepare('SELECT id, auth_hash, pub, revoked FROM accounts WHERE email = ?');
  const acctById = db.prepare('SELECT pub, revoked FROM accounts WHERE id = ?');
  const acctSetPub = db.prepare('UPDATE accounts SET pub = ? WHERE id = ? AND pub IS NULL');
  const acctSetRevoked = db.prepare('UPDATE accounts SET revoked = ? WHERE id = ?');
  const revokedOfDevice = db.prepare('SELECT a.revoked FROM devices d JOIN accounts a ON a.id = d.account WHERE d.id = ?');
  const sessInsert = db.prepare('INSERT INTO sessions (hash, account, last_seen, device) VALUES (?, ?, ?, ?)');
  const sessOfDevice = db.prepare('SELECT hash FROM sessions WHERE account = ? AND device = ?');
  const sessGet = db.prepare('SELECT account, last_seen FROM sessions WHERE hash = ?');
  const sessSeen = db.prepare('UPDATE sessions SET last_seen = ? WHERE hash = ?');
  const sessDel = db.prepare('DELETE FROM sessions WHERE hash = ?');
  const sessTrim = db.prepare(`DELETE FROM sessions WHERE account = ?1 AND hash NOT IN
    (SELECT hash FROM sessions WHERE account = ?1 ORDER BY last_seen DESC, rowid DESC LIMIT ?2)`);
  const sessStale = db.prepare('DELETE FROM sessions WHERE last_seen < ?');
  // Written only when it changed: a reconnect wave after a restart stays read-only.
  const link = db.prepare(`UPDATE devices SET account = ?1, name = ?2, session = ?3 WHERE id = ?4
    AND (account IS NOT ?1 OR name IS NOT ?2 OR session IS NOT ?3)`);
  const unlinkSession = db.prepare('UPDATE devices SET account = NULL, name = NULL, session = NULL WHERE session = ?');
  const owned = db.prepare(`SELECT d.id, d.name, s.device FROM devices d LEFT JOIN sessions s ON s.hash = d.session
    WHERE d.account = ? ORDER BY d.name, d.id`);
  const linkedBy = db.prepare('SELECT session FROM devices WHERE id = ? AND account = ?');
  /** Ends a login, and takes the PC it linked out of the account (it may not be sharing to re-register). */
  const endSession = (hash) => {
    unlinkSession.run(hash);
    sessDel.run(hash);
  };
  /** New login session for `account` from device key `device`: the token goes to the app, only its hash is stored. */
  const newSession = (account, device) => {
    const token = randomBytes(32).toString('base64url');
    sessInsert.run(sha256(token).toString('hex'), account, Date.now(), device);
    sessTrim.run(account, SESSIONS_PER_ACCOUNT);
    return token;
  };
  return {
    close: () => db.close(),
    /** New account with public key `pub`; its first login token (for device key `device`), or null if the email is taken. */
    signup(email, auth, pub, device) {
      try {
        const { lastInsertRowid } = acctInsert.run(email, sha256(auth).toString('hex'), pub, Date.now());
        return newSession(Number(lastInsertRowid), device);
      } catch (e) {
        if (e.errcode === SQLITE_CONSTRAINT_UNIQUE) return null;
        throw e;
      }
    },
    /**
     * `{ token, revoked }` if `auth` is right for `email`, else null (unknown email and wrong auth alike).
     * `pub`: the account key the app derived. Kept for accounts from before it existed; the app checks
     * `revoked` against its own, so a wrong one stored here can't fool it.
     */
    login(email, auth, pub, device) {
      const row = acctGet.get(email);
      // Hashed either way, so an unknown email takes as long as a wrong password.
      const ok = timingSafeEqual(sha256(auth), Buffer.from(row?.auth_hash ?? '00'.repeat(32), 'hex'));
      if (!row || !ok) return null;
      if (!row.pub) acctSetPub.run(pub, row.id);
      return { token: newSession(row.id, device), revoked: row.revoked ? JSON.parse(row.revoked) : null };
    },
    /** The account's public key and signed revoked list (null = none yet). */
    keys(account) {
      const row = acctById.get(account);
      return { pub: row?.pub ?? null, revoked: row?.revoked ? JSON.parse(row.revoked) : null };
    },
    /**
     * Stores `list` ({v, revoked, sig}, signature already checked) if newer than the stored one, and
     * ends every login of a now-revoked device key (which unlinks its PCs). False if not newer.
     */
    revoke(account, list) {
      db.exec('BEGIN');
      try {
        const cur = acctById.get(account)?.revoked;
        if (cur && list.v <= JSON.parse(cur).v) {
          db.exec('ROLLBACK');
          return false;
        }
        acctSetRevoked.run(JSON.stringify(list), account);
        for (const device of list.revoked) for (const { hash } of sessOfDevice.all(account, device)) endSession(hash);
        db.exec('COMMIT');
        return true;
      } catch (e) {
        db.exec('ROLLBACK');
        throw e;
      }
    },
    /** The device keys revoked by the account device `id` belongs to (empty if none). */
    revokedFor(id) {
      const row = revokedOfDevice.get(id);
      return new Set(row?.revoked ? JSON.parse(row.revoked).revoked : []);
    },
    /** `{ account, hash }` of a login token, or null. */
    session(token) {
      const hash = sha256(token).toString('hex');
      const row = sessGet.get(hash);
      if (!row) return null;
      if (row.last_seen < Date.now() - DAY_MS) try { sessSeen.run(Date.now(), hash); } catch {}
      return { account: row.account, hash };
    },
    logout(token) {
      endSession(sha256(token).toString('hex'));
    },
    /** Device `id` belongs to the account of login `sess` (null = to none) and is listed as `name`. */
    link: (id, sess, name) => link.run(sess?.account ?? null, sess ? name : null, sess?.hash ?? null, id),
    devices: (account) => owned.all(account),
    /** Takes `id` out of the account and ends the login that linked it, so it can't link itself back. */
    unlink(account, id) {
      const row = linkedBy.get(id, account);
      if (!row) return false;
      // A device that registered before its session column existed has none: unlink it by ID.
      if (row.session) endSession(row.session);
      link.run(null, null, null, id);
      return true;
    },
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
        sessStale.run(Date.now() - ttlDays * DAY_MS);
        db.exec('COMMIT');
      } catch (e) {
        db.exec('ROLLBACK');
        throw e;
      }
    },
  };
}
