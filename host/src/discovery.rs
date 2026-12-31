//! LAN discovery (PROTOCOL.md §2): a UDP probe broadcast, answered by every sharing host.

#[cfg(not(target_os = "linux"))]
use std::net::ToSocketAddrs;
use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::json;

#[cfg(not(target_os = "linux"))]
use crate::device_name;
use crate::{DISCOVERY_PORT, MAX_NAME, Peer, Shared, clean};

const PROBE: &[u8] = b"REMOTEDESK?";
/// How often the responder checks whether the host stopped.
const STOP_POLL: Duration = Duration::from_millis(200);
/// Replies per second at most. A reply is up to ~25x a probe: with spoofed senders, this caps what
/// we can be made to reflect at anyone.
const MAX_REPLIES: u32 = 20;

/// Senders we answer: LAN, link-local, loopback and CGNAT/VPN ranges (Tailscale uses 100.64/10).
/// A spoofed probe "from" an internet address gets nothing reflected at it.
pub(crate) fn lan_source(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => {
            let [a, b, ..] = v.octets();
            v.is_private() || v.is_link_local() || v.is_loopback() || (a == 100 && b & 0xC0 == 64)
        }
        IpAddr::V6(_) => false,
    }
}

pub(crate) fn discovery_responder(sock: UdpSocket, sh: Arc<Shared>, stop: Arc<AtomicBool>) {
    _ = sock.set_read_timeout(Some(STOP_POLL));
    let mut buf = [0u8; 64];
    let mut window = (Instant::now(), 0u32);
    while !stop.load(Ordering::Relaxed) {
        if let Ok((n, from)) = sock.recv_from(&mut buf)
            && &buf[..n] == PROBE
            && lan_source(from.ip())
        {
            if window.0.elapsed() >= Duration::from_secs(1) {
                window = (Instant::now(), 0);
            }
            window.1 += 1;
            if window.1 > MAX_REPLIES {
                continue;
            }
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
    Some(Peer { name: clean(&r.name, MAX_NAME), address: ip.to_string(), port: r.port })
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

/// Every IPv4 address of this PC (LAN, VPN, ...).
#[cfg(target_os = "linux")]
pub(crate) fn local_ipv4() -> Vec<Ipv4Addr> {
    let mut ips = Vec::new();
    let mut list = std::ptr::null_mut();
    // SAFETY: `list` is valid to write to; it is only used if the call succeeded.
    if unsafe { libc::getifaddrs(&mut list) } != 0 {
        return ips;
    }
    let mut at = list;
    // SAFETY: a list getifaddrs made, null-terminated and ours until freeifaddrs. An address is null or a
    // sockaddr of the family it names, and an AF_INET one is a sockaddr_in (maybe not aligned as one).
    unsafe {
        while let Some(i) = at.as_ref() {
            let up = i.ifa_flags & (libc::IFF_UP | libc::IFF_LOOPBACK) as u32 == libc::IFF_UP as u32;
            if up && i.ifa_addr.as_ref().is_some_and(|a| i32::from(a.sa_family) == libc::AF_INET) {
                let a = i.ifa_addr.cast::<libc::sockaddr_in>().read_unaligned();
                ips.push(Ipv4Addr::from(u32::from_be(a.sin_addr.s_addr)));
            }
            at = i.ifa_next;
        }
        libc::freeifaddrs(list);
    }
    ips
}

/// Every IPv4 address of this PC (LAN, VPN, ...). Resolving our own hostname lists them without a crate.
#[cfg(not(target_os = "linux"))]
pub(crate) fn local_ipv4() -> Vec<Ipv4Addr> {
    let mut ips: Vec<Ipv4Addr> = (device_name().as_str(), 0)
        .to_socket_addrs()
        .map(|it| {
            it.filter_map(|a| match a.ip() {
                IpAddr::V4(v) if !v.is_loopback() => Some(v),
                _ => None,
            })
            .collect()
        })
        .unwrap_or_default();
    ips.dedup();
    ips
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovery_reply() {
        let ip: IpAddr = "192.168.1.7".parse().unwrap();
        let p = parse_reply(br#"{"name":"HOST-PC","port":8080,"v":2}"#, ip).unwrap();
        assert_eq!(p, Peer { name: "HOST-PC".into(), address: "192.168.1.7".into(), port: 8080 });
        assert_eq!(parse_reply(b"REMOTEDESK?", ip), None);
        assert_eq!(parse_reply(br#"{"name":"x","port":70000}"#, ip), None);
    }

    #[test]
    fn responder_answers_only_lan_probes_and_rate_limits() {
        for ok in ["192.168.1.7", "10.1.2.3", "172.16.0.1", "169.254.9.9", "127.0.0.1", "100.100.1.1"] {
            assert!(lan_source(ok.parse().unwrap()), "{ok}");
        }
        for bad in ["8.8.8.8", "100.128.0.1", "172.32.0.1", "::1"] {
            assert!(!lan_source(bad.parse().unwrap()), "{bad}");
        }

        let opts = crate::HostOptions {
            device_name: "T".into(),
            password: None,
            require_approval: true,
            server: None,
            account: None,
        };
        let sh = Arc::new(Shared::new(
            "t".into(),
            1234,
            opts,
            crate::Perms::default(),
            Box::new(|_| {}),
            std::sync::mpsc::channel().0,
        ));
        let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        let addr = sock.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let st = stop.clone();
        let responder = std::thread::spawn(move || discovery_responder(sock, sh, st));

        let me = UdpSocket::bind("127.0.0.1:0").unwrap();
        me.set_read_timeout(Some(Duration::from_millis(300))).unwrap();
        me.send_to(b"REMOTEDESK?x", addr).unwrap(); // not the probe: no answer
        for _ in 0..MAX_REPLIES * 2 {
            me.send_to(PROBE, addr).unwrap();
        }
        let mut buf = [0u8; 512];
        let mut got = 0;
        while let Ok((n, _)) = me.recv_from(&mut buf) {
            assert_eq!(parse_reply(&buf[..n], addr.ip()).unwrap().port, 1234);
            got += 1;
        }
        assert_eq!(got, MAX_REPLIES, "one second's worth of replies, no more");
        stop.store(true, Ordering::Relaxed);
        responder.join().unwrap();
    }
}
