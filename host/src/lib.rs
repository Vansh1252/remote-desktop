mod capture;
mod input;
mod relay;

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, ToSocketAddrs, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rtc::interceptor::Registry;
use rtc::media::Sample;
use rtc::peer_connection::configuration::media_engine::MIME_TYPE_H264;
use rtc::peer_connection::configuration::setting_engine::{SctpMaxMessageSize, SettingEngineBuilder};
use rtc::rtp_transceiver::rtp_sender::{
    RTCRtpCodec, RTCRtpCodecParameters, RTCRtpCodingParameters, RTCRtpEncodingParameters,
    RtpCodecKind,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{Notify, mpsc as tmpsc};
use webrtc::data_channel::{DataChannel, DataChannelEvent};
use webrtc::media_stream::MediaStreamTrack;
use webrtc::media_stream::track_local::TrackLocal;
use webrtc::media_stream::track_local::static_sample::TrackLocalStaticSample;
use webrtc::peer_connection::{
    MediaEngine, PeerConnection, PeerConnectionBuilder, PeerConnectionEventHandler,
    RTCConfigurationBuilder, RTCIceGatheringState, RTCIceServer, RTCPeerConnectionState,
    RTCSessionDescription, register_default_interceptors,
};

use input::Rect;

type Res<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

pub const DEFAULT_PORT: u16 = 8080;
pub const DISCOVERY_PORT: u16 = 8081;
const PROBE: &[u8] = b"REMOTEDESK?";
const RELEASE_ALL: &str = r#"{"t":"release_all"}"#;
const APPROVAL_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_FAILS: u32 = 5;
const LOCKOUT: Duration = Duration::from_secs(60);
const MAX_FILE: u64 = 4 << 30;
const MAX_CHAT: usize = 4096;
/// Data channel messages top out at 256 KB (the SCTP max-message-size we advertise, and Chrome's).
const MAX_CLIP: usize = 200_000;
/// SDP offer cap, for the HTTP body and the relayed `sdp` alike.
const MAX_BODY: usize = 64 * 1024;
/// Non-trickle answers wait for gathering; an unreachable STUN/TURN server must not stall the viewer.
const GATHER_TIMEOUT: Duration = Duration::from_secs(5);
static INDEX: &str = include_str!("../static/index.html");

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

#[derive(Serialize, Clone, Debug)]
pub struct Request {
    pub name: String,
    pub ip: String,
    pub via: Via,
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
    Request { name: String, ip: String, via: Via },
    Connected { name: String, ip: String, via: Via },
    Disconnected,
    Chat { text: String },
    File { name: String, path: String, size: u64 },
    Online { state: OnlineState, id: Option<String>, error: Option<String> },
}

/// This PC's name (COMPUTERNAME).
pub fn device_name() -> String {
    std::env::var("COMPUTERNAME").or_else(|_| std::env::var("HOSTNAME")).unwrap_or("This PC".into())
}

/// Where received files go: `Downloads\RemoteDesk`.
pub fn received_dir() -> PathBuf {
    dirs::download_dir().unwrap_or_else(|| dirs::home_dir().unwrap_or_default().join("Downloads")).join("RemoteDesk")
}

/// Host clipboard as text ("" if empty or not text).
pub fn clipboard_text() -> String {
    arboard::Clipboard::new().and_then(|mut c| c.get_text()).unwrap_or_default()
}

pub fn set_clipboard_text(text: &str) -> Result<(), String> {
    arboard::Clipboard::new().and_then(|mut c| c.set_text(text)).map_err(|e| e.to_string())
}

// ---- shared state ----

struct Pending {
    id: u64,
    req: Request,
    tx: mpsc::Sender<bool>,
}

struct Shared {
    token: String,
    port: u16,
    opts: Mutex<HostOptions>,
    perms: Mutex<Perms>,
    pending: Mutex<Option<Pending>>,
    session: Mutex<Option<Arc<Live>>>,
    limiter: Mutex<Limiter>,
    online: Mutex<Online>,
    kick: Notify,
    input: mpsc::Sender<(String, Rect)>,
    on_event: Box<dyn Fn(HostEvent) + Send + Sync>,
}

impl Shared {
    fn new(token: String, port: u16, opts: HostOptions, on_event: Box<dyn Fn(HostEvent) + Send + Sync>, input: mpsc::Sender<(String, Rect)>) -> Self {
        Shared {
            token,
            port,
            opts: Mutex::new(opts),
            perms: Mutex::default(),
            pending: Mutex::default(),
            session: Mutex::default(),
            limiter: Mutex::default(),
            online: Mutex::default(),
            kick: Notify::new(),
            input,
            on_event,
        }
    }

    fn emit(&self, ev: HostEvent) {
        (self.on_event)(ev)
    }

    fn live(&self) -> Option<Arc<Live>> {
        self.session.lock().unwrap().clone()
    }

    fn perms(&self) -> Perms {
        *self.perms.lock().unwrap()
    }

    fn release_all(&self) {
        _ = self.input.send((RELEASE_ALL.into(), Rect::default()));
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
    out: tmpsc::UnboundedSender<String>,
    out_rx: Mutex<Option<tmpsc::UnboundedReceiver<String>>>,
    monitor: AtomicUsize,
    quality: AtomicUsize,
    rect: Mutex<Rect>,
    stop: AtomicBool,
    /// Last clipboard text seen or set by the viewer, so we don't echo it back.
    last_clip: Mutex<String>,
}

impl Live {
    fn new(Request { name, ip, via }: Request, monitor: usize) -> Self {
        let (out, rx) = tmpsc::unbounded_channel();
        Live {
            name,
            ip,
            via,
            since_ms: SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64),
            out,
            out_rx: Mutex::new(Some(rx)),
            monitor: AtomicUsize::new(monitor),
            quality: AtomicUsize::new(capture::DEFAULT_QUALITY),
            rect: Mutex::default(),
            stop: AtomicBool::new(false),
            last_clip: Mutex::default(),
        }
    }

    /// Queue a message to the viewer (sent once the data channel is open).
    fn send(&self, v: Value) {
        _ = self.out.send(v.to_string());
    }
}

/// Ends a session: stop capture, release held keys, clear it from `Shared` and tell the embedder.
struct Guard(Arc<Shared>, Arc<Live>);

impl Drop for Guard {
    fn drop(&mut self) {
        let Guard(sh, live) = self;
        live.stop.store(true, Ordering::Relaxed);
        sh.release_all();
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

// ---- auth ----

#[derive(Debug, PartialEq)]
enum Auth {
    Code,
    Password,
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
struct Limiter(HashMap<IpAddr, (u32, Instant)>);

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

/// Normalizes options (empty password/server = none, blank name = this PC's, no trailing `/` on the
/// server) and rejects passwords under 8 characters and servers that aren't http(s) URLs.
pub fn validate_options(mut opts: HostOptions) -> Result<HostOptions, String> {
    opts.password = opts.password.filter(|p| !p.is_empty());
    if opts.password.as_ref().is_some_and(|p| p.chars().count() < 8) {
        return Err("password must be at least 8 characters".into());
    }
    opts.server = opts.server.map(|s| s.trim().trim_end_matches('/').to_owned()).filter(|s| !s.is_empty());
    if let Some(s) = &opts.server {
        let rest = s.strip_prefix("https://").or_else(|| s.strip_prefix("http://"));
        // Query/fragment would end up in the middle of the derived `/host` WebSocket URL.
        if !rest.is_some_and(|r| !r.is_empty() && !r.contains(|c: char| c.is_whitespace() || c == '?' || c == '#')) {
            return Err("server must be an http:// or https:// URL".into());
        }
    }
    opts.device_name = opts.device_name.trim().chars().take(64).collect();
    if opts.device_name.is_empty() {
        opts.device_name = device_name();
    }
    Ok(opts)
}

/// Query parameter, url-decoded (`+` = space, as URLSearchParams encodes it).
fn param(query: &str, key: &str) -> Option<String> {
    let v = query.split('&').find_map(|kv| kv.split_once('=').filter(|(k, _)| *k == key).map(|(_, v)| v))?;
    Some(percent_encoding::percent_decode_str(&v.replace('+', " ")).decode_utf8_lossy().into_owned())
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

struct Handler {
    gathered: tmpsc::Sender<()>,
    connected: tmpsc::Sender<()>,
    done: tmpsc::Sender<()>,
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
        println!("connection: {state}");
        match state {
            RTCPeerConnectionState::Connected => _ = self.connected.try_send(()),
            RTCPeerConnectionState::Failed
            | RTCPeerConnectionState::Disconnected
            | RTCPeerConnectionState::Closed => _ = self.done.try_send(()),
            _ => {}
        }
    }

    async fn on_data_channel(&self, dc: Arc<dyn DataChannel>) {
        tokio::spawn(channel_task(dc, self.sh.clone(), self.live.clone()));
    }
}

async fn channel_task(dc: Arc<dyn DataChannel>, sh: Arc<Shared>, live: Arc<Live>) {
    // The outgoing queue drains in its own task, so no send is ever cancelled half-way.
    let sender = live.out_rx.lock().unwrap().take().map(|mut rx| {
        let dc = dc.clone();
        tokio::spawn(async move {
            while let Some(s) = rx.recv().await {
                _ = dc.send_text(&s).await;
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
}

fn hello(sh: &Shared, live: &Live) -> Value {
    let name = sh.opts.lock().unwrap().device_name.clone();
    json!({
        "t": "hello", "v": 2, "name": name,
        "monitors": capture::monitors(),
        "monitor": live.monitor.load(Ordering::Relaxed),
        "quality": capture::QUALITIES[live.quality.load(Ordering::Relaxed)].0,
        "perms": sh.perms(),
    })
}

/// A file being received. Dropping it before `done` deletes the partial file.
struct Incoming {
    id: u64,
    path: PathBuf,
    file: Option<File>,
    size: u64,
    got: u64,
    done: bool,
}

impl Drop for Incoming {
    fn drop(&mut self) {
        if !self.done {
            drop(self.file.take()); // close before delete (Windows)
            _ = std::fs::remove_file(&self.path);
        }
    }
}

fn file_done(id: u64, error: Option<&str>) -> Option<Value> {
    Some(match error {
        None => json!({"t": "file_done", "id": id, "ok": true}),
        Some(e) => json!({"t": "file_done", "id": id, "ok": false, "error": e}),
    })
}

/// One message from the viewer (a trust boundary: anything may arrive). Returns a reply, if any.
fn route(sh: &Shared, live: &Live, file: &mut Option<Incoming>, is_text: bool, data: &[u8]) -> Option<Value> {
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
            let rect = *live.rect.lock().unwrap();
            // No rect yet = capture hasn't opened the monitor; a move would land at (0,0).
            if (perms.control || t == "release_all") && !(t == "move" && rect.w == 0) {
                _ = sh.input.send((String::from_utf8_lossy(data).into_owned(), rect));
            }
            None
        }
        "clip" => {
            let text = v["text"].as_str()?;
            if perms.clipboard && text.len() <= MAX_CLIP {
                *live.last_clip.lock().unwrap() = text.to_owned();
                if let Err(e) = set_clipboard_text(text) {
                    eprintln!("clipboard: {e}");
                }
            }
            None
        }
        "chat" => {
            let text = v["text"].as_str().filter(|t| t.len() <= MAX_CHAT)?;
            sh.emit(HostEvent::Chat { text: text.to_owned() });
            None
        }
        "monitor" => {
            let i = v["i"].as_u64()? as usize;
            (i < capture::monitors().len()).then(|| {
                live.monitor.store(i, Ordering::Relaxed);
                json!({"t": "monitor", "i": i})
            })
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
                    *file = Some(Incoming { id, path, file: Some(f), size, got: 0, done: false });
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

/// A viewer-supplied file name made safe: last path component only, no characters Windows rejects,
/// no reserved device names.
fn sanitize(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("");
    let clean: String = base.chars().filter(|c| !c.is_control() && !r#"<>:"/\|?*"#.contains(*c)).take(200).collect();
    let clean = clean.trim().trim_end_matches(['.', ' ']);
    if clean.is_empty() {
        return "file".into();
    }
    let stem = clean.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")) && stem.as_bytes()[3].is_ascii_digit());
    if device { format!("_{clean}") } else { clean.to_owned() }
}

/// Create `dir/name`, or `name (1).ext`, `name (2).ext`... if taken. create_new makes it race-free.
fn create_unique(dir: &Path, name: &str) -> std::io::Result<(PathBuf, File)> {
    std::fs::create_dir_all(dir)?;
    let p = Path::new(name);
    let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or(name);
    let ext = p.extension().and_then(|e| e.to_str()).map(|e| format!(".{e}")).unwrap_or_default();
    for n in 0..1000 {
        let path = dir.join(if n == 0 { name.to_owned() } else { format!("{stem} ({n}){ext}") });
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(f) => return Ok((path, f)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::other("too many files with this name"))
}

/// Per-session thread: host pointer (≤ 30/s, only on change) and host clipboard (every ~500 ms).
fn poll_host(sh: &Shared, live: &Live) {
    use enigo::Mouse;
    let enigo = enigo::Enigo::new(&enigo::Settings::default()).ok();
    let mut clip = arboard::Clipboard::new().ok();
    *live.last_clip.lock().unwrap() = clip.as_mut().and_then(|c| c.get_text().ok()).unwrap_or_default();
    let mut last_cursor = String::new();
    for tick in 0u64.. {
        std::thread::sleep(Duration::from_millis(33));
        if live.stop.load(Ordering::Relaxed) {
            break;
        }
        if let Some(pos) = enigo.as_ref().and_then(|e| e.location().ok()) {
            let m = cursor_msg(pos, *live.rect.lock().unwrap()).to_string();
            if m != last_cursor {
                _ = live.out.send(m.clone());
                last_cursor = m;
            }
        }
        if tick % 15 == 0
            && sh.perms().clipboard
            && let Some(text) = clip.as_mut().and_then(|c| c.get_text().ok())
        {
            let mut last = live.last_clip.lock().unwrap();
            if *last != text {
                if text.len() <= MAX_CLIP {
                    live.send(json!({"t": "clip", "text": text}));
                }
                *last = text;
            }
        }
    }
}

fn cursor_msg((px, py): (i32, i32), r: Rect) -> Value {
    let v = px >= r.x && py >= r.y && px < r.x + r.w && py < r.y + r.h;
    let n = |p: i32, o: i32, s: i32| if v { f64::from(p - o) / f64::from((s - 1).max(1)) } else { 0.0 };
    json!({"t": "cursor", "x": n(px, r.x, r.w), "y": n(py, r.y, r.h), "v": v})
}

/// Answers one viewer offer and starts streaming once connected. Returns the answer JSON.
/// ponytail: one viewer at a time, a new offer kicks the previous one; multi-viewer needs a session map.
/// `ice` is empty on the LAN, else the STUN/TURN servers the connection server handed out.
async fn answer(sh: Arc<Shared>, offer: &str, viewer: Request, ice: Vec<RTCIceServer>) -> Res<String> {
    let offer: RTCSessionDescription = serde_json::from_str(offer)?;
    sh.kick.notify_waiters();

    let codec = RTCRtpCodec {
        mime_type: MIME_TYPE_H264.to_owned(),
        clock_rate: 90000,
        channels: 0,
        sdp_fmtp_line: "level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f"
            .to_owned(),
        rtcp_feedback: vec![],
    };
    let mut media = MediaEngine::default();
    media.register_codec(
        RTCRtpCodecParameters { rtp_codec: codec.clone(), payload_type: 102, ..Default::default() },
        RtpCodecKind::Video,
    )?;
    let registry = register_default_interceptors(Registry::new(), &mut media)?;

    let live = Arc::new(Live::new(viewer, capture::primary_index()));
    let (gathered, mut gathered_rx) = tmpsc::channel(1);
    let (connected, mut connected_rx) = tmpsc::channel(1);
    let (done, mut done_rx) = tmpsc::channel(1);
    let handler = Handler { gathered, connected, done, sh: sh.clone(), live: live.clone() };

    // 256 KB data channel messages (default 64 KB) so clipboard text fits in one `clip`.
    let pc = PeerConnectionBuilder::new()
        .with_configuration(RTCConfigurationBuilder::new().with_ice_servers(ice).build())
        .with_setting_engine(SettingEngineBuilder::new().with_sctp_max_message_size(SctpMaxMessageSize::Unbounded).build())
        .with_media_engine(media)
        .with_interceptor_registry(registry)
        .with_handler(Arc::new(handler))
        .with_udp_addrs(vec!["0.0.0.0:0"])
        .build()
        .await?;

    let ssrc = rand::random::<u32>();
    let track = Arc::new(TrackLocalStaticSample::new(
        Instant::now(),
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
    )?);
    let sender = pc.add_track(track.clone() as Arc<dyn TrackLocal>).await?;

    pc.set_remote_description(offer).await?;
    let ans = pc.create_answer(None).await?;
    pc.set_local_description(ans).await?;
    // Non-trickle: the answer carries every candidate gathered by now (local_description fills
    // them in), so a slow or dead STUN/TURN server costs at most GATHER_TIMEOUT.
    _ = tokio::time::timeout(GATHER_TIMEOUT, gathered_rx.recv()).await;
    let local = pc.local_description().await.ok_or("no local description")?;

    tokio::spawn(async move {
        tokio::select! {
            _ = connected_rx.recv() => {}
            _ = done_rx.recv() => { _ = pc.close().await; return; }
            _ = sh.kick.notified() => { _ = pc.close().await; return; }
        }
        *sh.session.lock().unwrap() = Some(live.clone());
        let guard = Guard(sh.clone(), live.clone());
        sh.emit(HostEvent::Connected { name: live.name.clone(), ip: live.ip.clone(), via: live.via });

        let pt = match sender.get_parameters().await.ok().and_then(|p| p.rtp_parameters.codecs.first().map(|c| c.payload_type)) {
            Some(pt) => pt,
            None => { eprintln!("no negotiated H.264 codec"); _ = pc.close().await; return; }
        };
        // Capture runs on its own thread; frames come back over a channel (blocking_send errors
        // instead of panicking once this task is gone).
        let (frame_tx, mut frames) = tmpsc::channel::<(Vec<u8>, Duration)>(8);
        let l = live.clone();
        std::thread::spawn(move || {
            let res = capture::stream(&l.stop, &l.monitor, &l.quality, &l.rect, |data, duration| _ = frame_tx.blocking_send((data, duration)));
            if let Err(e) = res {
                eprintln!("capture stopped: {e}");
            }
        });
        let (s, l) = (sh.clone(), live.clone());
        std::thread::spawn(move || poll_host(&s, &l));

        // One Notified registered up front, so a kick can't slip in between loop iterations.
        let kicked = sh.kick.notified();
        tokio::pin!(kicked);
        kicked.as_mut().enable();
        loop {
            tokio::select! {
                f = frames.recv() => match f {
                    Some((data, duration)) => {
                        let sample = Sample { data: data.into(), duration, ..Sample::new(Instant::now()) };
                        if let Err(e) = track.sample_writer(ssrc, pt).write_sample(&sample).await {
                            eprintln!("write_sample: {e}");
                        }
                    }
                    None => break, // capture thread ended
                },
                _ = done_rx.recv() => break,
                _ = &mut kicked => break,
            }
        }
        _ = pc.close().await;
        drop(guard);
    });

    Ok(serde_json::to_string(&local)?)
}

// ---- HTTP signaling ----

fn header(h: &str) -> tiny_http::Header {
    h.parse().unwrap()
}

fn serve(server: &tiny_http::Server, sh: Arc<Shared>, rt: tokio::runtime::Handle) {
    for req in server.incoming_requests() {
        let (sh, h) = (sh.clone(), rt.clone());
        // Own thread per request: an offer can wait 30 s for the host user's approval.
        // ponytail: unbounded thread-per-request; fine on a LAN, use a pool if ever exposed wider.
        std::thread::spawn(move || respond(req, &sh, &h));
    }
}

fn respond(mut req: tiny_http::Request, sh: &Arc<Shared>, rt: &tokio::runtime::Handle) {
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
#[allow(clippy::too_many_arguments)]
fn handle_offer(
    sh: &Arc<Shared>,
    rt: &tokio::runtime::Handle,
    secret: &str,
    name: &str,
    ip: IpAddr,
    via: Via,
    body: &str,
    ice: Vec<RTCIceServer>,
) -> Result<String, (u16, String)> {
    let name: String = name.chars().filter(|c| !c.is_control()).take(64).collect();
    let name = Some(name.trim().to_owned()).filter(|n| !n.is_empty()).unwrap_or("Unknown device".into());

    let ask = {
        let mut lim = sh.limiter.lock().unwrap();
        let now = Instant::now();
        if lim.blocked(ip, now) {
            return Err((429, "too many attempts".into()));
        }
        let opts = sh.opts.lock().unwrap();
        match check_secret(secret, &sh.token, opts.password.as_deref()) {
            Some(Auth::Password) => false,
            Some(Auth::Code) => opts.require_approval,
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
    let viewer = Request { name, ip: ip.to_string(), via };
    if ask && !approve(sh, viewer.clone()) {
        return Err((403, "declined".into()));
    }
    rt.block_on(answer(sh.clone(), body, viewer, ice)).map_err(|e| {
        eprintln!("offer failed: {e}");
        (500, e.to_string())
    })
}

/// Ask the host user. One request at a time; false on decline, timeout or another pending request.
fn approve(sh: &Shared, req: Request) -> bool {
    let (tx, rx) = mpsc::channel();
    let id = rand::random::<u64>();
    {
        let mut p = sh.pending.lock().unwrap();
        if p.is_some() {
            return false;
        }
        *p = Some(Pending { id, req: req.clone(), tx });
    }
    sh.emit(HostEvent::Request { name: req.name, ip: req.ip, via: req.via });
    let ok = rx.recv_timeout(APPROVAL_TIMEOUT).unwrap_or(false);
    let mut p = sh.pending.lock().unwrap();
    if p.as_ref().is_some_and(|p| p.id == id) {
        *p = None;
    }
    ok
}

// ---- LAN discovery ----

fn discovery_responder(sock: UdpSocket, sh: Arc<Shared>, stop: Arc<AtomicBool>) {
    _ = sock.set_read_timeout(Some(Duration::from_millis(200)));
    let mut buf = [0u8; 64];
    while !stop.load(Ordering::Relaxed) {
        if let Ok((n, from)) = sock.recv_from(&mut buf)
            && &buf[..n] == PROBE
        {
            let name = sh.opts.lock().unwrap().device_name.clone();
            _ = sock.send_to(json!({"name": name, "port": sh.port, "v": 2}).to_string().as_bytes(), from);
        }
    }
}

fn parse_reply(buf: &[u8], ip: IpAddr) -> Option<Peer> {
    #[derive(Deserialize)]
    struct Reply {
        name: String,
        port: u16,
    }
    let r: Reply = serde_json::from_slice(buf).ok()?;
    Some(Peer { name: r.name.chars().filter(|c| !c.is_control()).take(64).collect(), address: ip.to_string(), port: r.port })
}

/// Find hosts on the LAN: broadcast `REMOTEDESK?` and collect replies for `timeout`.
pub fn discover(timeout: Duration) -> Vec<Peer> {
    let mut peers: Vec<Peer> = Vec::new();
    let Ok(sock) = UdpSocket::bind(("0.0.0.0", 0)) else { return peers };
    _ = sock.set_broadcast(true);
    let directed = local_ipv4().into_iter().map(|ip| {
        let [a, b, c, _] = ip.octets();
        Ipv4Addr::new(a, b, c, 255) // ponytail: assumes /24 subnets; read real masks if users have bigger LANs
    });
    for target in std::iter::once(Ipv4Addr::BROADCAST).chain(directed) {
        _ = sock.send_to(PROBE, (target, DISCOVERY_PORT));
    }
    let deadline = Instant::now() + timeout;
    let mut buf = [0u8; 512];
    while let Some(left) = deadline.checked_duration_since(Instant::now()).filter(|d| !d.is_zero()) {
        _ = sock.set_read_timeout(Some(left));
        if let Ok((n, from)) = sock.recv_from(&mut buf)
            && let Some(p) = parse_reply(&buf[..n], from.ip())
            && !peers.iter().any(|q| q.address == p.address)
        {
            peers.push(p);
        }
    }
    peers
}

/// Every IPv4 address of this PC (LAN, VPN, ...). Resolving our own hostname lists them without a crate.
fn local_ipv4() -> Vec<Ipv4Addr> {
    let mut ips: Vec<Ipv4Addr> = (device_name().as_str(), 0)
        .to_socket_addrs()
        .map(|it| it.filter_map(|a| match a.ip() { IpAddr::V4(v) if !v.is_loopback() => Some(v), _ => None }).collect())
        .unwrap_or_default();
    ips.dedup();
    ips
}

// ---- Host ----

/// A running host: HTTP signaling on `port`, LAN discovery on 8081, the connection server link when
/// `server` is set, one remote viewer at a time. Dropping it stops everything.
pub struct Host {
    pub token: String,
    pub port: u16,
    pub addresses: Vec<String>,
    sh: Arc<Shared>,
    server: Option<Arc<tiny_http::Server>>,
    stop: Arc<AtomicBool>,
    threads: Vec<std::thread::JoinHandle<()>>,
    /// Runs every session and the relay; HTTP threads block_on it.
    rt: Option<tokio::runtime::Runtime>,
    relay: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl Host {
    /// `on_event` is called from engine threads; keep it quick and don't call back into `Host` from it.
    pub fn start(port: u16, opts: HostOptions, on_event: impl Fn(HostEvent) + Send + Sync + 'static) -> Result<Host, String> {
        let opts = validate_options(opts)?;
        #[cfg(windows)]
        let _ = enigo::set_dpi_awareness(); // pixel-exact absolute moves at 125%/150% scaling
        let server = Arc::new(
            tiny_http::Server::http(("0.0.0.0", port)).map_err(|e| format!("port {port} unavailable: {e}"))?,
        );
        let token = format!("{:016x}", rand::random::<u64>());

        let (input_tx, input_rx) = mpsc::channel::<(String, Rect)>();
        std::thread::spawn(move || {
            let mut inj = match input::Injector::new() {
                Ok(i) => i,
                Err(e) => return eprintln!("input disabled: {e}"),
            };
            for (msg, rect) in input_rx {
                inj.handle(&msg, rect);
            }
        });

        let relay_server = opts.server.clone();
        let sh = Arc::new(Shared::new(token.clone(), port, opts, Box::new(on_event), input_tx));
        let stop = Arc::new(AtomicBool::new(false));
        let rt = tokio::runtime::Runtime::new().map_err(|e| format!("tokio runtime: {e}"))?;
        let (srv, s, h) = (server.clone(), sh.clone(), rt.handle().clone());
        let mut threads = vec![std::thread::spawn(move || serve(&srv, s, h))];
        match UdpSocket::bind(("0.0.0.0", DISCOVERY_PORT)) {
            Ok(sock) => {
                let (s, st) = (sh.clone(), stop.clone());
                threads.push(std::thread::spawn(move || discovery_responder(sock, s, st)));
            }
            Err(e) => eprintln!("LAN discovery off (UDP {DISCOVERY_PORT}: {e})"),
        }
        let mut addresses: Vec<String> = local_ipv4().iter().map(|ip| ip.to_string()).collect();
        if addresses.is_empty() {
            addresses.push("<this-pc-ip>".into());
        }
        let host = Host { token, port, addresses, sh, server: Some(server), stop, threads, rt: Some(rt), relay: Mutex::default() };
        host.restart_relay(relay_server);
        Ok(host)
    }

    pub fn options(&self) -> HostOptions {
        self.sh.opts.lock().unwrap().clone()
    }

    /// Password must be ≥ 8 characters (empty = none). A changed `server` reconnects the relay.
    pub fn update_options(&self, opts: HostOptions) -> Result<(), String> {
        let opts = validate_options(opts)?;
        let changed = {
            let mut o = self.sh.opts.lock().unwrap();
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
    pub fn pending(&self) -> Option<Request> {
        self.sh.pending.lock().unwrap().as_ref().map(|p| p.req.clone())
    }

    pub fn session(&self) -> Option<SessionInfo> {
        let l = self.sh.live()?;
        Some(SessionInfo { name: l.name.clone(), ip: l.ip.clone(), via: l.via, since_ms: l.since_ms, perms: self.sh.perms() })
    }

    /// Accept or decline the pending request (no-op if none).
    pub fn respond(&self, accept: bool) {
        if let Some(p) = self.sh.pending.lock().unwrap().take() {
            _ = p.tx.send(accept);
        }
    }

    /// Chat from the host user to the viewer (dropped if nobody is connected).
    pub fn send_chat(&self, text: &str) {
        if let Some(l) = self.sh.live() {
            l.send(json!({"t": "chat", "text": text}));
        }
    }

    pub fn disconnect_viewer(&self) {
        self.sh.kick.notify_waiters();
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        self.respond(false);
        self.stop.store(true, Ordering::Relaxed);
        self.sh.kick.notify_waiters();
        let server = self.server.take().expect("set in start");
        server.unblock();
        for t in self.threads.drain(..) {
            _ = t.join();
        }
        // tiny_http's Drop wakes its accept thread by connecting to the listen address, but on Windows
        // connecting to 0.0.0.0 fails, so the port would stay bound until the next request arrives
        // (and "Stop sharing" -> "Start sharing" would fail). Drop it, then wake it via loopback.
        // The woken thread closes the listener on its own time; keep poking until connects are
        // refused (bounded), so a restart right after this returns can bind the port.
        drop(server);
        let (loopback, deadline) = ((Ipv4Addr::LOCALHOST, self.port).into(), Instant::now() + Duration::from_secs(1));
        while std::net::TcpStream::connect_timeout(&loopback, Duration::from_millis(200)).is_ok() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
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
            drop(Host::start(18080, opts.clone(), |_| {}).expect("start"));
            std::net::TcpListener::bind(("0.0.0.0", 18080)).expect("port still bound after Host drop");
        }
    }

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
    fn filenames() {
        assert_eq!(sanitize("../../etc/passwd"), "passwd");
        assert_eq!(sanitize(r"C:\Users\x\a?b*.txt"), "ab.txt");
        assert_eq!(sanitize("con.txt"), "_con.txt");
        assert_eq!(sanitize("LPT1"), "_LPT1");
        assert_eq!(sanitize(" .. "), "file");
        assert_eq!(sanitize("x. "), "x");
        assert_eq!(sanitize("a\u{0}b\nc.png"), "abc.png");

        let dir = std::env::temp_dir().join(format!("rd-test-{}", rand::random::<u32>()));
        let names: Vec<String> = (0..3)
            .map(|_| create_unique(&dir, "a.txt").unwrap().0.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["a.txt", "a (1).txt", "a (2).txt"]);
        assert_eq!(create_unique(&dir, ".env").unwrap().0.file_name().unwrap(), ".env");
        assert_eq!(create_unique(&dir, ".env").unwrap().0.file_name().unwrap(), ".env (1)");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn discovery_reply() {
        let ip: IpAddr = "192.168.1.7".parse().unwrap();
        let p = parse_reply(br#"{"name":"HOST-PC","port":8080,"v":2}"#, ip).unwrap();
        assert_eq!(p, Peer { name: "HOST-PC".into(), address: "192.168.1.7".into(), port: 8080 });
        assert_eq!(parse_reply(b"REMOTEDESK?", ip), None);
        assert_eq!(parse_reply(br#"{"name":"x","port":70000}"#, ip), None);
    }

    #[test]
    fn routing_survives_bad_input() {
        let (tx, rx) = mpsc::channel();
        let opts = HostOptions { device_name: "T".into(), password: None, require_approval: true, server: None };
        let sh = Shared::new("t".into(), 0, opts, Box::new(|_| {}), tx);
        let live = Live::new(Request { name: "v".into(), ip: "1.2.3.4".into(), via: Via::Lan }, 0);
        *live.rect.lock().unwrap() = Rect { x: 0, y: 0, w: 100, h: 100 };
        let mut f = None;
        let junk: [&[u8]; 12] = [
            b"", b"\xff\xfe", b"null", b"[1]", b"5", br#"{"t":5}"#, br#"{"t":"chat","text":7}"#,
            br#"{"t":"file_start","id":-1}"#, br#"{"t":"file_end","id":3}"#, br#"{"t":"quality","q":"ultra"}"#,
            br#"{"t":"clip"}"#, br#"{"t":"nope","x":{}}"#,
        ];
        for m in junk {
            assert!(route(&sh, &live, &mut f, true, m).is_none(), "{m:?}");
        }
        assert!(route(&sh, &live, &mut f, false, b"chunk without a file").is_none());

        // Input is forwarded only while control is allowed.
        route(&sh, &live, &mut f, true, br#"{"t":"move","x":0.5,"y":0.5}"#);
        assert!(rx.try_recv().is_ok());
        *sh.perms.lock().unwrap() = Perms { control: false, clipboard: false, files: false };
        route(&sh, &live, &mut f, true, br#"{"t":"move","x":0.5,"y":0.5}"#);
        assert!(rx.try_recv().is_err());
        let r = route(&sh, &live, &mut f, true, br#"{"t":"file_start","id":9,"name":"a","size":1}"#).unwrap();
        assert_eq!(r, json!({"t":"file_done","id":9,"ok":false,"error":"file transfer disabled"}));

        assert_eq!(cursor_msg((150, 50), Rect { x: 100, y: 0, w: 101, h: 101 }), json!({"t":"cursor","x":0.5,"y":0.5,"v":true}));
        assert_eq!(cursor_msg((5, 50), Rect { x: 100, y: 0, w: 101, h: 101 })["v"], false);
    }
}
