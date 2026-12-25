//! The router may give the server a different address. To find it anyway, the client asks
//! the whole local network over UDP "who has this fingerprint?". The answer isn't trusted:
//! it only provides an address, and TLS checks who is there.

use std::future::poll_fn;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket as StdUdpSocket};
use std::task::{Context, Poll};
use std::time::Duration;

use data_encoding::HEXLOWER;
use if_addrs::{IfAddr, Ifv4Addr};
use rustbox_api::Fingerprint;
use tokio::io::ReadBuf;
use tokio::net::UdpSocket;
use tokio::time::{Instant, sleep, timeout_at};

const DISCOVER_WAIT: Duration = Duration::from_millis(1500);
const MAX_ANSWERS: usize = 8;

fn question(fp: &Fingerprint) -> String {
    format!("rust-box? {}", HEXLOWER.encode(&fp[..16]))
}

fn reply(fp: &Fingerprint) -> String {
    format!("rust-box! {} ", HEXLOWER.encode(&fp[..16]))
}

/// Asks `targets` and returns the addresses that answered.
pub async fn discover(fingerprint: &Fingerprint, targets: &[SocketAddr]) -> Vec<String> {
    let from = if matches!(targets, [only] if only.ip().is_loopback()) { Ipv4Addr::LOCALHOST } else { Ipv4Addr::UNSPECIFIED };
    let Ok(socket) = UdpSocket::bind((from, 0)).await else { return Vec::new() };
    if socket.set_broadcast(true).is_err() {
        return Vec::new();
    }
    for target in targets {
        let _ = socket.send_to(question(fingerprint).as_bytes(), target).await; // if one network fails, the others remain
    }
    gather(|cx, buf| socket.poll_recv_from(cx, buf), &reply(fingerprint), if targets.len() == 1 { 1 } else { MAX_ANSWERS }).await
}

/// Collects up to `max` different addresses while there is time.
async fn gather(mut receive: impl FnMut(&mut Context<'_>, &mut ReadBuf<'_>) -> Poll<io::Result<SocketAddr>>, prefix: &str, max: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut space = [0; 256];
    let end = Instant::now() + DISCOVER_WAIT;
    // The time is also checked here: `timeout_at` prefers what is ready, so a socket that
    // always fails would never let it expire.
    while out.len() < max && Instant::now() < end {
        let mut buf = ReadBuf::new(&mut space);
        let from = match timeout_at(end, poll_fn(|cx| receive(cx, &mut buf))).await {
            Ok(Ok(got)) => got,
            Ok(Err(_)) => {
                sleep(Duration::from_millis(10)).await; // Windows reports ICMP errors from closed destinations here
                continue;
            }
            Err(_) => break,
        };
        let Some(port) = buf.filled().strip_prefix(prefix.as_bytes()).and_then(port) else { continue };
        let host = SocketAddr::new(from.ip(), port).to_string();
        if !out.contains(&host) {
            out.push(host);
        }
    }
    out
}

fn port(text: &[u8]) -> Option<u16> {
    let text = std::str::from_utf8(text).ok().filter(|t| t.bytes().all(|b| b.is_ascii_digit()))?;
    text.parse().ok().filter(|p| *p > 0)
}

/// Replies to [`discover`]'s questions until it's canceled.
pub async fn answer(socket: UdpSocket, fingerprint: Fingerprint, port: u16) {
    let (question, reply) = (question(&fingerprint), format!("{}{port}", reply(&fingerprint)));
    let mut buf = [0; 256];
    loop {
        match socket.recv_from(&mut buf).await {
            Ok((n, from)) if buf[..n] == *question.as_bytes() => {
                let _ = socket.send_to(reply.as_bytes(), from).await;
            }
            Ok(_) => {}
            // Among others, Windows reports here that whoever asked is already gone.
            Err(_) => sleep(Duration::from_millis(100)).await,
        }
    }
}

/// This device's addresses on private networks or VPNs, starting with the one used to
/// reach the outside.
pub fn local_ips() -> Vec<Ipv4Addr> {
    let mut out: Vec<_> = local_networks().iter().map(|n| n.ip).collect();
    // Connecting a UDP socket sends nothing: it only asks the system for the route.
    let route = StdUdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).and_then(|s| {
        s.connect((Ipv4Addr::new(192, 0, 2, 1), 9))?;
        s.local_addr()
    });
    if let Ok(main) = route
        && let Some(i) = out.iter().position(|ip| IpAddr::V4(*ip) == main.ip())
    {
        out.swap(0, i);
    }
    out
}

