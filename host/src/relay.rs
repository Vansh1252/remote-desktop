//! Internet mode (PROTOCOL.md §5.1): a WebSocket to the connection server's `/host`. The server
//! relays viewer offers to us and our answers back; media never goes through it.

use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{Map, Value, json};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;

use crate::signal::handle_offer;
use crate::{Online, OnlineState, Shared, Via, ice_servers};

const MAX_BACKOFF: Duration = Duration::from_secs(30);
/// Server messages are ≤ 128 KB (§5.1); anything bigger is not from a well-behaved server.
const MAX_MSG: usize = 128 * 1024;
/// The server pings every 30 s, so this much silence means the link is dead without a FIN.
const IDLE: Duration = Duration::from_secs(75);

/// `http(s)://host[/path]` → `ws(s)://host[/path]/host`. Expects a URL that passed validate_options.
pub(crate) fn ws_url(server: &str) -> String {
    match server.strip_prefix("https://") {
        Some(rest) => format!("wss://{rest}/host"),
        None => format!("ws://{}/host", server.trim_start_matches("http://")),
    }
}

pub(crate) fn identity_path() -> PathBuf {
    dirs::config_dir().unwrap_or_default().join("RemoteDesk").join("identity.json")
}

/// `(id, key)` saved for `server`, if any.
fn load_identity(path: &Path, server: &str) -> Option<(String, String)> {
    let v: Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    // Older versions saved the key unsealed: unseal passes that through, and the next `registered` seals it.
    let key = crate::unseal(v[server]["key"].as_str()?).inspect_err(|e| log::warn!("relay: saved ID: {e}")).ok()?;
    Some((v[server]["id"].as_str()?.to_owned(), key))
}

/// Saves (or with `None` forgets) the identity for `server`, its key sealed, keeping other servers' entries.
fn save_identity(path: &Path, server: &str, ident: Option<(&str, &str)>) -> std::io::Result<()> {
    let mut all: Map<String, Value> =
        std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    match ident {
        Some((id, key)) => {
            let key = crate::seal(key).unwrap_or_else(|_| key.to_owned()); // sealing is Windows-only
            all.insert(server.to_owned(), json!({"id": id, "key": key}))
        }
        None => all.remove(server),
    };
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    // Write then rename: a crash mid-write must not lose the ID people use to reach this PC.
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(&all)?)?;
    std::fs::rename(&tmp, path)
}

/// Stays registered with `server` until aborted (Host drop or server change) or `replaced`.
pub(crate) async fn run(sh: Arc<Shared>, server: String, ident: PathBuf) {
    let mut backoff = Duration::from_secs(1);
    let mut error = None;
    loop {
        let id = load_identity(&ident, &server).map(|(id, _)| id);
        set(&sh, &server, Online { state: OnlineState::Connecting, id, error: error.take() });
        match session(&sh, &server, &ident, &mut backoff).await {
            Ok(()) => {
                let msg = "this ID was registered from another connection".to_owned();
                return set(&sh, &server, Online { state: OnlineState::Error, id: None, error: Some(msg) });
            }
            Err(e) => {
                log::warn!("relay: {e}");
                error = Some(e);
            }
        }
        // ±20 % jitter so hosts don't reconnect in lockstep after a server restart.
        tokio::time::sleep(backoff.mul_f64(rand::random_range(0.8..=1.2))).await;
        backoff = (backoff * 2).min(MAX_BACKOFF);
    }
}

/// Only the relay for the currently configured server may report: one that was just replaced by a
/// server change must not overwrite its successor's state.
fn set(sh: &Shared, server: &str, online: Online) {
    if sh.opts.lock().unwrap().server.as_deref() == Some(server) {
        sh.set_online(online);
    }
}

