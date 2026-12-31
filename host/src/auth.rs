//! Checking secrets (docs/PROTOCOL.md §1.1, §1.2, §5.3): offer proofs, the password handshake, resume
//! tokens and the wrong-secret limiter. No I/O: `signal::handle_offer` decides with these.

use std::collections::HashMap;
use std::net::IpAddr;
use std::time::{Duration, Instant};

use curve25519_dalek::ristretto::{CompressedRistretto, RistrettoPoint};
use curve25519_dalek::scalar::Scalar;
use curve25519_dalek::traits::Identity;
use ring::signature::{self, Ed25519KeyPair, KeyPair};
use ring::{digest, hmac, pbkdf2};

use crate::{Account, HostOptions};

pub(crate) const MAX_FAILS: u32 = 5;
/// Wrong secrets from all IPs together per LOCKOUT window before password logins pause (`Limiter`).
pub(crate) const GLOBAL_FAILS: u32 = 20;
pub(crate) const LOCKOUT: Duration = Duration::from_secs(60);
/// How long a resume token outlives its session, to cover an auto-reconnect after a network drop.
pub(crate) const RESUME_GRACE: Duration = Duration::from_secs(60);
/// Password handshakes waiting for their second request (`Pakes`), and how long each may wait.
pub(crate) const MAX_PAKES: usize = 64;
pub(crate) const PAKE_TTL: Duration = Duration::from_secs(60);
/// Of those, how many per IP (`limit_key`), so one client can't push everyone else's out.
pub(crate) const MAX_PAKES_PER_IP: usize = 4;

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

/// The answer's `mac`: we know the secret and saw these offer fingerprints.
pub(crate) fn answer_mac(key: &hmac::Key, offer_fp: &str, answer_sdp: &str) -> String {
    hex(hmac::sign(key, format!("rd3|answer|{offer_fp}|{}", fingerprints(answer_sdp)).as_bytes()).as_ref())
}

// ---- Account logins (PROTOCOL.md §5.3): device keys certified by the account key ----
// Each signed-in PC has its own Ed25519 device key. The account key (derived from the password, so only
// someone who types it can sign) certifies it at login. A PC proves membership with its device key and
// certificate; revoking its device key (a list the account key signs) locks it out. Nothing here is
// secret to the host, so no constant-time care is needed.

/// Most revoked device keys an account may list (fits the server's 64 KB body cap).
pub(crate) const MAX_REVOKED: usize = 500;

fn ed25519_ok(public: &[u8], msg: &[u8], sig: &[u8]) -> bool {
    signature::UnparsedPublicKey::new(&signature::ED25519, public).verify(msg, sig).is_ok()
}

/// What the account key signs to make `device` (an Ed25519 public key) one of the account's PCs.
fn cert_msg(device: &[u8]) -> String {
    format!("rd-account|cert|{}", hex(device))
}

/// A member's credential, `device(32) ‖ cert(64) ‖ sig(64)` as 320 lowercase hex digits (one spelling
/// per key, so the server's revoked check can't be dodged with uppercase): certified by the
/// account, not revoked, and `sig` is the device key's signature on `msg`.
fn member_ok(acct: &Account, cred: &str, msg: &str) -> bool {
    let canonical = |c: &&str| c.len() == 320 && c.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    let (Some(b), Some(account)) = (Some(cred).filter(canonical).and_then(unhex), unhex(&acct.account_pub)) else {
        return false;
    };
    let (device, cert, sig) = (&b[..32], &b[32..96], &b[96..]);
    ed25519_ok(&account, cert_msg(device).as_bytes(), cert)
        && !acct.revoked.contains(&hex(device))
        && ed25519_ok(device, msg.as_bytes(), sig)
}

/// What let a viewer in, kept with its session and resume token: once it no longer holds, both end.
/// None for a session code, which is spent by then. No Debug: it would print the password.
#[derive(Clone)]
pub(crate) enum Credential {
    /// An account login: the account's and the viewer's device public keys, hex.
    Account { account: String, device: String },
    /// The unattended password, as it was then.
    Password(String),
}

impl Credential {
    /// Still signed in to that same account (a password change makes a new account key) and the device key isn't
    /// revoked; or the unattended password is still that one.
    pub(crate) fn holds(&self, opts: &HostOptions) -> bool {
        match self {
            Credential::Account { account, device } => {
                opts.account.as_ref().is_some_and(|a| a.account_pub == *account && !a.revoked.contains(device))
            }
            Credential::Password(p) => opts.password.as_ref() == Some(p),
        }
    }
}

/// This PC's device key pair, from its seed.
fn device_pair(acct: &Account) -> Option<Ed25519KeyPair> {
    Ed25519KeyPair::from_seed_unchecked(&unhex(&acct.device_seed)?).ok()
}

