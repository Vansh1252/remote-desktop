//! Signaling (PROTOCOL.md §1): the HTTP offer endpoint, and the auth every offer goes through
//! whichever way it arrived (secrets, rate limit, resume tokens, the host user's approval).

use std::collections::HashMap;
use std::io::Read;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use webrtc::peer_connection::RTCIceServer;

use crate::{ApprovalRequest, HostEvent, MAX_NAME, Pending, Shared, Via, answer, clean, now_ms};

const APPROVAL_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_FAILS: u32 = 5;
const LOCKOUT: Duration = Duration::from_secs(60);
/// How long a resume token outlives its session, to cover an auto-reconnect after a network drop.
const RESUME_GRACE: Duration = Duration::from_secs(60);
/// SDP offer cap, for the HTTP body and the relayed `sdp` alike.
const MAX_BODY: usize = 64 * 1024;
static INDEX: &str = include_str!("../static/index.html");

#[derive(Debug, PartialEq)]
enum Auth {
    Code,
    Password,
    Resume,
}

/// Length leaks, contents don't: no early exit on the first differing byte.
fn ct_eq(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn check_secret(secret: &str, token: &str, password: Option<&str>) -> Option<Auth> {
    let code = ct_eq(secret, token);
    let pw = password.is_some_and(|p| ct_eq(secret, p));
    if pw {
        Some(Auth::Password)
    } else if code {
        Some(Auth::Code)
    } else {
        None
    }
}

/// Wrong secrets per IP: (count, window start). The 5th failure restarts the clock as a 60 s lockout.
#[derive(Default)]
pub(crate) struct Limiter(HashMap<IpAddr, (u32, Instant)>);

impl Limiter {
    fn blocked(&self, ip: IpAddr, now: Instant) -> bool {
        self.0.get(&ip).is_some_and(|&(n, t)| n >= MAX_FAILS && now.duration_since(t) < LOCKOUT)
    }

    fn fail(&mut self, ip: IpAddr, now: Instant) {
        self.0.retain(|_, (_, t)| now.duration_since(*t) < LOCKOUT);
        let e = self.0.entry(ip).or_insert((0, now));
        e.0 += 1;
        if e.0 == MAX_FAILS {
            e.1 = now;
        }
    }
}

/// Resume tokens (`hello.resume`): one per session, each `(token, when its session ended)`.
/// Valid while the session is live and for RESUME_GRACE after it ends. Single-use, but used up only
/// when a session started with it connects, so an attempt whose ICE fails doesn't burn it.
#[derive(Default)]
pub(crate) struct Resumes(Vec<(String, Option<Instant>)>);

impl Resumes {
    /// The session holding `token` is live.
    pub(crate) fn add(&mut self, token: &str) {
        self.0.push((token.to_owned(), None));
    }

    /// The session holding `token` ended on its own (not kicked): start its grace period.
    pub(crate) fn ended(&mut self, token: &str, now: Instant) {
        for (t, end) in &mut self.0 {
            if t == token {
                *end = Some(now);
            }
        }
    }

    pub(crate) fn revoke(&mut self, token: &str) {
        self.0.retain(|(t, _)| t != token);
    }

    pub(crate) fn clear(&mut self) {
        self.0.clear();
    }

    /// Whether `secret` is a valid token (it stays valid until `consume`d).
    fn valid(&mut self, secret: &str, now: Instant) -> bool {
        self.0.retain(|(_, end)| end.is_none_or(|e| now.duration_since(e) < RESUME_GRACE));
        self.0.iter().any(|(t, _)| ct_eq(secret, t))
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

/// Bind the HTTP server on `first`, or the next free port of the ten from `first` (§1).
pub(crate) fn bind_http(first: u16) -> Result<(tiny_http::Server, u16), String> {
    let mut last = String::new();
    for port in first..=first.saturating_add(9) {
        match tiny_http::Server::http(("0.0.0.0", port)) {
            Ok(s) => return Ok((s, port)),
            Err(e) => last = e.to_string(),
        }
    }
    Err(format!("ports {first}-{} unavailable: {last}", first.saturating_add(9)))
}

fn header(h: &str) -> tiny_http::Header {
    h.parse().unwrap()
}

pub(crate) fn serve(server: &tiny_http::Server, sh: Arc<Shared>, rt: tokio::runtime::Handle) {
    for req in server.incoming_requests() {
        let (sh, h) = (sh.clone(), rt.clone());
        // Own thread per request: an offer can wait 30 s for the host user's approval.
        // ponytail: unbounded thread-per-request; fine on a LAN, use a pool if ever exposed wider.
        std::thread::spawn(move || respond_http(req, &sh, &h));
    }
}

fn respond_http(mut req: tiny_http::Request, sh: &Arc<Shared>, rt: &tokio::runtime::Handle) {
    let url = req.url().to_owned();
    let (path, query) = url.split_once('?').unwrap_or((&url, ""));
    let resp = match (req.method(), path) {
        (tiny_http::Method::Get, "/") => {
            tiny_http::Response::from_string(INDEX).with_header(header("Content-Type: text/html; charset=utf-8"))
        }
        (tiny_http::Method::Options, "/offer") => tiny_http::Response::from_string("").with_status_code(204),
        (tiny_http::Method::Post, "/offer") => match offer(&mut req, query, sh, rt) {
            Ok(json) => tiny_http::Response::from_string(json).with_header(header("Content-Type: application/json")),
            Err((code, msg)) => tiny_http::Response::from_string(msg).with_status_code(code),
        },
        _ => tiny_http::Response::from_string("not found").with_status_code(404),
    };
    // CORS: the desktop app's viewer runs on its own origin. The secret is the access control.
    let cors = [
        header("Access-Control-Allow-Origin: *"),
        header("Access-Control-Allow-Methods: POST"),
        header("Access-Control-Allow-Headers: Content-Type"),
        header("Access-Control-Allow-Private-Network: true"),
    ];
    let resp = cors.into_iter().fold(resp, |r, h| r.with_header(h));
    _ = req.respond(resp);
}

fn offer(req: &mut tiny_http::Request, query: &str, sh: &Arc<Shared>, rt: &tokio::runtime::Handle) -> Result<String, (u16, String)> {
    let ip = req.remote_addr().map_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED), |a| a.ip());
    let mut body = String::new();
    // One byte over the cap is enough for handle_offer to see the body is too big.
    req.as_reader().take(MAX_BODY as u64 + 1).read_to_string(&mut body).map_err(|_| (400, "bad body".to_string()))?;
    let secret = param(query, "token").unwrap_or_default();
    let name = param(query, "name").unwrap_or_default();
    handle_offer(sh, rt, &secret, &name, ip, Via::Lan, &body, vec![])
}

/// The one offer path for both transports (HTTP §1, relay §5.1), so their auth can't drift apart:
/// rate limit, secret, body cap, approval, then answer. Blocks for up to the 30 s approval wait,
/// so call it from a plain thread, never an async worker.
#[allow(clippy::too_many_arguments)] // each is one field of the offer; a struct would only rename them
pub(crate) fn handle_offer(
    sh: &Arc<Shared>,
    rt: &tokio::runtime::Handle,
    secret: &str,
    name: &str,
    ip: IpAddr,
    via: Via,
    body: &str,
    ice: Vec<RTCIceServer>,
) -> Result<String, (u16, String)> {
    let name = clean(name, MAX_NAME);
    let name = Some(name.trim().to_owned()).filter(|n| !n.is_empty()).unwrap_or("Unknown device".into());

    let (ask, resumed) = {
        let mut lim = sh.limiter.lock().unwrap();
        let now = Instant::now();
        if lim.blocked(ip, now) {
            return Err((429, "too many attempts".into()));
        }
        let opts = sh.opts.lock().unwrap();
        let auth = check_secret(secret, &sh.token, opts.password.as_deref())
            .or_else(|| sh.resumes.lock().unwrap().valid(secret, now).then_some(Auth::Resume));
        match auth {
            Some(Auth::Password) => (false, None),
            Some(Auth::Resume) => (false, Some(secret.to_owned())),
            Some(Auth::Code) => (opts.require_approval, None),
            None => {
                lim.fail(ip, now);
                return Err((401, "bad token".into()));
            }
        }
    };

    // Trust boundary: cap the SDP size.
    if body.len() > MAX_BODY {
        return Err((413, "body too big".into()));
    }
    let expires_ms = now_ms() + APPROVAL_TIMEOUT.as_millis() as u64;
    let viewer = ApprovalRequest { name, ip: ip.to_string(), via, expires_ms };
    if ask && !approve(sh, viewer.clone()) {
        return Err((403, "declined".into()));
    }
    rt.block_on(answer(sh.clone(), body, viewer, resumed, ice)).map_err(|e| {
        log::warn!("offer failed: {e}");
        (500, e.to_string())
    })
}

/// Ask the host user. One request at a time; false on decline, timeout or another pending request.
fn approve(sh: &Shared, req: ApprovalRequest) -> bool {
    let (tx, rx) = mpsc::channel();
    let id = rand::random::<u64>();
    {
        let mut p = sh.pending.lock().unwrap();
        if p.is_some() {
            return false;
        }
        *p = Some(Pending { id, req: req.clone(), tx });
    }
    let ApprovalRequest { name, ip, via, expires_ms } = req;
    sh.emit(HostEvent::Request { name, ip, via, expires_ms });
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
        assert_eq!(check_secret("abc", "abc", None), Some(Auth::Code));
        assert_eq!(check_secret("password1", "abc", Some("password1")), Some(Auth::Password));
        assert_eq!(check_secret("abd", "abc", Some("password1")), None);
        assert_eq!(check_secret("", "abc", None), None);
        assert_eq!(param("token=a%2Bb+c&name=Bob%27s%20PC", "token").as_deref(), Some("a+b c"));
        assert_eq!(param("token=a%2Bb+c&name=Bob%27s%20PC", "name").as_deref(), Some("Bob's PC"));
        assert!(validate_options(HostOptions { device_name: "x".into(), password: Some("short".into()), require_approval: true, server: None }).is_err());
        assert_eq!(validate_options(HostOptions { device_name: " ".into(), password: Some("".into()), require_approval: true, server: None }).unwrap().password, None);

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

        assert!(!r.valid("", at));
        assert!(!r.valid("liv", at));
        assert!(r.valid("live", at), "valid while its session is live");
        assert!(r.valid("live", at), "an offer alone doesn't use it up");
        assert!(r.consume("live"), "the session started with it connected");
        assert!(!r.valid("live", at), "single-use");
        assert!(!r.consume("live"), "a second session with the same token must not connect");
        assert!(!r.valid("old", at), "expired 60 s after its session ended");
        assert!(!r.valid("kicked", at), "revoked");
        assert!(r.valid("ended", at), "still within its grace period");

        r.add("x");
        r.clear();
        assert!(!r.valid("x", at), "cleared by Disconnect");
    }

    #[test]
    fn port_fallback() {
        let first = 18100;
        let held = std::net::TcpListener::bind(("0.0.0.0", first)).expect("test port free");
        let (_server, port) = bind_http(first).unwrap();
        assert!((first + 1..=first + 9).contains(&port), "{port}");
        drop(held);
    }
}
