//! Checking secrets (docs/PROTOCOL.md §1.1, §1.2, §5.3): offer proofs, the password handshake, resume
//! tokens and the wrong-secret limiter. No I/O: `signal::handle_offer` decides with these.

use std::collections::HashMap;
use std::net::IpAddr;
use std::time::{Duration, Instant};

use curve25519_dalek::ristretto::{CompressedRistretto, RistrettoPoint};
use curve25519_dalek::scalar::Scalar;
use curve25519_dalek::traits::Identity;
use ring::{digest, hmac, pbkdf2};

pub(crate) const MAX_FAILS: u32 = 5;
/// Wrong secrets from all IPs together per LOCKOUT window before password logins pause (`Limiter`).
pub(crate) const GLOBAL_FAILS: u32 = 20;
pub(crate) const LOCKOUT: Duration = Duration::from_secs(60);
/// How long a resume token outlives its session, to cover an auto-reconnect after a network drop.
pub(crate) const RESUME_GRACE: Duration = Duration::from_secs(60);
/// Password handshakes waiting for their second request (`Pakes`), and how long each may wait.
pub(crate) const MAX_PAKES: usize = 64;
pub(crate) const PAKE_TTL: Duration = Duration::from_secs(60);

// ---- Proof of the secret (PROTOCOL.md §1.1) ----
// The viewer never sends the code/password: whoever relays the SDP (the LAN, the connection server)
// could read it, and could swap the DTLS fingerprints to sit in the middle. It sends
// HMAC(K, offer fingerprints + name) instead, and we answer with HMAC(K, both sides' fingerprints).
// Session code and resume tokens: K = PBKDF2(secret); they are random, so a recorded proof can't be
// guessed back. The password is human-chosen: its K comes from a PAKE (§1.2) instead. Mirrors rtc.ts.

pub(crate) fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

/// Lowercase or uppercase hex → bytes. None on an odd length or any other character.
pub(crate) fn unhex(h: &str) -> Option<Vec<u8>> {
    if !h.len().is_multiple_of(2) {
        return None;
    }
    (0..h.len()).step_by(2).map(|i| h.get(i..i + 2).and_then(|b| u8::from_str_radix(b, 16).ok())).collect()
}

/// K for a secret. ~100k HMACs: derive once per secret (start, new code, new resume token).
pub(crate) fn auth_key(secret: &str) -> hmac::Key {
    let mut k = [0u8; 32];
    let rounds = std::num::NonZeroU32::new(100_000).expect("non-zero");
    pbkdf2::derive(pbkdf2::PBKDF2_HMAC_SHA256, rounds, b"remotedesk-v3", secret.as_bytes(), &mut k);
    hmac::Key::new(hmac::HMAC_SHA256, &k)
}

/// Every `a=fingerprint` value, lowercased, sorted, deduped, '\n'-joined. "" = none.
pub(crate) fn fingerprints(sdp: &str) -> String {
    const P: &str = "a=fingerprint:";
    let mut v: Vec<String> = sdp
        .lines()
        .map(str::trim)
        .filter(|l| l.get(..P.len()).is_some_and(|p| p.eq_ignore_ascii_case(P)))
        .map(|l| l[P.len()..].trim().to_lowercase())
        .collect();
    v.sort();
    v.dedup();
    v.join("\n")
}

/// `tag` (hex, the token after its prefix) is HMAC(key, offer fingerprints + the name as sent). Constant-time.
pub(crate) fn proves(key: &hmac::Key, tag: &str, offer_fp: &str, name: &str) -> bool {
    let tag = Some(tag).filter(|h| h.len() == 64).and_then(unhex);
    tag.is_some_and(|t| hmac::verify(key, format!("rd3|offer|{offer_fp}|{name}").as_bytes(), &t).is_ok())
}

/// The proof key for account logins to device `id` (§5.3): HMAC(account key, "rd-account|device|" + id).
/// Every PC of an account shares the key, so binding the ID stops a server from sending a login meant
/// for one of them to another.
pub(crate) fn device_key(account_key: &[u8], id: &str) -> hmac::Key {
    let k = hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, account_key), format!("rd-account|device|{id}").as_bytes());
    hmac::Key::new(hmac::HMAC_SHA256, k.as_ref())
}

