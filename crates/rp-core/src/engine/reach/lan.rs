//! The console on the LAN (or a VPN to it): discovery and wake, the session request over HTTP,
//! control over TCP and the stream on a socket of its own. A dropped stream is reconnected,
//! and a picture change or a step down starts a new one.

use super::{Opened, Reach, ctrl_config, session_init};
use crate::engine::ctrl_io::CtrlIo as _;
use crate::engine::{Ctx, Fail, LoginLimits, ctrl_login, fatal, other, wait_unless_stopped};
use crate::{SessionError, SessionEvent};
use rp_proto::ctrl::Ctrl;
use rp_proto::discovery::{Host, HostState};
use rp_proto::senkusha::SenkushaResult;
use rp_proto::session::{self, InitResult};
use rp_proto::stream::Codec;
use rp_proto::target::{Console, Target};
use std::io::{self, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream, UdpSocket};
use std::sync::atomic::Ordering;
use std::thread;
use std::time::{Duration, Instant};

const WAKE_TIMEOUT: Duration = Duration::from_secs(30);
const WAKE_RESEND: Duration = Duration::from_secs(5);
/// No discovery answer at the start: how long wake-ups go out before "unreachable". A PS5
/// settling into rest mode answers nothing for a while (live, PS5 Pro, 2026-11-28: silent from
/// about 19 s to 37 s after the rest request, sampled every second, then standby again).
const SILENT_WAIT: Duration = Duration::from_secs(25);
/// Busy is retried this often on every attempt, a first one too. The console refuses for a
/// while after any client leaves, ours or another (live, 2026-11-28: refused 6 s after a
/// clean stop, accepted after 10-14 s), and that answer is the same as a session in use.
const BUSY_RETRIES: usize = 7;
const BUSY_RETRY_WAIT: Duration = Duration::from_secs(2);
/// Longest a ctrl socket write may block.
const CTRL_WRITE_TIMEOUT: Duration = Duration::from_secs(1);

/// The console at `SessionConfig::host`.
pub(crate) struct Lan;

impl Reach for Lan {
    fn find(&mut self, cx: &mut Ctx<'_>) -> Result<Console, Fail> {
        wake_and_find(cx).map(|host| host.console())
    }

    /// Session init over HTTP, then ctrl login until a session id (or fallback) is set.
    fn open(&mut self, cx: &mut Ctx<'_>, codec: Codec) -> Result<Opened, Fail> {
        let ip = cx.cfg.host;
        let addr = SocketAddr::new(ip, session::PORT);
        let host = ip.to_string();
        let (target, rpcrypt) = session_init(cx, &cx.cfg.rp_key, BUSY_RETRIES, BUSY_RETRY_WAIT, |target| {
            let req = session::init_request(target, &host, &cx.cfg.regist_key).map_err(|e| fatal(e.to_string()))?;
            http_exchange(addr, &req, target)
        })?;

        thread::sleep(session::CTRL_CONNECT_DELAY);
        let mut ctrl = Ctrl::new(ctrl_config(target, host, cx.cfg.regist_key, codec)?, rpcrypt.clone());
        let req = ctrl.connect_request().map_err(|e| fatal(e.to_string()))?;
        if cx.inner.stop.load(Ordering::SeqCst) {
            return Err(Fail::Stopped);
        }
        let mut tcp = TcpStream::connect_timeout(&addr, session::CONNECT_TIMEOUT).map_err(|_| SessionError::Unreachable)?;
        // For the socket's whole life (login and the rp-ctrl thread): a console that stops reading
        // must not block login, stop() or the final GOTO_BED.
        tcp.set_write_timeout(Some(CTRL_WRITE_TIMEOUT)).map_err(|e| other(e.to_string()))?;
        tcp.write_all(&req).map_err(|e| other(format!("ctrl send: {e}")))?;

        // Mid-game there is nobody at the keyboard expecting a passcode prompt.
        let limits = LoginLimits { ask_passcode: cx.ask_passcode, ..LoginLimits::DEFAULT };
        let asked = ctrl_login(&mut ctrl, &mut tcp, cx.inner, cx.v, limits)?;
        Ok(Opened { target, rpcrypt, ctrl, io: Box::new(tcp), asked })
    }

    fn stream_socket(&mut self, ip: IpAddr) -> Result<UdpSocket, Fail> {
        let any: IpAddr = if ip.is_ipv6() { Ipv6Addr::UNSPECIFIED.into() } else { Ipv4Addr::UNSPECIFIED.into() };
        let sock = UdpSocket::bind((any, 0)).map_err(|e| other(format!("udp bind: {e}")))?;
        sock.connect((ip, session::STREAM_PORT)).map_err(|e| other(format!("udp connect: {e}")))?;
        Ok(sock)
    }

    fn can_restart(&self) -> bool {
        true
    }

    fn unmeasured(&self) -> SenkushaResult {
        SenkushaResult::fallback()
    }

    /// On the same subnet as a Wi-Fi or Ethernet link. A tunnel back home is the only way in.
    fn reachable_without_vpn(&self, host: IpAddr) -> bool {
        rp_net::on_physical_lan(host)
    }
}

/// The wake credential: the regist key's ASCII bytes up to the NUL, read as hex.
fn wake_credential(regist_key: &[u8; 16]) -> Option<u64> {
    let len = regist_key.iter().position(|&b| b == 0).unwrap_or(16);
    u64::from_str_radix(std::str::from_utf8(&regist_key[..len]).ok()?, 16).ok()
}

