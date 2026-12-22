// Rate limiting: in-memory fixed-window counters keyed per IP (prefix) or device ID.

/**
 * Rate-limit key: IPv4 as is, IPv6 by prefix (/64 by default). One subscriber gets at least a /64
 * (often a /56 or /48), so keying on the full address would hand an attacker billions of buckets.
 */
export function ipKey(ip, hextets = 4) {
  if (!ip.includes(':')) return ip;
  const [head, tail = ''] = ip.split('%')[0].split('::');
  const h = head ? head.split(':') : [];
  const t = tail ? tail.split(':') : [];
  const all = [...h, ...Array(Math.max(0, 8 - h.length - t.length)).fill('0'), ...t];
  return all.slice(0, hextets).map((x) => parseInt(x, 16).toString(16)).join(':') + `::/${hextets * 16}`;
}

/** Fixed-window counter per key (an ipKey, or a device ID). */
export function limiter(max, windowMs = 60_000) {
  const hits = new Map(); // key -> { n, reset }
  return {
    allow(ip, now = Date.now()) {
      let e = hits.get(ip);
      if (!e || now >= e.reset) hits.set(ip, (e = { n: 0, reset: now + windowMs }));
      return ++e.n <= max;
    },
    /** Already used up, without counting this call. */
    over(ip, now = Date.now()) {
      const e = hits.get(ip);
      return !!e && now < e.reset && e.n >= max;
    },
    prune(now = Date.now()) {
      for (const [ip, e] of hits) if (now >= e.reset) hits.delete(ip);
    },
  };
}
