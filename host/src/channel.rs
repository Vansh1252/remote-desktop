//! The data channel: every message from the viewer (`route`, a trust boundary) and what the host
//! pushes to it unasked (`poll_host`: pointer, clipboard).

use std::io::Write;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::mpsc as tmpsc;
use webrtc::data_channel::{DataChannel, DataChannelEvent};

use crate::files::{self, Incoming, create_unique, file_done, received_dir, sanitize};
use crate::input::Rect;
use crate::state::{Live, Shared, clip_msg};
use crate::{
    CLIP_EVERY_TICKS, CURSOR_EVERY, HostEvent, MAX_CHAT, MAX_FILE, MAX_KEY_CODE, MAX_MSG, MAX_TEXT, MONITOR_EVERY,
    OUT_QUEUE, capture, clean, clipboard_seq, clipboard_text, cursor_shape, input, set_clipboard_text,
};

pub(crate) async fn channel_task(dc: Arc<dyn DataChannel>, sh: Arc<Shared>, live: Arc<Live>, up: tmpsc::Sender<bool>) {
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

pub(crate) fn hello(sh: &Shared, live: &Live) -> Value {
    let name = sh.opts.lock().unwrap().device_name.clone();
    json!({
        "t": "hello", "v": 2, "name": name,
        "monitors": capture::monitors(),
        "monitor": live.monitor.load(Ordering::Relaxed),
        "quality": capture::QUALITIES[live.quality.load(Ordering::Relaxed)].0,
        "perms": sh.perms(),
        "resume": live.resume,
        "text": true,
        "os": std::env::consts::OS,
    })
}

/// One message from the viewer (a trust boundary: anything may arrive). Returns a reply, if any.
pub(crate) fn route(
    sh: &Shared,
    live: &Live,
    file: &mut Option<Incoming>,
    is_text: bool,
    data: &[u8],
) -> Option<Value> {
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
        "move" | "btn" | "wheel" | "key" | "text" | "release_all" => {
            let msg = input::Msg::deserialize(&v).ok()?;
            match &msg {
                input::Msg::Key { code, .. } if code.len() > MAX_KEY_CODE => return None,
                input::Msg::Text { text } if text.len() > MAX_TEXT => return None,
                _ => {}
            }
            let rect = *live.rect.lock().unwrap();
            // No rect yet = capture hasn't opened the monitor; a move would land at (0,0).
            if (perms.control || t == "release_all") && !(t == "move" && rect.w == 0) {
                _ = sh.input.send((msg, rect, live.cred.is_none()));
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
pub(crate) fn poll_host(sh: &Shared, live: &Live) {
    let desktop = input::desktop().ok();
    *live.last_clip.lock().unwrap() = clipboard_text().unwrap_or_default();
    let mut clip_seq = clipboard_seq();
    let mut last_cursor = None;
    for tick in 0u64.. {
        std::thread::sleep(CURSOR_EVERY);
        if live.stop.load(Ordering::Relaxed) {
            break;
        }
        if let Some(pos) = desktop.as_ref().and_then(|d| d.location().ok()) {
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
        if let Some(text) = clipboard_text() {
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
pub(crate) type CursorKey = (Option<(i32, i32)>, Rect);

pub(crate) fn cursor_key((px, py): (i32, i32), r: Rect) -> CursorKey {
    let inside = px >= r.x && py >= r.y && px < r.x + r.w && py < r.y + r.h;
    (inside.then_some((px, py)), r)
}

/// `s` is the pointer's shape as a CSS cursor name (see `cursor_shape`); older viewers ignore it.
pub(crate) fn cursor_msg((pos, r): CursorKey, shape: &str) -> Value {
    let n = |p: i32, o: i32, s: i32| f64::from(p - o) / f64::from((s - 1).max(1));
    match pos {
        Some((px, py)) => json!({"t": "cursor", "x": n(px, r.x, r.w), "y": n(py, r.y, r.h), "v": true, "s": shape}),
        None => json!({"t": "cursor", "x": 0.0, "y": 0.0, "v": false, "s": shape}),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Mutex, mpsc};

    use super::*;
    use crate::{ApprovalRequest, HostOptions, Perms, Via};

    #[test]
    fn cursor_changes() {
        let r = Rect { x: 100, y: 0, w: 101, h: 101 };
        assert_eq!(cursor_key((150, 50), r), cursor_key((150, 50), r));
        assert_ne!(cursor_key((150, 50), r), cursor_key((151, 50), r));
        // Off the streamed monitor, moving around sends nothing new...
        assert_eq!(cursor_key((5, 50), r), cursor_key((7, 900), r));
        // ...but switching monitors does, even with the pointer standing still.
        assert_ne!(cursor_key((150, 50), r), cursor_key((150, 50), Rect { x: 0, ..r }));
        assert_eq!(
            cursor_msg(cursor_key((150, 50), r), "text"),
            json!({"t":"cursor","x":0.5,"y":0.5,"v":true,"s":"text"})
        );
        assert_eq!(cursor_msg(cursor_key((5, 50), r), "default")["v"], false);
    }

    #[test]
    fn routing_survives_bad_input() {
        let (tx, rx) = mpsc::channel();
        let opts = HostOptions {
            device_name: "T".into(),
            password: None,
            require_approval: true,
            server: None,
            account: None,
        };
        let sh = Shared::new("t".into(), 0, opts, Perms::default(), Box::new(|_| {}), tx);
        let live = current_live(&sh);
        *live.rect.lock().unwrap() = Rect { x: 0, y: 0, w: 100, h: 100 };
        let mut f = None;
        let long_text = json!({"t": "text", "text": "a".repeat(MAX_TEXT + 1)}).to_string();
        let long_key = json!({"t": "key", "code": "K".repeat(256 * 1024), "down": true}).to_string();
        let junk: [&[u8]; 17] = [
            b"",
            b"\xff\xfe",
            b"null",
            b"[1]",
            b"5",
            br#"{"t":5}"#,
            br#"{"t":"chat","text":7}"#,
            br#"{"t":"file_start","id":-1}"#,
            br#"{"t":"file_end","id":3}"#,
            br#"{"t":"quality","q":"ultra"}"#,
            br#"{"t":"clip"}"#,
            br#"{"t":"nope","x":{}}"#,
            br#"{"t":"move","x":"a"}"#,
            br#"{"t":"key","code":5,"down":true}"#,
            br#"{"t":"text","text":5}"#,
            long_key.as_bytes(),
            long_text.as_bytes(),
        ];
        for m in junk {
            assert!(route(&sh, &live, &mut f, true, m).is_none(), "{m:?}");
        }
        assert!(route(&sh, &live, &mut f, false, b"chunk without a file").is_none());
        assert!(rx.try_recv().is_err(), "malformed input reaches the injector");

        // Input is forwarded (parsed) only while control is allowed.
        route(&sh, &live, &mut f, true, br#"{"t":"move","x":0.5,"y":0.5}"#);
        assert_eq!(rx.try_recv().unwrap().0, input::Msg::Move { x: 0.5, y: 0.5 });
        route(&sh, &live, &mut f, true, r#"{"t":"text","text":"hé 👍"}"#.as_bytes());
        assert_eq!(rx.try_recv().unwrap().0, input::Msg::Text { text: "hé 👍".into() });
        *sh.perms.lock().unwrap() = Perms { control: false, clipboard: false, files: false };
        route(&sh, &live, &mut f, true, br#"{"t":"move","x":0.5,"y":0.5}"#);
        route(&sh, &live, &mut f, true, br#"{"t":"text","text":"hi"}"#);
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
        let live = Arc::new(Live::new(
            ApprovalRequest { id: 0, name: "v".into(), ip: "1.2.3.4".into(), via: Via::Lan, expires_ms: 0 },
            0,
        ));
        *sh.session.lock().unwrap() = Some(live.clone());
        live
    }

    /// Only the current, live session reaches the injector: not one that was replaced, one being
    /// disconnected, or one whose connection hasn't become the session yet.
    #[test]
    fn only_the_current_session_routes() {
        let (tx, rx) = mpsc::channel();
        let opts = HostOptions {
            device_name: "T".into(),
            password: None,
            require_approval: true,
            server: None,
            account: None,
        };
        let sh = Shared::new("t".into(), 0, opts, Perms::default(), Box::new(|_| {}), tx);
        let key = br#"{"t":"key","code":"KeyA","down":true}"#;
        let old = current_live(&sh);
        assert!(route(&sh, &old, &mut None, true, key).is_none());
        assert!(rx.try_recv().is_ok(), "the current session's input goes through");

        let connecting = Live::new(
            ApprovalRequest { id: 0, name: "w".into(), ip: "5.6.7.8".into(), via: Via::Lan, expires_ms: 0 },
            0,
        );
        route(&sh, &connecting, &mut None, true, key);
        assert!(rx.try_recv().is_err(), "not the session yet");

        let new = current_live(&sh);
        route(&sh, &old, &mut None, true, key);
        assert!(rx.try_recv().is_err(), "replaced");
        assert!(
            route(&sh, &old, &mut None, true, br#"{"t":"monitor","i":0}"#).is_none(),
            "replaced: no replies either"
        );

        new.stop.store(true, Ordering::Relaxed);
        route(&sh, &new, &mut None, true, key);
        assert!(rx.try_recv().is_err(), "being disconnected");
    }

    /// Chat reaches the host user's screen (and the CLI host's terminal): no escape sequences or
    /// reading-order tricks, but line breaks survive.
    #[test]
    fn chat_is_cleaned() {
        let got = Arc::new(Mutex::new(Vec::new()));
        let g = got.clone();
        let opts = HostOptions {
            device_name: "T".into(),
            password: None,
            require_approval: true,
            server: None,
            account: None,
        };
        let on_event = Box::new(move |e| {
            if let HostEvent::Chat { text } = e {
                g.lock().unwrap().push(text)
            }
        });
        let sh = Shared::new("t".into(), 0, opts, Perms::default(), on_event, mpsc::channel().0);
        let live = current_live(&sh);
        let msg =
            json!({"t": "chat", "text": "hi\u{1b}[2J\u{1b}]0;pwned\u{7}\r\nline 2 \u{202E}fdp.exe\n日本"}).to_string();
        route(&sh, &live, &mut None, true, msg.as_bytes());
        assert_eq!(*got.lock().unwrap(), ["hi[2J]0;pwned\nline 2 fdp.exe\n日本"]);
    }
}
