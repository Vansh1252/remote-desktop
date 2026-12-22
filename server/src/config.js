// Server settings from the environment (see .env.example).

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
