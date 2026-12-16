//! LAN discovery and wake-up: the UDP loops around `rp_proto::discovery`'s datagrams.

use rp_proto::discovery::{Host, Subnet, parse_response, srch_packet, wakeup_packet};
use rp_proto::target::Console;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

/// The discovery ports searched, PS5's first.
const CONSOLE_PORTS: [u16; 2] = [Console::Ps5.discovery_port(), Console::Ps4.discovery_port()];

/// Local ports discovery sends from.
const LOCAL_PORTS: std::ops::RangeInclusive<u16> = 9303..=9319;

/// [`LOCAL_PORTS`] in the order to try them: from the one after `prev`, wrapping, without
/// `prev` itself. The whole range in order with `None` or a `prev` outside it.
fn ports_after(prev: Option<u16>) -> impl Iterator<Item = u16> {
    let ports = LOCAL_PORTS;
    let start = prev.filter(|p| ports.contains(p)).map_or(0, |p| usize::from(p - ports.start()) + 1);
    ports.clone().cycle().skip(start).take(ports.len()).filter(move |&p| Some(p) != prev)
}

/// A socket on the first free port of [`ports_after`]`(prev)`, or on any free port when the
/// whole range is taken.
fn bind(prev: Option<u16>) -> io::Result<UdpSocket> {
    for port in ports_after(prev) {
        if let Ok(s) = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, port)) {
            return Ok(s);
        }
    }
    UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))
}

/// Sends from one local port with no console found before the search moves to the next port.
/// A PS5 can stop answering one source port while it answers the others (live, PS5 Pro,
/// 2026-11-27: unicast from 9303 got nothing for minutes, 9304 and up were answered at once).
const SILENT_SENDS: u32 = 2;

/// `sock` replaced by one on the next local port, with the same options. Keeps `sock` on error.
fn next_port(sock: &mut UdpSocket) {
    let prev = sock.local_addr().ok().map(|a| a.port());
    if let Ok(s) = bind(prev)
        && s.set_broadcast(sock.broadcast().unwrap_or(false)).is_ok()
    {
        *sock = s;
    }
}

/// Broadcast SRCH for both PS4 and PS5 (or unicast to `target`) and collect replies.
/// Re-sends every 250 ms so a single lost datagram doesn't hide a console.
/// Always waits the full `timeout`; [`probe`] returns as soon as one known console answers.
pub fn discover(target: Option<IpAddr>, timeout: Duration) -> io::Result<Vec<Host>> {
    let dest = target.unwrap_or(IpAddr::V4(Ipv4Addr::BROADCAST));
    search(dest, CONSOLE_PORTS, timeout, None)
}

/// Unicast SRCH to `ip` and return its first parsable reply, or `None` after `timeout`.
/// Re-sends every 250 ms like [`discover`]. Replies from other addresses are ignored.
pub fn probe(ip: IpAddr, timeout: Duration) -> io::Result<Option<Host>> {
    probe_ports(ip, CONSOLE_PORTS, timeout)
}

/// [`probe`] with the destination ports (PS5, PS4) given, so tests can run a fake console.
fn probe_ports(ip: IpAddr, ports: [u16; 2], timeout: Duration) -> io::Result<Option<Host>> {
    Ok(search(ip, ports, timeout, Some(ip))?.into_iter().find(|h| h.addr == ip))
}

/// SRCH to `dest` on `ports` (PS5's first) until `timeout`, or until a reply from `until`.
fn search(dest: IpAddr, ports: [u16; 2], timeout: Duration, until: Option<IpAddr>) -> io::Result<Vec<Host>> {
    let mut sock = bind(None)?;
    sock.set_broadcast(true)?;
    let deadline = Instant::now() + timeout;
    let mut next_send = Instant::now();
    let mut found: Vec<Host> = Vec::new();
    let mut sends = 0;
    // A reply is a few hundred bytes; room for a long running-app name.
    let mut buf = [0u8; 2048];

    while Instant::now() < deadline {
        if Instant::now() >= next_send {
            if found.is_empty() && sends == SILENT_SENDS {
                next_port(&mut sock);
                sends = 0;
            }
            sends += 1;
            for (c, port) in [Console::Ps5, Console::Ps4].into_iter().zip(ports) {
                // Ignore per-send errors (e.g. no PS4 listener); replies are what matter.
                let _ = sock.send_to(&srch_packet(c), SocketAddr::new(dest, port));
            }
            next_send = Instant::now() + Duration::from_millis(250);
        }
        let wait = deadline
            .min(next_send)
            .saturating_duration_since(Instant::now())
            .max(Duration::from_millis(1));
        if let Some(addr) = receive(&sock, wait, &mut buf, &mut found)?
            && until == Some(addr)
        {
            break;
        }
    }
    Ok(found)
}

