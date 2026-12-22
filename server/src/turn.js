// ICE servers handed to viewers (GET /ice) and hosts (with each offer): STUN, plus TURN credentials.
import { createHmac } from 'node:crypto';

// Not shorter: coturn ends a relayed session when its credential expires, and remote sessions run
// for hours. Anyone can fetch fresh credentials, so a short TTL wouldn't stop relay abuse anyway;
// coturn's quotas (deploy/docker-compose.yml) are what bound it.
const TURN_TTL_S = 24 * 3600;

// coturn `use-auth-secret` (TURN REST API): the TURN server recomputes the HMAC, so no shared state.
export function iceServers(cfg) {
  const out = [];
  if (cfg.stunUrls.length) out.push({ urls: cfg.stunUrls });
  if (cfg.turnUrls.length && cfg.turnSecret) {
    const username = `${Math.floor(Date.now() / 1000) + TURN_TTL_S}:rd`;
    const credential = createHmac('sha1', cfg.turnSecret).update(username).digest('base64');
    out.push({ urls: cfg.turnUrls, username, credential });
  }
  return out;
}
