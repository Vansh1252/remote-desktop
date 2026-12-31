//! The engine's public types: their serde shapes are the docs/PROTOCOL.md §4 contract.

use std::net::IpAddr;

use serde::{Deserialize, Serialize};

use crate::{MAX_NAME, auth, clean, device_name, discovery};

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct HostOptions {
    pub device_name: String,
    pub password: Option<String>,
    pub require_approval: bool,
    /// Connection server base URL (§5); None = internet off. Default keeps pre-v2 callers working.
    #[serde(default)]
    pub server: Option<String>,
    /// Signed in to an account on `server` (§5.3). None = signed out.
    #[serde(default)]
    pub account: Option<Account>,
}

/// An account login (PROTOCOL.md §5.3). Debug never prints it: the token and seed are credentials.
#[derive(Serialize, Deserialize, Clone, PartialEq)]
pub struct Account {
    /// Login token: registering with it lists this PC in the account's devices.
    pub token: String,
    /// The account's public key (Ed25519, 64 hex digits). Derived from the password: only someone who types
    /// it can certify a PC or revoke one. A viewer it certified (and not revoked) connects without asking.
    pub account_pub: String,
    /// This PC's device key: an Ed25519 seed, 64 hex digits. It never leaves the PC.
    pub device_seed: String,
    /// The account key's signature on this PC's device public key, 128 hex digits.
    pub cert: String,
    /// Device public keys the account revoked (64 hex digits each), from its signed list (§5.3).
    #[serde(default)]
    pub revoked: Vec<String>,
}

impl std::fmt::Debug for Account {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Account { .. }")
    }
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
    Request {
        id: u32,
        name: String,
        ip: String,
        via: Via,
        expires_ms: u64,
    },
    /// The pending request ended: answered, timed out, or the host stopped.
    RequestClosed,
    /// Sharing stopped outside the UI: by the embedder, or by a Linux desktop (its Stop button, or the screen was
    /// locked). In the second case the embedder should drop the `Host`.
    Stopped,
    Connected {
        name: String,
        ip: String,
        via: Via,
    },
    Disconnected,
    Chat {
        text: String,
    },
    File {
        name: String,
        path: String,
        size: u64,
    },
    Online {
        state: OnlineState,
        id: Option<String>,
        error: Option<String>,
    },
    /// Someone keeps sending wrong codes/passwords: `count` in the last minute, from all addresses.
    WrongSecrets {
        count: u32,
        passwords_paused: bool,
    },
}

/// Unattended passwords skip approval. Guessing one takes a live, rate-limited attempt per guess
/// (the PAKE, §1.2), but people pick guessable ones, so make the space bigger anyway.
pub const MIN_PASSWORD: usize = 12;

/// Like a session code: 16 hex digits, ignoring spaces and dashes (how the UI groups it). The
/// viewer tells the two apart by this (rtc.ts isSessionCode), so a password mustn't look like one.
pub(crate) fn looks_like_code(s: &str) -> bool {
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
            let host = if auth.starts_with('[') {
                auth.split(']').next().unwrap_or_default()
            } else {
                auth.split(':').next().unwrap_or_default()
            };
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
    if let Some(a) = &mut opts.account {
        let hex_of = |s: &mut String, n: usize| {
            s.make_ascii_lowercase();
            s.len() == n && s.bytes().all(|b| b.is_ascii_hexdigit())
        };
        if !hex_of(&mut a.account_pub, 64) || !hex_of(&mut a.device_seed, 64) || !hex_of(&mut a.cert, 128) {
            return Err("bad account login".into());
        }
        if a.revoked.len() > auth::MAX_REVOKED || !a.revoked.iter_mut().all(|r| hex_of(r, 64)) {
            return Err("bad revoked device list".into());
        }
        if !auth::cert_matches(a) {
            return Err("the account certificate isn't for this PC's device key".into());
        }
        if a.token.is_empty() || a.token.len() > 256 || !a.token.bytes().all(|b| b.is_ascii_graphic()) {
            return Err("bad account login token".into());
        }
    }
    opts.device_name = clean(opts.device_name.trim(), MAX_NAME).trim().to_owned();
    if opts.device_name.is_empty() {
        opts.device_name = device_name();
    }
    Ok(opts)
}