/// Waits up to `wait` for one datagram. A console reply replaces that console's earlier entry in
/// `found` or is added; returns its address. Timeouts and anything unparsable give `None`.
fn receive(sock: &UdpSocket, wait: Duration, buf: &mut [u8], found: &mut Vec<Host>) -> io::Result<Option<IpAddr>> {
    sock.set_read_timeout(Some(wait))?;
    match sock.recv_from(buf) {
        Ok((n, from)) => {
            let Some(h) = parse_response(from.ip(), &buf[..n]) else { return Ok(None) };
            let addr = h.addr;
            match found.iter_mut().find(|x| x.addr == addr) {
                Some(existing) => *existing = h,
                None => found.push(h),
            }
            Ok(Some(addr))
        }
        // ConnectionReset: Windows reports ICMP port-unreachable (no listener at a probed
        // address or console port) here.
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::ConnectionReset
            ) =>
        {
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

/// Hosts probed per pacing tick, and the tick length: 16 hosts × 2 consoles
/// every 10 ms, so a /24 takes about 160 ms instead of one 508-datagram burst.
const SWEEP_BATCH: usize = 16;
const SWEEP_TICK: Duration = Duration::from_millis(10);
/// A full pass repeats at most this often, so a lost datagram doesn't hide a console.
const SWEEP_PASS: Duration = Duration::from_secs(1);

/// Upper bound on addresses one sweep probes (four /22s).
pub const MAX_SWEEP_HOSTS: usize = 4096;

/// Unicast SRCH to every host in `subnets`, for networks where broadcast doesn't
/// reach the console (VLANs, mesh Wi-Fi, a VPN). Sends are paced; replies are
/// collected until `timeout`.
/// More than [`MAX_SWEEP_HOSTS`] addresses is `InvalidInput`.
pub fn discover_sweep(subnets: &[Subnet], timeout: Duration) -> io::Result<Vec<Host>> {
    let mut targets: Vec<Ipv4Addr> = subnets.iter().flat_map(Subnet::hosts).collect();
    targets.sort_unstable();
    targets.dedup();
    if targets.len() > MAX_SWEEP_HOSTS {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "sweep covers more than 4096 hosts"));
    }

    let mut sock = bind(None)?;
    let deadline = Instant::now() + timeout;
    let mut found: Vec<Host> = Vec::new();
    let mut buf = [0u8; 1024];
    let mut cursor = 0;
    let mut pass_start = Instant::now();
    let mut next_send = Instant::now();
    let mut pass_done = false;

    while Instant::now() < deadline {
        if !targets.is_empty() && Instant::now() >= next_send {
            if cursor == targets.len() {
                cursor = 0;
                pass_start = (pass_start + SWEEP_PASS).max(Instant::now());
                pass_done = true;
            }
            if Instant::now() >= pass_start {
                // A whole pass and nothing found by the time the next one is due: it goes out
                // from another port. Not sooner: a PS5 in rest mode takes ~150 ms to answer
                // (live, iPad, 2026-11-29), and a reply to a closed port is lost.
                if pass_done && found.is_empty() {
                    next_port(&mut sock);
                }
                pass_done = false;
                let end = (cursor + SWEEP_BATCH).min(targets.len());
                for ip in &targets[cursor..end] {
                    for c in [Console::Ps5, Console::Ps4] {
                        // Unreachable hosts are expected; replies are what matter.
                        let _ = sock.send_to(&srch_packet(c), SocketAddr::new(IpAddr::V4(*ip), c.discovery_port()));
                    }
                }
                cursor = end;
                next_send = Instant::now() + SWEEP_TICK;
            } else {
                next_send = pass_start;
            }
        }
        let wake = if targets.is_empty() { deadline } else { deadline.min(next_send) };
        let wait = wake.saturating_duration_since(Instant::now()).max(Duration::from_millis(1));
        receive(&sock, wait, &mut buf, &mut found)?;
    }
    Ok(found)
}

