mod capture;
mod discovery;
mod files;
mod input;
mod relay;
mod signal;
mod vault;

use std::collections::VecDeque;
use std::io::Write;
use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rtc::interceptor::{Attribute, Interceptor, Packet, Registry, Slot, StreamInfo, TaggedPacket};
use rtc::peer_connection::configuration::media_engine::MIME_TYPE_H264;
use rtc::peer_connection::configuration::setting_engine::{SctpMaxMessageSize, SettingEngineBuilder};
use rtc::rtcp::payload_feedbacks::full_intra_request::FullIntraRequest;
use rtc::rtcp::payload_feedbacks::picture_loss_indication::PictureLossIndication;
use rtc::rtcp::receiver_report::ReceiverReport;
use rtc::rtp_transceiver::rtp_sender::{
    RTCRtpCodec, RTCRtpCodecParameters, RTCRtpCodingParameters, RTCRtpEncodingParameters, RtpCodecKind,
};
use rtc::sansio::Protocol;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{Notify, mpsc as tmpsc};
use webrtc::data_channel::{DataChannel, DataChannelEvent};
use webrtc::media_stream::MediaStreamTrack;
use rtc::rtp::packetizer::Packetizer;
use webrtc::media_stream::track_local::static_rtp::TrackLocalStaticRTP;
use webrtc::media_stream::track_local::{TrackLocal, TrackLocalEvent};
use webrtc::peer_connection::{
    MediaEngine, PeerConnection, PeerConnectionBuilder, PeerConnectionEventHandler,
    RTCConfigurationBuilder, RTCIceGatheringState, RTCIceServer, RTCPeerConnectionState,
    RTCSessionDescription, register_default_interceptors,
};
use webrtc::rtp_transceiver::RtpSender;

pub use discovery::discover;
pub use files::received_dir;
use files::{Incoming, create_unique, file_done, sanitize};
pub use vault::{seal, unseal};
use input::Rect;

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
/// Monitor switches restart capture: at most one per this long.
const MONITOR_EVERY: Duration = Duration::from_millis(250);

// ---- public types (serde shapes are the PROTOCOL.md §4 contract) ----

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct HostOptions {
    pub device_name: String,
    pub password: Option<String>,
    pub require_approval: bool,
    /// Connection server base URL (§5); None = internet off. Default keeps pre-v2 callers working.
    #[serde(default)]
    pub server: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
pub struct Perms {
    pub control: bool,
    pub clipboard: bool,
    pub files: bool,
}

impl Default for Perms {
    fn default() -> Self {
        Perms { control: true, clipboard: true, files: true }
    }
}

/// How a viewer reached us: HTTP on the LAN, or relayed by the connection server.
#[derive(Serialize, Clone, Copy, Debug, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Via {
    Lan,
    Internet,
}

#[derive(Serialize, Clone, Copy, Debug, Default, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum OnlineState {
    #[default]
    Off,
    Connecting,
    Online,
    Error,
}

/// Registration with the connection server.
#[derive(Serialize, Clone, Debug, Default, PartialEq)]
pub struct Online {
    pub state: OnlineState,
    pub id: Option<String>,
    pub error: Option<String>,
}

/// A viewer waiting for the host user's Accept/Decline.
#[derive(Serialize, Clone, Debug)]
pub struct ApprovalRequest {
    /// Names this request in `Host::respond`, so a click meant for one request can't answer the next.
    /// u32: it travels to JS as a number. 0 until `approve` asks.
    pub id: u32,
    pub name: String,
    pub ip: String,
    pub via: Via,
    /// When the request is declined by itself (unix ms).
    pub expires_ms: u64,
}

#[derive(Serialize, Clone, Debug)]
pub struct SessionInfo {
    pub name: String,
    pub ip: String,
    pub via: Via,
    pub since_ms: u64,
    pub perms: Perms,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Peer {
    pub name: String,
    pub address: String,
    pub port: u16,
}

#[derive(Serialize, Clone, Debug)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HostEvent {
    Request { id: u32, name: String, ip: String, via: Via, expires_ms: u64 },
    /// The pending request ended: answered, timed out, or the host stopped.
    RequestClosed,
    /// Sharing stopped outside the UI. Only the embedder emits this; the engine never does.
    Stopped,
    Connected { name: String, ip: String, via: Via },
    Disconnected,
    Chat { text: String },
    File { name: String, path: String, size: u64 },
    Online { state: OnlineState, id: Option<String>, error: Option<String> },
    /// Someone keeps sending wrong codes/passwords: `count` in the last minute, from all addresses.
    WrongSecrets { count: u32, passwords_paused: bool },
}

/// This PC's name (COMPUTERNAME).
pub fn device_name() -> String {
    std::env::var("COMPUTERNAME").or_else(|_| std::env::var("HOSTNAME")).unwrap_or("This PC".into())
}

