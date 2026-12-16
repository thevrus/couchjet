//! The socket side of STUN, for the punch (`remote`) and the NAT check (`nat`). The wire format
//! is `holepunch::stun`'s.

use crate::holepunch::stun;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, ToSocketAddrs, UdpSocket};
use std::time::{Duration, Instant};

/// Per server and try. One 5 s wait is the alternative; two shorter tries get past a lost packet.
const WAIT: Duration = Duration::from_secs(1);

/// The server's first IPv4 address, `None` when the name does not resolve to one.
pub(crate) fn resolve(host: &str, port: u16) -> Option<SocketAddr> {
    (host, port).to_socket_addrs().ok()?.find(SocketAddr::is_ipv4)
}

/// `socket`'s public address as `server` sees it, `None` when it does not answer in two tries.
pub(crate) fn query(socket: &UdpSocket, server: SocketAddr) -> Option<SocketAddrV4> {
    let mut transaction = [0u8; 12];
    getrandom::fill(&mut transaction).ok()?;
    let mut buf = [0u8; 1500];
    for _ in 0..2 {
        socket.send_to(&stun::binding_request(transaction), server).ok()?;
        let until = Instant::now() + WAIT;
        loop {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            socket.set_read_timeout(Some(left)).ok()?;
            match socket.recv_from(&mut buf) {
                Ok((n, from)) if from == server => {
                    if let Some(public) = stun::parse_binding_response(&buf[..n], &transaction) {
                        return Some(public);
                    }
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
    }
    None
}

/// The address of the interface the route towards `server` leaves from (a socket bound to
/// 0.0.0.0 doesn't know it). No packet is sent: connecting a UDP socket only picks the route.
pub(crate) fn route_local(server: SocketAddr) -> Option<Ipv4Addr> {
    let s = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    s.connect(server).ok()?;
    match s.local_addr().ok()? {
        SocketAddr::V4(local) => Some(*local.ip()),
        SocketAddr::V6(_) => None,
    }
}