/// Local ports one wake-up goes out from. Nothing answers a wake-up, so a source port the
/// console ignores (see [`SILENT_SENDS`]) cannot be noticed: send from several instead.
const WAKE_PORTS: usize = 3;

pub fn wakeup(host: IpAddr, console: Console, credential: u64) -> io::Result<()> {
    wakeup_to(SocketAddr::new(host, console.discovery_port()), &wakeup_packet(console, credential))
}

/// `packet` to `dest` from [`WAKE_PORTS`] local ports. An error only if none of them sent it.
fn wakeup_to(dest: SocketAddr, packet: &[u8]) -> io::Result<()> {
    let mut prev = None;
    let mut result = Err(io::ErrorKind::AddrNotAvailable.into());
    for _ in 0..WAKE_PORTS {
        let sent = bind(prev).and_then(|sock| {
            prev = sock.local_addr().ok().map(|a| a.port());
            sock.set_broadcast(true)?;
            sock.send_to(packet, dest)
        });
        match sent {
            Ok(_) => result = Ok(()),
            Err(e) if result.is_err() => result = Err(e),
            Err(_) => {}
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use rp_proto::discovery::HostState;

    #[test]
    fn sweep_refuses_more_than_cap() {
        let five: Vec<Subnet> = (0..5).map(|i| Subnet::parse(&format!("10.0.{}.0/22", i * 4)).unwrap()).collect();
        let e = discover_sweep(&five, Duration::from_millis(1)).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidInput);
    }

    /// A fake PS5 on loopback answers the sweep. Skips if port 9302 is taken.
    #[test]
    fn sweep_finds_fake_console_on_loopback() {
        let Ok(console) = UdpSocket::bind((Ipv4Addr::LOCALHOST, Console::Ps5.discovery_port())) else { return };
        let responder = std::thread::spawn(move || {
            let mut buf = [0u8; 256];
            console.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            let (n, from) = console.recv_from(&mut buf).unwrap();
            assert_eq!(&buf[..n], srch_packet(Console::Ps5));
            let reply = b"HTTP/1.1 200 Ok\nhost-type:PS5\nhost-name:Fake\n\
                          device-discovery-protocol-version:00030010\n\0";
            console.send_to(reply, from).unwrap();
        });
        let subnets = [Subnet::parse("127.0.0.1").unwrap()];
        let found = discover_sweep(&subnets, Duration::from_millis(500)).unwrap();
        responder.join().unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].host_name.as_deref(), Some("Fake"));
        assert_eq!(found[0].state, HostState::Ready);
    }

    /// A console slower to answer than one pass takes is still found: the socket its reply
    /// goes to stays open until the next pass is due.
    #[test]
    fn sweep_finds_a_console_that_answers_late() {
        let Ok(console) = UdpSocket::bind((Ipv4Addr::LOCALHOST, Console::Ps5.discovery_port())) else { return };
        let responder = std::thread::spawn(move || {
            let mut buf = [0u8; 256];
            console.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            let (_, from) = console.recv_from(&mut buf).unwrap();
            std::thread::sleep(Duration::from_millis(200));
            let reply = b"HTTP/1.1 620 Server Standby\nhost-type:PS5\nhost-name:Slow\n\
                          device-discovery-protocol-version:00030010\n\0";
            console.send_to(reply, from).unwrap();
        });
        let subnets = [Subnet::parse("127.0.0.1").unwrap()];
        let found = discover_sweep(&subnets, Duration::from_millis(700)).unwrap();
        responder.join().unwrap();
        assert_eq!(found.len(), 1, "the late reply was lost");
        assert_eq!(found[0].host_name.as_deref(), Some("Slow"));
    }

    /// The probe returns on the fake console's reply instead of waiting out the timeout.
    #[test]
    fn probe_returns_on_first_reply() {
        let console = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = console.local_addr().unwrap().port();
        let responder = std::thread::spawn(move || {
            let mut buf = [0u8; 256];
            console.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            let (n, from) = console.recv_from(&mut buf).unwrap();
            assert_eq!(&buf[..n], srch_packet(Console::Ps5));
            let reply = b"HTTP/1.1 620 Server Standby\nhost-type:PS5\nhost-name:Fake\n\
                          device-discovery-protocol-version:00030010\n\0";
            console.send_to(reply, from).unwrap();
        });
        let start = Instant::now();
        // The PS4 port gets nothing listening: only the PS5 reply counts.
        let found = probe_ports(IpAddr::V4(Ipv4Addr::LOCALHOST), [port, 9], Duration::from_secs(5)).unwrap();
        let took = start.elapsed();
        responder.join().unwrap();
        let h = found.expect("fake console answered");
        assert_eq!(h.host_name.as_deref(), Some("Fake"));
        assert_eq!(h.state, HostState::Standby);
        assert!(took < Duration::from_secs(2), "waited {took:?} after the reply");
    }

    #[test]
    fn local_ports_are_tried_after_the_previous_one_wrapping() {
        let all: Vec<u16> = LOCAL_PORTS.collect();
        assert_eq!(ports_after(None).collect::<Vec<_>>(), all);
        assert_eq!(ports_after(Some(80)).collect::<Vec<_>>(), all, "a port outside the range");
        assert_eq!(ports_after(Some(9303)).collect::<Vec<_>>(), all[1..]);
        let mid: Vec<u16> = (9311..=9319).chain(9303..=9309).collect();
        assert_eq!(ports_after(Some(9310)).collect::<Vec<_>>(), mid);
        assert_eq!(ports_after(Some(9319)).collect::<Vec<_>>(), all[..all.len() - 1]);
    }

    /// One wake-up reaches the console from several different source ports.
    #[test]
    fn wakeup_goes_out_from_several_local_ports() {
        let console = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        console.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let packet = wakeup_packet(Console::Ps5, 1234);
        wakeup_to(console.local_addr().unwrap(), &packet).unwrap();
        let mut from_ports = Vec::new();
        let mut buf = [0u8; 256];
        for _ in 0..WAKE_PORTS {
            let (n, from) = console.recv_from(&mut buf).unwrap();
            assert_eq!(&buf[..n], packet);
            from_ports.push(from.port());
        }
        from_ports.sort_unstable();
        from_ports.dedup();
        assert_eq!(from_ports.len(), WAKE_PORTS, "distinct source ports");
    }

    /// A console that never answers the first source port is found from the next one.
    #[test]
    fn probe_moves_to_another_local_port_when_one_is_ignored() {
        let console = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = console.local_addr().unwrap().port();
        let responder = std::thread::spawn(move || {
            let mut buf = [0u8; 256];
            console.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let (_, ignored) = console.recv_from(&mut buf).unwrap();
            loop {
                let (_, from) = console.recv_from(&mut buf).unwrap();
                if from.port() != ignored.port() {
                    let reply = b"HTTP/1.1 200 Ok\nhost-type:PS5\nhost-name:Fake\n\
                                  device-discovery-protocol-version:00030010\n\0";
                    console.send_to(reply, from).unwrap();
                    return;
                }
            }
        });
        let silent = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let ps4 = silent.local_addr().unwrap().port();
        let found = probe_ports(IpAddr::V4(Ipv4Addr::LOCALHOST), [port, ps4], Duration::from_secs(3)).unwrap();
        responder.join().unwrap();
        assert_eq!(found.expect("found from the second port").host_name.as_deref(), Some("Fake"));
    }

    #[test]
    fn probe_gives_none_when_nobody_answers() {
        let silent = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = silent.local_addr().unwrap().port();
        let found = probe_ports(IpAddr::V4(Ipv4Addr::LOCALHOST), [port, port], Duration::from_millis(300)).unwrap();
        assert!(found.is_none());
    }
}