/// `s` without control characters or the invisible format characters that change how text reads
/// (a right-to-left override shows "invoice\u{202E}fdp.exe" as "invoiceexe.pdf"), at most `max` chars.
fn clean(s: &str, max: usize) -> String {
    let format = |c: char| matches!(c, '\u{061C}' | '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}');
    s.chars().filter(|&c| !c.is_control() && !format(c)).take(max).collect()
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// Host clipboard text (None if empty of text).
pub fn clipboard_text() -> Option<String> {
    arboard::Clipboard::new().and_then(|mut c| c.get_text()).ok()
}

/// The clipboard's change counter, so pollers read the text only after it changed. None where the
/// OS has no cheap counter: read every time.
pub fn clipboard_seq() -> Option<u32> {
    #[cfg(windows)]
    {
        // SAFETY: no arguments or preconditions. 0 means the counter is unavailable.
        let n = unsafe { windows_sys::Win32::System::DataExchange::GetClipboardSequenceNumber() };
        (n != 0).then_some(n)
    }
    #[cfg(not(windows))]
    None
}

/// The host pointer's shape as a CSS cursor name: each standard Windows cursor maps to its CSS twin,
/// anything else (an app's own cursor) to "default".
/// ponytail: a hidden pointer also reads "default", because Windows hides it on a PC with no mouse plugged
/// in and the viewer must not lose its pointer then. Custom cursor images would need their bitmap sent.
pub fn cursor_shape() -> &'static str {
    #[cfg(windows)]
    {
        use std::sync::OnceLock;
        use windows_sys::Win32::UI::WindowsAndMessaging::*;
        // System cursors are shared handles: what LoadCursorW(NULL, IDC_x) returns is what GetCursorInfo reports.
        static SHAPES: OnceLock<Vec<(usize, &'static str)>> = OnceLock::new();
        let shapes = SHAPES.get_or_init(|| {
            [
                (IDC_IBEAM, "text"), (IDC_HAND, "pointer"), (IDC_WAIT, "wait"), (IDC_APPSTARTING, "progress"),
                (IDC_CROSS, "crosshair"), (IDC_NO, "not-allowed"), (IDC_HELP, "help"), (IDC_SIZEALL, "move"),
                (IDC_SIZEWE, "ew-resize"), (IDC_SIZENS, "ns-resize"), (IDC_SIZENWSE, "nwse-resize"),
                (IDC_SIZENESW, "nesw-resize"),
            ]
            .into_iter()
            // SAFETY: loading a predefined system cursor has no preconditions; null on failure, which matches nothing.
            .map(|(id, css)| (unsafe { LoadCursorW(std::ptr::null_mut(), id) } as usize, css))
            .collect()
        });
        let mut ci = CURSORINFO { cbSize: size_of::<CURSORINFO>() as u32, ..Default::default() };
        // SAFETY: ci is a valid CURSORINFO with cbSize set, as GetCursorInfo requires.
        if unsafe { GetCursorInfo(&mut ci) } == 0 {
            return "default";
        }
        shapes.iter().find(|&&(h, _)| h != 0 && h == ci.hCursor as usize).map_or("default", |&(_, css)| css)
    }
    #[cfg(not(windows))]
    "default"
}

pub fn set_clipboard_text(text: &str) -> Result<(), String> {
    arboard::Clipboard::new().and_then(|mut c| c.set_text(text)).map_err(|e| e.to_string())
}

// ---- shared state ----

struct Pending {
    id: u32,
    req: ApprovalRequest,
    tx: mpsc::Sender<bool>,
}

struct Shared {
    /// The session code and its proof key (signal::auth_key); the code itself is never compared.
    /// A new one after each session it let in (`new_code`).
    code: Mutex<(String, ring::hmac::Key)>,
    /// Password logins between their two requests (PROTOCOL.md §1.2).
    pakes: Mutex<signal::Pakes>,
    port: u16,
    opts: Mutex<HostOptions>,
    perms: Mutex<Perms>,
    pending: Mutex<Option<Pending>>,
    session: Mutex<Option<Arc<Live>>>,
    limiter: Mutex<signal::Limiter>,
    resumes: Mutex<signal::Resumes>,
    online: Mutex<Online>,
    kick: Notify,
    input: mpsc::Sender<(input::Msg, Rect)>,
    on_event: Box<dyn Fn(HostEvent) + Send + Sync>,
}

impl Shared {
    fn new(token: String, port: u16, opts: HostOptions, perms: Perms, on_event: Box<dyn Fn(HostEvent) + Send + Sync>, input: mpsc::Sender<(input::Msg, Rect)>) -> Self {
        Shared {
            code: Mutex::new((token.clone(), signal::auth_key(&token))),
            pakes: Mutex::default(),
            port,
            opts: Mutex::new(opts),
            perms: Mutex::new(perms),
            pending: Mutex::default(),
            session: Mutex::default(),
            limiter: Mutex::default(),
            resumes: Mutex::default(),
            online: Mutex::default(),
            kick: Notify::new(),
            input,
            on_event,
        }
    }

    fn emit(&self, ev: HostEvent) {
        (self.on_event)(ev)
    }

    /// A fresh session code: the old one let someone in and is used up. Resume tokens still cover
    /// that viewer's reconnects. The key is derived outside the lock (~100k HMACs).
    fn new_code(&self) {
        let token = new_token();
        let key = signal::auth_key(&token);
        *self.code.lock().unwrap() = (token, key);
    }

    fn live(&self) -> Option<Arc<Live>> {
        self.session.lock().unwrap().clone()
    }

    fn perms(&self) -> Perms {
        *self.perms.lock().unwrap()
    }

    fn release_all(&self) {
        _ = self.input.send((input::Msg::ReleaseAll, Rect::default()));
    }

    fn set_online(&self, o: Online) {
        *self.online.lock().unwrap() = o.clone();
        let Online { state, id, error } = o;
        self.emit(HostEvent::Online { state, id, error });
    }
}

/// One viewer's session state, shared by its data channel, capture thread and poller thread.
struct Live {
    name: String,
    ip: String,
    via: Via,
    since_ms: u64,
    out: tmpsc::Sender<String>,
    out_rx: Mutex<Option<tmpsc::Receiver<String>>>,
    monitor: AtomicUsize,
    /// When the viewer last switched monitors.
    monitor_at: Mutex<Option<Instant>>,
    quality: AtomicUsize,
    rect: Mutex<Rect>,
    stop: AtomicBool,
    /// The viewer asked for a keyframe (RTCP PLI/FIR): capture encodes the next frame as an IDR.
    want_idr: AtomicBool,
    /// What bandwidth adaptation says the network takes, in bits/s (u32::MAX until the first report);
    /// capture encodes at the lower of this and the quality preset.
    net_bps: AtomicU32,
    /// Last clipboard text seen or set by the viewer, so we don't echo it back.
    last_clip: Mutex<String>,
    /// This session's resume token (`hello.resume`); registered in `Shared::resumes` once connected.
    resume: String,
    /// The resume token this session was accepted with, used up when it connects.
    resumed_with: Option<String>,
    /// Accepted with the session code: once connected, the code is replaced.
    by_code: bool,
}

impl Live {
    fn new(ApprovalRequest { name, ip, via, .. }: ApprovalRequest, monitor: usize) -> Self {
        let (out, rx) = tmpsc::channel(OUT_QUEUE);
        Live {
            name,
            ip,
            via,
            since_ms: now_ms(),
            out,
            out_rx: Mutex::new(Some(rx)),
            monitor: AtomicUsize::new(monitor),
            monitor_at: Mutex::default(),
            quality: AtomicUsize::new(capture::DEFAULT_QUALITY),
            rect: Mutex::default(),
            stop: AtomicBool::new(false),
            want_idr: AtomicBool::new(false),
            net_bps: AtomicU32::new(u32::MAX),
            last_clip: Mutex::default(),
            resume: format!("{:032x}", rand::random::<u128>()),
            resumed_with: None,
            by_code: false,
        }
    }

    /// Queue a message to the viewer (sent once the data channel is open); dropped if the queue is full.
    fn send(&self, v: Value) {
        _ = self.out.try_send(v.to_string());
    }

    /// The session the data channel belongs to is the current one and not being torn down: a
    /// replaced or disconnected viewer, or one still connecting, must not reach input/clipboard/files.
    fn current(&self, sh: &Shared) -> bool {
        !self.stop.load(Ordering::Relaxed) && sh.live().is_some_and(|l| std::ptr::eq(&*l, self))
    }
}

/// `{"t":"clip"}` for `text`, unless it is over MAX_MSG once serialized (escaping can grow text a lot).
fn clip_msg(text: &str) -> Option<String> {
    Some(json!({"t": "clip", "text": text}).to_string()).filter(|m| m.len() <= MAX_MSG)
}

/// Ends a session: stop capture, release held keys, clear it from `Shared` and tell the embedder.
struct Guard(Arc<Shared>, Arc<Live>);

impl Drop for Guard {
    fn drop(&mut self) {
        let Guard(sh, live) = self;
        live.stop.store(true, Ordering::Relaxed);
        sh.release_all();
        // A kicked session's token is already revoked; one that dropped gets its grace period.
        sh.resumes.lock().unwrap().ended(&live.resume, Instant::now());
        let mine = {
            let mut s = sh.session.lock().unwrap();
            let mine = s.as_ref().is_some_and(|l| Arc::ptr_eq(l, live));
            if mine {
                *s = None;
            }
            mine
        };
        if mine {
            sh.emit(HostEvent::Disconnected);
        }
    }
}

/// Unattended passwords skip approval. Guessing one takes a live, rate-limited attempt per guess
/// (the PAKE, §1.2), but people pick guessable ones, so make the space bigger anyway.
pub const MIN_PASSWORD: usize = 12;

fn new_token() -> String {
    format!("{:016x}", rand::random::<u64>())
}

/// Like a session code: 16 hex digits, ignoring spaces and dashes (how the UI groups it). The
/// viewer tells the two apart by this (rtc.ts isSessionCode), so a password mustn't look like one.
fn looks_like_code(s: &str) -> bool {
    let v: Vec<char> = s.chars().filter(|c| !c.is_whitespace() && *c != '-').collect();
    v.len() == 16 && v.iter().all(char::is_ascii_hexdigit)
}

/// Normalizes options (empty password/server = none, blank name = this PC's, no trailing `/` on the
/// server) and rejects passwords under MIN_PASSWORD characters and servers that aren't http(s) URLs.
/// Plain http only to this network: it would show the device key (and so the ID) to anyone on the path.
pub fn validate_options(mut opts: HostOptions) -> Result<HostOptions, String> {
    opts.password = opts.password.filter(|p| !p.is_empty());
    if opts.password.as_ref().is_some_and(|p| p.chars().count() < MIN_PASSWORD) {
        return Err(format!("password must be at least {MIN_PASSWORD} characters"));
    }
    if opts.password.as_deref().is_some_and(looks_like_code) {
        return Err("password can't look like a session code (16 letters a-f and digits)".into());
    }
    opts.server = opts.server.map(|s| s.trim().trim_end_matches('/').to_owned()).filter(|s| !s.is_empty());
    if let Some(s) = &opts.server {
        let rest = s.strip_prefix("https://").or_else(|| s.strip_prefix("http://"));
        // Query/fragment would end up in the middle of the derived `/host` WebSocket URL.
        if !rest.is_some_and(|r| !r.is_empty() && !r.contains(|c: char| c.is_whitespace() || c == '?' || c == '#')) {
            return Err("server must be an http:// or https:// URL".into());
        }
        if let Some(r) = s.strip_prefix("http://") {
            let auth = r.split('/').next().unwrap_or_default();
            let host = if auth.starts_with('[') { auth.split(']').next().unwrap_or_default() } else { auth.split(':').next().unwrap_or_default() };
            let lan = host.eq_ignore_ascii_case("localhost")
                || match host.trim_start_matches('[').parse::<IpAddr>() {
                    Ok(IpAddr::V6(v)) => v.is_loopback() || v.is_unique_local() || v.is_unicast_link_local(),
                    Ok(ip) => discovery::lan_source(ip),
                    Err(_) => !host.contains('.') && !host.contains('@'), // a one-word LAN name
                };
            if !lan {
                return Err("an internet server must use https:// (plain http:// only for this network)".into());
            }
        }
    }
    opts.device_name = clean(opts.device_name.trim(), MAX_NAME).trim().to_owned();
    if opts.device_name.is_empty() {
        opts.device_name = device_name();
    }
    Ok(opts)
}

// ---- WebRTC ----

/// The browser's `RTCIceServer[]` JSON (`urls` is a string or an array) as webrtc-rs servers.
/// Entries webrtc-rs would reject (bad URL, TURN without credentials) are dropped: one bad entry
/// would otherwise fail the whole PeerConnection.
fn ice_servers(v: &Value) -> Vec<RTCIceServer> {
    let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| {
            let urls = match &s["urls"] {
                Value::String(u) => vec![u.clone()],
                Value::Array(a) => a.iter().filter_map(|u| u.as_str().map(str::to_owned)).collect(),
                _ => return None,
            };
            let server = RTCIceServer { urls, username: text(&s["username"]), credential: text(&s["credential"]) };
            (!server.urls.is_empty() && server.urls().is_ok()).then_some(server)
        })
        .collect()
}

