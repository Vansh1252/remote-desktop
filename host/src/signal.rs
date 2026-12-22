//! Signaling (PROTOCOL.md §1): the HTTP offer endpoint, and the auth every offer goes through
//! whichever way it arrived (secrets, rate limit, resume tokens, the host user's approval).

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{IpAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use curve25519_dalek::ristretto::{CompressedRistretto, RistrettoPoint};
use curve25519_dalek::scalar::Scalar;
use curve25519_dalek::traits::Identity;
use ring::{digest, hmac, pbkdf2};
use serde_json::json;
use webrtc::peer_connection::RTCIceServer;

use crate::{ApprovalRequest, HostEvent, MAX_NAME, Pending, Shared, Via, answer, clean, now_ms};

const APPROVAL_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_FAILS: u32 = 5;
/// Wrong secrets from all IPs together per LOCKOUT window before password logins pause (`Limiter`).
const GLOBAL_FAILS: u32 = 20;
const LOCKOUT: Duration = Duration::from_secs(60);
/// Wrong secrets from all IPs per LOCKOUT window that make the host user hear about it.
const WARN_FAILS: u32 = 5;
/// How long a resume token outlives its session, to cover an auto-reconnect after a network drop.
const RESUME_GRACE: Duration = Duration::from_secs(60);
/// SDP offer cap, for the HTTP body and the relayed `sdp` alike.
const MAX_BODY: usize = 64 * 1024;
/// HTTP request headers cap.
const MAX_HEAD: usize = 8 * 1024;
/// Time for a whole HTTP request (headers and body) to arrive, and for the response to be taken.
const READ_TIMEOUT: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 10 });
/// Open HTTP connections, in all and per client IP. An offer holds one while it awaits approval.
const MAX_CONNS: usize = 32;
const MAX_CONNS_PER_IP: usize = 4;
/// Password handshakes waiting for their second request (`Pakes`), and how long each may wait.
const MAX_PAKES: usize = 64;
const PAKE_TTL: Duration = Duration::from_secs(60);
static INDEX: &str = include_str!("../static/index.html");

#[derive(Debug, PartialEq)]
enum Auth {
    Code,
    Password,
    Resume,
}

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
fn proves(key: &hmac::Key, tag: &str, offer_fp: &str, name: &str) -> bool {
    let tag = Some(tag).filter(|h| h.len() == 64).and_then(unhex);
    tag.is_some_and(|t| hmac::verify(key, format!("rd3|offer|{offer_fp}|{name}").as_bytes(), &t).is_ok())
}

/// The answer's `mac`: we know the secret and saw these offer fingerprints.
fn answer_mac(key: &hmac::Key, offer_fp: &str, answer_sdp: &str) -> String {
    hex(hmac::sign(key, format!("rd3|answer|{offer_fp}|{}", fingerprints(answer_sdp)).as_bytes()).as_ref())
}

// ---- Password handshake (PROTOCOL.md §1.2): SPAKE2 over ristretto255 ----
// A MAC keyed by PBKDF2(password) lets whoever records it try passwords offline as fast as they can
// hash. With SPAKE2 the key comes from a Diffie-Hellman exchange blinded by the password, so a
// recording is useless and each guess costs a live attempt (counted by `Limiter`). Mirrors rtc.ts.

fn sha512(parts: &[&[u8]]) -> [u8; 64] {
    let mut c = digest::Context::new(&digest::SHA512);
    parts.iter().for_each(|p| c.update(p));
    c.finish().as_ref().try_into().expect("SHA-512 is 64 bytes")
}

/// SPAKE2's M and N: hashed onto the group, so nobody knows their discrete logs.
fn spake_m() -> RistrettoPoint {
    RistrettoPoint::from_uniform_bytes(&sha512(&[b"remotedesk spake2 M"]))
}

fn spake_n() -> RistrettoPoint {
    RistrettoPoint::from_uniform_bytes(&sha512(&[b"remotedesk spake2 N"]))
}

fn pw_scalar(password: &str) -> Scalar {
    Scalar::from_bytes_mod_order_wide(&sha512(&[b"rd4|pw|", password.as_bytes()]))
}

fn random_scalar() -> Scalar {
    Scalar::from_bytes_mod_order_wide(&rand::random())
}

