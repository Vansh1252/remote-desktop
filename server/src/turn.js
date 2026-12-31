// ICE servers handed to viewers (GET /ice) and hosts (with each offer): STUN, plus TURN credentials.
import { createHmac } from 'node:crypto';
import { ipKey } from './limits.js';

// Not shorter: coturn ends a relayed session when its credential expires, and remote sessions run
// for hours. Anyone can fetch fresh credentials, so a short TTL wouldn't stop relay abuse anyway;
// coturn's quotas (deploy/docker-compose.yml) are what bound it.
const TURN_TTL_S = 24 * 3600;

/**
 * coturn `use-auth-secret` (TURN REST API): the TURN server recomputes the HMAC, so no shared state.
 * `ip`: who gets the credential. coturn counts --user-quota by the username after the colon, so that part
 * must differ per client, and be the same each time one client asks. Hashed: coturn logs it.
 */
export function iceServers(cfg, ip) {
  const out = [];
  if (cfg.stunUrls.length) out.push({ urls: cfg.stunUrls });
  if (cfg.turnUrls.length && cfg.turnSecret) {
    // /48 for IPv6: one customer commonly holds a whole /48.
    const client = createHmac('sha256', cfg.turnSecret).update(`turn-user|${ipKey(ip, 3)}`).digest('hex').slice(0, 16);
    const username = `${Math.floor(Date.now() / 1000) + TURN_TTL_S}:${client}`;
    const credential = createHmac('sha1', cfg.turnSecret).update(username).digest('base64');
    out.push({ urls: cfg.turnUrls, username, credential });
  }
  return out;
}