/// Passes the viewer's RTCP that the session acts on up to it: keyframe requests (PLI/FIR, answered
/// with an IDR), and receiver reports (bandwidth adaptation, docs/ARCHITECTURE.md §3.15).
/// webrtc-rs ends inbound RTCP at the end of the interceptor chain unless an interceptor marks it
/// `DeliverToApplication`; this one sits last (FEEDBACK_SLOT) and marks only those.
#[derive(Default)]
struct ViewerFeedback {
    read: VecDeque<TaggedPacket>,
    write: VecDeque<TaggedPacket>,
}

impl Protocol<TaggedPacket, TaggedPacket, ()> for ViewerFeedback {
    type Rout = TaggedPacket;
    type Wout = TaggedPacket;
    type Eout = ();
    type Error = rtc::shared::error::Error;
    type Time = Instant;

    fn handle_read(&mut self, mut msg: TaggedPacket) -> Result<(), Self::Error> {
        if let Packet::Rtcp(packets) = &mut msg.message.packet {
            packets.retain(|p| {
                let p = p.as_any();
                p.is::<PictureLossIndication>()
                    || p.is::<FullIntraRequest>()
                    || p.is::<ReceiverReport>()
            });
            if packets.is_empty() {
                return Ok(()); // NACKs, SDES...: the interceptors before us already acted on them
            }
            msg.message.add(Attribute::DeliverToApplication);
        }
        self.read.push_back(msg);
        Ok(())
    }

