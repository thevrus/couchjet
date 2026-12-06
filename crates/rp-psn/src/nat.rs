//! A check, before trying internet play, of how this network maps UDP to the internet.
//!
//! One socket asks two STUN servers at different addresses for its public address. RFC 5780
//! section 4.3 names the outcomes: the same public address and port for both means
//! endpoint-independent mapping, and the console can reach the port we announce through PSN.
//! A different port means the mapping depends on where the packets go (RFC 5780 tests II and
//! III, which this check cannot tell apart), and the punch only gets through if the console
//! finds us from a port we did not announce. The built-in servers send no OTHER-ADDRESS (checked
//! 2026-12-06), so the RFC's own alternate-address test and its filtering tests (section 4.4)
//! can't run against them; two servers stand in for the alternate address.
//!
//! Nothing here touches PSN or a console. Nothing here logs: the public address is the
//! person's, so the caller decides whether to show it.

use crate::holepunch::stun;
use crate::remote::stun_query;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, ToSocketAddrs, UdpSocket};

/// How the network maps one socket's traffic to the internet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NatMapping {
    /// The public address is this device's own: no NAT on the way.
    NoNat,
    /// The same public address and port towards both servers: hole punching should work.
    EndpointIndependent,
    /// A different public address or port per server: internet play may fail here.
    EndpointDependent,
    /// Only one server answered, or the second shared the first one's IP and reported the same
    /// mapping, which an address-dependent NAT would also do: not enough to compare.
    OneServer,
    /// No server answered: UDP to the internet is blocked, or there is no internet.
    NoAnswer,
}

/// What [`nat_check`] found. Its `Debug` leaves the public address out.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct NatCheck {
    pub mapping: NatMapping,
    /// The network sits behind carrier-grade NAT (RFC 6598's 100.64.0.0/10) as well, as
    /// mobile networks and some home providers do. Hole punching through it often fails.
    pub carrier_nat: bool,
    /// The public address the first server reported. The person's own address: keep it out of logs.
    pub public: Option<SocketAddrV4>,
}

impl std::fmt::Debug for NatCheck {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NatCheck")
            .field("mapping", &self.mapping)
            .field("carrier_nat", &self.carrier_nat)
            .field("public", &self.public.map(|_| "<redacted>"))
            .finish()
    }
}

/// Asks the first two servers that answer, at different addresses, for `socket`'s public
/// address and classifies the result. A server whose address was already asked is skipped,
/// and servers on another IP than the first answer are tried before ones on the same IP (only
/// a different IP can show an address-dependent NAT, RFC 5780 section 4.3). Blocks
/// for up to two seconds per server that stays silent.
pub fn nat_check(socket: &UdpSocket, servers: &[(&str, u16)]) -> NatCheck {
    let mut addrs: Vec<SocketAddr> = Vec::new();
    for (host, port) in servers {
        let found = (*host, *port).to_socket_addrs().ok().and_then(|mut all| all.find(SocketAddr::is_ipv4));
        if let Some(addr) = found
            && !addrs.contains(&addr)
        {
            addrs.push(addr);
        }
    }
    let Some((first_server, first)) = addrs.iter().find_map(|&s| stun_query(socket, s).map(|m| (s, m))) else {
        return classify(None, &[]);
    };
    let mut rest: Vec<SocketAddr> = addrs.into_iter().filter(|&s| s != first_server).collect();
    rest.sort_by_key(|s| s.ip() == first_server.ip());
    let second = rest.into_iter().find_map(|s| stun_query(socket, s).map(|m| (s, m)));
    let local = local_address(socket, first_server);
    let answers: Vec<(SocketAddr, SocketAddrV4)> = std::iter::once((first_server, first)).chain(second).collect();
    classify(local, &answers)
}

/// [`nat_check`] on a fresh socket against the built-in servers.
pub fn nat_check_default() -> std::io::Result<NatCheck> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    Ok(nat_check(&socket, &stun::SERVERS))
}

/// The address this socket sends from towards `server`: its own port, and the address of the
/// interface the route picks (a socket bound to 0.0.0.0 doesn't know it).
fn local_address(socket: &UdpSocket, server: SocketAddr) -> Option<SocketAddrV4> {
    let SocketAddr::V4(bound) = socket.local_addr().ok()? else { return None };
    if !bound.ip().is_unspecified() {
        return Some(bound);
    }
    // No packet is sent: connecting a UDP socket only picks the route.
    let route = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).and_then(|s| s.connect(server).and_then(|()| s.local_addr()));
    match route {
        Ok(SocketAddr::V4(r)) => Some(SocketAddrV4::new(*r.ip(), bound.port())),
        _ => None,
    }
}