/// The answer's `mac`: we know the secret and saw these offer fingerprints.
pub(crate) fn answer_mac(key: &hmac::Key, offer_fp: &str, answer_sdp: &str) -> String {
    hex(hmac::sign(key, format!("rd3|answer|{offer_fp}|{}", fingerprints(answer_sdp)).as_bytes()).as_ref())
}

// ---- Password handshake (PROTOCOL.md §1.2): SPAKE2 over ristretto255 ----
// A MAC keyed by PBKDF2(password) lets whoever records it try passwords offline as fast as they can
// hash. With SPAKE2 the key comes from a Diffie-Hellman exchange blinded by the password, so a
// recording is useless and each guess costs a live attempt (counted by `Limiter`). Mirrors rtc.ts.

pub(crate) fn sha512(parts: &[&[u8]]) -> [u8; 64] {
    let mut c = digest::Context::new(&digest::SHA512);
    parts.iter().for_each(|p| c.update(p));
    c.finish().as_ref().try_into().expect("SHA-512 is 64 bytes")
}

/// SPAKE2's M and N: hashed onto the group, so nobody knows their discrete logs.
pub(crate) fn spake_m() -> RistrettoPoint {
    RistrettoPoint::from_uniform_bytes(&sha512(&[b"remotedesk spake2 M"]))
}

pub(crate) fn spake_n() -> RistrettoPoint {
    RistrettoPoint::from_uniform_bytes(&sha512(&[b"remotedesk spake2 N"]))
}

pub(crate) fn pw_scalar(password: &str) -> Scalar {
    Scalar::from_bytes_mod_order_wide(&sha512(&[b"rd4|pw|", password.as_bytes()]))
}

pub(crate) fn random_scalar() -> Scalar {
    Scalar::from_bytes_mod_order_wide(&rand::random())
}

/// The shared key both sides derive. Every field is 32 bytes, so plain concatenation is unambiguous.
pub(crate) fn pake_key(x: &[u8; 32], y: &[u8; 32], z: RistrettoPoint, w: &Scalar) -> [u8; 32] {
    if z == RistrettoPoint::identity() {
        return rand::random(); // only a peer who knows w can force this; give it a key nobody has
    }
    let mut c = digest::Context::new(&digest::SHA256);
    for p in [b"rd4|key|".as_slice(), x, y, z.compress().as_bytes(), w.as_bytes()] {
        c.update(p);
    }
    c.finish().as_ref().try_into().expect("SHA-256 is 32 bytes")
}

/// Our half for the viewer's `x_hex` (X = x·B + w·M): (Y, the key). None if X isn't a group element.
/// No password set: a random w, so the reply looks the same and every key just fails later.
pub(crate) fn pake_respond(password: Option<&str>, x_hex: &str, y: Scalar) -> Option<([u8; 32], [u8; 32])> {
    let xb: [u8; 32] = unhex(x_hex)?.try_into().ok()?;
    let x = CompressedRistretto(xb).decompress()?;
    let w = password.map_or_else(random_scalar, pw_scalar);
    let yb = (RistrettoPoint::mul_base(&y) + w * spake_n()).compress().to_bytes();
    Some((yb, pake_key(&xb, &yb, y * (x - w * spake_m()), &w)))
}

/// Handshakes between their two requests: (sid, key, started). Single-use; PAKE_TTL each; at most
/// MAX_PAKES, the oldest dropped first (a flood can only make a password login retry).
#[derive(Default)]
pub(crate) struct Pakes(pub(crate) Vec<(String, [u8; 32], Instant)>);

impl Pakes {
    pub(crate) fn add(&mut self, key: [u8; 32], now: Instant) -> String {
        self.0.retain(|(_, _, t)| now.duration_since(*t) < PAKE_TTL);
        if self.0.len() >= MAX_PAKES {
            self.0.remove(0);
        }
        let sid = format!("{:016x}", rand::random::<u64>());
        self.0.push((sid.clone(), key, now));
        sid
    }

