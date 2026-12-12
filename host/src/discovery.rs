//! LAN discovery (PROTOCOL.md §2): a UDP probe broadcast, answered by every sharing host.

use std::net::{IpAddr, Ipv4Addr, ToSocketAddrs, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::json;

use crate::{DISCOVERY_PORT, MAX_NAME, Peer, Shared, clean, device_name};

const PROBE: &[u8] = b"REMOTEDESK?";
/// How often the responder checks whether the host stopped.
const STOP_POLL: Duration = Duration::from_millis(200);

pub(crate) fn discovery_responder(sock: UdpSocket, sh: Arc<Shared>, stop: Arc<AtomicBool>) {
    _ = sock.set_read_timeout(Some(STOP_POLL));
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

/// Every IPv4 address of this PC (LAN, VPN, ...). Resolving our own hostname lists them without a crate.
pub(crate) fn local_ipv4() -> Vec<Ipv4Addr> {
    let mut ips: Vec<Ipv4Addr> = (device_name().as_str(), 0)
        .to_socket_addrs()
        .map(|it| it.filter_map(|a| match a.ip() { IpAddr::V4(v) if !v.is_loopback() => Some(v), _ => None }).collect())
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
}