/// The shared key both sides derive. Every field is 32 bytes, so plain concatenation is unambiguous.
fn pake_key(x: &[u8; 32], y: &[u8; 32], z: RistrettoPoint, w: &Scalar) -> [u8; 32] {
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
fn pake_respond(password: Option<&str>, x_hex: &str, y: Scalar) -> Option<([u8; 32], [u8; 32])> {
    let xb: [u8; 32] = unhex(x_hex)?.try_into().ok()?;
    let x = CompressedRistretto(xb).decompress()?;
    let w = password.map_or_else(random_scalar, pw_scalar);
    let yb = (RistrettoPoint::mul_base(&y) + w * spake_n()).compress().to_bytes();
    Some((yb, pake_key(&xb, &yb, y * (x - w * spake_m()), &w)))
}

/// Handshakes between their two requests: (sid, key, started). Single-use; PAKE_TTL each; at most
/// MAX_PAKES, the oldest dropped first (a flood can only make a password login retry).
#[derive(Default)]
pub(crate) struct Pakes(Vec<(String, [u8; 32], Instant)>);

impl Pakes {
    fn add(&mut self, key: [u8; 32], now: Instant) -> String {
        self.0.retain(|(_, _, t)| now.duration_since(*t) < PAKE_TTL);
        if self.0.len() >= MAX_PAKES {
            self.0.remove(0);
        }
        let sid = format!("{:016x}", rand::random::<u64>());
        self.0.push((sid.clone(), key, now));
        sid
    }

    fn take(&mut self, sid: &str, now: Instant) -> Option<hmac::Key> {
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
fn limit_key(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v) => IpAddr::V6((u128::from(v) & (u128::MAX << 64)).into()),
        v4 => v4,
    }
}

impl Limiter {
    fn blocked(&self, ip: IpAddr, now: Instant) -> bool {
        self.0.get(&limit_key(ip)).is_some_and(|&(n, t)| n >= MAX_FAILS && now.duration_since(t) < LOCKOUT)
    }

    /// GLOBAL_FAILS wrong secrets from anywhere within a LOCKOUT window: passwords are off until it ends.
    fn flooded(&self, now: Instant) -> bool {
        self.1.is_some_and(|(n, t)| n >= GLOBAL_FAILS && now.duration_since(t) < LOCKOUT)
    }

    /// Counts a wrong secret; returns how many came from all IPs in the current window.
    fn fail(&mut self, ip: IpAddr, now: Instant) -> u32 {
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
    fn valid(&mut self, tag: &str, offer_fp: &str, name: &str, now: Instant) -> Option<(String, hmac::Key)> {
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

/// Query parameter, url-decoded (`+` = space, as URLSearchParams encodes it).
fn param(query: &str, key: &str) -> Option<String> {
    let v = query.split('&').find_map(|kv| kv.split_once('=').filter(|(k, _)| *k == key).map(|(_, v)| v))?;
    Some(percent_encoding::percent_decode_str(&v.replace('+', " ")).decode_utf8_lossy().into_owned())
}

/// Bind the HTTP listener on `first`, or the next free port of the ten from `first` (§1).
pub(crate) fn bind_http(first: u16) -> Result<(TcpListener, u16), String> {
    let mut last = String::new();
    for port in first..=first.saturating_add(9) {
        match TcpListener::bind(("0.0.0.0", port)) {
            Ok(s) => return Ok((s, port)),
            Err(e) => last = e.to_string(),
        }
    }
    Err(format!("ports {first}-{} unavailable: {last}", first.saturating_add(9)))
}

/// Open connections per client IP, so one LAN client can't take every slot.
#[derive(Default)]
struct Conns(Mutex<HashMap<IpAddr, usize>>);

/// One connection's place in `Conns`, given back on drop.
struct Slot(Arc<Conns>, IpAddr);

impl Conns {
    fn take(self: &Arc<Self>, ip: IpAddr) -> Option<Slot> {
        let mut m = self.0.lock().unwrap();
        let n = m.get(&ip).copied().unwrap_or(0);
        if n >= MAX_CONNS_PER_IP || m.values().sum::<usize>() >= MAX_CONNS {
            return None;
        }
        m.insert(ip, n + 1);
        Some(Slot(self.clone(), ip))
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut m = (self.0).0.lock().unwrap();
        if let Some(n) = m.get_mut(&self.1) {
            *n -= 1;
            if *n == 0 {
                m.remove(&self.1);
            }
        }
    }
}

/// Accepts until `stop` is set (then one more connection wakes it). A minimal HTTP/1.1 server of our
/// own rather than tiny_http, which sets no socket timeouts and grows a thread per idle connection:
/// here every connection has a slot (capped, per IP too) and the whole request a read deadline.
pub(crate) fn serve(listener: TcpListener, sh: Arc<Shared>, rt: tokio::runtime::Handle, stop: Arc<AtomicBool>) {
    let conns = Arc::new(Conns::default());
    for conn in listener.incoming() {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let Ok(stream) = conn else {
            std::thread::sleep(Duration::from_millis(10)); // e.g. out of sockets: don't spin
            continue;
        };
        let Some(slot) = stream.peer_addr().ok().and_then(|a| conns.take(a.ip())) else {
            continue; // over the cap: dropping the stream closes it
        };
        let (sh, rt) = (sh.clone(), rt.clone());
        // Own thread per connection: an offer can wait 30 s for the host user's approval.
        std::thread::spawn(move || {
            respond_http(stream, slot.1, &sh, &rt);
            drop(slot);
        });
    }
}

/// Reads into `buf` before `deadline`. Err = the status to answer with (408 when time is up).
fn read_by(s: &mut TcpStream, buf: &mut [u8], deadline: Instant) -> Result<usize, u16> {
    let left = deadline.checked_duration_since(Instant::now()).filter(|d| !d.is_zero()).ok_or(408u16)?;
    s.set_read_timeout(Some(left)).map_err(|_| 400u16)?;
    match s.read(buf) {
        Ok(0) => Err(400),
        Ok(n) => Ok(n),
        Err(_) => Err(408),
    }
}

/// One request: `(method, target, body)`. Headers ≤ MAX_HEAD, body ≤ MAX_BODY (by Content-Length,
/// checked before reading it), all of it within READ_TIMEOUT. No chunked bodies: browsers send a length.
fn read_request(s: &mut TcpStream) -> Result<(String, String, Vec<u8>), u16> {
    let deadline = Instant::now() + READ_TIMEOUT;
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i;
        }
        if buf.len() > MAX_HEAD {
            return Err(431);
        }
        let n = read_by(s, &mut chunk, deadline)?;
        buf.extend_from_slice(&chunk[..n]);
    };
    let head = std::str::from_utf8(&buf[..end]).map_err(|_| 400u16)?;
    let mut lines = head.split("\r\n");
    let mut first = lines.next().unwrap_or_default().split(' ');
    let (method, target) = (first.next().unwrap_or_default().to_owned(), first.next().unwrap_or_default().to_owned());
    let (mut len, mut expect) = (0, false);
    for (k, v) in lines.filter_map(|l| l.split_once(':')) {
        match k.trim().to_ascii_lowercase().as_str() {
            "content-length" => len = v.trim().parse::<usize>().map_err(|_| 400u16)?,
            "transfer-encoding" => return Err(411),
            "expect" => expect = v.trim().eq_ignore_ascii_case("100-continue"),
            _ => {}
        }
    }
    if len > MAX_BODY {
        return Err(413);
    }
    if expect {
        _ = s.write_all(b"HTTP/1.1 100 Continue\r\n\r\n"); // curl waits a second for this otherwise
    }
    let mut body = buf.split_off(end + 4);
    while body.len() < len {
        let n = read_by(s, &mut chunk, deadline)?;
        body.extend_from_slice(&chunk[..n]);
    }
    body.truncate(len);
    Ok((method, target, body))
}

fn respond_http(mut s: TcpStream, ip: IpAddr, sh: &Arc<Shared>, rt: &tokio::runtime::Handle) {
    _ = s.set_write_timeout(Some(READ_TIMEOUT));
    let (code, ctype, body) = match read_request(&mut s) {
        Err(code) => (code, "text/plain", String::new()),
        Ok((method, target, body)) => {
            let (path, query) = target.split_once('?').unwrap_or((&target, ""));
            match (method.as_str(), path) {
                ("GET", "/") => (200, "text/html; charset=utf-8", INDEX.to_owned()),
                ("OPTIONS", "/offer") => (204, "text/plain", String::new()),
                ("POST", "/offer") => {
                    let secret = param(query, "token").unwrap_or_default();
                    let name = param(query, "name").unwrap_or_default();
                    let res = String::from_utf8(body)
                        .map_err(|_| (400, "bad body".to_owned()))
                        .and_then(|body| handle_offer(sh, rt, &secret, &name, ip, Via::Lan, &body, vec![]));
                    match res {
                        Ok(json) => (200, "application/json", json),
                        Err((code, msg)) => (code, "text/plain", msg),
                    }
                }
                _ => (404, "text/plain", "not found".to_owned()),
            }
        }
    };
    let reason = match code {
        200 => "OK",
        204 => "No Content",
        401 => "Unauthorized",
        403 => "Declined",
        404 => "Not Found",
        408 => "Request Timeout",
        413 => "Payload Too Large",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        _ => "Bad Request",
    };
    // CORS: the desktop app's viewer runs on its own origin. The secret is the access control (no
    // cookies or other ambient credentials, so a hostile page gains nothing over a direct request).
    let head = format!(
        "HTTP/1.1 {code} {reason}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\
         Access-Control-Allow-Origin: *\r\nAccess-Control-Allow-Methods: POST\r\n\
         Access-Control-Allow-Headers: Content-Type\r\nAccess-Control-Allow-Private-Network: true\r\n\r\n",
        body.len()
    );
    _ = s.write_all(head.as_bytes()).and_then(|()| s.write_all(body.as_bytes()));
}

/// The one offer path for both transports (HTTP §1, relay §5.1), so their auth can't drift apart:
/// rate limit, secret, body cap, approval, then answer. Blocks for up to the 30 s approval wait,
/// so call it from a plain thread, never an async worker.
#[allow(clippy::too_many_arguments)] // each is one field of the offer; a struct would only rename them
pub(crate) fn handle_offer(
    sh: &Arc<Shared>,
    rt: &tokio::runtime::Handle,
    proof: &str,
    raw_name: &str,
    ip: IpAddr,
    via: Via,
    body: &str,
    ice: Vec<RTCIceServer>,
) -> Result<String, (u16, String)> {
    let name = clean(raw_name, MAX_NAME);
    let name = Some(name.trim().to_owned()).filter(|n| !n.is_empty()).unwrap_or("Unknown device".into());

    // Step 1 of a password login (§1.2): no SDP yet, nothing to check, approve or count.
    if let Some(x) = proof.strip_prefix("pw1.") {
        let now = Instant::now();
        {
            let lim = sh.limiter.lock().unwrap();
            if lim.blocked(ip, now) || lim.flooded(now) {
                return Err((429, "too many attempts".into()));
            }
        }
        let password = sh.opts.lock().unwrap().password.clone();
        let (y, key) = pake_respond(password.as_deref(), x, random_scalar()).ok_or((400, "bad pake".to_owned()))?;
        let sid = sh.pakes.lock().unwrap().add(key, now);
        return Ok(json!({"type": "pake", "pake": hex(&y), "sid": sid}).to_string());
    }

    // Trust boundary: cap the SDP size. The proof covers its fingerprints, so it's read first.
    if body.len() > MAX_BODY {
        return Err((413, "body too big".into()));
    }
    let offer_fp = serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|v| v["sdp"].as_str().map(fingerprints))
        .filter(|f| !f.is_empty())
        .ok_or((400, "offer without a DTLS fingerprint".to_owned()))?;

    let (ask, resumed, by_code, key) = {
        let mut lim = sh.limiter.lock().unwrap();
        let now = Instant::now();
        if lim.blocked(ip, now) {
            return Err((429, "too many attempts".into()));
        }
        let opts = sh.opts.lock().unwrap();
        let auth = if let Some((sid, tag)) = proof.strip_prefix("pw2.").and_then(|r| r.split_once('.')) {
            let k = sh.pakes.lock().unwrap().take(sid, now).filter(|_| opts.password.is_some());
            k.filter(|k| proves(k, tag, &offer_fp, raw_name)).map(|k| (Auth::Password, k, None))
        } else if let Some(tag) = proof.strip_prefix("v3.") {
            let code_key = sh.code.lock().unwrap().1.clone();
            if proves(&code_key, tag, &offer_fp, raw_name) {
                Some((Auth::Code, code_key, None))
            } else {
                sh.resumes.lock().unwrap().valid(tag, &offer_fp, raw_name, now).map(|(t, k)| (Auth::Resume, k, Some(t)))
            }
        } else {
            None
        };
        match auth {
            Some((Auth::Resume, k, t)) => (false, t, false, k),
            Some((Auth::Code, k, _)) => (opts.require_approval, None, true, k),
            // Guessing from many addresses: right and wrong passwords alike get 429 (no oracle, no
            // count) until the window ends. Random codes and resume tokens don't need this, so they
            // keep working: the flood can only pause unattended password access.
            _ if lim.flooded(now) => return Err((429, "too many attempts".into())),
            Some((Auth::Password, k, _)) => (false, None, false, k),
            None => {
                let n = lim.fail(ip, now);
                drop((opts, lim));
                // Tell the host user once at WARN_FAILS and once when passwords pause, not per guess.
                if n == WARN_FAILS || n == GLOBAL_FAILS {
                    sh.emit(HostEvent::WrongSecrets { count: n, passwords_paused: n == GLOBAL_FAILS });
                }
                return Err((401, "bad token".into()));
            }
        }
    };

    let expires_ms = now_ms() + APPROVAL_TIMEOUT.as_millis() as u64;
    let viewer = ApprovalRequest { id: 0, name, ip: ip.to_string(), via, expires_ms };
    if ask && !approve(sh, viewer.clone()) {
        return Err((403, "declined".into()));
    }
    let local = rt.block_on(answer(sh.clone(), body, viewer, resumed, by_code, ice)).map_err(|e| {
        log::warn!("offer failed: {e}");
        (500, e.to_string())
    })?;
    let mac = answer_mac(&key, &offer_fp, &local.sdp);
    Ok(json!({"type": "answer", "sdp": local.sdp, "mac": mac}).to_string())
}

/// Ask the host user. One request at a time; false on decline, timeout or another pending request.
fn approve(sh: &Shared, mut req: ApprovalRequest) -> bool {
    let (tx, rx) = mpsc::channel();
    let id = rand::random::<u32>().max(1);
    req.id = id;
    {
        let mut p = sh.pending.lock().unwrap();
        if p.is_some() {
            return false;
        }
        *p = Some(Pending { id, req: req.clone(), tx });
    }
    let ApprovalRequest { id, name, ip, via, expires_ms } = req;
    sh.emit(HostEvent::Request { id, name, ip, via, expires_ms });
    let ok = rx.recv_timeout(APPROVAL_TIMEOUT).unwrap_or(false);
    {
        let mut p = sh.pending.lock().unwrap();
        if p.as_ref().is_some_and(|p| p.id == id) {
            *p = None;
        }
    }
    sh.emit(HostEvent::RequestClosed);
    ok
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{HostOptions, validate_options};

    #[test]
    fn secret_and_rate_limit() {
        assert_eq!(param("token=a%2Bb+c&name=Bob%27s%20PC", "token").as_deref(), Some("a+b c"));
        assert_eq!(param("token=a%2Bb+c&name=Bob%27s%20PC", "name").as_deref(), Some("Bob's PC"));
        assert!(validate_options(HostOptions { device_name: "x".into(), password: Some("short".into()), require_approval: true, server: None }).is_err());
        assert_eq!(validate_options(HostOptions { device_name: " ".into(), password: Some("".into()), require_approval: true, server: None }).unwrap().password, None);
        let opt = |pw: Option<&str>, server: &str| {
            validate_options(HostOptions { device_name: "x".into(), password: pw.map(Into::into), require_approval: true, server: Some(server.into()) })
        };
        assert!(opt(Some("elevenchars"), "").is_err());
        assert!(opt(Some("twelve chars"), "").is_ok());
        assert!(opt(Some("0123 4567 89ab cdef"), "").is_err(), "the viewer would take it for a session code");
        // Plain http only to this network: the device key would cross the internet in clear text.
        for ok in ["https://connect.example.com", "http://192.168.1.5:8090", "http://localhost:8090/rd", "http://[::1]:80", "http://[fd00::1]", "http://100.101.1.2", "http://homeserver:8090"] {
            assert!(opt(None, ok).is_ok(), "{ok}");
        }
        for bad in ["http://connect.example.com", "http://8.8.8.8:80", "http://[2001:db8::1]", "http://user@evil.example", "http://100.128.0.1", "http://evil@pc"] {
            assert!(opt(None, bad).is_err(), "{bad}");
        }

        let (ip, other) = ("10.0.0.1".parse().unwrap(), "10.0.0.2".parse().unwrap());
        let t0 = Instant::now();
        let mut l = Limiter::default();
        for _ in 0..4 {
            l.fail(ip, t0);
        }
        assert!(!l.blocked(ip, t0));
        l.fail(ip, t0 + Duration::from_secs(30));
        assert!(l.blocked(ip, t0 + Duration::from_secs(31)));
        assert!(!l.blocked(other, t0 + Duration::from_secs(31)));
        assert!(l.blocked(ip, t0 + Duration::from_secs(89)));
        assert!(!l.blocked(ip, t0 + Duration::from_secs(90)));
        // Failures spread beyond the window don't add up.
        let mut l = Limiter::default();
        for i in 0..5 {
            l.fail(other, t0 + Duration::from_secs(61 * i));
        }
        assert!(!l.blocked(other, t0 + Duration::from_secs(61 * 4)));
        // IPv6: one /64 is one budget, whichever of its addresses guesses.
        let mut l = Limiter::default();
        for i in 1..=MAX_FAILS {
            l.fail(format!("2001:db8:1:2::{i:x}").parse().unwrap(), t0);
        }
        assert!(l.blocked("2001:db8:1:2:ffff::1".parse().unwrap(), t0));
        assert!(!l.blocked("2001:db8:1:3::1".parse().unwrap(), t0), "the next /64 is someone else");
    }

    /// A minimal offer body: answer() fails on it (500), but it carries a fingerprint to prove.
    const OFFER: &str = r#"{"type":"offer","sdp":"v=0\r\na=fingerprint:sha-256 AA:BB\r\n"}"#;
    const OFFER_SDP: &str = "v=0\r\na=fingerprint:sha-256 AA:BB\r\n";

    /// What a viewer sends for `secret` (rtc.ts offerProof).
    fn proof(secret: &str, sdp: &str, name: &str) -> String {
        let t = hmac::sign(&auth_key(secret), format!("rd3|offer|{}|{name}", fingerprints(sdp)).as_bytes());
        format!("v3.{}", t.as_ref().iter().map(|b| format!("{b:02x}")).collect::<String>())
    }

    /// The same vector as rtc.test.ts: viewer and host must derive the same bytes.
    #[test]
    fn proof_vector() {
        let offer = "v=0\r\na=fingerprint:SHA-256 AB:CD:01\r\nm=video\r\nA=Fingerprint: sha-256 ab:cd:01 \r\na=fingerprint:sha-512 FF:00\r\n";
        let (fo, k) = (fingerprints(offer), auth_key("correct horse"));
        assert_eq!(fo, "sha-256 ab:cd:01\nsha-512 ff:00");
        assert_eq!(fingerprints("v=0\r\n"), "");
        let p = "v3.7073396370b14b984b6db88b70f29edda7db5d01d88ecd2ce8106f6d5dc016b1";
        assert_eq!(proof("correct horse", offer, "Bob's PC"), p);
        let t = &p[3..];
        assert!(proves(&k, t, &fo, "Bob's PC"));
        assert!(!proves(&k, t, &fo, "IT Support"), "the name is bound: a relay can't rename the viewer");
        assert!(!proves(&k, t, "sha-256 ee:ee", "Bob's PC"), "fingerprints are bound: a relay can't swap them");
        assert!(!proves(&auth_key("correct horsf"), t, &fo, "Bob's PC"), "another secret");
        assert!(!proves(&k, "correct horse", &fo, "Bob's PC"), "the raw secret is no proof");
        assert!(!proves(&k, &t[..t.len() - 2], &fo, "Bob's PC"));
        assert!(!proves(&k, &format!("{}é", &t[..t.len() - 2]), &fo, "Bob's PC"), "non-ASCII mustn't panic");
        let answer = "v=0\r\na=fingerprint:sha-256 12:34\r\n";
        assert_eq!(answer_mac(&k, &fo, answer), "e1f7193416224d12a7775f2fa6beb0ec0ea0d489fd248f31b6968e5b26ce3909");
    }

    #[test]
    fn resume_tokens() {
        let t0 = Instant::now();
        let mut r = Resumes::default();
        r.add("live");
        r.add("ended");
        r.add("old");
        r.add("kicked");
        r.ended("ended", t0 + Duration::from_secs(10));
        r.ended("old", t0);
        r.revoke("kicked");
        let at = t0 + Duration::from_secs(65);
        let ok = |r: &mut Resumes, t: &str| r.valid(&proof(t, OFFER_SDP, "n")[3..], &fingerprints(OFFER_SDP), "n", at).is_some();

        assert!(!ok(&mut r, ""));
        assert!(!ok(&mut r, "liv"));
        assert!(ok(&mut r, "live"), "valid while its session is live");
        assert!(ok(&mut r, "live"), "an offer alone doesn't use it up");
        assert!(r.consume("live"), "the session started with it connected");
        assert!(!ok(&mut r, "live"), "single-use");
        assert!(!r.consume("live"), "a second session with the same token must not connect");
        assert!(!ok(&mut r, "old"), "expired 60 s after its session ended");
        assert!(!ok(&mut r, "kicked"), "revoked");
        assert!(ok(&mut r, "ended"), "still within its grace period");

        r.add("x");
        r.clear();
        assert!(!ok(&mut r, "x"), "cleared by Disconnect");
    }

    #[test]
    fn port_fallback() {
        let first = 18100;
        let held = std::net::TcpListener::bind(("0.0.0.0", first)).expect("test port free");
        let (_server, port) = bind_http(first).unwrap();
        assert!((first + 1..=first + 9).contains(&port), "{port}");
        drop(held);
    }

    fn shared(password: Option<&str>) -> Arc<Shared> {
        let opts = HostOptions { device_name: "T".into(), password: password.map(Into::into), require_approval: false, server: None };
        Arc::new(Shared::new("code".into(), 0, opts, crate::Perms::default(), Box::new(|_| {}), mpsc::channel().0))
    }

    /// The viewer's side of the handshake (rtc.ts pakeStart): X for `x`, then the key from the host's Y.
    fn viewer_pake(password: &str, x: Scalar) -> (String, impl Fn(&str) -> [u8; 32]) {
        let w = pw_scalar(password);
        let xb = (RistrettoPoint::mul_base(&x) + w * spake_m()).compress().to_bytes();
        (hex(&xb), move |y_hex: &str| {
            let yb: [u8; 32] = unhex(y_hex).unwrap().try_into().unwrap();
            let y = CompressedRistretto(yb).decompress().unwrap();
            pake_key(&xb, &yb, x * (y - w * spake_n()), &w)
        })
    }

    /// A whole password login as rtc.ts does it: step 1, then the offer proven under the PAKE key.
    /// `tamper` changes the step-2 token before it's sent.
    fn pw_login(sh: &Arc<Shared>, rt: &tokio::runtime::Runtime, password: &str, ip: &str, tamper: impl Fn(String) -> String) -> Result<String, u16> {
        let ip: IpAddr = ip.parse().unwrap();
        let (x, finish) = viewer_pake(password, random_scalar());
        let r = handle_offer(sh, rt.handle(), &format!("pw1.{x}"), "x", ip, Via::Internet, "", vec![]).map_err(|e| e.0)?;
        let v: serde_json::Value = serde_json::from_str(&r).unwrap();
        assert_eq!(v["type"], "pake");
        let key = hmac::Key::new(hmac::HMAC_SHA256, &finish(v["pake"].as_str().unwrap()));
        let tag = hex(hmac::sign(&key, format!("rd3|offer|{}|x", fingerprints(OFFER_SDP)).as_bytes()).as_ref());
        let token = tamper(format!("pw2.{}.{tag}", v["sid"].as_str().unwrap()));
        handle_offer(sh, rt.handle(), &token, "x", ip, Via::Internet, OFFER, vec![]).map_err(|e| e.0)
    }

    /// The same vector as rtc.test.ts, with x and y fixed: viewer and host must derive the same bytes.
    #[test]
    fn pake_vector() {
        let fixed = |s: &[u8]| Scalar::from_bytes_mod_order_wide(&sha512(&[s]));
        let (x, finish) = viewer_pake("correct horse", fixed(b"x"));
        let (y, key) = pake_respond(Some("correct horse"), &x, fixed(b"y")).unwrap();
        assert_eq!(hex(spake_m().compress().as_bytes()), SPAKE_M);
        assert_eq!(hex(spake_n().compress().as_bytes()), SPAKE_N);
        assert_eq!(x, PAKE_X);
        assert_eq!(hex(&y), PAKE_Y);
        assert_eq!(hex(&key), PAKE_K);
        assert_eq!(finish(PAKE_Y), key, "both sides hold the same key");

        let (x2, finish2) = viewer_pake("correct horsf", fixed(b"x"));
        let (y2, key2) = pake_respond(Some("correct horse"), &x2, fixed(b"y")).unwrap();
        assert_ne!(finish2(&hex(&y2)), key2, "a wrong password gets a different key, and Y alone gives nothing to check it against");
        assert!(pake_respond(Some("p"), "zz", fixed(b"y")).is_none());
        assert!(pake_respond(Some("p"), &"ff".repeat(32), fixed(b"y")).is_none(), "not a group element");
        assert!(pake_respond(Some("p"), &x[..62], fixed(b"y")).is_none());
    }

    const SPAKE_M: &str = "fca7e0ccdff66d025046d06c7608fcaaa8a20d172d3b0f94ea1a1e97cc1cb92e";
    const SPAKE_N: &str = "f0767ddecfc82f7330dc7326ee0aa17c97155f2e5cd49c88f3b450a474e5cf51";
    const PAKE_X: &str = "c4555806ed24d2f2431b51d130850c1cd097c85dd84d66c4a56da14f3eecea6e";
    const PAKE_Y: &str = "04f5a84163f517535a5ba4ee3acaad75ac9c46b78be91594550dd345def8fe42";
    const PAKE_K: &str = "2fb0cd6e8d77329a9d2345fedf32d84d179635ae93688ffcebabe20972c5bad7";

    /// Passwords only work through the handshake; each try is one live, counted guess.
    #[test]
    fn password_logins() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let sh = shared(Some("correct horse battery"));
        let ok = |r: Result<String, u16>| r.unwrap_err();
        assert_eq!(ok(pw_login(&sh, &rt, "correct horse battery", "10.0.0.1", |t| t)), 500, "right password: on to the (bad) SDP");
        assert_eq!(ok(pw_login(&sh, &rt, "correct horse batterz", "10.0.0.2", |t| t)), 401);
        assert_eq!(ok(pw_login(&sh, &rt, "correct horse battery", "10.0.0.3", |t| t.replace("pw2.", "pw2.0"))), 401, "unknown handshake");
        let v3 = proof("correct horse battery", OFFER_SDP, "x");
        let offer = |p: &str| handle_offer(&sh, rt.handle(), p, "x", "10.0.0.4".parse().unwrap(), Via::Internet, OFFER, vec![]).map_err(|e| e.0);
        assert_eq!(offer(&v3).unwrap_err(), 401, "a PBKDF2 proof of the password is refused: it could be cracked from a recording");

        // Single-use: the same step-2 token again fails.
        let (x, finish) = viewer_pake("correct horse battery", random_scalar());
        let ip = "10.0.0.5".parse().unwrap();
        let v: serde_json::Value = serde_json::from_str(&handle_offer(&sh, rt.handle(), &format!("pw1.{x}"), "x", ip, Via::Lan, "", vec![]).unwrap()).unwrap();
        let key = hmac::Key::new(hmac::HMAC_SHA256, &finish(v["pake"].as_str().unwrap()));
        let token = format!("pw2.{}.{}", v["sid"].as_str().unwrap(), hex(hmac::sign(&key, format!("rd3|offer|{}|x", fingerprints(OFFER_SDP)).as_bytes()).as_ref()));
        let step2 = || handle_offer(&sh, rt.handle(), &token, "x", ip, Via::Lan, OFFER, vec![]).map_err(|e| e.0);
        assert_eq!(step2().unwrap_err(), 500);
        assert_eq!(step2().unwrap_err(), 401, "a handshake is used up by its first offer");

        // No password set: step 1 still answers (same shape), the login fails.
        let none = shared(None);
        assert_eq!(ok(pw_login(&none, &rt, "anything at all", "10.0.0.6", |t| t)), 401);

        // Handshakes expire and are capped.
        let t0 = Instant::now();
        let mut p = Pakes::default();
        let first = p.add([1; 32], t0);
        let late = p.add([2; 32], t0);
        assert!(p.take(&late, t0 + PAKE_TTL).is_none(), "expired");
        let mut p = Pakes::default();
        let first2 = p.add([1; 32], t0);
        for _ in 0..MAX_PAKES {
            p.add([3; 32], t0);
        }
        assert!(p.take(&first2, t0).is_none(), "the oldest gave way");
        assert_eq!(p.0.len(), MAX_PAKES);
        drop(first);
    }

    /// Many addresses guessing the password: after GLOBAL_FAILS misses in a window, passwords answer
    /// 429 whether right or wrong, while the session code still gets through.
    #[test]
    fn password_guessing_from_many_ips_pauses_passwords() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let warned = Arc::new(Mutex::new(Vec::new()));
        let w = warned.clone();
        let opts = HostOptions { device_name: "T".into(), password: Some("password1".into()), require_approval: false, server: None };
        let on_event = Box::new(move |e| {
            if let HostEvent::WrongSecrets { count, passwords_paused } = e {
                w.lock().unwrap().push((count, passwords_paused));
            }
        });
        let sh = Arc::new(Shared::new("code".into(), 0, opts, crate::Perms::default(), on_event, mpsc::channel().0));
        let login = |p: &str, ip: &str| pw_login(&sh, &rt, p, ip, |t| t).unwrap_err();
        assert_eq!(login("password1", "10.0.0.1"), 500, "right password: on to the (bad) SDP");
        for i in 0..GLOBAL_FAILS {
            assert_eq!(login("guess", &format!("10.1.0.{i}")), 401);
        }
        assert_eq!(login("password1", "10.2.0.1"), 429, "right password, during the flood");
        assert_eq!(login("guess", "10.2.0.2"), 429);
        let code = proof("code", OFFER_SDP, "x");
        let offer = handle_offer(&sh, rt.handle(), &code, "x", "10.2.0.3".parse().unwrap(), Via::Internet, OFFER, vec![]);
        assert_eq!(offer.unwrap_err().0, 500, "the session code still works");
        assert_eq!(*warned.lock().unwrap(), [(WARN_FAILS, false), (GLOBAL_FAILS, true)], "told once, then once more when paused");

        let t0 = Instant::now();
        let mut l = Limiter::default();
        for i in 0..GLOBAL_FAILS {
            l.fail(IpAddr::from([10, 0, 0, i as u8]), t0);
        }
        assert!(l.flooded(t0 + Duration::from_secs(59)));
        assert!(!l.flooded(t0 + Duration::from_secs(60)));
    }

    /// A new code makes the old one useless.
    #[test]
    fn new_code_retires_the_old_one() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let sh = shared(None);
        let offer = |p: &str| handle_offer(&sh, rt.handle(), p, "x", "10.0.0.1".parse().unwrap(), Via::Lan, OFFER, vec![]).map_err(|e| e.0);
        assert_eq!(offer(&proof("code", OFFER_SDP, "x")).unwrap_err(), 500);
        sh.new_code();
        let code = sh.code.lock().unwrap().0.clone();
        assert!(crate::looks_like_code(&code) && code != "code");
        assert_eq!(offer(&proof("code", OFFER_SDP, "x")).unwrap_err(), 401);
        assert_eq!(offer(&proof(&code, OFFER_SDP, "x")).unwrap_err(), 500);
    }

    /// The HTTP endpoint against hostile clients: idle and slow connections are cut at READ_TIMEOUT,
    /// one IP can't hold more than MAX_CONNS_PER_IP connections, oversized bodies are refused from
    /// the header alone, and a normal offer still works.
    #[test]
    fn http_withstands_idle_slow_and_big_clients() {
        use std::io::{Read, Write};
        let rt = tokio::runtime::Runtime::new().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let (sh, h, st) = (shared(None), rt.handle().clone(), stop.clone());
        let server = std::thread::spawn(move || serve(listener, sh, h, st));
        let request = |req: &[u8]| {
            let mut c = TcpStream::connect(addr).unwrap();
            c.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            _ = c.write_all(req); // may fail: the server can refuse the connection
            let mut resp = String::new();
            _ = c.read_to_string(&mut resp);
            resp
        };

        // Idle connections fill this IP's slots...
        let idle: Vec<TcpStream> = (0..MAX_CONNS_PER_IP).map(|_| TcpStream::connect(addr).unwrap()).collect();
        std::thread::sleep(Duration::from_millis(200));
        // ...so one more is closed at once, without an answer.
        assert_eq!(request(b"GET / HTTP/1.1\r\n\r\n"), "");
        // Each idle one is cut off after READ_TIMEOUT, not held forever.
        let t0 = Instant::now();
        for mut c in idle {
            c.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut resp = String::new();
            _ = c.read_to_string(&mut resp);
            assert!(resp.starts_with("HTTP/1.1 408"), "{resp}");
        }
        assert!(t0.elapsed() < READ_TIMEOUT * 2, "{:?}", t0.elapsed());
        std::thread::sleep(Duration::from_millis(100)); // their threads give the slots back

        // A slow body (one byte, then nothing) is cut off at the deadline too.
        let resp = request(b"POST /offer?token=code HTTP/1.1\r\nContent-Length: 100\r\n\r\n{");
        assert!(resp.starts_with("HTTP/1.1 408"), "{resp}");
        // Too big: refused on the header, the body never read.
        let resp = request(format!("POST /offer?token=code HTTP/1.1\r\nContent-Length: {}\r\n\r\n", MAX_BODY + 1).as_bytes());
        assert!(resp.starts_with("HTTP/1.1 413"), "{resp}");
        assert!(request(&[b'a'; MAX_HEAD + 10]).starts_with("HTTP/1.1 431"));
        assert!(request(b"POST /offer HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n").starts_with("HTTP/1.1 411"));

        // Well-formed requests work as before.
        let resp = request(b"GET /?token=x HTTP/1.1\r\nHost: a\r\n\r\n");
        assert!(resp.starts_with("HTTP/1.1 200 OK\r\n") && resp.contains("text/html") && resp.contains("Access-Control-Allow-Origin: *"), "{resp}");
        assert!(request(b"OPTIONS /offer HTTP/1.1\r\n\r\n").starts_with("HTTP/1.1 204"));
        let resp = request(format!("POST /offer?token=nope&name=a HTTP/1.1\r\nContent-Length: {}\r\n\r\n{OFFER}", OFFER.len()).as_bytes());
        assert!(resp.starts_with("HTTP/1.1 401") && resp.ends_with("bad token"), "{resp}");
        let resp = request(b"POST /offer?token=code HTTP/1.1\r\nContent-Length: 2\r\nExpect: 100-continue\r\n\r\n{}");
        assert!(resp.starts_with("HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 400"), "an offer without a fingerprint: {resp}");

        stop.store(true, Ordering::Relaxed);
        _ = TcpStream::connect(addr);
        server.join().unwrap();
    }
}