    fn poll_read(&mut self) -> Option<TaggedPacket> {
        self.read.pop_front()
    }

    fn handle_write(&mut self, msg: TaggedPacket) -> Result<(), Self::Error> {
        self.write.push_back(msg);
        Ok(())
    }

    fn poll_write(&mut self) -> Option<TaggedPacket> {
        self.write.pop_front()
    }
}

impl Interceptor for ViewerFeedback {
    fn bind_local_stream(&mut self, _: &StreamInfo) {}
    fn unbind_local_stream(&mut self, _: &StreamInfo) {}
    fn bind_remote_stream(&mut self, _: &StreamInfo) {}
    fn unbind_remote_stream(&mut self, _: &StreamInfo) {}
}

struct Handler {
    gathered: tmpsc::Sender<()>,
    /// true = connected, false = this session is over (connection failed/closed, data channel closed).
    up: tmpsc::Sender<bool>,
    sh: Arc<Shared>,
    live: Arc<Live>,
}

#[async_trait::async_trait]
impl PeerConnectionEventHandler for Handler {
    async fn on_ice_gathering_state_change(&self, state: RTCIceGatheringState) {
        if state == RTCIceGatheringState::Complete {
            let _ = self.gathered.try_send(());
        }
    }

    async fn on_connection_state_change(&self, state: RTCPeerConnectionState) {
        log::info!("connection: {state}");
        // Not Disconnected: that is often a short network blip ICE recovers from (back to
        // Connected); if it doesn't, webrtc-rs moves on to Failed by itself.
        match state {
            RTCPeerConnectionState::Connected => _ = self.up.try_send(true),
            RTCPeerConnectionState::Failed | RTCPeerConnectionState::Closed => _ = self.up.try_send(false),
            _ => {}
        }
    }

    async fn on_data_channel(&self, dc: Arc<dyn DataChannel>) {
        tokio::spawn(channel_task(dc, self.sh.clone(), self.live.clone(), self.up.clone()));
    }
}

async fn channel_task(dc: Arc<dyn DataChannel>, sh: Arc<Shared>, live: Arc<Live>, up: tmpsc::Sender<bool>) {
    // The outgoing queue drains in its own task, so no send is ever cancelled half-way.
    let sender = live.out_rx.lock().unwrap().take().map(|mut rx| {
        let dc = dc.clone();
        tokio::spawn(async move {
            while let Some(s) = rx.recv().await {
                if let Err(e) = dc.send_text(&s).await {
                    log::warn!("data channel send: {e}");
                }
            }
        })
    });
    live.send(hello(&sh, &live));
    let mut file = None;
    while let Some(ev) = dc.poll().await {
        match ev {
            DataChannelEvent::OnMessage(m) => {
                if let Some(reply) = route(&sh, &live, &mut file, m.is_string, &m.data) {
                    live.send(reply);
                }
            }
            DataChannelEvent::OnClose => break,
            _ => {}
        }
    }
    if let Some(s) = sender {
        s.abort();
    }
    sh.release_all(); // never leave remote keys/buttons held down
    // The viewer closed its side: end the session now rather than when ICE times out.
    _ = up.try_send(false);
}

fn hello(sh: &Shared, live: &Live) -> Value {
    let name = sh.opts.lock().unwrap().device_name.clone();
    json!({
        "t": "hello", "v": 2, "name": name,
        "monitors": capture::monitors(),
        "monitor": live.monitor.load(Ordering::Relaxed),
        "quality": capture::QUALITIES[live.quality.load(Ordering::Relaxed)].0,
        "perms": sh.perms(),
        "resume": live.resume,
    })
}

