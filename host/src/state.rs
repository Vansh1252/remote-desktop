//! State shared by the HTTP/relay threads and every session (`Shared`), and one viewer's session (`Live`).

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Instant;

use serde_json::{Value, json};
use tokio::sync::{Notify, mpsc as tmpsc};

use crate::input::Rect;
use crate::{ApprovalRequest, HostEvent, HostOptions, MAX_MSG, OUT_QUEUE, Online, Perms, Via, new_token, now_ms};
use crate::{auth, capture, input};

pub(crate) struct Pending {
    pub(crate) id: u32,
    pub(crate) req: ApprovalRequest,
    pub(crate) tx: mpsc::Sender<bool>,
}

pub(crate) struct Shared {
    /// The session code and its proof key (auth::auth_key); the code itself is never compared.
    /// A new one after each session it let in (`new_code`).
    pub(crate) code: Mutex<(String, ring::hmac::Key)>,
    /// Password logins between their two requests (PROTOCOL.md §1.2).
    pub(crate) pakes: Mutex<auth::Pakes>,
    pub(crate) port: u16,
    pub(crate) opts: Mutex<HostOptions>,
    pub(crate) perms: Mutex<Perms>,
    pub(crate) pending: Mutex<Option<Pending>>,
    pub(crate) session: Mutex<Option<Arc<Live>>>,
    pub(crate) limiter: Mutex<auth::Limiter>,
    pub(crate) resumes: Mutex<auth::Resumes>,
    pub(crate) online: Mutex<Online>,
    pub(crate) kick: Notify,
    pub(crate) input: mpsc::Sender<(input::Msg, Rect)>,
    pub(crate) on_event: Box<dyn Fn(HostEvent) + Send + Sync>,
}

