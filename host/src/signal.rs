//! Signaling (PROTOCOL.md §1): the HTTP offer endpoint, and the one decision every offer goes through
//! whichever way it arrived (`handle_offer`: rate limit, secret via `auth`, the host user's approval).

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{IpAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use ring::hmac;
use serde_json::json;
use webrtc::peer_connection::RTCIceServer;

use crate::auth::{
    Credential, GLOBAL_FAILS, account_answer, account_offer_ok, answer_mac, fingerprints, hex, pake_respond, proves,
    random_scalar,
};
use crate::discovery::lan_source;
use crate::{ApprovalRequest, HostEvent, MAX_NAME, Pending, Shared, Via, answer, clean, now_ms};

const APPROVAL_TIMEOUT: Duration = Duration::from_secs(30);
/// Wrong secrets from all IPs per LOCKOUT window that make the host user hear about it.
const WARN_FAILS: u32 = 5;
/// SDP offer cap, for the HTTP body and the relayed `sdp` alike.
const MAX_BODY: usize = 64 * 1024;
/// HTTP request headers cap.
const MAX_HEAD: usize = 8 * 1024;
/// Time for a whole HTTP request (headers and body) to arrive, and for the response to be taken.
const READ_TIMEOUT: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 10 });
/// Open HTTP connections, in all and per client IP. An offer holds one while it awaits approval.
const MAX_CONNS: usize = 32;
const MAX_CONNS_PER_IP: usize = 4;
static INDEX: &str = include_str!("../static/index.html");

/// How the answer proves we're the host the viewer meant (§1.1, §5.3).
enum Proof {
    /// HMAC with the key the offer was proven with (code, password, resume token).
    Mac(hmac::Key),
    /// Signed with our device key, under our account certificate.
    Account,
}