/// Waits the whole `timeout` even after the console answers: the wake loop is paced by it.
fn find(ip: IpAddr, timeout: Duration) -> Option<Host> {
    rp_net::discovery::discover(Some(ip), timeout).ok()?.into_iter().find(|h| h.addr == ip)
}

/// [`find`], never spinning: a pass that comes back empty at once (a bind or receive error)
/// is followed by a short wait. `Err` when stopped meanwhile.
fn find_paced(cx: &Ctx<'_>, ip: IpAddr) -> Result<Option<Host>, Fail> {
    let start = Instant::now();
    let found = find(ip, Duration::from_secs(1));
    if found.is_none() && start.elapsed() < Duration::from_millis(100) && !wait_unless_stopped(cx.inner, Duration::from_millis(250)) {
        return Err(Fail::Stopped);
    }
    Ok(found)
}

/// Discovery (3 tries of up to 1 s, each ending on the first reply), then wake from standby
/// if needed. No answer at all: wake-ups for [`SILENT_WAIT`] before giving up, since a console
/// that just went to rest mode is silent for a while. Those go out blind, so only to an
/// address on a subnet of this device: the wake credential is not sent to an address that
/// never answered across a VPN or the internet. Emits Waking / Connecting.
fn wake_and_find(cx: &Ctx<'_>) -> Result<Host, Fail> {
    let ip = cx.cfg.host;
    let stop = || cx.inner.stop.load(Ordering::SeqCst);
    let mut host = None;
    for _ in 0..3 {
        if stop() {
            return Err(Fail::Stopped);
        }
        host = rp_net::discovery::probe(ip, Duration::from_secs(1)).ok().flatten();
        if host.is_some() {
            break;
        }
    }
    let mut waking = false;
    let mut host = match host {
        Some(h) => h,
        None if cx.tuning.no_wake || !rp_net::on_physical_lan(ip) => return Err(SessionError::Unreachable.into()),
        None => {
            let cred = wake_credential(&cx.cfg.regist_key).ok_or(SessionError::Unreachable)?;
            log!(cx.v, "no answer; sending wake-ups for up to {} s", SILENT_WAIT.as_secs());
            cx.inner.events.push(SessionEvent::Waking);
            waking = true;
            let deadline = Instant::now() + SILENT_WAIT;
            let mut next_wake = Instant::now();
            loop {
                if stop() {
                    return Err(Fail::Stopped);
                }
                if Instant::now() >= next_wake {
                    // Its kind is unknown until it answers, and a wake-up is not answered.
                    for console in [Console::Ps5, Console::Ps4] {
                        let _ = rp_net::discovery::wakeup(ip, console, cred);
                    }
                    next_wake += WAKE_RESEND;
                }
                if let Some(h) = find_paced(cx, ip)? {
                    break h;
                }
                if Instant::now() >= deadline {
                    return Err(SessionError::Unreachable.into());
                }
            }
        }
    };
    log!(cx.v, "console state {:?}", host.state);
    if host.state == HostState::Standby {
        if cx.tuning.no_wake {
            return Err(SessionError::Unreachable.into());
        }
        if !waking {
            cx.inner.events.push(SessionEvent::Waking);
        }
        let cred = wake_credential(&cx.cfg.regist_key).ok_or(SessionError::CannotWake)?;
        let deadline = Instant::now() + WAKE_TIMEOUT;
        let mut next_wake = Instant::now();
        loop {
            if stop() {
                return Err(Fail::Stopped);
            }
            if Instant::now() >= next_wake {
                rp_net::discovery::wakeup(ip, host.console(), cred).map_err(|_| SessionError::CannotWake)?;
                next_wake += WAKE_RESEND;
            }
            if let Some(h) = find_paced(cx, ip)?
                && h.state == HostState::Ready
            {
                log!(cx.v, "console awake");
                host = h;
                break;
            }
            if Instant::now() >= deadline {
                return Err(SessionError::CannotWake.into());
            }
        }
    }
    cx.inner.events.push(SessionEvent::Connecting);
    Ok(host)
}

/// One HTTP exchange on the session port, reading until the header is complete.
fn http_exchange(addr: SocketAddr, req: &[u8], target: Target) -> Result<InitResult, Fail> {
    let mut tcp = TcpStream::connect_timeout(&addr, session::CONNECT_TIMEOUT).map_err(|e| match e.kind() {
        // The console answers discovery but nothing listens on the session port.
        io::ErrorKind::ConnectionRefused => Fail::Err(SessionError::RemotePlayOff),
        _ => Fail::Err(SessionError::Unreachable),
    })?;
    tcp.write_all(req).map_err(|e| other(format!("session send: {e}")))?;
    let deadline = Instant::now() + session::RESPONSE_TIMEOUT;
    let mut buf = Vec::new();
    let mut chunk = [0u8; 512];
    loop {
        if let Some(r) = session::parse_init_response(&buf, target).map_err(|e| other(e.to_string()))? {
            return Ok(r);
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(Fail::Err(SessionError::Unreachable));
        }
        match tcp.read_within(&mut chunk, left) {
            Ok(0) => return Err(other("session: connection closed before response")),
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {}
            Err(e) => return Err(other(format!("session receive: {e}"))),
        }
    }
}