    pub(crate) fn take(&mut self, sid: &str, now: Instant) -> Option<hmac::Key> {
        self.0.retain(|(_, _, t)| now.duration_since(*t) < PAKE_TTL);
        let i = self.0.iter().position(|(s, _, _)| s == sid)?;
        Some(hmac::Key::new(hmac::HMAC_SHA256, &self.0.remove(i).1))
    }

    /// The password changed: handshakes begun with the old one must not finish.
    pub(crate) fn clear(&mut self) {
        self.0.clear();
    }
}

/// Wrong secrets per IP: (count, window start). The 5th failure restarts the clock as a 60 s lockout.
/// Plus every IP's together (`all`): a viewer with many addresses (or a server that claims them, §5.1)
/// must not get 5 guesses per address per minute at a user-chosen password.
#[derive(Default)]
pub(crate) struct Limiter(HashMap<IpAddr, (u32, Instant)>, Option<(u32, Instant)>);

/// One budget per IPv6 /64 (what one customer or one machine gets), or every address of it would
/// be a fresh one. IPv4 per address.
pub(crate) fn limit_key(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v) => IpAddr::V6((u128::from(v) & (u128::MAX << 64)).into()),
        v4 => v4,
    }
}

impl Limiter {
    pub(crate) fn blocked(&self, ip: IpAddr, now: Instant) -> bool {
        self.0.get(&limit_key(ip)).is_some_and(|&(n, t)| n >= MAX_FAILS && now.duration_since(t) < LOCKOUT)
    }

    /// GLOBAL_FAILS wrong secrets from anywhere within a LOCKOUT window: passwords are off until it ends.
    pub(crate) fn flooded(&self, now: Instant) -> bool {
        self.1.is_some_and(|(n, t)| n >= GLOBAL_FAILS && now.duration_since(t) < LOCKOUT)
    }

    /// Counts a wrong secret; returns how many came from all IPs in the current window.
    pub(crate) fn fail(&mut self, ip: IpAddr, now: Instant) -> u32 {
        self.0.retain(|_, (_, t)| now.duration_since(*t) < LOCKOUT);
        let e = self.0.entry(limit_key(ip)).or_insert((0, now));
        e.0 += 1;
        if e.0 == MAX_FAILS {
            e.1 = now;
        }
        let all = self.1.get_or_insert((0, now));
        if now.duration_since(all.1) >= LOCKOUT {
            *all = (0, now);
        }
        all.0 += 1;
        all.0
    }
}

/// Resume tokens (`hello.resume`): one per session, each `(token, its key, when its session ended)`.
/// Valid while the session is live and for RESUME_GRACE after it ends. Single-use, but used up only
/// when a session started with it connects, so an attempt whose ICE fails doesn't burn it.
#[derive(Default)]
pub(crate) struct Resumes(Vec<(String, hmac::Key, Option<Instant>)>);

impl Resumes {
    /// The session holding `token` is live.
    pub(crate) fn add(&mut self, token: &str) {
        self.0.push((token.to_owned(), auth_key(token), None));
    }

    /// The session holding `token` ended on its own (not kicked): start its grace period.
    pub(crate) fn ended(&mut self, token: &str, now: Instant) {
        for (t, _, end) in &mut self.0 {
            if t == token {
                *end = Some(now);
            }
        }
    }

    pub(crate) fn revoke(&mut self, token: &str) {
        self.0.retain(|(t, _, _)| t != token);
    }

    pub(crate) fn clear(&mut self) {
        self.0.clear();
    }

    /// The valid token (and its key) that `tag` proves, if any. It stays valid until `consume`d.
    pub(crate) fn valid(&mut self, tag: &str, offer_fp: &str, name: &str, now: Instant) -> Option<(String, hmac::Key)> {
        self.0.retain(|(_, _, end)| end.is_none_or(|e| now.duration_since(e) < RESUME_GRACE));
        self.0.iter().find(|(_, k, _)| proves(k, tag, offer_fp, name)).map(|(t, k, _)| (t.clone(), k.clone()))
    }

    /// A session started with `token` connected: use the token up. False if it is gone meanwhile
    /// (another session connected with it first, or the host user revoked it).
    pub(crate) fn consume(&mut self, token: &str) -> bool {
        let n = self.0.len();
        self.revoke(token);
        self.0.len() < n
    }
}