/// One message from the viewer (a trust boundary: anything may arrive). Returns a reply, if any.
fn route(sh: &Shared, live: &Live, file: &mut Option<Incoming>, is_text: bool, data: &[u8]) -> Option<Value> {
    if !live.current(sh) {
        return None;
    }
    let perms = sh.perms();
    if !is_text {
        let f = file.as_mut()?;
        let id = f.id;
        let err = if !perms.files {
            Some("file transfer disabled")
        } else if f.got + data.len() as u64 > f.size {
            Some("more data than declared")
        } else if f.file.as_mut().is_none_or(|w| w.write_all(data).is_err()) {
            Some("write failed")
        } else {
            f.got += data.len() as u64;
            None
        };
        return err.and_then(|e| {
            *file = None; // deletes the partial file
            file_done(id, Some(e))
        });
    }
    let v: Value = serde_json::from_slice(data).ok()?;
    let t = v["t"].as_str()?;
    match t {
        "move" | "btn" | "wheel" | "key" | "release_all" => {
            let msg = input::Msg::deserialize(&v).ok()?;
            if matches!(&msg, input::Msg::Key { code, .. } if code.len() > MAX_KEY_CODE) {
                return None;
            }
            let rect = *live.rect.lock().unwrap();
            // No rect yet = capture hasn't opened the monitor; a move would land at (0,0).
            if (perms.control || t == "release_all") && !(t == "move" && rect.w == 0) {
                _ = sh.input.send((msg, rect));
            }
            None
        }
        "clip" => {
            let text = v["text"].as_str()?;
            // The data channel caps what arrives at MAX_MSG already; this keeps the cap explicit.
            if perms.clipboard && data.len() <= MAX_MSG {
                *live.last_clip.lock().unwrap() = text.to_owned();
                if let Err(e) = set_clipboard_text(text) {
                    log::warn!("clipboard: {e}");
                }
            }
            None
        }
        "chat" => {
            let text = v["text"].as_str().filter(|t| t.len() <= MAX_CHAT)?;
            // Shown to the host user (printed raw by the CLI host): no escape sequences, keep line breaks.
            let text = text.split('\n').map(|l| clean(l, MAX_CHAT)).collect::<Vec<_>>().join("\n");
            sh.emit(HostEvent::Chat { text });
            None
        }
        "monitor" => {
            // Enumerating monitors and restarting capture cost real time: skip no-op and too-quick
            // switches, and reply with the monitor actually streamed so the viewer stays in step.
            let i = v["i"].as_u64()? as usize;
            let mut at = live.monitor_at.lock().unwrap();
            if i != live.monitor.load(Ordering::Relaxed)
                && at.is_none_or(|t| t.elapsed() >= MONITOR_EVERY)
                && i < capture::monitors().len()
            {
                live.monitor.store(i, Ordering::Relaxed);
                *at = Some(Instant::now());
            }
            Some(json!({"t": "monitor", "i": live.monitor.load(Ordering::Relaxed)}))
        }
        "quality" => {
            let q = v["q"].as_str()?;
            let i = capture::QUALITIES.iter().position(|(name, ..)| *name == q)?;
            live.quality.store(i, Ordering::Relaxed);
            None
        }
        "file_start" => {
            let id = v["id"].as_u64()?;
            *file = None; // one file at a time: a new start abandons the previous one
            let size = v["size"].as_u64().unwrap_or(u64::MAX);
            if !perms.files {
                return file_done(id, Some("file transfer disabled"));
            }
            if size > MAX_FILE {
                return file_done(id, Some("file too large (max 4 GB)"));
            }
            match create_unique(&received_dir(), &sanitize(v["name"].as_str().unwrap_or(""))) {
                Ok((path, f)) => {
                    let f = Incoming::new(id, path, f, size);
                    if !files::room_for(&f.path, size) {
                        return file_done(id, Some("not enough disk space")); // `f` dropped: deleted
                    }
                    *file = Some(f);
                    None
                }
                Err(e) => file_done(id, Some(&e.to_string())),
            }
        }
        "file_end" => {
            let id = v["id"].as_u64()?;
            let mut f = file.take_if(|f| f.id == id)?;
            if f.got != f.size {
                return file_done(id, Some("incomplete file"));
            }
            // The last buffered megabyte is still in memory: only a flushed file is done.
            if f.file.as_mut().is_none_or(|w| w.flush().is_err()) {
                return file_done(id, Some("write failed"));
            }
            f.done = true;
            let name = f.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            sh.emit(HostEvent::File { name, path: f.path.to_string_lossy().into_owned(), size: f.size });
            file_done(id, None)
        }
        "file_cancel" => {
            let id = v["id"].as_u64()?;
            file.take_if(|f| f.id == id); // dropped => partial file deleted
            None
        }
        _ => None,
    }
}

/// Per-session thread: host pointer position and shape (≤ 30/s, only on change) and host clipboard (every ~500 ms).
fn poll_host(sh: &Shared, live: &Live) {
    use enigo::Mouse;
    let enigo = enigo::Enigo::new(&enigo::Settings::default()).ok();
    let mut clip = arboard::Clipboard::new().ok();
    *live.last_clip.lock().unwrap() = clip.as_mut().and_then(|c| c.get_text().ok()).unwrap_or_default();
    let mut clip_seq = clipboard_seq();
    let mut last_cursor = None;
    for tick in 0u64.. {
        std::thread::sleep(CURSOR_EVERY);
        if live.stop.load(Ordering::Relaxed) {
            break;
        }
        if let Some(pos) = enigo.as_ref().and_then(|e| e.location().ok()) {
            let key = (cursor_key(pos, *live.rect.lock().unwrap()), cursor_shape());
            // Cursor updates are the first to go when the viewer falls behind; the next change resends.
            if last_cursor != Some(key) && live.out.capacity() > OUT_QUEUE / 2 {
                live.send(cursor_msg(key.0, key.1));
                last_cursor = Some(key);
            }
        }
        if tick % CLIP_EVERY_TICKS != 0 || !sh.perms().clipboard {
            continue;
        }
        // Read the text only when the clipboard changed (always, where there's no counter).
        let seq = clipboard_seq();
        if seq.is_some() && seq == clip_seq {
            continue;
        }
        clip_seq = seq;
        if let Some(text) = clip.as_mut().and_then(|c| c.get_text().ok()) {
            let mut last = live.last_clip.lock().unwrap();
            if *last != text {
                match clip_msg(&text) {
                    Some(m) => _ = live.out.try_send(m),
                    None => log::info!("clipboard not sent to the viewer: too big"),
                }
                *last = text;
            }
        }
    }
}

/// What the viewer's cursor depends on: the pointer if it's on the streamed monitor, and that monitor.
type CursorKey = (Option<(i32, i32)>, Rect);

fn cursor_key((px, py): (i32, i32), r: Rect) -> CursorKey {
    let inside = px >= r.x && py >= r.y && px < r.x + r.w && py < r.y + r.h;
    (inside.then_some((px, py)), r)
}

/// `s` is the pointer's shape as a CSS cursor name (see `cursor_shape`); older viewers ignore it.
fn cursor_msg((pos, r): CursorKey, shape: &str) -> Value {
    let n = |p: i32, o: i32, s: i32| f64::from(p - o) / f64::from((s - 1).max(1));
    match pos {
        Some((px, py)) => json!({"t": "cursor", "x": n(px, r.x, r.w), "y": n(py, r.y, r.h), "v": true, "s": shape}),
        None => json!({"t": "cursor", "x": 0.0, "y": 0.0, "v": false, "s": shape}),
    }
}