fn local_networks() -> Vec<Ifv4Addr> {
    let all = if_addrs::get_if_addrs().unwrap_or_default();
    // The loopback interface may have more addresses: none of them is reachable from outside.
    let loopback: Vec<_> = all.iter().filter(|i| i.is_loopback()).map(|i| i.name.clone()).collect();
    let usable = all.into_iter().filter(|i| i.is_oper_up() && !loopback.contains(&i.name));
    usable
        .filter_map(|i| match i.addr {
            IfAddr::V4(v4) if !v4.is_link_local() => Some(v4),
            _ => None,
        })
        .collect()
}

/// The broadcast address of each local network.
pub(crate) fn broadcast_targets(port: u16) -> Vec<SocketAddr> {
    local_networks().iter().filter_map(|n| broadcast(n.ip, n.prefixlen)).map(|ip| SocketAddrV4::new(ip, port).into()).collect()
}

/// There is none on a point-to-point VPN.
fn broadcast(ip: Ipv4Addr, prefix: u8) -> Option<Ipv4Addr> {
    (prefix <= 30).then(|| Ipv4Addr::from_bits(ip.to_bits() | u32::MAX >> prefix))
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn local() -> UdpSocket {
        UdpSocket::bind("127.0.0.1:0").await.unwrap()
    }

    #[tokio::test]
    async fn finds_only_whom_it_asks_for() {
        let socket = local().await;
        let to = [socket.local_addr().unwrap()];
        let (fp, other) = ([1; 32], [2; 32]);
        tokio::spawn(answer(socket, fp, 4321));
        assert_eq!(discover(&fp, &to).await, ["127.0.0.1:4321"]);
        assert!(discover(&other, &to).await.is_empty(), "answered for someone else");
    }

    /// Whoever asks may be gone by the time of the answer, and Windows reports it as an error.
    #[tokio::test]
    async fn survives_whoever_leaves() {
        let socket = local().await;
        let to = socket.local_addr().unwrap();
        tokio::spawn(answer(socket, [1; 32], 4321));
        for _ in 0..3 {
            local().await.send_to(question(&[1; 32]).as_bytes(), to).await.unwrap();
        }
        assert_eq!(discover(&[1; 32], &[to]).await, ["127.0.0.1:4321"]);
        // The same while asking: nobody is listening at the first address.
        let gone = local().await.local_addr().unwrap();
        assert_eq!(discover(&[1; 32], &[gone, to]).await, ["127.0.0.1:4321"]);
    }

    /// The packets have to be those of the Go version, and whatever anybody sends can't
    /// become an odd address or an endless list.
    #[tokio::test]
    async fn ignores_strange_answers() {
        let socket = local().await;
        let to = [socket.local_addr().unwrap(), "127.0.0.1:9".parse().unwrap()];
        let tag = "ab".repeat(16);
        let expected = format!("rust-box? {tag}");
        tokio::spawn(async move {
            let mut buf = [0; 256];
            let (n, from) = socket.recv_from(&mut buf).await.unwrap();
            assert_eq!(buf[..n], *expected.as_bytes());
            for port in ["", "0", "x", "+1", "99999", "80 ", "80", "80"] {
                socket.send_to(format!("rust-box! {tag} {port}").as_bytes(), from).await.unwrap();
            }
            for port in 1000..1020 {
                socket.send_to(format!("rust-box! {tag} {port}").as_bytes(), from).await.unwrap();
            }
        });
        let found = discover(&[0xab; 32], &to).await;
        assert_eq!((found.len(), found[0].as_str(), found[1].as_str()), (MAX_ANSWERS, "127.0.0.1:80", "127.0.0.1:1000"));
    }

    /// There is always something ready, but the search has to end anyway.
    #[tokio::test(start_paused = true)]
    async fn a_broken_socket_does_not_go_on_forever() {
        let broken = gather(|_, _| Poll::Ready(Err(io::ErrorKind::NetworkDown.into())), "x", MAX_ANSWERS);
        assert!(tokio::time::timeout(DISCOVER_WAIT * 2, broken).await.expect("it never ended").is_empty());
    }

    #[test]
    fn broadcast_addresses() {
        let ip = Ipv4Addr::new(192, 168, 5, 10);
        for (prefix, expected) in [(24, Some([192, 168, 5, 255])), (16, Some([192, 168, 255, 255])), (30, Some([192, 168, 5, 11])), (31, None), (32, None)] {
            assert_eq!(broadcast(ip, prefix), expected.map(Ipv4Addr::from), "/{prefix}");
        }
        assert_eq!(broadcast(ip, 0), Some(Ipv4Addr::BROADCAST));
    }

    #[test]
    fn local_addresses() {
        let ips = local_ips();
        assert!(ips.iter().all(|ip| !ip.is_loopback() && !ip.is_link_local()), "{ips:?}");
    }
}