#[derive(Debug, PartialEq)]
enum Auth {
    Account,
    Code,
    Password,
    Resume,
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
        // This network only, like discovery: on a PC with a public address the port must not face the internet.
        let peer = stream.peer_addr().ok().map(|a| a.ip()).filter(|ip| lan_source(*ip));
        let Some(slot) = peer.and_then(|ip| conns.take(ip)) else {
            continue; // not from here, or over the cap: dropping the stream closes it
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
        let sid = sh.pakes.lock().unwrap().add(ip, key, now);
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

    let me = sh.online.lock().unwrap().id.clone(); // our ID on the server: account logins name it
    let (ask, resumed, code, key, cred) = {
        let mut lim = sh.limiter.lock().unwrap();
        let now = Instant::now();
        if lim.blocked(ip, now) {
            return Err((429, "too many attempts".into()));
        }
        let opts = sh.opts.lock().unwrap();
        let auth = if let Some((sid, tag)) = proof.strip_prefix("pw2.").and_then(|r| r.split_once('.')) {
            let k = sh.pakes.lock().unwrap().take(sid, now).filter(|_| opts.password.is_some());
            let cred = opts.password.clone().map(Credential::Password);
            k.filter(|k| proves(k, tag, &offer_fp, raw_name)).map(|k| (Auth::Password, Proof::Mac(k), None, cred))
        } else if let Some(tag) = proof.strip_prefix("v3.") {
            let (code, code_key) = sh.code.lock().unwrap().clone();
            if proves(&code_key, tag, &offer_fp, raw_name) {
                Some((Auth::Code, Proof::Mac(code_key), Some(code), None))
            } else {
                sh.resumes
                    .lock()
                    .unwrap()
                    .valid(tag, &offer_fp, raw_name, now)
                    .map(|(t, k, c)| (Auth::Resume, Proof::Mac(k), Some(t), c))
            }
        } else if let Some(cred) = proof.strip_prefix("ac1.") {
            // One of our account's PCs (§5.3). Only over the server: with no ID there is nothing to bind it to.
            let member = opts
                .account
                .as_ref()
                .zip(me.as_deref())
                .filter(|(a, me)| account_offer_ok(a, cred, &offer_fp, raw_name, me));
            // The device key was checked to be lowercase, as the revoked list is (§5.3).
            member.map(|(a, _)| {
                let by = Credential::Account { account: a.account_pub.clone(), device: cred[..64].to_owned() };
                (Auth::Account, Proof::Account, None, Some(by))
            })
        } else {
            None
        };
        match auth {
            Some((Auth::Resume, k, t, c)) => (false, t, None, k, c),
            Some((Auth::Code, k, code, _)) => (opts.require_approval, None, code, k, None),
            // Our own account: never asks, even with require_approval, and doesn't spend the code.
            Some((Auth::Account, k, _, c)) => (false, None, None, k, c),
            // Guessing from many addresses: right and wrong passwords alike get 429 (no oracle, no
            // count) until the window ends. Random codes and resume tokens don't need this, so they
            // keep working: the flood can only pause unattended password access.
            _ if lim.flooded(now) => return Err((429, "too many attempts".into())),
            Some((Auth::Password, k, _, c)) => (false, None, None, k, c),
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
    let local = rt.block_on(answer(sh.clone(), body, viewer, resumed, code, cred, ice)).map_err(|e| {
        log::warn!("offer failed: {e}");
        (500, e.to_string())
    })?;
    let mac = match key {
        Proof::Mac(k) => answer_mac(&k, &offer_fp, &local.sdp),
        Proof::Account => {
            let o = sh.opts.lock().unwrap();
            let signed = o.account.as_ref().zip(me.as_deref());
            let signed = signed.and_then(|(a, me)| account_answer(a, &offer_fp, &local.sdp, me));
            signed.ok_or((500, "signed out of the account".to_owned()))? // since the offer was checked
        }
    };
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
    use curve25519_dalek::ristretto::{CompressedRistretto, RistrettoPoint};
    use curve25519_dalek::scalar::Scalar;
    use ring::hmac;

    use super::*;
    use crate::auth::*;
    use crate::{HostOptions, validate_options};

    #[test]
    fn secret_and_rate_limit() {
        assert_eq!(param("token=a%2Bb+c&name=Bob%27s%20PC", "token").as_deref(), Some("a+b c"));
        assert_eq!(param("token=a%2Bb+c&name=Bob%27s%20PC", "name").as_deref(), Some("Bob's PC"));
        assert!(
            validate_options(HostOptions {
                device_name: "x".into(),
                password: Some("short".into()),
                require_approval: true,
                server: None,
                account: None
            })
            .is_err()
        );
        assert_eq!(
            validate_options(HostOptions {
                device_name: " ".into(),
                password: Some("".into()),
                require_approval: true,
                server: None,
                account: None
            })
            .unwrap()
            .password,
            None
        );
        let opt = |pw: Option<&str>, server: &str| {
            validate_options(HostOptions {
                device_name: "x".into(),
                password: pw.map(Into::into),
                require_approval: true,
                server: Some(server.into()),
                account: None,
            })
        };
        assert!(opt(Some("elevenchars"), "").is_err());
        assert!(opt(Some("twelve chars"), "").is_ok());
        assert!(opt(Some("0123 4567 89ab cdef"), "").is_err(), "the viewer would take it for a session code");
        // Plain http only to this network: the device key would cross the internet in clear text.
        for ok in [
            "https://connect.example.com",
            "http://192.168.1.5:8090",
            "http://localhost:8090/rd",
            "http://[::1]:80",
            "http://[fd00::1]",
            "http://100.101.1.2",
            "http://homeserver:8090",
        ] {
            assert!(opt(None, ok).is_ok(), "{ok}");
        }
        for bad in [
            "http://connect.example.com",
            "http://8.8.8.8:80",
            "http://[2001:db8::1]",
            "http://user@evil.example",
            "http://100.128.0.1",
            "http://evil@pc",
        ] {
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
        r.add("live", None);
        r.add("ended", None);
        r.add("old", None);
        r.add("kicked", None);
        r.ended("ended", t0 + Duration::from_secs(10));
        r.ended("old", t0);
        r.revoke("kicked");
        let at = t0 + Duration::from_secs(65);
        let ok = |r: &mut Resumes, t: &str| {
            r.valid(&proof(t, OFFER_SDP, "n")[3..], &fingerprints(OFFER_SDP), "n", at).is_some()
        };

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

        r.add("x", None);
        r.clear();
        assert!(!ok(&mut r, "x"), "cleared by Disconnect");

        let (aa, bb) = ("aa".repeat(32), "bb".repeat(32));
        let mut opts = shared(None).opts.lock().unwrap().clone();
        opts.account = Some(host_account(&[&aa]));
        let by = |o: &HostOptions, device: &str| {
            let account = o.account.as_ref().unwrap().account_pub.clone();
            Some(Credential::Account { account, device: device.into() })
        };
        r.add("pc1", by(&opts, &aa));
        r.add("pc2", by(&opts, &bb));
        r.add("code", None);
        r.drop_invalid(&opts);
        assert!(!ok(&mut r, "pc1"), "its device key was revoked");
        assert!(ok(&mut r, "pc2") && ok(&mut r, "code"), "other sessions' tokens stay");
        opts.account.as_mut().unwrap().account_pub = "cc".repeat(32);
        r.drop_invalid(&opts);
        assert!(!ok(&mut r, "pc2"), "the password changed: a new account key");
        r.add("pc3", by(&opts, &bb));
        opts.account = None;
        r.drop_invalid(&opts);
        assert!(!ok(&mut r, "pc3") && ok(&mut r, "code"), "signed out; a session code's token stays");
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
        let opts = HostOptions {
            device_name: "T".into(),
            password: password.map(Into::into),
            require_approval: false,
            server: None,
            account: None,
        };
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
    fn pw_login(
        sh: &Arc<Shared>,
        rt: &tokio::runtime::Runtime,
        password: &str,
        ip: &str,
        tamper: impl Fn(String) -> String,
    ) -> Result<String, u16> {
        let ip: IpAddr = ip.parse().unwrap();
        let (x, finish) = viewer_pake(password, random_scalar());
        let r =
            handle_offer(sh, rt.handle(), &format!("pw1.{x}"), "x", ip, Via::Internet, "", vec![]).map_err(|e| e.0)?;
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
        assert_ne!(
            finish2(&hex(&y2)),
            key2,
            "a wrong password gets a different key, and Y alone gives nothing to check it against"
        );
        assert!(pake_respond(Some("p"), "zz", fixed(b"y")).is_none());
        assert!(pake_respond(Some("p"), &"ff".repeat(32), fixed(b"y")).is_none(), "not a group element");
        assert!(pake_respond(Some("p"), &x[..62], fixed(b"y")).is_none());
    }

    const SPAKE_M: &str = "fca7e0ccdff66d025046d06c7608fcaaa8a20d172d3b0f94ea1a1e97cc1cb92e";
    const SPAKE_N: &str = "f0767ddecfc82f7330dc7326ee0aa17c97155f2e5cd49c88f3b450a474e5cf51";
    const PAKE_X: &str = "c4555806ed24d2f2431b51d130850c1cd097c85dd84d66c4a56da14f3eecea6e";
    const PAKE_Y: &str = "04f5a84163f517535a5ba4ee3acaad75ac9c46b78be91594550dd345def8fe42";
    const PAKE_K: &str = "2fb0cd6e8d77329a9d2345fedf32d84d179635ae93688ffcebabe20972c5bad7";

    // Account vectors (§5.3), from Node's own Ed25519 (rtc.test.ts and the server tests pin the same ones).
    // Seeds: account 0a×32, this host's device 0d×32, a viewer's device 0e×32.
    const A_PUB: &str = "43a72e714401762df66b68c26dfbdf2682aaec9f2474eca4613e424a0fbafd3c";
    const H_CERT: &str = "0d39919e5660a2dda7ab4abe68c0f7bc855d797ddeea5b7414d0f5043ddb7d2b360a6504eeb3fc8f052dd927078deec1cb12828cb37c9bb776f81f3239ef130c";
    const V_PUB: &str = "0beef5a9e679e6a3e134fe27837bff32c7cb5f5d44ea09bcb0e542bad6a4c0cc";
    /// The viewer's `ac1.` credential for OFFER, name "x", device 123456789.
    const V_CRED: &str = "0beef5a9e679e6a3e134fe27837bff32c7cb5f5d44ea09bcb0e542bad6a4c0ccf16604f399a22fbe5767ed1272552b2cc2accbaf19ed0a5ba0b911b676e130ae9e8f34902314c1f26fb63564f91e842cf6aada5e706d080201945755f31f390c56356068c5f5bdb5ad1eb9556fdb4f5953aef90db1eda051cfe528b999e1fbe0b6155b226fb4fe55a1ea98cae8c3e0c938fd8794d21961f8e44fa0b8da33fc07";
    /// The host's answer `mac` for that offer and an answer with fingerprint sha-256 12:34.
    const H_ANSWER: &str = "91a28a0b74381593a4d9469579208926afc8ad82c8839b7644359b9eba9a4b3a0d39919e5660a2dda7ab4abe68c0f7bc855d797ddeea5b7414d0f5043ddb7d2b360a6504eeb3fc8f052dd927078deec1cb12828cb37c9bb776f81f3239ef130c9da8e92595aaf15f52e821704b8c4ab432ae47e7fc4d8cc4200264dc04d58686da8a003bc2df4da26117420894a2a437378bdcb7a6bc522b42f78a7b9ef7380c";

    fn host_account(revoked: &[&str]) -> crate::Account {
        crate::Account {
            token: "t".into(),
            account_pub: A_PUB.into(),
            device_seed: "0d".repeat(32),
            cert: H_CERT.into(),
            revoked: revoked.iter().map(|r| r.to_string()).collect(),
        }
    }

    /// A credential as a viewer makes it: device `seed`, certified by account `signer`, for device `id`.
    fn cred(seed: u8, signer: u8, id: &str) -> String {
        use ring::signature::{Ed25519KeyPair, KeyPair};
        let pair = |b: u8| Ed25519KeyPair::from_seed_unchecked(&[b; 32]).unwrap();
        let (dev, acct) = (pair(seed), pair(signer));
        let cert = acct.sign(format!("rd-account|cert|{}", hex(dev.public_key().as_ref())).as_bytes());
        let sig = dev.sign(format!("rd4|offer|{}|x|{id}", fingerprints(OFFER_SDP)).as_bytes());
        format!("ac1.{}{}{}", hex(dev.public_key().as_ref()), hex(cert.as_ref()), hex(sig.as_ref()))
    }

    /// Our own account (§5.3): a device key the account certified gets in without a prompt; another
    /// account's, a revoked one, or one meant for another of our PCs doesn't.
    #[test]
    fn account_logins() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let opts = HostOptions {
            device_name: "T".into(),
            password: None,
            require_approval: true,
            server: None,
            account: Some(host_account(&[])),
        };
        let sh = Arc::new(Shared::new(
            "code".into(),
            0,
            validate_options(opts).unwrap(),
            crate::Perms::default(),
            Box::new(|_| {}),
            mpsc::channel().0,
        ));
        assert_eq!(cred(0x0e, 0x0a, "123456789"), format!("ac1.{V_CRED}"), "ring signs as Node does");
        let offer = |p: &str, ip: &str| {
            handle_offer(&sh, rt.handle(), p, "x", ip.parse().unwrap(), Via::Internet, OFFER, vec![]).map_err(|e| e.0)
        };
        let mine = format!("ac1.{V_CRED}");
        assert_eq!(offer(&mine, "10.0.0.9").unwrap_err(), 401, "no ID yet: account logins can't work");
        sh.online.lock().unwrap().id = Some("123456789".into());
        // Approval is on, so anything that asked would wait 30 s for nobody: 500 means it went straight on.
        assert_eq!(offer(&mine, "10.0.0.1").unwrap_err(), 500, "certified, no prompt");
        assert_eq!(offer(&cred(0x0e, 0x0b, "123456789"), "10.0.0.2").unwrap_err(), 401, "another account's PC");
        assert_eq!(offer(&cred(0x0e, 0x0a, "987654321"), "10.0.0.3").unwrap_err(), 401, "meant for another of our PCs");
        assert_eq!(offer(&mine[..mine.len() - 2], "10.0.0.4").unwrap_err(), 401, "truncated");
        assert_eq!(offer(&format!("v3.{}", &V_CRED[..64]), "10.0.0.5").unwrap_err(), 401, "not a code proof");

        sh.opts.lock().unwrap().account = Some(host_account(&[V_PUB]));
        assert_eq!(offer(&mine, "10.0.0.6").unwrap_err(), 401, "revoked");
        assert_eq!(
            offer(&cred(0x0f, 0x0a, "123456789"), "10.0.0.7").unwrap_err(),
            500,
            "another of our PCs still gets in"
        );
        sh.opts.lock().unwrap().account = None;
        assert_eq!(offer(&mine, "10.0.0.8").unwrap_err(), 401, "signed out");

        // Our answer: our own credential over both fingerprints and our ID.
        let answer = "v=0\r\na=fingerprint:sha-256 12:34\r\n";
        let a = host_account(&[]);
        assert_eq!(crate::auth::account_answer(&a, &fingerprints(OFFER_SDP), answer, "123456789").unwrap(), H_ANSWER);

        let check = |a: crate::Account| {
            validate_options(HostOptions {
                device_name: "x".into(),
                password: None,
                require_approval: true,
                server: None,
                account: Some(a),
            })
        };
        let upper =
            crate::Account { account_pub: A_PUB.to_uppercase(), revoked: vec![V_PUB.to_uppercase()], ..a.clone() };
        let ok = check(upper).unwrap().account.unwrap();
        assert_eq!((ok.account_pub.as_str(), ok.revoked[0].as_str()), (A_PUB, V_PUB), "lowercased");
        let bad = [
            crate::Account { token: "".into(), ..a.clone() },
            crate::Account { token: "a b".into(), ..a.clone() },
            crate::Account { account_pub: "zz".repeat(32), ..a.clone() },
            crate::Account { device_seed: "0e".repeat(32), ..a.clone() }, // the cert is for another device key
            crate::Account { cert: "00".repeat(64), ..a.clone() },
            crate::Account { revoked: vec!["ab".into()], ..a.clone() },
            crate::Account { revoked: vec![V_PUB.into(); crate::auth::MAX_REVOKED + 1], ..a.clone() },
        ];
        for b in bad {
            assert!(check(b).is_err());
        }
        assert_eq!(format!("{:?}", check(a).unwrap().account), "Some(Account { .. })", "never logged");
    }

    /// Passwords only work through the handshake; each try is one live, counted guess.
    #[test]
    fn password_logins() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let sh = shared(Some("correct horse battery"));
        let ok = |r: Result<String, u16>| r.unwrap_err();
        assert_eq!(
            ok(pw_login(&sh, &rt, "correct horse battery", "10.0.0.1", |t| t)),
            500,
            "right password: on to the (bad) SDP"
        );
        assert_eq!(ok(pw_login(&sh, &rt, "correct horse batterz", "10.0.0.2", |t| t)), 401);
        assert_eq!(
            ok(pw_login(&sh, &rt, "correct horse battery", "10.0.0.3", |t| t.replace("pw2.", "pw2.0"))),
            401,
            "unknown handshake"
        );
        let v3 = proof("correct horse battery", OFFER_SDP, "x");
        let offer = |p: &str| {
            handle_offer(&sh, rt.handle(), p, "x", "10.0.0.4".parse().unwrap(), Via::Internet, OFFER, vec![])
                .map_err(|e| e.0)
        };
        assert_eq!(
            offer(&v3).unwrap_err(),
            401,
            "a PBKDF2 proof of the password is refused: it could be cracked from a recording"
        );

        // Single-use: the same step-2 token again fails.
        let (x, finish) = viewer_pake("correct horse battery", random_scalar());
        let ip = "10.0.0.5".parse().unwrap();
        let v: serde_json::Value = serde_json::from_str(
            &handle_offer(&sh, rt.handle(), &format!("pw1.{x}"), "x", ip, Via::Lan, "", vec![]).unwrap(),
        )
        .unwrap();
        let key = hmac::Key::new(hmac::HMAC_SHA256, &finish(v["pake"].as_str().unwrap()));
        let token = format!(
            "pw2.{}.{}",
            v["sid"].as_str().unwrap(),
            hex(hmac::sign(&key, format!("rd3|offer|{}|x", fingerprints(OFFER_SDP)).as_bytes()).as_ref())
        );
        let step2 = || handle_offer(&sh, rt.handle(), &token, "x", ip, Via::Lan, OFFER, vec![]).map_err(|e| e.0);
        assert_eq!(step2().unwrap_err(), 500);
        assert_eq!(step2().unwrap_err(), 401, "a handshake is used up by its first offer");

        // No password set: step 1 still answers (same shape), the login fails.
        let none = shared(None);
        assert_eq!(ok(pw_login(&none, &rt, "anything at all", "10.0.0.6", |t| t)), 401);

        // Handshakes expire and are capped.
        let t0 = Instant::now();
        let mut p = Pakes::default();
        let ip = |n: u32| IpAddr::from(std::net::Ipv4Addr::from(0x0a00_0000 + n));
        let first = p.add(ip(0), [1; 32], t0);
        let late = p.add(ip(0), [2; 32], t0);
        assert!(p.take(&late, t0 + PAKE_TTL).is_none(), "expired");
        let mut p = Pakes::default();
        let first2 = p.add(ip(0), [1; 32], t0);
        for _ in 0..MAX_PAKES {
            p.add(ip(1), [3; 32], t0);
        }
        assert_eq!(p.0.len(), 1 + MAX_PAKES_PER_IP, "one client only pushes out its own");
        assert!(p.take(&first2, t0).is_some());
        let first2 = p.add(ip(0), [1; 32], t0);
        for n in 0..MAX_PAKES as u32 {
            p.add(ip(100 + n), [3; 32], t0);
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
        let opts = HostOptions {
            device_name: "T".into(),
            password: Some("password1".into()),
            require_approval: false,
            server: None,
            account: None,
        };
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
        let offer =
            handle_offer(&sh, rt.handle(), &code, "x", "10.2.0.3".parse().unwrap(), Via::Internet, OFFER, vec![]);
        assert_eq!(offer.unwrap_err().0, 500, "the session code still works");
        assert_eq!(
            *warned.lock().unwrap(),
            [(WARN_FAILS, false), (GLOBAL_FAILS, true)],
            "told once, then once more when paused"
        );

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
        let offer = |p: &str| {
            handle_offer(&sh, rt.handle(), p, "x", "10.0.0.1".parse().unwrap(), Via::Lan, OFFER, vec![])
                .map_err(|e| e.0)
        };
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
        let resp =
            request(format!("POST /offer?token=code HTTP/1.1\r\nContent-Length: {}\r\n\r\n", MAX_BODY + 1).as_bytes());
        assert!(resp.starts_with("HTTP/1.1 413"), "{resp}");
        assert!(request(&[b'a'; MAX_HEAD + 10]).starts_with("HTTP/1.1 431"));
        assert!(request(b"POST /offer HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n").starts_with("HTTP/1.1 411"));

        // Well-formed requests work as before.
        let resp = request(b"GET /?token=x HTTP/1.1\r\nHost: a\r\n\r\n");
        assert!(
            resp.starts_with("HTTP/1.1 200 OK\r\n")
                && resp.contains("text/html")
                && resp.contains("Access-Control-Allow-Origin: *"),
            "{resp}"
        );
        assert!(request(b"OPTIONS /offer HTTP/1.1\r\n\r\n").starts_with("HTTP/1.1 204"));
        let resp = request(
            format!("POST /offer?token=nope&name=a HTTP/1.1\r\nContent-Length: {}\r\n\r\n{OFFER}", OFFER.len())
                .as_bytes(),
        );
        assert!(resp.starts_with("HTTP/1.1 401") && resp.ends_with("bad token"), "{resp}");
        let resp = request(b"POST /offer?token=code HTTP/1.1\r\nContent-Length: 2\r\nExpect: 100-continue\r\n\r\n{}");
        assert!(
            resp.starts_with("HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 400"),
            "an offer without a fingerprint: {resp}"
        );

        stop.store(true, Ordering::Relaxed);
        _ = TcpStream::connect(addr);
        server.join().unwrap();
    }
}