/// The verdict from this socket's own address (when known) and, in the order they answered,
/// each server's address with the mapped address it reported.
fn classify(local: Option<SocketAddrV4>, answers: &[(SocketAddr, SocketAddrV4)]) -> NatCheck {
    let public = answers.first().map(|&(_, mapped)| mapped);
    let mapping = match answers {
        [] => NatMapping::NoAnswer,
        [(_, first), ..] if Some(*first) == local => NatMapping::NoNat,
        [_] => NatMapping::OneServer,
        [(_, first), (_, second), ..] if first != second => NatMapping::EndpointDependent,
        // Equal mappings from one IP: an address-dependent NAT gives those too.
        [(a, _), (b, _), ..] if a.ip() == b.ip() => NatMapping::OneServer,
        _ => NatMapping::EndpointIndependent,
    };
    // A mapped address in the shared range means the last NAT before the internet is not ours
    // to see past. So does an interface address in it that differs from the mapped one: the
    // carrier gave this device (or its router) a shared address and maps it again. A mesh VPN
    // that numbers its devices from this same range is flagged as carrier NAT too.
    let carrier_nat = public.is_some_and(|p| shared(*p.ip()))
        || local.zip(public).is_some_and(|(l, p)| shared(*l.ip()) && l.ip() != p.ip());
    NatCheck { mapping, carrier_nat, public }
}

