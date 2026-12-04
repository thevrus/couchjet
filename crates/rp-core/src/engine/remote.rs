//! A session with a console reached through PSN instead of the LAN.
//!
//! What differs from the LAN path:
//! - No discovery or wake: PSN already found the console and the hole is punched.
//! - Registration, the session request and the control connection all run over RUDP on the
//!   first punched socket. The console hands
//!   out the two keys for this session during that registration.
//! - While control logs in, a second hole is punched for the stream
//!   Then the console is told to switch to it and confirms with control message 0x34
//!   The stream runs on that second socket.
//! - No network probe: Senkusha could run on the second socket, with fixed values as the
//!   fallback when it fails. Only the fallback is used here for now.
//! - One attempt. A drop ends the session: the sockets are spent and a new try needs a new
//!   PSN session, which is the caller's to make.
//!
//! [`register_remote`] runs only the registration and keeps its keys as a lasting pairing.
//!
//! Not yet checked against a console.

use super::{Ctx, Fail, LOGIN_POLL, LoginLimits, attempt, ctrl_login, fatal, other, random};
use super::probe::{self, Outcome, Probe};
use crate::rudp_channel::RudpChannel;
use crate::{Codec, Inner, SessionError, SessionEvent};
use rp_proto::ctrl::{Ctrl, CtrlConfig, CtrlEvent, msg};
use rp_proto::regist::{self, PsnSecret, RegistResult, ResponseStatus};
use rp_proto::rpcrypt::RpCrypt;
use rp_proto::senkusha::SenkushaResult;
use rp_proto::session::{self, InitResult};
use rp_proto::stream::Codec as ProtoCodec;
use rp_proto::target::Target;
use std::io::{self, Read, Write};
use std::net::{SocketAddrV4, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

/// The MTU told to the console through PSN when the path could not be measured. The LAN
/// fallback, 1454, is too big for many internet paths (tunnels, PPPoE, mobile); the vendor's
/// own client config defaults to this.
const PSN_MTU: u32 = 1400;

/// What the stream assumes of a PSN path that was not measured.
pub(super) fn unmeasured() -> SenkushaResult {
    SenkushaResult { mtu_in: PSN_MTU, mtu_out: PSN_MTU, ..SenkushaResult::fallback() }
}
/// How long the console has to confirm the switch to the stream connection.
const SWITCH_TIMEOUT: Duration = Duration::from_secs(5);

/// Punches the second hole (for the stream) and returns its socket, connected to the console.
/// The error is words for a person and must not hold addresses or ids. When the flag is set
/// (the session stopped or failed meanwhile) it must give up within a fraction of a second:
/// the session cannot end before it returns.
pub type DataPunch = Box<dyn FnMut(&AtomicBool) -> Result<UdpSocket, String> + Send>;

/// A console reached through PSN: what the hole punch produced. Made by the caller (from
/// `rp_psn::Remote`), so this crate needs no PSN code.
pub struct RemoteLink {
    /// The first punched socket, connected to the console. Control runs on it.
    pub ctrl: UdpSocket,
    /// The console's address on that socket.
    pub peer: SocketAddrV4,
    /// The three values the PSN session agreed on; they stand in for the pairing PIN.
    pub custom_data1: [u8; 16],
    pub data1: [u8; 16],
    pub data2: [u8; 16],
    pub account_id: [u8; 8],
    /// Called once, while control logs in. Whatever it owns (the PSN session) lives until
    /// the play session ends.
    pub punch_data: DataPunch,
}

/// The engine's side of a [`RemoteLink`].
pub(crate) struct State {
    link: RemoteLink,
    /// False once control has used the first socket.
    fresh: bool,
    /// The stream socket, from the switch until the stream takes it.
    data: Option<UdpSocket>,
}

impl State {
    pub(super) fn new(link: RemoteLink) -> State {
        State { link, fresh: true, data: None }
    }

    pub(super) fn take_data(&mut self) -> Option<UdpSocket> {
        self.data.take()
    }
}

/// The control connection's transport: TCP on the LAN, RUDP through PSN.
pub(crate) trait CtrlIo: Write + Send + 'static {
    /// Reads what the console sent, waiting up to `timeout` (not zero). Nothing in time is
    /// `WouldBlock` or `TimedOut`; `Ok(0)` means the console closed the connection.
    fn read_within(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<usize>;
    /// Nothing more will be written: let what is queued reach the console.
    fn finish_writes(&mut self);
}

impl CtrlIo for TcpStream {
    fn read_within(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<usize> {
        self.set_read_timeout(Some(timeout))?;
        self.read(buf)
    }

    fn finish_writes(&mut self) {
        let _ = self.shutdown(std::net::Shutdown::Write);
    }
}

impl CtrlIo for RudpChannel {
    fn read_within(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<usize> {
        RudpChannel::read_within(self, buf, timeout)
    }

    /// The reads that follow resend what the console has not acknowledged.
    fn finish_writes(&mut self) {}
}

/// The whole session: one attempt at the asked size, no reconnect and no quality steps.
pub(super) fn session(cx: &mut Ctx<'_>) -> Result<(), SessionError> {
    cx.inner.events.push(SessionEvent::Connecting);
    // Measured on the stream socket during `open`; until then (and if that fails) the stream
    // uses `unmeasured`.
    cx.probe = Probe::Failed;
    let cfg = cx.cfg;
    let level = super::policy::level_at(cfg, cfg.height);
    let codec = match (cfg.hdr, cfg.codec_pref) {
        (true, _) => ProtoCodec::H265Hdr,
        (false, Codec::H265) => ProtoCodec::H265,
        (false, Codec::H264) => ProtoCodec::H264,
    };
    match attempt(cx, level, codec, false) {
        Ok(()) | Err(Fail::Stopped) => Ok(()),
        Err(Fail::Err(e)) => Err(e),
        Err(Fail::Rejected(e) | Fail::Fatal(e)) => Err(SessionError::Other(e)),
        Err(Fail::NoVideo) => Err(SessionError::Other("no video from the console".into())),
        // Neither is raised on a PSN session.
        Err(Fail::StepDown | Fail::NewPicture) => Err(SessionError::ConnectionLost),
        Err(Fail::Passcode) => Err(SessionError::Other("The console asked for its login passcode.".into())),
    }
}

fn io_fail(what: &str, e: io::Error) -> Fail {
    match e.kind() {
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => Fail::Err(SessionError::Unreachable),
        _ => other(format!("{what}: {e}")),
    }
}

/// What [`open`] gives the stream: the console's target, the session cipher, control and
/// its channel, and whether the console asked for the passcode.
pub(super) type Opened = (Target, RpCrypt, Ctrl, RudpChannel, bool);

/// Registration, session request and control login over RUDP, the second hole punch and the
/// switch to it. The bool: the console asked for the passcode during login.
pub(super) fn open(cx: &mut Ctx<'_>, codec: ProtoCodec) -> Result<Opened, Fail> {
    let mut state = cx.remote.take().ok_or_else(|| fatal("not a PSN session"))?;
    let opened = open_on(cx, &mut state, codec);
    cx.remote = Some(state);
    let (opened, measured) = opened?;
    if let Some(r) = measured {
        cx.probe = Probe::Measured(r);
    }
    Ok(opened)
}

/// [`open`], plus the network probe's result on the stream socket if it measured the path.
fn open_on(
    cx: &Ctx<'_>,
    state: &mut State,
    codec: ProtoCodec,
) -> Result<(Opened, Option<SenkushaResult>), Fail> {
    if !std::mem::take(&mut state.fresh) {
        return Err(fatal("the PSN connection was already used"));
    }
    let link = &mut state.link;
    let stopped = || cx.inner.stop.load(Ordering::SeqCst);
    let (mut channel, keys) = regist_on(link)?;
    log!(cx.v, "registered through PSN");

    // The session request, as on the LAN but naming the punched port.
    let host = link.peer.ip().to_string();
    let port = link.peer.port();
    let mut target = Target::Ps5_1;
    let mut nonce = None;
    for _ in 0..session::MAX_INIT_REQUESTS {
        if stopped() {
            return Err(Fail::Stopped);
        }
        let request = session::init_request_at(target, &host, port, &keys.rp_regist_key).map_err(|e| fatal(e.to_string()))?;
        channel.handshake().map_err(|e| io_fail("session", e))?;
        let response = channel.request(&request).map_err(|e| io_fail("session", e))?;
        let result = session::parse_init_response(&response, target)
            .map_err(|e| other(e.to_string()))?
            .ok_or_else(|| other("session: the console's answer was cut short"))?;
        channel.finish();
        match result {
            InitResult::Ok { nonce: n, .. } => {
                log!(cx.v, "session init ok through PSN (target {target:?})");
                nonce = Some(n);
                break;
            }
            InitResult::VersionMismatch { server_target } => target = server_target,
            InitResult::Failed { reason: session::reason::IN_USE, .. } => return Err(SessionError::Busy.into()),
            InitResult::Failed { http_code, reason, .. } => {
                return Err(other(format!(
                    "session init failed: HTTP {http_code}, reason {reason:#010x} ({})",
                    session::reason_string(reason)
                )));
            }
        }
    }
    let nonce = nonce.ok_or_else(|| other("session init: too many version mismatches"))?;
    let rpcrypt = session::init_rpcrypt(target, &nonce, &keys.rp_key).map_err(|e| fatal(e.to_string()))?;

    thread::sleep(session::CTRL_CONNECT_DELAY);
    let mut ctrl = Ctrl::new_remote(
        CtrlConfig {
            target,
            host,
            regist_key: keys.rp_regist_key,
            did: session::make_did(&random()?),
            codec,
            enable_dualsense: true,
            enable_keyboard: false,
        },
        rpcrypt.clone(),
        port,
    );
    let request = ctrl.connect_request().map_err(|e| fatal(e.to_string()))?;
    if stopped() {
        return Err(Fail::Stopped);
    }
    channel.handshake().map_err(|e| io_fail("ctrl", e))?;
    let response = channel.request(&request).map_err(|e| io_fail("ctrl", e))?;
    for event in ctrl.feed(&response).map_err(|e| other(e.to_string()))? {
        log!(cx.v, "ctrl {}", event.summary());
    }
    channel.ack().map_err(|e| io_fail("ctrl", e))?;

    let (asked, data, measured) = login_punch_switch(&mut ctrl, &mut channel, &mut link.punch_data, cx.inner, cx.v)?;
    state.data = Some(data);
    Ok(((target, rpcrypt, ctrl, channel, asked), measured))
}

/// Registration over RUDP on the link's first socket: the console answers with its keys
/// (in place of a PIN, the PSN session's values key the request). Returns the channel, still
/// open for the next request, and the keys. Play ([`open_on`]) and [`register_remote`] both
/// run this, so the two cannot drift apart.
fn regist_on(link: &RemoteLink) -> Result<(RudpChannel, RegistResult), Fail> {
    let sock = link.ctrl.try_clone().map_err(|e| other(format!("udp clone: {e}")))?;
    let local = sock.local_addr().map_or_else(|_| regist::DEFAULT_LOCAL_ADDR.to_string(), |a| a.ip().to_string());
    let mut channel = RudpChannel::new(sock, u32::from_le_bytes(random()?), u32::from_le_bytes(random()?));
    let secret = PsnSecret { custom_data1: link.custom_data1, data1: link.data1, data2: link.data2 };
    let request = regist::Request::new_psn(Target::Ps5_1, &random()?, link.account_id, &local, &secret)
        .map_err(|e| other(e.to_string()))?;
    channel.handshake().map_err(|e| io_fail("registration", e))?;
    let response = channel.request(&request.bytes()).map_err(|e| io_fail("registration", e))?;
    let keys = match request.parse_response(&response) {
        Ok(ResponseStatus::Done(keys)) => keys,
        Ok(_) => return Err(other("registration through PSN: the console's answer was cut short")),
        Err(e) => return Err(other(format!("The console did not accept this PSN account for Remote Play ({e})."))),
    };
    channel.finish();
    Ok((channel, keys))
}

/// Registration only, for a lasting pairing without a PIN: the same exchange a PSN play
/// session starts with, then nothing more. No session request and no control connection.
/// On success the link comes back with the keys: save them first (`RegistFile::from_result`,
/// never print them), then drop the link, which leaves its PSN session. Leaving is a network
/// call a second Ctrl-C can cut short, so it must not come before the keys are on disk. On
/// failure the link is dropped here.
///
/// `stop` is looked at before the exchange; once started it runs to its RUDP timeouts
/// (a few seconds when the console stays silent).
pub fn register_remote(link: RemoteLink, stop: &AtomicBool) -> Result<(RegistResult, RemoteLink), SessionError> {
    if stop.load(Ordering::SeqCst) {
        return Err(SessionError::Other("stopped".into()));
    }
    match regist_on(&link) {
        Ok((_, keys)) => Ok((keys, link)),
        Err(Fail::Err(e)) => Err(e),
        Err(Fail::Fatal(e) | Fail::Rejected(e)) => Err(SessionError::Other(e)),
        Err(Fail::Stopped) => Err(SessionError::Other("stopped".into())),
        // Not raised by registration.
        Err(Fail::NoVideo | Fail::StepDown | Fail::NewPicture | Fail::Passcode) => {
            Err(SessionError::Other("registration through PSN failed".into()))
        }
    }
}

/// Control login with the second hole punched and the network probe run on it meanwhile,
/// then the switch to it. Control has to keep being read the whole time, or the console's
/// messages go unacknowledged. Returns whether the passcode was asked for, the stream
/// socket, and the probe's result if it measured the path.
fn login_punch_switch(
    ctrl: &mut Ctrl,
    channel: &mut RudpChannel,
    punch: &mut DataPunch,
    inner: &Inner,
    v: bool,
) -> Result<(bool, UdpSocket, Option<SenkushaResult>), Fail> {
    let stopped = || inner.stop.load(Ordering::SeqCst);
    let give_up = AtomicBool::new(false);
    let (tag, rng) = (u32::from_le_bytes(random()?), u64::from_le_bytes(random()?));
    let (asked, data, measured) = thread::scope(|scope| {
        let punching = scope.spawn(|| {
            let sock = punch(&give_up)?;
            let t = Instant::now();
            let measured = match probe::run_on(&sock, &inner.stop, &give_up, tag, rng) {
                Outcome::Measured(r) => {
                    log!(v, "senkusha on the stream socket: rtt {} us, mtu in {} out {}, {} ms", r.rtt_us, r.mtu_in, r.mtu_out, t.elapsed().as_millis());
                    Some(r)
                }
                Outcome::Failed(e) | Outcome::Aborted(e) => {
                    log!(v, "senkusha on the stream socket failed ({e}); using defaults");
                    None
                }
            };
            Ok::<_, String>((sock, measured))
        });
        let mut login = || {
            let asked = ctrl_login(ctrl, channel, inner, v, LoginLimits::DEFAULT)?;
            while !punching.is_finished() {
                if stopped() {
                    return Err(Fail::Stopped);
                }
                pump(ctrl, channel, v)?;
            }
            Ok(asked)
        };
        let asked = login();
        // The scope waits for the punch: on a stop or a failed login, tell it to give up.
        give_up.store(asked.is_err(), Ordering::SeqCst);
        let data = punching.join().map_err(|_| other("the stream hole punch stopped unexpectedly"));
        let asked = asked?;
        let (data, measured) = data?.map_err(other)?;
        Ok::<_, Fail>((asked, data, measured))
    })?;
    log!(v, "stream connection punched");

    channel.switch_to_stream(random()?).map_err(|e| io_fail("ctrl", e))?;
    let deadline = Instant::now() + SWITCH_TIMEOUT;
    'switch: loop {
        if stopped() {
            return Err(Fail::Stopped);
        }
        if Instant::now() >= deadline {
            return Err(other("The console did not switch to the stream connection."));
        }
        for event in pump(ctrl, channel, v)? {
            if matches!(event, CtrlEvent::Message { msg_type: msg::SWITCH_TO_STREAM_CONNECTION, .. }) {
                break 'switch;
            }
        }
    }
    drain(&data).map_err(|e| other(format!("stream socket: {e}")))?;
    Ok((asked, data, measured))
}

/// One round of the control connection: send what is queued, read for up to [`LOGIN_POLL`].
fn pump(ctrl: &mut Ctrl, channel: &mut RudpChannel, v: bool) -> Result<Vec<CtrlEvent>, Fail> {
    let send = |ctrl: &mut Ctrl, channel: &mut RudpChannel| -> Result<(), Fail> {
        let out = ctrl.take_outgoing();
        if out.is_empty() { Ok(()) } else { channel.write_all(&out).map_err(|e| other(format!("ctrl send: {e}"))) }
    };
    send(ctrl, channel)?;
    let mut chunk = [0u8; 1024];
    let events = match channel.read_within(&mut chunk, LOGIN_POLL) {
        Ok(0) => return Err(other("ctrl: console closed the connection")),
        Ok(n) => ctrl.feed(&chunk[..n]).map_err(|e| other(e.to_string()))?,
        Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => Vec::new(),
        Err(e) => return Err(other(format!("ctrl receive: {e}"))),
    };
    for event in events.iter().filter(|e| !matches!(e, CtrlEvent::HeartbeatRequest)) {
        log!(v, "ctrl {}", event.summary());
    }
    send(ctrl, channel)?;
    Ok(events)
}

/// Drops what is left on the stream socket from the hole punch, before the
/// stream starts on it.
fn drain(sock: &UdpSocket) -> io::Result<()> {
    sock.set_nonblocking(true)?;
    let mut buf = [0u8; 1500];
    while sock.recv(&mut buf).is_ok() {}
    sock.set_nonblocking(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rp_audio::AudioSink as _;
    use rp_proto::ctrl;
    use rp_proto::rudp;
    use std::net::Ipv4Addr;
    use std::sync::Arc;
    use std::sync::mpsc;

    struct NoEvents;

    impl crate::EventSink for NoEvents {
        fn on_event(&self, _: SessionEvent) {}
    }

    fn inner() -> Inner {
        let queue = crate::events::spawn(Arc::new(NoEvents), None);
        let (cmd_tx, _) = mpsc::channel();
        let (mic, _) = crate::mic::MicState::new(false);
        Inner::new(queue, cmd_tx, mic, rp_audio::NullAudioSink::new().control())
    }

    fn crypt() -> RpCrypt {
        RpCrypt::init_auth(Target::Ps5_1, &[3; 16], &[5; 16]).unwrap()
    }

    fn frame(kind: u16, data: &[u8]) -> Vec<u8> {
        let mut out = (0xC000 | (8 + data.len()) as u16).to_be_bytes().to_vec();
        out.extend_from_slice(&[0x24, 0x4F, 0x24, 0x4F]);
        out.extend_from_slice(&kind.to_be_bytes());
        out.extend_from_slice(data);
        out
    }

    fn pair() -> (UdpSocket, UdpSocket) {
        let a = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let b = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        a.connect(b.local_addr().unwrap()).unwrap();
        b.connect(a.local_addr().unwrap()).unwrap();
        (a, b)
    }

    /// A console on loopback, after it answered the control request: it sends the session id,
    /// acknowledges every control message and confirms the switch. Returns the type of each
    /// control message it got, in order.
    fn console(sock: UdpSocket) -> mpsc::Receiver<u16> {
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let rp = crypt();
            let (mut counter, mut cipher) = (0x4000u16, 0u64);
            let mut say = |sock: &UdpSocket, msg_type: u16, payload: &[u8]| {
                let message = ctrl::encode_message(&rp, &mut cipher, msg_type, payload);
                sock.send(&frame(rudp::kind::CTRL_MESSAGE, &[&counter.to_be_bytes()[..], &message].concat())).unwrap();
                counter += 1;
            };
            let mut id = vec![0x4a];
            id.extend_from_slice(b"ABCDEFGHIJKLMNOPQRSTUVWXYZ0123");
            say(&sock, msg::SESSION_ID, &id);
            sock.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
            let mut buf = [0u8; 2048];
            while let Ok(n) = sock.recv(&mut buf) {
                let frames = rudp::frames(&buf[..n]);
                let Some(first) = frames.first().filter(|f| f.kind == rudp::kind::CTRL_MESSAGE) else { continue };
                let acked = first.next_counter().unwrap().to_be_bytes();
                let _ = sock.send(&frame(rudp::kind::ACK, &[0, 0, acked[0], acked[1], 0, 0x92]));
                let msg_type = u16::from_be_bytes([first.data[6], first.data[7]]);
                if tx.send(msg_type).is_err() {
                    break;
                }
                if msg_type == SWITCH_REQUEST {
                    say(&sock, msg::SWITCH_TO_STREAM_CONNECTION, &[]);
                }
            }
        });
        rx
    }

    /// The control message type of the switch request.
    const SWITCH_REQUEST: u16 = 0x000D;

    /// Control as it stands once the console answered the request with 200.
    fn logged_in_ctrl(sock: UdpSocket) -> (Ctrl, RudpChannel) {
        let mut ctrl = Ctrl::new_remote(
            CtrlConfig {
                target: Target::Ps5_1,
                host: "127.0.0.1".into(),
                regist_key: *b"12345678\0\0\0\0\0\0\0\0",
                did: session::make_did(&[9; 16]),
                codec: ProtoCodec::H265,
                enable_dualsense: true,
                enable_keyboard: false,
            },
            crypt(),
            50123,
        );
        ctrl.connect_request().unwrap();
        ctrl.feed(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n").unwrap();
        (ctrl, RudpChannel::new(sock, 1, 0))
    }

    #[test]
    fn login_runs_beside_the_stream_punch_and_the_switch_waits_for_both() {
        let (client, server) = pair();
        let seen = console(server);
        let (mut ctrl, mut channel) = logged_in_ctrl(client);
        let (data, far) = pair();
        // Left over from the hole punch: must not reach the stream.
        far.send(&[6; 88]).unwrap();
        let punched = Arc::new(AtomicBool::new(false));
        let flag = punched.clone();
        let mut data = Some(data);
        let mut punch: DataPunch = Box::new(move |_| {
            thread::sleep(Duration::from_millis(300));
            flag.store(true, Ordering::SeqCst);
            data.take().ok_or_else(|| "punched twice".to_string())
        });
        let Ok((asked, sock, _)) = login_punch_switch(&mut ctrl, &mut channel, &mut punch, &inner(), false) else {
            panic!("login, punch and switch should succeed");
        };
        assert!(!asked, "no passcode was asked for");
        assert!(ctrl.session_id().is_some());
        assert!(punched.load(Ordering::SeqCst));
        let seen: Vec<u16> = seen.try_iter().collect();
        assert_eq!(seen.iter().filter(|t| **t == SWITCH_REQUEST).count(), 1, "one switch request");
        assert_eq!(seen.last(), Some(&SWITCH_REQUEST), "the switch comes after login's messages");
        sock.set_read_timeout(Some(Duration::from_millis(50))).unwrap();
        assert!(sock.recv(&mut [0u8; 128]).is_err(), "the stream socket starts empty");
    }

    #[test]
    fn register_remote_stopped_first_sends_nothing() {
        let (client, console) = pair();
        let link = RemoteLink {
            peer: SocketAddrV4::new(Ipv4Addr::LOCALHOST, console.local_addr().unwrap().port()),
            ctrl: client,
            custom_data1: [1; 16],
            data1: [2; 16],
            data2: [3; 16],
            account_id: [4; 8],
            punch_data: Box::new(|_| Err("not used".into())),
        };
        let stop = AtomicBool::new(true);
        assert!(matches!(register_remote(link, &stop), Err(SessionError::Other(why)) if why == "stopped"));
        console.set_read_timeout(Some(Duration::from_millis(50))).unwrap();
        assert!(console.recv(&mut [0u8; 64]).is_err(), "nothing reached the console");
    }

    #[test]
    fn a_failed_stream_punch_ends_the_attempt_with_its_words() {
        let (client, server) = pair();
        let _seen = console(server);
        let (mut ctrl, mut channel) = logged_in_ctrl(client);
        let mut punch: DataPunch = Box::new(|_| Err("no route".into()));
        match login_punch_switch(&mut ctrl, &mut channel, &mut punch, &inner(), false) {
            Err(Fail::Err(SessionError::Other(why))) => assert_eq!(why, "no route"),
            _ => panic!("expected the punch's error"),
        }
    }

    #[test]
    fn stop_during_the_punch_ends_the_attempt() {
        let (client, server) = pair();
        let _seen = console(server);
        let (mut ctrl, mut channel) = logged_in_ctrl(client);
        let inner = Arc::new(inner());
        let stopper = inner.clone();
        let (data, _far) = pair();
        let mut data = Some(data);
        // A punch that would take two minutes, as one waiting for a silent console does.
        let mut punch: DataPunch = Box::new(move |give_up| {
            thread::sleep(Duration::from_millis(200));
            stopper.stop.store(true, Ordering::SeqCst);
            let until = Instant::now() + Duration::from_secs(120);
            while Instant::now() < until {
                if give_up.load(Ordering::SeqCst) {
                    return Err("stopped".into());
                }
                thread::sleep(Duration::from_millis(20));
            }
            data.take().ok_or_else(|| "punched twice".to_string())
        });
        let started = Instant::now();
        assert!(matches!(login_punch_switch(&mut ctrl, &mut channel, &mut punch, &inner, false), Err(Fail::Stopped)));
        assert!(started.elapsed() < Duration::from_secs(5), "the punch was told to give up");
    }
}