/// Answers one viewer offer and starts streaming once connected. Returns the answer JSON.
/// ponytail: one viewer at a time, a newly connected one replaces the previous one; multi-viewer needs a session map.
/// `ice` is empty on the LAN, else the STUN/TURN servers the connection server handed out.
/// `resumed` is the resume token the offer was accepted with, if any; `by_code`, whether it was the session code.
async fn answer(sh: Arc<Shared>, offer: &str, viewer: ApprovalRequest, resumed: Option<String>, by_code: bool, ice: Vec<RTCIceServer>) -> Res<RTCSessionDescription> {
    let offer: RTCSessionDescription = serde_json::from_str(offer)?;

    let codec = RTCRtpCodec {
        mime_type: MIME_TYPE_H264.to_owned(),
        clock_rate: 90000,
        channels: 0,
        sdp_fmtp_line: "level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f"
            .to_owned(),
        // No goog-remb: the browser's estimate is meaningless without abs-send-time (§3.15).
        rtcp_feedback: vec![],
    };
    let mut media = MediaEngine::default();
    media.register_codec(
        RTCRtpCodecParameters { rtp_codec: codec.clone(), payload_type: 102 },
        RtpCodecKind::Video,
    )?;
    // The defaults negotiate `nack pli` on our codec, so the viewer does send PLIs.
    let registry = register_default_interceptors(Registry::new(), &mut media)?
        .with(Slot::from(FEEDBACK_SLOT), ViewerFeedback::default());

    let live = Arc::new(Live { resumed_with: resumed, by_code, ..Live::new(viewer, capture::primary_index()) });
    let (gathered, mut gathered_rx) = tmpsc::channel(1);
    let (up, up_rx) = tmpsc::channel(4);
    let handler = Handler { gathered, up, sh: sh.clone(), live: live.clone() };

    // 256 KB data channel messages (default 64 KB) so clipboard text fits in one `clip`.
    let pc = PeerConnectionBuilder::new()
        .with_configuration(RTCConfigurationBuilder::new().with_ice_servers(ice).build())
        .with_setting_engine(SettingEngineBuilder::new().with_sctp_max_message_size(SctpMaxMessageSize::Unbounded).build())
        .with_data_channel_send_buffer_limit(DC_SEND_LIMIT)
        .with_media_engine(media)
        .with_interceptor_registry(registry)
        .with_handler(Arc::new(handler))
        .with_udp_addrs(vec!["0.0.0.0:0"])
        .build()
        .await?;

    let ssrc = rand::random::<u32>();
    // Our own packetizer rather than TrackLocalStaticSample's: that one stamps each frame with the
    // sum of the *earlier* frames' durations, i.e. the previous frame's time. DXGI sends frames only
    // when the screen changes, so the gaps are uneven, and an off-by-one-frame timestamp looks like
    // network jitter: the viewer's jitter buffer (and latency) keeps growing. stream_session stamps
    // each frame with its own time instead.
    let packetizer = rtc::rtp::packetizer::new_packetizer(
        Instant::now(),
        RTP_MTU,
        0, // set per packet: the negotiated payload type
        ssrc,
        codec.payloader()?,
        Box::new(rtc::rtp::sequence::new_random_sequencer()),
        codec.clock_rate,
    );
    let track = Arc::new(TrackLocalStaticRTP::new(
        MediaStreamTrack::new(
            "screen".into(),
            "screen-video".into(),
            "screen".into(),
            RtpCodecKind::Video,
            vec![RTCRtpEncodingParameters {
                rtp_coding_parameters: RTCRtpCodingParameters { ssrc: Some(ssrc), ..Default::default() },
                codec,
                ..Default::default()
            }],
        ),
    ));
    let sender = pc.add_track(track.clone() as Arc<dyn TrackLocal>).await?;

    pc.set_remote_description(offer).await?;
    let ans = pc.create_answer(None).await?;
    pc.set_local_description(ans).await?;
    // Non-trickle: the answer carries every candidate gathered by now (local_description fills
    // them in), so a slow or dead STUN/TURN server costs at most GATHER_TIMEOUT.
    _ = tokio::time::timeout(GATHER_TIMEOUT, gathered_rx.recv()).await;
    let local = pc.local_description().await.ok_or("no local description")?;

    tokio::spawn(stream_session(sh, live, pc, track, packetizer, sender, up_rx));
    Ok(local)
}

