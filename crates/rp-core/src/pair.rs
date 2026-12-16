//! Pairing (registration) with a console: discovery, UDP search, TCP regist.
//! Blocking; call it off the UI thread. Moved from `rp regist` in rp-cli.

use rp_proto::discovery::Console;
use rp_proto::regist::{self, PsnId, RegistError, Request, ResponseStatus};
use rp_proto::target::Target;
use std::fmt;
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream, UdpSocket};
use std::time::{Duration, Instant};

/// What a successful pairing returns. Save it; `regist_key` and `rp_key` are secrets.
pub struct Pairing {
    pub nickname: String,
    pub mac: [u8; 6],
    pub target: Target,
    pub regist_key: [u8; 16],
    pub rp_key: [u8; 16],
}

impl fmt::Debug for Pairing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Pairing")
            .field("nickname", &self.nickname)
            .field("mac", &self.mac)
            .field("target", &self.target)
            .field("regist_key", &"<redacted>")
            .field("rp_key", &"<redacted>")
            .finish()
    }
}

/// Display strings are written to be shown to a user as-is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PairError {
    /// No discovery reply, or the TCP connection failed.
    Unreachable,
    /// The console refused the search: its pairing screen with the PIN is not open.
    PinScreenNotOpen,
    /// The console answered HTTP 403. Assumed to mean a wrong or expired PIN
    /// (not yet confirmed on hardware).
    WrongPin,
    /// A step took longer than its 3 s limit.
    Timeout,
    /// Anything else; the text is technical.
    Other(String),
}

impl fmt::Display for PairError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PairError::Unreachable => f.write_str("Can't reach the console. Check that it's on and on the same network."),
            PairError::PinScreenNotOpen => f.write_str(
                "The console isn't ready to pair. Open Settings > System > Remote Play > Pair Device on it, then try again.",
            ),
            PairError::WrongPin => f.write_str("The console didn't accept that PIN. Check the PIN on the TV and try again."),
            PairError::Timeout => f.write_str("The console stopped answering. Try again."),
            PairError::Other(s) => write!(f, "Pairing failed: {s}"),
        }
    }
}

impl std::error::Error for PairError {}

impl From<RegistError> for PairError {
    fn from(e: RegistError) -> Self {
        match e {
            RegistError::HttpStatus { code: 403, .. } => PairError::WrongPin,
            e => PairError::Other(e.to_string()),
        }
    }
}

fn io_err(what: &str, e: io::Error) -> PairError {
    match e.kind() {
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut => PairError::Timeout,
        _ => PairError::Other(format!("{what}: {e}")),
    }
}

/// Pairs with the console at `host` using the 8-digit `pin` shown on its screen and the
/// base64 PSN account ID (from `rp_psn`). Each network step has a 3 s limit.
pub fn pair(host: IpAddr, pin: u32, psn_account_id_b64: &str) -> Result<Pairing, PairError> {
    let account_id = regist::parse_psn_account_id(psn_account_id_b64)?;

    // The target (PS4 firmware generation / PS5) comes from the discovery reply.
    let h = rp_net::discovery::probe(host, Duration::from_secs(2))
        .map_err(|e| io_err("discovery", e))?
        .ok_or(PairError::Unreachable)?;
    let target = Target::from_system_version(h.system_version.as_deref().unwrap_or(""), h.console() == Console::Ps5);
    register(host, regist::PORT, target, pin, account_id)
}

/// Search, then TCP regist. `port` is `regist::PORT` except in tests.
fn register(host: IpAddr, port: u16, target: Target, pin: u32, account_id: [u8; 8]) -> Result<Pairing, PairError> {
    let mut ambassador = [0u8; 16];
    getrandom::fill(&mut ambassador).map_err(|e| PairError::Other(format!("random: {e}")))?;
    let req = Request::new(target, &ambassador, pin, PsnId::AccountId(account_id), regist::DEFAULT_LOCAL_ADDR)?;

    let peer = search(host, port, target)?;
    std::thread::sleep(regist::SEARCH_SLEEP); // PS4 doesn't accept requests immediately

    let mut tcp = TcpStream::connect_timeout(&peer, regist::CONNECT_TIMEOUT).map_err(|e| match e.kind() {
        io::ErrorKind::TimedOut | io::ErrorKind::ConnectionRefused => PairError::Unreachable,
        _ => io_err("connect", e),
    })?;
    tcp.set_write_timeout(Some(regist::SEND_TIMEOUT)).map_err(|e| io_err("socket", e))?;
    tcp.write_all(&req.header).map_err(|e| io_err("send", e))?;
    tcp.write_all(&req.payload).map_err(|e| io_err("send", e))?;

    let r = recv(&mut tcp, &req)?;
    Ok(Pairing { nickname: r.server_nickname, mac: r.server_mac, target: r.target, regist_key: r.rp_regist_key, rp_key: r.rp_key })
}

