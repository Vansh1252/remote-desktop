mod auth;
mod capture;
mod channel;
mod discovery;
mod feedback;
mod files;
mod input;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod mac;
mod platform;
#[cfg(target_os = "linux")]
mod portal;
mod relay;
mod session;
mod signal;
mod state;
mod types;
mod vault;
#[cfg(target_os = "linux")]
mod x11;

use std::net::{Ipv4Addr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::json;

pub use discovery::discover;
pub use files::received_dir;
use input::Rect;
pub use platform::{clipboard_seq, clipboard_text, cursor_shape, device_name, set_clipboard_text};
use session::{answer, ice_servers};
use state::{Pending, Shared};
pub use types::*;
pub use vault::{seal, unseal};

type Res<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

pub const DEFAULT_PORT: u16 = 8080;
pub const DISCOVERY_PORT: u16 = 8081;
/// How long `discover` listens for replies (PROTOCOL §2).
pub const DISCOVER_TIMEOUT: Duration = Duration::from_millis(1200);
const MAX_FILE: u64 = 4 << 30;
const MAX_CHAT: usize = 4096;
/// Device and viewer names, in characters.
const MAX_NAME: usize = 64;
/// Every data channel message, as serialized UTF-8 (PROTOCOL §3; the SCTP max-message-size we
/// advertise, and Chrome's).
const MAX_MSG: usize = 256 * 1024;
/// Non-trickle answers wait for gathering; an unreachable STUN/TURN server must not stall the viewer.
const GATHER_TIMEOUT: Duration = Duration::from_secs(5);
/// Encoded frames waiting for the network; capture blocks (and so drops frames) beyond this.
const FRAME_QUEUE: usize = 8;
/// RTP payload size cap, as webrtc-rs uses: fits a 1280-byte path MTU after IP/UDP/SRTP overhead.
const RTP_MTU: usize = 1200;
/// Host pointer poll: ≤ 30 cursor messages per second.
const CURSOR_EVERY: Duration = Duration::from_millis(33);
/// Host clipboard poll, in cursor ticks (~500 ms).
const CLIP_EVERY_TICKS: u64 = 15;
/// Interceptor slot for ViewerFeedback: after every built-in one (the highest is 13_000), so they
/// have all seen the RTCP first.
const FEEDBACK_SLOT: usize = 14_000;
/// Messages waiting for the data channel. Past half full, cursor updates are dropped; when full,
/// everything is (a viewer that stopped reading must not grow our memory).
const OUT_QUEUE: usize = 256;
/// Bytes the data channel may hold unacknowledged before sends wait (webrtc-rs default: unbounded).
const DC_SEND_LIMIT: usize = 4 << 20;
/// An answered offer whose viewer never connects is dropped after this.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(60);
/// `KeyboardEvent.code` values are ≤ 20 characters; anything longer is junk (and log spam).
const MAX_KEY_CODE: usize = 32;
/// Typed text per message, bytes: the viewer sends at most 1000 characters at a time.
const MAX_TEXT: usize = 4096;
/// Monitor switches restart capture: at most one per this long.
const MONITOR_EVERY: Duration = Duration::from_millis(250);

/// `s` without control characters or the invisible format characters that change how text reads
/// (a right-to-left override shows "invoice\u{202E}fdp.exe" as "invoiceexe.pdf"), at most `max` chars.
fn clean(s: &str, max: usize) -> String {
    let format = |c: char| matches!(c, '\u{061C}' | '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}');
    s.chars().filter(|&c| !c.is_control() && !format(c)).take(max).collect()
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

fn new_token() -> String {
    format!("{:016x}", rand::random::<u64>())
}

// ---- Host ----

/// A running host: HTTP signaling on `port`, LAN discovery on 8081, the connection server link when
/// `server` is set, one remote viewer at a time. Dropping it stops everything.
pub struct Host {
    pub port: u16,
    pub addresses: Vec<String>,
    sh: Arc<Shared>,
    stop: Arc<AtomicBool>,
    threads: Vec<std::thread::JoinHandle<()>>,
    /// Runs every session and the relay; HTTP threads block_on it.
    rt: Option<tokio::runtime::Runtime>,
    relay: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl Host {
    /// Listens on `port`, or the next free one of the ten from it (see `Host::port`). `perms` apply
    /// from the first viewer on. `on_event` is called from engine threads; keep it quick and don't
    /// call back into `Host` from it. On a Wayland desktop this waits until the user answered its question about
    /// sharing the screen (the first time; see portal.rs). On a Mac it fails until the user allowed it (mac.rs).
    pub fn start(
        port: u16,
        opts: HostOptions,
        perms: Perms,
        on_event: impl Fn(HostEvent) + Send + Sync + 'static,
    ) -> Result<Host, String> {
        let opts = validate_options(opts)?;
        #[cfg(windows)]
        let _ = enigo::set_dpi_awareness(); // pixel-exact absolute moves at 125%/150% scaling
        #[cfg(target_os = "macos")]
        {
            // The tests that start a host don't look at the screen.
            if !cfg!(test) {
                mac::allowed()?;
            }
            mac::no_nap();
        }
        let (listener, port) = signal::bind_http(port)?;
        let token = new_token();
        let rt = tokio::runtime::Runtime::new().map_err(|e| format!("tokio runtime: {e}"))?;
        #[cfg(target_os = "linux")]
        let portal = linux::wayland().then(|| portal::Portal::open(rt.handle())).transpose()?;

        let (input_tx, input_rx) = mpsc::channel::<(input::Msg, Rect, bool)>();
        std::thread::spawn(move || {
            let mut inj = match input::Injector::new() {
                Ok(i) => i,
                Err(e) => return log::error!("input disabled: {e}"),
            };
            for (msg, rect, guest) in input_rx {
                // Someone let in for one session can't use it to change what they're allowed, or to let themselves back in.
                if !(guest && inj.on_own_window(&msg)) {
                    inj.handle(&msg, rect);
                }
            }
        });

        let relay_server = opts.server.clone();
        let sh = Arc::new(Shared::new(token, port, opts, perms, Box::new(on_event), input_tx));
        let stop = Arc::new(AtomicBool::new(false));
        #[cfg(target_os = "linux")]
        if let Some(p) = portal {
            let s = sh.clone();
            p.on_closed(move || {
                s.kick_all();
                s.emit(HostEvent::Stopped);
            });
        }
        let (s, h, st) = (sh.clone(), rt.handle().clone(), stop.clone());
        let mut threads = vec![std::thread::spawn(move || signal::serve(listener, s, h, st))];
        match UdpSocket::bind(("0.0.0.0", DISCOVERY_PORT)) {
            Ok(sock) => {
                let (s, st) = (sh.clone(), stop.clone());
                threads.push(std::thread::spawn(move || discovery::discovery_responder(sock, s, st)));
            }
            Err(e) => log::warn!("LAN discovery off (UDP {DISCOVERY_PORT}: {e})"),
        }
        // Empty when the PC has no LAN address: the UI says so rather than showing a fake one.
        // Only those `signal::serve` answers on.
        let lan = discovery::local_ipv4().into_iter().filter(|ip| discovery::lan_source((*ip).into()));
        let addresses: Vec<String> = lan.map(|ip| ip.to_string()).collect();
        let host = Host { port, addresses, sh, stop, threads, rt: Some(rt), relay: Mutex::default() };
        host.restart_relay(relay_server);
        Ok(host)
    }

    /// The current session code (64 random bits as 16 hex digits). Changes after each session it let in.
    pub fn token(&self) -> String {
        self.sh.code.lock().unwrap().0.clone()
    }

    pub fn options(&self) -> HostOptions {
        self.sh.opts.lock().unwrap().clone()
    }

    /// Password must be ≥ 12 characters (empty = none). A changed `server` reconnects the relay.
    pub fn update_options(&self, opts: HostOptions) -> Result<(), String> {
        let opts = validate_options(opts)?;
        let changed = {
            let mut o = self.sh.opts.lock().unwrap();
            if o.password != opts.password {
                self.sh.pakes.lock().unwrap().clear();
            }
            // The relay registers with the login token and name (§5.3): a change re-registers.
            let token = |o: &HostOptions| o.account.as_ref().map(|a| a.token.clone());
            let relink = token(&o) != token(&opts) || o.device_name != opts.device_name;
            let changed = o.server != opts.server || (relink && opts.server.is_some());
            *o = opts;
            changed.then(|| o.server.clone())
        };
        self.sh.drop_invalid();
        if let Some(server) = changed {
            self.restart_relay(server);
        }
        Ok(())
    }

    fn restart_relay(&self, server: Option<String>) {
        let mut relay = self.relay.lock().unwrap();
        if let Some(old) = relay.take() {
            old.abort();
        }
        match server {
            Some(s) => {
                let rt = self.rt.as_ref().expect("set until drop");
                *relay = Some(rt.spawn(relay::run(self.sh.clone(), s, relay::identity_path())));
            }
            None => self.sh.set_online(Online::default()),
        }
    }

    /// Internet registration state (`off` when no server is set).
    pub fn online(&self) -> Online {
        self.sh.online.lock().unwrap().clone()
    }

    pub fn permissions(&self) -> Perms {
        self.sh.perms()
    }

    /// Applies to the current viewer (who is told) and later ones.
    pub fn set_permissions(&self, perms: Perms) {
        *self.sh.perms.lock().unwrap() = perms;
        if !perms.control {
            self.sh.release_all();
        }
        if let Some(l) = self.sh.live() {
            l.send(json!({"t": "perms", "perms": perms}));
        }
    }

    /// The viewer waiting for Accept/Decline, if any.
    pub fn pending(&self) -> Option<ApprovalRequest> {
        self.sh.pending.lock().unwrap().as_ref().map(|p| p.req.clone())
    }

    pub fn session(&self) -> Option<SessionInfo> {
        let l = self.sh.live()?;
        Some(SessionInfo {
            name: l.name.clone(),
            ip: l.ip.clone(),
            via: l.via,
            since_ms: l.since_ms,
            perms: self.sh.perms(),
        })
    }

    /// Accept or decline pending request `id` (no-op if it's gone: timed out, or replaced by another).
    pub fn respond(&self, id: u32, accept: bool) {
        let mut p = self.sh.pending.lock().unwrap();
        if let Some(p) = p.take_if(|p| p.id == id) {
            _ = p.tx.send(accept);
        }
    }

    /// Chat from the host user to the viewer (dropped if nobody is connected).
    pub fn send_chat(&self, text: &str) {
        if let Some(l) = self.sh.live() {
            l.send(json!({"t": "chat", "text": text}));
        }
    }

    /// Ends the session (and any viewer still connecting), and revokes every resume token so
    /// nobody comes back without asking again.
    pub fn disconnect_viewer(&self) {
        self.sh.resumes.lock().unwrap().clear();
        // Cut its input off now, not once the session task has closed the connection.
        if let Some(l) = self.sh.live() {
            l.stop.store(true, Ordering::Relaxed);
        }
        self.sh.kick_all();
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        if let Some(p) = self.sh.pending.lock().unwrap().take() {
            _ = p.tx.send(false); // whatever is pending is declined
        }
        self.stop.store(true, Ordering::Relaxed);
        self.sh.kick_all();
        // The HTTP thread blocks in accept: wake it with a loopback connection, after which it sees
        // `stop` and closes the listener, so "Stop sharing" -> "Start sharing" can bind the port again.
        // Poke until it's gone (bounded: a full accept backlog can refuse a poke).
        let (loopback, deadline) = ((Ipv4Addr::LOCALHOST, self.port).into(), Instant::now() + Duration::from_secs(1));
        while !self.threads[0].is_finished() && Instant::now() < deadline {
            _ = std::net::TcpStream::connect_timeout(&loopback, Duration::from_millis(200));
            std::thread::sleep(Duration::from_millis(5));
        }
        for t in self.threads.drain(..) {
            _ = t.join();
        }
        if let Some(r) = self.relay.lock().unwrap().take() {
            r.abort();
        }
        #[cfg(target_os = "linux")]
        if let Some(p) = portal::current() {
            p.close();
        }
        // Dropped sessions run their guards (stop capture, release keys). Shut down on a plain thread:
        // tokio panics if a runtime is dropped inside async code, and we can't know our caller.
        if let Some(rt) = self.rt.take() {
            _ = std::thread::spawn(move || rt.shutdown_timeout(Duration::from_secs(1))).join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stop_frees_the_port() {
        let opts = HostOptions {
            device_name: "t".into(),
            password: None,
            require_approval: false,
            server: None,
            account: None,
        };
        for _ in 0..2 {
            let host = Host::start(18080, opts.clone(), Perms::default(), |_| {}).expect("start");
            let port = host.port;
            drop(host);
            std::net::TcpListener::bind(("0.0.0.0", port)).expect("port still bound after Host drop");
        }
    }

    #[test]
    fn clean_strips_controls_and_bidi() {
        assert_eq!(clean("invoice\u{202E}fdp.exe", 64), "invoicefdp.exe");
        assert_eq!(clean("a\u{200B}b\u{200F}c\u{2066}d\u{2069}e\u{FEFF}f\u{061C}g", 64), "abcdefg");
        assert_eq!(clean("tab\there\nnul\u{0}del\u{7F}", 64), "tabherenuldel");
        assert_eq!(clean("Zoë's PC — 日本", 64), "Zoë's PC — 日本");
        assert_eq!(clean("\u{202E}abcdef", 3), "abc", "max counts kept characters");
        let opts = HostOptions {
            device_name: " \u{202E}PC ".into(),
            password: None,
            require_approval: true,
            server: None,
            account: None,
        };
        assert_eq!(validate_options(opts).unwrap().device_name, "PC");
    }
}