/// The session behind one answer: once the viewer connects, it replaces the current one and
/// streams until the viewer leaves, the host user disconnects it, or a newer viewer replaces it.
async fn stream_session(
    sh: Arc<Shared>,
    live: Arc<Live>,
    pc: impl PeerConnection,
    track: Arc<TrackLocalStaticRTP>,
    mut packetizer: impl Packetizer,
    sender: Arc<dyn RtpSender>,
    mut up: tmpsc::Receiver<bool>,
) {
    tokio::select! {
        u = up.recv() => if u != Some(true) { _ = pc.close().await; return; },
        _ = sh.kick.notified() => { _ = pc.close().await; return; }
        _ = tokio::time::sleep(CONNECT_TIMEOUT) => { _ = pc.close().await; return; }
    }
    // Single-use: a second session racing in with the same token (or one revoked meanwhile) stays out.
    if let Some(t) = &live.resumed_with
        && !sh.resumes.lock().unwrap().consume(t)
    {
        _ = pc.close().await;
        return;
    }
    // Connected: only now replace the current viewer, so a newcomer whose ICE fails leaves a working
    // session alone. No .await until `kicked` is enabled: a Disconnect click must reach either the
    // replaced session or this one, never fall in between.
    sh.kick.notify_waiters();
    let kicked = sh.kick.notified();
    tokio::pin!(kicked);
    kicked.as_mut().enable();
    *sh.session.lock().unwrap() = Some(live.clone());
    sh.resumes.lock().unwrap().add(&live.resume);
    // A session code lets one viewer in, then it's spent: a code seen over someone's shoulder, or
    // left in a chat, is no good later. (Before Connected, which makes the UI show the new one.)
    if live.by_code {
        sh.new_code();
    }
    let guard = Guard(sh.clone(), live.clone());
    sh.emit(HostEvent::Connected { name: live.name.clone(), ip: live.ip.clone(), via: live.via });

    let pt = match sender.get_parameters().await.ok().and_then(|p| p.rtp_parameters.codecs.first().map(|c| c.payload_type)) {
        Some(pt) => pt,
        None => { log::error!("no negotiated H.264 codec"); _ = pc.close().await; return; }
    };
    // Capture runs on its own thread; frames come back over a channel (blocking_send errors
    // instead of panicking once this task is gone).
    let (frame_tx, mut frames) = tmpsc::channel::<(Vec<u8>, Instant)>(FRAME_QUEUE);
    let start = Instant::now();
    let l = live.clone();
    std::thread::spawn(move || {
        let res = capture::stream(&l.stop, &l.monitor, &l.quality, &l.rect, &l.want_idr, &l.net_bps, |data, at| _ = frame_tx.blocking_send((data, at)));
        if let Err(e) = res {
            log::error!("capture stopped: {e}");
        }
    });
    let (s, l) = (sh.clone(), live.clone());
    std::thread::spawn(move || poll_host(&s, &l));
    // ViewerFeedback lets through keyframe requests and what bandwidth adaptation needs.
    let (t, l) = (track.clone(), live.clone());
    let feedback = tokio::spawn(async move {
        let mut bwe = capture::Bwe::default();
        let mut saw_rr = false; // logged once: is the viewer's feedback arriving?
        while let Some(TrackLocalEvent::OnRtcpPacket(packets)) = t.poll().await {
            let cap = capture::QUALITIES[l.quality.load(Ordering::Relaxed).min(capture::QUALITIES.len() - 1)].1;
            let before = l.net_bps.load(Ordering::Relaxed);
            let mut bps = None;
            for p in &packets {
                let p = p.as_any();
                if let Some(rr) = p.downcast_ref::<ReceiverReport>() {
                    // We send one stream, so every report block is about it.
                    for r in &rr.reports {
                        if !saw_rr {
                            saw_rr = true;
                            log::info!("bandwidth: viewer sends receiver reports, loss {}%", u32::from(r.fraction_lost) * 100 / 256);
                        }
                        bps = Some(bwe.on_loss(f64::from(r.fraction_lost) / 256.0, cap));
                    }
                } else {
                    l.want_idr.store(true, Ordering::Relaxed); // PLI or FIR
                }
            }
            if let Some(bps) = bps {
                if u64::from(bps) * 10 < u64::from(before.min(cap)) * 9 {
                    log::info!("bandwidth: down to {} kbps", bps / 1000);
                }
                l.net_bps.store(bps, Ordering::Relaxed);
            }
        }
    });

    let was_kicked = loop {
        tokio::select! {
            f = frames.recv() => match f {
                Some((data, at)) => {
                    // RTP time = when the frame was encoded, on the 90 kHz video clock (wraps, as RTP does).
                    let ticks = (at.saturating_duration_since(start).as_secs_f64() * 90_000.0) as u64 as u32;
                    let pkts = packetizer.packetize(at, &data.into(), 0).unwrap_or_else(|e| {
                        log::warn!("packetize: {e}");
                        vec![]
                    });
                    for mut p in pkts {
                        p.header.payload_type = pt;
                        p.header.timestamp = p.header.timestamp.wrapping_add(ticks);
                        if let Err(e) = track.write_rtp(p).await {
                            log::warn!("write_rtp: {e}");
                            break;
                        }
                    }
                }
                None => break false, // capture thread ended
            },
            u = up.recv() => if u != Some(true) { break false }, // true again = recovered from a blip
            _ = &mut kicked => break true,
        }
    };
    feedback.abort();
    if was_kicked {
        // Replaced or disconnected by the host user: this viewer must not come back on its own.
        sh.resumes.lock().unwrap().revoke(&live.resume);
    }
    _ = pc.close().await;
    drop(guard);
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
    /// call back into `Host` from it.
    pub fn start(port: u16, opts: HostOptions, perms: Perms, on_event: impl Fn(HostEvent) + Send + Sync + 'static) -> Result<Host, String> {
        let opts = validate_options(opts)?;
        #[cfg(windows)]
        let _ = enigo::set_dpi_awareness(); // pixel-exact absolute moves at 125%/150% scaling
        let (listener, port) = signal::bind_http(port)?;
        let token = new_token();

        let (input_tx, input_rx) = mpsc::channel::<(input::Msg, Rect)>();
        std::thread::spawn(move || {
            let mut inj = match input::Injector::new() {
                Ok(i) => i,
                Err(e) => return log::error!("input disabled: {e}"),
            };
            for (msg, rect) in input_rx {
                inj.handle(&msg, rect);
            }
        });

        let relay_server = opts.server.clone();
        let sh = Arc::new(Shared::new(token, port, opts, perms, Box::new(on_event), input_tx));
        let stop = Arc::new(AtomicBool::new(false));
        let rt = tokio::runtime::Runtime::new().map_err(|e| format!("tokio runtime: {e}"))?;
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
        let addresses: Vec<String> = discovery::local_ipv4().iter().map(|ip| ip.to_string()).collect();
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

    /// Password must be ≥ 8 characters (empty = none). A changed `server` reconnects the relay.
    pub fn update_options(&self, opts: HostOptions) -> Result<(), String> {
        let opts = validate_options(opts)?;
        let changed = {
            let mut o = self.sh.opts.lock().unwrap();
            if o.password != opts.password {
                self.sh.pakes.lock().unwrap().clear();
            }
            let changed = o.server != opts.server;
            *o = opts;
            changed.then(|| o.server.clone())
        };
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
        Some(SessionInfo { name: l.name.clone(), ip: l.ip.clone(), via: l.via, since_ms: l.since_ms, perms: self.sh.perms() })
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
        self.sh.kick.notify_waiters();
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        if let Some(p) = self.sh.pending.lock().unwrap().take() {
            _ = p.tx.send(false); // whatever is pending is declined
        }
        self.stop.store(true, Ordering::Relaxed);
        self.sh.kick.notify_waiters();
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
        let opts = HostOptions { device_name: "t".into(), password: None, require_approval: false, server: None };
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
        let opts = HostOptions { device_name: " \u{202E}PC ".into(), password: None, require_approval: true, server: None };
        assert_eq!(validate_options(opts).unwrap().device_name, "PC");
    }

    #[test]
    fn clip_fits_serialized() {
        assert!(clip_msg(&"a".repeat(200_000)).is_some());
        // 140 KB of quotes escape to 280 KB: over the limit though the raw text is well under it.
        assert!(clip_msg(&"\"".repeat(140_000)).is_none());
        let fits = MAX_MSG - r#"{"t":"clip","text":""}"#.len();
        assert_eq!(clip_msg(&"x".repeat(fits)).map(|m| m.len()), Some(MAX_MSG));
        assert!(clip_msg(&"x".repeat(fits + 1)).is_none());
    }

    #[test]
    fn cursor_changes() {
        let r = Rect { x: 100, y: 0, w: 101, h: 101 };
        assert_eq!(cursor_key((150, 50), r), cursor_key((150, 50), r));
        assert_ne!(cursor_key((150, 50), r), cursor_key((151, 50), r));
        // Off the streamed monitor, moving around sends nothing new...
        assert_eq!(cursor_key((5, 50), r), cursor_key((7, 900), r));
        // ...but switching monitors does, even with the pointer standing still.
        assert_ne!(cursor_key((150, 50), r), cursor_key((150, 50), Rect { x: 0, ..r }));
        assert_eq!(cursor_msg(cursor_key((150, 50), r), "text"), json!({"t":"cursor","x":0.5,"y":0.5,"v":true,"s":"text"}));
        assert_eq!(cursor_msg(cursor_key((5, 50), r), "default")["v"], false);
    }

    #[test]
    fn routing_survives_bad_input() {
        let (tx, rx) = mpsc::channel();
        let opts = HostOptions { device_name: "T".into(), password: None, require_approval: true, server: None };
        let sh = Shared::new("t".into(), 0, opts, Perms::default(), Box::new(|_| {}), tx);
        let live = current_live(&sh);
        *live.rect.lock().unwrap() = Rect { x: 0, y: 0, w: 100, h: 100 };
        let mut f = None;
        let long_key = json!({"t": "key", "code": "K".repeat(256 * 1024), "down": true}).to_string();
        let junk: [&[u8]; 15] = [
            b"", b"\xff\xfe", b"null", b"[1]", b"5", br#"{"t":5}"#, br#"{"t":"chat","text":7}"#,
            br#"{"t":"file_start","id":-1}"#, br#"{"t":"file_end","id":3}"#, br#"{"t":"quality","q":"ultra"}"#,
            br#"{"t":"clip"}"#, br#"{"t":"nope","x":{}}"#, br#"{"t":"move","x":"a"}"#, br#"{"t":"key","code":5,"down":true}"#,
            long_key.as_bytes(),
        ];
        for m in junk {
            assert!(route(&sh, &live, &mut f, true, m).is_none(), "{m:?}");
        }
        assert!(route(&sh, &live, &mut f, false, b"chunk without a file").is_none());
        assert!(rx.try_recv().is_err(), "malformed input reaches the injector");

        // Input is forwarded (parsed) only while control is allowed.
        route(&sh, &live, &mut f, true, br#"{"t":"move","x":0.5,"y":0.5}"#);
        assert_eq!(rx.try_recv().unwrap().0, input::Msg::Move { x: 0.5, y: 0.5 });
        *sh.perms.lock().unwrap() = Perms { control: false, clipboard: false, files: false };
        route(&sh, &live, &mut f, true, br#"{"t":"move","x":0.5,"y":0.5}"#);
        assert!(rx.try_recv().is_err());
        route(&sh, &live, &mut f, true, br#"{"t":"release_all"}"#);
        assert_eq!(rx.try_recv().unwrap().0, input::Msg::ReleaseAll);
        let r = route(&sh, &live, &mut f, true, br#"{"t":"file_start","id":9,"name":"a","size":1}"#).unwrap();
        assert_eq!(r, json!({"t":"file_done","id":9,"ok":false,"error":"file transfer disabled"}));
        // Monitor: out of range or no change = no switch, the reply says what is streamed.
        let r = route(&sh, &live, &mut f, true, br#"{"t":"monitor","i":999}"#);
        assert_eq!(r, Some(json!({"t":"monitor","i":0})));
    }

    fn current_live(sh: &Shared) -> Arc<Live> {
        let live = Arc::new(Live::new(ApprovalRequest { id: 0, name: "v".into(), ip: "1.2.3.4".into(), via: Via::Lan, expires_ms: 0 }, 0));
        *sh.session.lock().unwrap() = Some(live.clone());
        live
    }

    /// Only the current, live session reaches the injector: not one that was replaced, one being
    /// disconnected, or one whose connection hasn't become the session yet.
    #[test]
    fn only_the_current_session_routes() {
        let (tx, rx) = mpsc::channel();
        let opts = HostOptions { device_name: "T".into(), password: None, require_approval: true, server: None };
        let sh = Shared::new("t".into(), 0, opts, Perms::default(), Box::new(|_| {}), tx);
        let key = br#"{"t":"key","code":"KeyA","down":true}"#;
        let old = current_live(&sh);
        assert!(route(&sh, &old, &mut None, true, key).is_none());
        assert!(rx.try_recv().is_ok(), "the current session's input goes through");

        let connecting = Live::new(ApprovalRequest { id: 0, name: "w".into(), ip: "5.6.7.8".into(), via: Via::Lan, expires_ms: 0 }, 0);
        route(&sh, &connecting, &mut None, true, key);
        assert!(rx.try_recv().is_err(), "not the session yet");

        let new = current_live(&sh);
        route(&sh, &old, &mut None, true, key);
        assert!(rx.try_recv().is_err(), "replaced");
        assert!(route(&sh, &old, &mut None, true, br#"{"t":"monitor","i":0}"#).is_none(), "replaced: no replies either");

        new.stop.store(true, Ordering::Relaxed);
        route(&sh, &new, &mut None, true, key);
        assert!(rx.try_recv().is_err(), "being disconnected");
    }

    /// A viewer that never reads can't grow the outgoing queue: it is bounded, cursor updates give
    /// way first.
    #[test]
    fn outgoing_queue_is_bounded() {
        let live = Live::new(ApprovalRequest { id: 0, name: "v".into(), ip: "1.2.3.4".into(), via: Via::Lan, expires_ms: 0 }, 0);
        for _ in 0..OUT_QUEUE * 4 {
            live.send(json!({"t": "chat", "text": "x"}));
        }
        assert_eq!(live.out.capacity(), 0);
        assert_eq!(live.out_rx.lock().unwrap().as_ref().unwrap().len(), OUT_QUEUE);
    }

    /// Chat reaches the host user's screen (and the CLI host's terminal): no escape sequences or
    /// reading-order tricks, but line breaks survive.
    #[test]
    fn chat_is_cleaned() {
        let got = Arc::new(Mutex::new(Vec::new()));
        let g = got.clone();
        let opts = HostOptions { device_name: "T".into(), password: None, require_approval: true, server: None };
        let on_event = Box::new(move |e| if let HostEvent::Chat { text } = e { g.lock().unwrap().push(text) });
        let sh = Shared::new("t".into(), 0, opts, Perms::default(), on_event, mpsc::channel().0);
        let live = current_live(&sh);
        let msg = json!({"t": "chat", "text": "hi\u{1b}[2J\u{1b}]0;pwned\u{7}\r\nline 2 \u{202E}fdp.exe\n日本"}).to_string();
        route(&sh, &live, &mut None, true, msg.as_bytes());
        assert_eq!(*got.lock().unwrap(), ["hi[2J]0;pwned\nline 2 fdp.exe\n日本"]);
    }
}