/// RFC 6598 shared address space, 100.64.0.0/10.
fn shared(ip: Ipv4Addr) -> bool {
    let [a, b, ..] = ip.octets();
    a == 100 && (b & 0xc0) == 64
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A STUN server on loopback. It reports the address it was asked from, with its port
    /// moved by `port_shift`, which stands in for a NAT that gives each destination its own port.
    fn stun_server(port_shift: u16, mapped_ip: Option<Ipv4Addr>) -> u16 {
        let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        let port = sock.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let mut buf = [0u8; 64];
            while let Ok((n, SocketAddr::V4(from))) = sock.recv_from(&mut buf) {
                if n != 20 {
                    continue;
                }
                let mut reply = vec![0x01, 0x01, 0x00, 0x0c];
                reply.extend_from_slice(&buf[4..20]);
                reply.extend_from_slice(&[0x00, 0x01, 0x00, 0x08, 0x00, 0x01]);
                reply.extend_from_slice(&from.port().wrapping_add(port_shift).to_be_bytes());
                reply.extend_from_slice(&mapped_ip.unwrap_or(*from.ip()).octets());
                let _ = sock.send_to(&reply, from);
            }
        });
        port
    }

    /// A port nothing answers on.
    fn silent_server() -> u16 {
        let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        let port = sock.local_addr().unwrap().port();
        // Kept open so the request isn't refused with an ICMP error, just never answered.
        std::mem::forget(sock);
        port
    }

    fn check(ports: &[u16]) -> NatCheck {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        let servers: Vec<(&str, u16)> = ports.iter().map(|&p| ("127.0.0.1", p)).collect();
        nat_check(&socket, &servers)
    }

    const PUBLIC: Ipv4Addr = Ipv4Addr::new(203, 0, 113, 7);

    /// Two servers on different IPs. macOS has only 127.0.0.1 on loopback, so the
    /// different-IP cases are checked at `classify`.
    const SERVER_A: SocketAddr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new(198, 51, 100, 1), 3478));
    const SERVER_B: SocketAddr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 1), 19302));
    const LOCAL: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 20), 5000);

    #[test]
    fn the_same_public_port_from_servers_on_two_ips_is_endpoint_independent() {
        let mapped = SocketAddrV4::new(PUBLIC, 6000);
        let c = classify(Some(LOCAL), &[(SERVER_A, mapped), (SERVER_B, mapped)]);
        assert_eq!(c.mapping, NatMapping::EndpointIndependent);
        assert!(!c.carrier_nat);
        assert_eq!(c.public, Some(mapped));
    }

    #[test]
    fn the_same_public_port_from_two_servers_on_one_ip_is_not_enough() {
        let c = check(&[stun_server(0, Some(PUBLIC)), stun_server(0, Some(PUBLIC))]);
        assert_eq!(c.mapping, NatMapping::OneServer);
        assert_eq!(c.public.map(|p| *p.ip()), Some(PUBLIC));
    }

    #[test]
    fn a_different_public_port_per_server_is_endpoint_dependent() {
        let c = check(&[stun_server(0, Some(PUBLIC)), stun_server(7, Some(PUBLIC))]);
        assert_eq!(c.mapping, NatMapping::EndpointDependent);
    }

    #[test]
    fn no_answer_from_any_server_means_udp_is_blocked() {
        let c = check(&[silent_server(), silent_server()]);
        assert_eq!(c, NatCheck { mapping: NatMapping::NoAnswer, carrier_nat: false, public: None });
    }

    #[test]
    fn a_silent_server_is_skipped_for_the_next_one() {
        // Two answers that differ: both servers after the silent one were asked.
        let c = check(&[silent_server(), stun_server(0, Some(PUBLIC)), stun_server(7, Some(PUBLIC))]);
        assert_eq!(c.mapping, NatMapping::EndpointDependent);
    }

    #[test]
    fn one_answer_is_not_enough_to_compare() {
        let c = check(&[stun_server(0, Some(PUBLIC)), silent_server()]);
        assert_eq!(c.mapping, NatMapping::OneServer);
    }

    #[test]
    fn the_same_server_listed_twice_is_asked_once() {
        let port = stun_server(0, Some(PUBLIC));
        let c = check(&[port, port]);
        assert_eq!(c.mapping, NatMapping::OneServer);
    }

    #[test]
    fn a_public_address_equal_to_the_sockets_own_means_no_nat() {
        // The loopback servers report the real source address: what a host with a public
        // address would see.
        let c = check(&[stun_server(0, None), stun_server(0, None)]);
        assert_eq!(c.mapping, NatMapping::NoNat);
    }

    #[test]
    fn a_mapped_address_in_the_shared_range_is_carrier_nat() {
        let mapped = SocketAddrV4::new(Ipv4Addr::new(100, 72, 1, 2), 6000);
        let c = classify(Some(LOCAL), &[(SERVER_A, mapped), (SERVER_B, mapped)]);
        assert_eq!(c.mapping, NatMapping::EndpointIndependent);
        assert!(c.carrier_nat);
        // The loopback flow reports it too.
        assert!(check(&[stun_server(0, Some(*mapped.ip())), stun_server(0, Some(*mapped.ip()))]).carrier_nat);
    }

    #[test]
    fn a_shared_interface_address_mapped_elsewhere_is_carrier_nat() {
        let local = SocketAddrV4::new(Ipv4Addr::new(100, 100, 3, 4), 5000);
        let mapped = SocketAddrV4::new(PUBLIC, 6000);
        let c = classify(Some(local), &[(SERVER_A, mapped), (SERVER_B, mapped)]);
        assert!(c.carrier_nat);
        assert_eq!(c.mapping, NatMapping::EndpointIndependent);
    }

    #[test]
    fn a_home_network_address_behind_one_nat_is_not_carrier_nat() {
        let local = SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 20), 5000);
        let mapped = SocketAddrV4::new(PUBLIC, 5000);
        assert!(!classify(Some(local), &[(SERVER_A, mapped), (SERVER_B, mapped)]).carrier_nat);
    }

    /// Against the built-in servers over the real network. Prints the verdict, not the address.
    #[test]
    #[ignore = "needs the internet"]
    fn live_check_against_the_built_in_servers() {
        let c = nat_check_default().unwrap();
        println!("mapping {:?}, carrier NAT {}", c.mapping, c.carrier_nat);
        assert_ne!(c.mapping, NatMapping::NoAnswer);
    }

    #[test]
    fn different_ports_from_one_ip_are_still_endpoint_dependent() {
        let a = SocketAddrV4::new(PUBLIC, 6000);
        let b = SocketAddrV4::new(PUBLIC, 6001);
        let other_port = SocketAddr::new(SERVER_A.ip(), 3479);
        assert_eq!(classify(Some(LOCAL), &[(SERVER_A, a), (other_port, b)]).mapping, NatMapping::EndpointDependent);
    }

    #[test]
    fn debug_leaves_the_public_address_out() {
        let c = classify(Some(LOCAL), &[(SERVER_A, SocketAddrV4::new(PUBLIC, 6000))]);
        assert!(!format!("{c:?}").contains("203.0.113.7"));
    }

    #[test]
    fn the_shared_range_is_100_64_slash_10() {
        assert!(shared(Ipv4Addr::new(100, 64, 0, 0)));
        assert!(shared(Ipv4Addr::new(100, 127, 255, 255)));
        assert!(!shared(Ipv4Addr::new(100, 63, 255, 255)));
        assert!(!shared(Ipv4Addr::new(100, 128, 0, 0)));
    }
}