/// The login's certificate is the account key's, for this PC's device key: catches a mixed-up login.
pub(crate) fn cert_matches(acct: &Account) -> bool {
    let (Some(pair), Some(account), Some(cert)) = (device_pair(acct), unhex(&acct.account_pub), unhex(&acct.cert))
    else {
        return false;
    };
    ed25519_ok(&account, cert_msg(pair.public_key().as_ref()).as_bytes(), &cert)
}

/// An account login to this PC: `cred` (the token after `ac1.`) signs the offer's fingerprints, the
/// viewer's name and our device ID `me`, so a server can't send it to another of the account's PCs.
pub(crate) fn account_offer_ok(acct: &Account, cred: &str, offer_fp: &str, name: &str, me: &str) -> bool {
    member_ok(acct, cred, &format!("rd4|offer|{offer_fp}|{name}|{me}"))
}

/// The answer's `mac` for an account login: our own credential, signing both sides' fingerprints and our ID.
pub(crate) fn account_answer(acct: &Account, offer_fp: &str, answer_sdp: &str, me: &str) -> Option<String> {
    let pair = device_pair(acct)?;
    let sig = pair.sign(format!("rd4|answer|{offer_fp}|{}|{me}", fingerprints(answer_sdp)).as_bytes());
    Some(format!("{}{}{}", hex(pair.public_key().as_ref()), acct.cert, hex(sig.as_ref())))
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

/// Handshakes between their two requests: (sid, key, started, whose). Single-use; PAKE_TTL each; at most
/// MAX_PAKES_PER_IP and MAX_PAKES, the oldest dropped first (a flood can only make a password login retry).
#[derive(Default)]
pub(crate) struct Pakes(pub(crate) Vec<(String, [u8; 32], Instant, IpAddr)>);

impl Pakes {
    pub(crate) fn add(&mut self, ip: IpAddr, key: [u8; 32], now: Instant) -> String {
        let ip = limit_key(ip);
        self.0.retain(|(_, _, t, _)| now.duration_since(*t) < PAKE_TTL);
        if self.0.iter().filter(|p| p.3 == ip).count() >= MAX_PAKES_PER_IP {
            let own = self.0.iter().position(|p| p.3 == ip).expect("just counted");
            self.0.remove(own);
        }
        if self.0.len() >= MAX_PAKES {
            self.0.remove(0);
        }
        let sid = format!("{:016x}", rand::random::<u64>());
        self.0.push((sid.clone(), key, now, ip));
        sid
    }

    pub(crate) fn take(&mut self, sid: &str, now: Instant) -> Option<hmac::Key> {
        self.0.retain(|(_, _, t, _)| now.duration_since(*t) < PAKE_TTL);
        let i = self.0.iter().position(|(s, ..)| s == sid)?;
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

/// Resume tokens (`hello.resume`): one per session, each `(token, its key, when its session ended,
/// the credential that first let it in)`. Valid while the session is live and for
/// RESUME_GRACE after it ends. Single-use, but used up only when a session started with it connects,
/// so an attempt whose ICE fails doesn't burn it.
/// A valid resume token: `(token, its key, its credential)`.
pub(crate) type Resumed = (String, hmac::Key, Option<Credential>);

#[derive(Default)]
pub(crate) struct Resumes(Vec<(String, hmac::Key, Option<Instant>, Option<Credential>)>);

impl Resumes {
    /// The session holding `token` is live. `cred`: what first let it in, unless a session code.
    pub(crate) fn add(&mut self, token: &str, cred: Option<Credential>) {
        self.0.push((token.to_owned(), auth_key(token), None, cred));
    }

    /// The session holding `token` ended on its own (not kicked): start its grace period.
    pub(crate) fn ended(&mut self, token: &str, now: Instant) {
        for (t, _, end, _) in &mut self.0 {
            if t == token {
                *end = Some(now);
            }
        }
    }

    pub(crate) fn revoke(&mut self, token: &str) {
        self.0.retain(|(t, ..)| t != token);
    }

    /// Drops the tokens whose credential no longer holds: a locked-out PC can't resume either.
    pub(crate) fn drop_invalid(&mut self, opts: &HostOptions) {
        self.0.retain(|(.., c)| c.as_ref().is_none_or(|c| c.holds(opts)));
    }

    pub(crate) fn clear(&mut self) {
        self.0.clear();
    }

    /// The valid token (its key and credential) that `tag` proves, if any. It stays valid until `consume`d.
    pub(crate) fn valid(&mut self, tag: &str, offer_fp: &str, name: &str, now: Instant) -> Option<Resumed> {
        self.0.retain(|(_, _, end, _)| end.is_none_or(|e| now.duration_since(e) < RESUME_GRACE));
        self.0
            .iter()
            .find(|(_, k, ..)| proves(k, tag, offer_fp, name))
            .map(|(t, k, _, d)| (t.clone(), k.clone(), d.clone()))
    }

    /// A session started with `token` connected: use the token up. False if it is gone meanwhile
    /// (another session connected with it first, or the host user revoked it).
    pub(crate) fn consume(&mut self, token: &str) -> bool {
        let n = self.0.len();
        self.revoke(token);
        self.0.len() < n
    }
}