/// One connection. `Ok` = `replaced` (don't reconnect); `Err` = why it ended (reconnect).
async fn session(sh: &Arc<Shared>, server: &str, ident: &Path, backoff: &mut Duration) -> Result<(), String> {
    let config = WebSocketConfig::default().max_message_size(Some(MAX_MSG)).max_frame_size(Some(MAX_MSG));
    let connect = tokio_tungstenite::connect_async_with_config(ws_url(server), Some(config), false);
    let (ws, _) = tokio::time::timeout(Duration::from_secs(10), connect)
        .await
        .map_err(|_| "connect timed out".to_owned())?
        .map_err(|e| e.to_string())?;
    let (mut sink, mut stream) = ws.split();

    let (id, key) = load_identity(ident, server).map_or((Value::Null, Value::Null), |(i, k)| (i.into(), k.into()));
    // The login token lists us in that account's devices, under our name (§5.3); none = in no account.
    let (account, name) = {
        let o = sh.opts.lock().unwrap();
        (o.account.as_ref().map(|a| a.token.clone()), o.device_name.clone())
    };
    let register = json!({"t": "register", "v": 1, "id": id, "key": key, "account": account, "name": name});
    sink.send(Message::text(register.to_string())).await.map_err(|e| e.to_string())?;

    // Offer handlers finish whenever their approval does; they hand answers back through here.
    let (out, mut answers) = mpsc::unbounded_channel::<String>();
    loop {
        let msg = tokio::select! {
            Some(a) = answers.recv() => {
                sink.send(Message::text(a)).await.map_err(|e| e.to_string())?;
                continue;
            }
            m = tokio::time::timeout(IDLE, stream.next()) => m,
        };
        let text = match msg {
            Err(_) => return Err("server went silent".into()),
            Ok(None | Some(Ok(Message::Close(_)))) => return Err("connection closed".into()),
            Ok(Some(Err(e))) => return Err(e.to_string()),
            Ok(Some(Ok(Message::Text(t)))) => t,
            Ok(Some(Ok(_))) => continue, // pings are answered by tungstenite itself
        };
        let Ok(v) = serde_json::from_str::<Value>(&text) else { continue };
        match v["t"].as_str() {
            Some("registered") => {
                // Account logins are signed for our ID (§5.3): a server that could give us another PC's could send us
                // that PC's logins.
                if id.is_string() && v["id"] != id {
                    return Err("the server answered with a different ID".into());
                }
                let (Some(id), Some(key)) = (v["id"].as_str(), v["key"].as_str()) else { continue };
                if let Err(e) = save_identity(ident, server, Some((id, key))) {
                    log::warn!("relay: saving identity: {e}"); // still online, just a new ID next time
                }
                *backoff = Duration::from_secs(1);
                set(sh, server, Online { state: OnlineState::Online, id: Some(id.to_owned()), error: None });
            }
            Some("error") => {
                return match v["code"].as_str() {
                    Some("replaced") => Ok(()),
                    Some("bad_key") => {
                        // Next attempt registers with null/null and gets a fresh ID.
                        _ = save_identity(ident, server, None);
                        Err("server rejected the saved ID; getting a new one".into())
                    }
                    code => Err(format!("server error: {}", code.unwrap_or("unknown"))),
                };
            }
            Some("offer") => {
                // Approval can take 30 s; handle_offer blocks, so it gets a blocking thread and the
                // loop keeps serving pings and other offers meanwhile.
                let (sh, out, rt) = (sh.clone(), out.clone(), tokio::runtime::Handle::current());
                tokio::task::spawn_blocking(move || {
                    let (status, body) = match relayed_offer(&sh, &rt, &v) {
                        Ok(answer) => (200, answer),
                        Err(e) => e,
                    };
                    _ = out.send(json!({"t": "answer", "sid": v["sid"], "status": status, "body": body}).to_string());
                });
            }
            _ => {}
        }
    }
}