impl Shared {
    pub(crate) fn new(
        token: String,
        port: u16,
        opts: HostOptions,
        perms: Perms,
        on_event: Box<dyn Fn(HostEvent) + Send + Sync>,
        input: mpsc::Sender<(input::Msg, Rect)>,
    ) -> Self {
        Shared {
            code: Mutex::new((token.clone(), auth::auth_key(&token))),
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

    pub(crate) fn emit(&self, ev: HostEvent) {
        (self.on_event)(ev)
    }

    /// A fresh session code: the old one let someone in and is used up. Resume tokens still cover
    /// that viewer's reconnects. The key is derived outside the lock (~100k HMACs).
    pub(crate) fn new_code(&self) {
        let token = new_token();
        let key = auth::auth_key(&token);
        *self.code.lock().unwrap() = (token, key);
    }

    /// `live` came in by an account device key that is now revoked.
    pub(crate) fn revoked(&self, live: &Live) -> bool {
        let opts = self.opts.lock().unwrap();
        let revoked = opts.account.as_ref().map_or(&[][..], |a| &a.revoked[..]);
        live.device.as_ref().is_some_and(|d| revoked.contains(d))
    }

    /// After a new revoked list (§5.3): the locked-out PC's session ends and its resume tokens go.
    pub(crate) fn drop_revoked(&self) {
        let revoked = self.opts.lock().unwrap().account.as_ref().map(|a| a.revoked.clone()).unwrap_or_default();
        self.resumes.lock().unwrap().revoke_devices(&revoked);
        if let Some(l) = self.live().filter(|l| self.revoked(l)) {
            l.stop.store(true, Ordering::Relaxed); // input off now, not once the connection closes
            self.kick.notify_waiters();
        }
    }

    pub(crate) fn live(&self) -> Option<Arc<Live>> {
        self.session.lock().unwrap().clone()
    }

    pub(crate) fn perms(&self) -> Perms {
        *self.perms.lock().unwrap()
    }

    pub(crate) fn release_all(&self) {
        _ = self.input.send((input::Msg::ReleaseAll, Rect::default()));
    }

    pub(crate) fn set_online(&self, o: Online) {
        *self.online.lock().unwrap() = o.clone();
        let Online { state, id, error } = o;
        self.emit(HostEvent::Online { state, id, error });
    }
}

/// One viewer's session state, shared by its data channel, capture thread and poller thread.
pub(crate) struct Live {
    pub(crate) name: String,
    pub(crate) ip: String,
    pub(crate) via: Via,
    pub(crate) since_ms: u64,
    pub(crate) out: tmpsc::Sender<String>,
    pub(crate) out_rx: Mutex<Option<tmpsc::Receiver<String>>>,
    pub(crate) monitor: AtomicUsize,
    /// When the viewer last switched monitors.
    pub(crate) monitor_at: Mutex<Option<Instant>>,
    pub(crate) quality: AtomicUsize,
    pub(crate) rect: Mutex<Rect>,
    pub(crate) stop: AtomicBool,
    /// The viewer asked for a keyframe (RTCP PLI/FIR): capture encodes the next frame as an IDR.
    pub(crate) want_idr: AtomicBool,
    /// What bandwidth adaptation says the network takes, in bits/s (u32::MAX until the first report);
    /// capture encodes at the lower of this and the quality preset.
    pub(crate) net_bps: AtomicU32,
    /// Last clipboard text seen or set by the viewer, so we don't echo it back.
    pub(crate) last_clip: Mutex<String>,
    /// This session's resume token (`hello.resume`); registered in `Shared::resumes` once connected.
    pub(crate) resume: String,
    /// The resume token this session was accepted with, used up when it connects.
    pub(crate) resumed_with: Option<String>,
    /// Accepted with the session code: once connected, the code is replaced.
    pub(crate) by_code: bool,
    /// The account device key that let this viewer in (directly or via a resume token), if any.
    pub(crate) device: Option<String>,
}

impl Live {
    pub(crate) fn new(ApprovalRequest { name, ip, via, .. }: ApprovalRequest, monitor: usize) -> Self {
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
            device: None,
        }
    }

    /// Queue a message to the viewer (sent once the data channel is open); dropped if the queue is full.
    pub(crate) fn send(&self, v: Value) {
        _ = self.out.try_send(v.to_string());
    }

    /// The session the data channel belongs to is the current one and not being torn down: a
    /// replaced or disconnected viewer, or one still connecting, must not reach input/clipboard/files.
    pub(crate) fn current(&self, sh: &Shared) -> bool {
        !self.stop.load(Ordering::Relaxed) && sh.live().is_some_and(|l| std::ptr::eq(&*l, self))
    }
}

/// `{"t":"clip"}` for `text`, unless it is over MAX_MSG once serialized (escaping can grow text a lot).
pub(crate) fn clip_msg(text: &str) -> Option<String> {
    Some(json!({"t": "clip", "text": text}).to_string()).filter(|m| m.len() <= MAX_MSG)
}

/// Ends a session: stop capture, release held keys, clear it from `Shared` and tell the embedder.
pub(crate) struct Guard(pub(crate) Arc<Shared>, pub(crate) Arc<Live>);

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clip_fits_serialized() {
        assert!(clip_msg(&"a".repeat(200_000)).is_some());
        // 140 KB of quotes escape to 280 KB: over the limit though the raw text is well under it.
        assert!(clip_msg(&"\"".repeat(140_000)).is_none());
        let fits = MAX_MSG - r#"{"t":"clip","text":""}"#.len();
        assert_eq!(clip_msg(&"x".repeat(fits)).map(|m| m.len()), Some(MAX_MSG));
        assert!(clip_msg(&"x".repeat(fits + 1)).is_none());
    }

    /// A viewer that never reads can't grow the outgoing queue: it is bounded, cursor updates give
    /// way first.
    #[test]
    fn outgoing_queue_is_bounded() {
        let live = Live::new(
            ApprovalRequest { id: 0, name: "v".into(), ip: "1.2.3.4".into(), via: Via::Lan, expires_ms: 0 },
            0,
        );
        for _ in 0..OUT_QUEUE * 4 {
            live.send(json!({"t": "chat", "text": "x"}));
        }
        assert_eq!(live.out.capacity(), 0);
        assert_eq!(live.out_rx.lock().unwrap().as_ref().unwrap().len(), OUT_QUEUE);
    }
}