/// UDP SRCx -> RESx. Returns the replying address, which is also the TCP peer.
fn search(ip: IpAddr, port: u16, target: Target) -> Result<SocketAddr, PairError> {
    let any: IpAddr = if ip.is_ipv6() { Ipv6Addr::UNSPECIFIED.into() } else { Ipv4Addr::UNSPECIFIED.into() };
    let sock = UdpSocket::bind((any, 0)).map_err(|e| io_err("bind", e))?;
    sock.connect((ip, port)).map_err(|e| io_err("connect", e))?;
    sock.send(regist::search_request(target)).map_err(|e| io_err("send search", e))?;
    let deadline = Instant::now() + regist::SEARCH_TIMEOUT;
    let mut buf = [0u8; 0xff];
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(PairError::Timeout);
        }
        sock.set_read_timeout(Some(left)).map_err(|e| io_err("socket", e))?;
        match sock.recv_from(&mut buf) {
            Ok((n, from)) if regist::is_search_response(target, &buf[..n]) => return Ok(from),
            Ok(_) => {}
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {}
            Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => return Err(PairError::PinScreenNotOpen),
            Err(e) => return Err(io_err("search receive", e)),
        }
    }
}

/// Read until the response is complete: 3 s for the header, then a fresh 3 s for the body.
fn recv(tcp: &mut TcpStream, req: &Request) -> Result<regist::RegistResult, PairError> {
    let mut received = Vec::new();
    let mut deadline = Instant::now() + regist::RESPONSE_TIMEOUT;
    let mut header_done = false;
    let mut chunk = [0u8; regist::RESPONSE_BUF_SIZE];
    loop {
        match req.parse_response(&received)? {
            ResponseStatus::Done(r) => return Ok(r),
            ResponseStatus::NeedBody { .. } if !header_done => {
                header_done = true;
                deadline = Instant::now() + regist::RESPONSE_TIMEOUT;
            }
            _ => {}
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(PairError::Timeout);
        }
        tcp.set_read_timeout(Some(left)).map_err(|e| io_err("socket", e))?;
        match tcp.read(&mut chunk) {
            Ok(0) => return Err(PairError::Other("console closed the connection early".into())),
            Ok(n) => received.extend_from_slice(&chunk[..n]),
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::Interrupted) => {}
            Err(e) => return Err(io_err("receive", e)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_redacts_keys() {
        let p = Pairing { nickname: "PS5".into(), mac: [1; 6], target: Target::Ps5_1, regist_key: [0xab; 16], rp_key: [0xcd; 16] };
        let s = format!("{p:?}");
        assert!(s.contains("<redacted>"));
        assert!(!s.contains("171") && !s.contains("205") && !s.to_lowercase().contains("abab"), "{s}");
    }

    use std::net::TcpListener;
    use std::thread;

    const LOCAL: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

    /// A console stand-in on one port number: answers the UDP search with RES3, then
    /// reads the TCP request and replies with `reply`. Returns the port and the request seen.
    /// Pairing talks UDP and TCP on the same port number. A free TCP port can have its UDP
    /// twin taken (another process, a parallel test), so try fresh ports until both bind.
    fn tcp_and_udp_on_one_port() -> (TcpListener, UdpSocket, u16) {
        for _ in 0..20 {
            let tcp = TcpListener::bind((LOCAL, 0)).unwrap();
            let port = tcp.local_addr().unwrap().port();
            match UdpSocket::bind((LOCAL, port)) {
                Ok(udp) => return (tcp, udp, port),
                Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => continue,
                Err(e) => panic!("udp bind: {e}"),
            }
        }
        panic!("no port free for both TCP and UDP after 20 tries");
    }

    const STUB_WAIT: Duration = Duration::from_secs(5);

    /// `TcpListener::accept` has no timeout: poll a non-blocking listener until `wait` passes.
    fn accept_within(tcp: &TcpListener, wait: Duration) -> (std::net::TcpStream, std::net::SocketAddr) {
        tcp.set_nonblocking(true).unwrap();
        let deadline = Instant::now() + wait;
        loop {
            match tcp.accept() {
                Ok((s, a)) => {
                    // An accepted socket inherits non-blocking on BSDs.
                    s.set_nonblocking(false).unwrap();
                    return (s, a);
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(10))
                }
                Err(e) => panic!("no connection to the stub: {e}"),
            }
        }
    }

    fn stub(reply: &'static [u8]) -> (u16, thread::JoinHandle<Vec<u8>>) {
        let (tcp, udp, port) = tcp_and_udp_on_one_port();
        let h = thread::spawn(move || {
            // A client that never searches or connects fails the test instead of hanging it.
            let mut buf = [0u8; 64];
            udp.set_read_timeout(Some(STUB_WAIT)).unwrap();
            let (n, from) = udp.recv_from(&mut buf).expect("no search request");
            assert_eq!(&buf[..n], regist::search_request(Target::Ps5_1));
            udp.send_to(b"RES3", from).unwrap();
            let (mut s, _) = accept_within(&tcp, STUB_WAIT);
            s.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            // Read the whole request (header + Content-Length bytes) so closing doesn't send RST.
            let mut req = Vec::new();
            let mut chunk = [0u8; 1024];
            loop {
                let n = s.read(&mut chunk).unwrap();
                assert!(n > 0, "client closed before sending the request");
                req.extend_from_slice(&chunk[..n]);
                let Some(end) = req.windows(4).position(|w| w == b"\r\n\r\n") else { continue };
                let head = String::from_utf8_lossy(&req[..end]);
                let len: usize = head
                    .lines()
                    .find_map(|l| l.strip_prefix("Content-Length: "))
                    .and_then(|v| v.trim().parse().ok())
                    .expect("request has Content-Length");
                if req.len() >= end + 4 + len {
                    break;
                }
            }
            s.write_all(reply).unwrap();
            req
        });
        (port, h)
    }

    #[test]
    fn network_403_maps_to_wrong_pin() {
        let (port, h) = stub(b"HTTP/1.1 403 Forbidden\r\nRP-Application-Reason: 80108b01\r\n\r\n");
        let r = register(LOCAL, port, Target::Ps5_1, 12345678, [9; 8]);
        assert_eq!(r.unwrap_err(), PairError::WrongPin);
        let req = h.join().unwrap();
        assert!(req.starts_with(b"POST /sie/ps5/rp/sess/rgst HTTP/1.1\r\n"), "{:?}", String::from_utf8_lossy(&req[..40]));
    }

    #[test]
    fn network_early_close_is_other() {
        let (port, h) = stub(b"HTTP/1.1 200 OK\r\nContent-Length: 64\r\n\r\nshort");
        let r = register(LOCAL, port, Target::Ps5_1, 12345678, [9; 8]);
        assert!(matches!(r, Err(PairError::Other(_))), "{r:?}");
        h.join().unwrap();
    }

    #[test]
    fn search_refused_means_pin_screen_closed() {
        // Nothing listens on this UDP port: the OS answers ICMP port-unreachable.
        let port = UdpSocket::bind((LOCAL, 0)).unwrap().local_addr().unwrap().port();
        let r = register(LOCAL, port, Target::Ps5_1, 12345678, [9; 8]);
        assert_eq!(r.unwrap_err(), PairError::PinScreenNotOpen);
    }

    #[test]
    fn http_403_is_wrong_pin() {
        assert_eq!(PairError::from(RegistError::HttpStatus { code: 403, reason: None }), PairError::WrongPin);
        assert!(matches!(PairError::from(RegistError::HttpStatus { code: 500, reason: None }), PairError::Other(_)));
    }
}