fn relayed_offer(sh: &Arc<Shared>, rt: &tokio::runtime::Handle, v: &Value) -> Result<String, (u16, String)> {
    // The rate limit keys on this IP: a viewer we can't place must not share a bucket with others.
    let ip: IpAddr = v["ip"].as_str().and_then(|s| s.parse().ok()).ok_or((400, "bad ip".to_owned()))?;
    if !v["sdp"].is_object() {
        return Err((400, "bad sdp".into()));
    }
    let sdp = v["sdp"].to_string(); // handle_offer caps it like an HTTP body
    let text = |k: &str| v[k].as_str().unwrap_or_default();
    handle_offer(sh, rt, text("token"), text("name"), ip, Via::Internet, &sdp, ice_servers(&v["ice"]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{HostOptions, Perms};

    fn temp(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("rd-{name}-{}", rand::random::<u32>())).join("identity.json")
    }

    #[test]
    fn urls() {
        assert_eq!(ws_url("https://connect.example.com"), "wss://connect.example.com/host");
        assert_eq!(ws_url("http://127.0.0.1:8090/rd"), "ws://127.0.0.1:8090/rd/host");
        let v = |s: &str| {
            let o = HostOptions {
                device_name: "x".into(),
                password: None,
                require_approval: true,
                server: Some(s.into()),
                account: None,
            };
            crate::validate_options(o).map(|o| o.server)
        };
        assert_eq!(v(" https://a.example.com// "), Ok(Some("https://a.example.com".into())));
        assert_eq!(v("http://10.0.0.1:8090/"), Ok(Some("http://10.0.0.1:8090".into())));
        assert_eq!(v(""), Ok(None));
        assert_eq!(v("/"), Ok(None));
        for bad in ["ftp://x", "example.com", "http://", "https://a b", "http://a?x=1", "ws://a"] {
            assert!(v(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn identity_round_trip() {
        let p = temp("ident");
        assert_eq!(load_identity(&p, "http://a"), None);
        save_identity(&p, "http://a", Some(("123456789", "k1"))).unwrap();
        save_identity(&p, "https://b", Some(("987654321", "k2"))).unwrap();
        assert_eq!(load_identity(&p, "http://a"), Some(("123456789".into(), "k1".into())));
        if cfg!(windows) {
            assert!(!std::fs::read_to_string(&p).unwrap().contains("k1"), "the key is sealed");
        }
        save_identity(&p, "http://a", None).unwrap();
        assert_eq!(load_identity(&p, "http://a"), None);
        assert_eq!(load_identity(&p, "https://b"), Some(("987654321".into(), "k2".into())));
        assert!(!p.with_extension("json.tmp").exists());
        std::fs::remove_dir_all(p.parent().unwrap()).unwrap();
    }

    /// From before keys were sealed: still read.
    #[test]
    fn plain_identity_is_read() {
        let p = temp("plain");
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, r#"{"http://a":{"id":"123456789","key":"k1"}}"#).unwrap();
        assert_eq!(load_identity(&p, "http://a"), Some(("123456789".into(), "k1".into())));
        std::fs::remove_dir_all(p.parent().unwrap()).unwrap();
    }

    /// A server that answers with another ID than the saved one: not online under it, and ours stays saved.
    #[test]
    fn another_id_is_refused() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let server = format!("http://{}", listener.local_addr().unwrap());
            let opts = HostOptions {
                device_name: "T".into(),
                password: None,
                require_approval: true,
                server: Some(server.clone()),
                account: None,
            };
            let input = std::sync::mpsc::channel().0;
            let sh = Arc::new(Shared::new("c".into(), 0, opts, Perms::default(), Box::new(|_| {}), input));
            let ident = temp("pin");
            save_identity(&ident, &server, Some(("123456789", "k1"))).unwrap();
            let (sh2, server2, ident2) = (sh.clone(), server.clone(), ident.clone());
            let link = tokio::spawn(async move { session(&sh2, &server2, &ident2, &mut Duration::from_secs(1)).await });
            let mut ws = tokio_tungstenite::accept_async(listener.accept().await.unwrap().0).await.unwrap();
            assert_eq!(next_json(&mut ws).await["id"], "123456789");
            let other = json!({"t": "registered", "id": "987654321", "key": "k2"});
            ws.send(Message::text(other.to_string())).await.unwrap();
            assert!(link.await.unwrap().unwrap_err().contains("different ID"));
            assert_eq!(sh.online.lock().unwrap().id, None);
            assert_eq!(load_identity(&ident, &server), Some(("123456789".into(), "k1".into())));
            std::fs::remove_dir_all(ident.parent().unwrap()).unwrap();
        });
    }

    #[test]
    fn ice_mapping() {
        let ice = ice_servers(&json!([
            {"urls": "stun:stun.l.google.com:19302"},
            {"urls": ["turn:t.example.com:3478?transport=udp", "turns:t.example.com:5349?transport=tcp"],
             "username": "1700000000:rd", "credential": "c2VjcmV0"},
            {"urls": "turn:t.example.com:3478"},       // TURN without credentials: webrtc-rs rejects it
            {"urls": "http://not-ice"}, {"urls": []}, {"urls": 5}, "junk",
        ]));
        assert_eq!(ice.len(), 2);
        assert_eq!(ice[0].urls, ["stun:stun.l.google.com:19302"]);
        assert_eq!(ice[0].username, "");
        assert_eq!(ice[1].urls.len(), 2);
        assert_eq!((ice[1].username.as_str(), ice[1].credential.as_str()), ("1700000000:rd", "c2VjcmV0"));
        assert!(ice_servers(&Value::Null).is_empty());
    }

    async fn next_json(ws: &mut tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>) -> Value {
        loop {
            let m = tokio::time::timeout(Duration::from_secs(10), ws.next()).await.unwrap().unwrap().unwrap();
            if let Message::Text(t) = m {
                return serde_json::from_str(&t).unwrap();
            }
        }
    }

    /// A stand-in signaling server: register → registered → identity saved; offers with a bad token
    /// or an unparsable IP come back as answers with the matching sid and status.
    #[test]
    fn relay_registers_and_answers() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let server = format!("http://{}", listener.local_addr().unwrap());
            let opts = HostOptions { device_name: "T".into(), password: None, require_approval: true, server: Some(server.clone()), account: None };
            let sh = Arc::new(Shared::new("right".into(), 0, opts, Perms::default(), Box::new(|_| {}), std::sync::mpsc::channel().0));
            let ident = temp("relay");
            let relay = tokio::spawn(run(sh.clone(), server.clone(), ident.clone()));

            let mut ws = tokio_tungstenite::accept_async(listener.accept().await.unwrap().0).await.unwrap();
            assert_eq!(next_json(&mut ws).await, json!({"t": "register", "v": 1, "id": null, "key": null, "account": null, "name": "T"}));
            let send = |v: Value| Message::text(v.to_string());
            ws.send(send(json!({"t": "registered", "id": "123456789", "key": "k".repeat(43)}))).await.unwrap();
            let sdp = json!({"type": "offer", "sdp": "v=0\r\na=fingerprint:sha-256 AA\r\n"});
            ws.send(send(json!({"t": "offer", "sid": "s1", "token": "wrong", "name": "V", "ip": "203.0.113.9", "sdp": sdp, "ice": []})))
                .await
                .unwrap();
            ws.send(send(json!({"t": "offer", "sid": "s2", "token": "right", "name": "V", "ip": "nope", "sdp": sdp, "ice": []})))
                .await
                .unwrap();

            let mut got = Vec::new();
            for _ in 0..2 {
                let v = next_json(&mut ws).await;
                got.push((v["t"].clone(), v["sid"].clone(), v["status"].clone()));
            }
            got.sort_by_key(|g| g.1.to_string());
            assert_eq!(got, [(json!("answer"), json!("s1"), json!(401)), (json!("answer"), json!("s2"), json!(400))]);

            // `registered` was handled before the offers, so the identity is on disk by now.
            assert_eq!(load_identity(&ident, &server), Some(("123456789".into(), "k".repeat(43))));
            assert_eq!(*sh.online.lock().unwrap(), Online { state: OnlineState::Online, id: Some("123456789".into()), error: None });
            relay.abort();
            _ = std::fs::remove_dir_all(ident.parent().unwrap());
        });
    }
}
