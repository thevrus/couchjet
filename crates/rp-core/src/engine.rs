//! The session loop, moved from `rp stream`: wake if in standby -> session init -> ctrl (own
//! thread, heartbeats) -> Takion + stream handshake on one blocking UDP rx thread -> frame
//! assembly -> decode thread (pool) -> congestion reports -> clean DISCONNECT. Never logs key
//! material.

use crate::events::EventTx;
use crate::idr::IdrPacer;
use crate::mic::MicCmd;
use crate::netcheck::{self, Link};
use crate::pipeline::{Pipeline, Shared};
use crate::probe::{self, Outcome, Probe};
use crate::resilience::{self, Level, LossWatch};
use rp_proto::senkusha::SenkushaResult;
use crate::passcode;
use crate::{Codec, Counters, CtrlCmd, Inner, Report, SessionConfig, SessionError, SessionEvent, SessionStats, Tuning, lock};
use rp_audio::{AudioSink, AudioStats, HapticsOut};
use rp_media::{SinkStats, VideoSink};
use rp_proto::av::{AvHeader, PacketStats};
use rp_proto::controller::{FeedbackSender, OutgoingFeedback, StateVersion};
use rp_proto::ctrl::{self, Ctrl, CtrlConfig, CtrlEvent};
use rp_proto::discovery::{self, Console, Host, HostState};
use rp_proto::ecdh::Ecdh;
use rp_proto::feedback::{HapticsRumble, Rumble, TriggerEffects};
use rp_proto::frame::{AudioReceiver, FrameAssembler, FrameAssemblerConfig, FrameEvent};
use rp_proto::gkcrypt::GkCrypt;
use rp_proto::mic::MicPacketizer;
use rp_proto::rpcrypt::RpCrypt;
use rp_proto::session::{self, InitResult};
use rp_proto::stream::{
    self, Codec as ProtoCodec, DataMessage, HandshakeConfig, LaunchSpec, StreamError, StreamEvent, StreamHandshake,
    VideoProfile,
};
use rp_proto::takion::{CongestionControl, DataType, FeedbackTx, Takion, TakionConfig, TakionError, TakionEvent, TakionSink};
use rp_proto::target::Target;
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// Default for the reported packet loss cap. INFERRED.
const PACKET_LOSS_MAX: f64 = 0.05;
const SECOND_US: u64 = 1_000_000;
/// Takion connect + BIG -> BANG -> STREAMINFO must finish within this.
const HANDSHAKE_TIMEOUT_US: u64 = 10 * SECOND_US;
/// Above 1080p: no video this long after the stream connected means restart at 1080p.
const NO_VIDEO_US: u64 = 3 * SECOND_US;
const STATS_US: u64 = SECOND_US / 2;
/// Connected but nothing received this long (video, audio and heartbeat acks all stopped): the
/// link is gone. A Wi-Fi blip leaves the ctrl TCP connection up, so this is what notices it.
const LINK_SILENT_US: u64 = 3 * SECOND_US;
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
/// How long the console's login passcode request waits for the person.
const PASSCODE_WAIT: Duration = Duration::from_secs(180);
/// Ctrl login read timeout: how often stop and a typed passcode are checked.
const LOGIN_POLL: Duration = Duration::from_millis(50);
/// Longest a ctrl socket write may block.
const CTRL_WRITE_TIMEOUT: Duration = Duration::from_secs(1);

macro_rules! log {
    ($on:expr, $($a:tt)*) => {
        if $on {
            eprintln!($($a)*)
        }
    };
}

// After `log!`, which it uses.
pub(crate) mod policy;
pub(crate) mod remote;
use policy::{Next, Policy};
use remote::CtrlIo;

/// Why an attempt ended early.
enum Fail {
    /// The stream handshake did not complete: worth a retry at 1080p / with H.264.
    Rejected(String),
    /// A stream above 1080p connected but no frame arrived within `NO_VIDEO_US`.
    NoVideo,
    /// `stop()` before the stream connected.
    Stopped,
    /// Sustained loss: restart one quality level down.
    StepDown,
    /// [`crate::Session::change_picture`] asked for a restart.
    NewPicture,
    /// A restart or reconnect met the console's passcode request: nobody is there to answer it
    /// mid-game, so the session ends and the person connects again.
    Passcode,
    Err(SessionError),
}

impl From<SessionError> for Fail {
    fn from(e: SessionError) -> Self {
        Fail::Err(e)
    }
}

impl Fail {
    /// A line for the log.
    fn why(&self) -> String {
        match self {
            Fail::Err(e) => e.to_string(),
            Fail::Rejected(e) => e.clone(),
            Fail::NoVideo => "no video within 3 s".into(),
            Fail::Stopped | Fail::StepDown | Fail::NewPicture | Fail::Passcode => "ended early".into(),
        }
    }
}

fn other(s: impl Into<String>) -> Fail {
    Fail::Err(SessionError::Other(s.into()))
}

fn random<const N: usize>() -> Result<[u8; N], Fail> {
    let mut b = [0u8; N];
    getrandom::fill(&mut b).map_err(|e| other(format!("random: {e}")))?;
    Ok(b)
}

fn to_media(c: ProtoCodec) -> rp_media::Codec {
    match c {
        ProtoCodec::H264 => rp_media::Codec::H264,
        ProtoCodec::H265 => rp_media::Codec::H265,
        ProtoCodec::H265Hdr => rp_media::Codec::H265Hdr,
    }
}

fn to_public(c: ProtoCodec) -> Codec {
    match c {
        ProtoCodec::H264 => Codec::H264,
        ProtoCodec::H265 | ProtoCodec::H265Hdr => Codec::H265,
    }
}

/// Network and drop counters, kept across attempts.
#[derive(Default)]
struct Meter {
    half: Counters,
    sec: Counters,
    total: Counters,
    idr_requests: u64,
    asm_skipped: u64,
    /// `asm_skipped` when the current stream started.
    asm_base: u64,
    /// `set_read_timeout` calls on the stream socket (see [`ReadTimeout`]).
    timeout_sets: u64,
    /// Data messages that went out but found the resend buffer full (see [`send`]).
    send_overflows: u64,
    /// Shared with the input thread, which sends on a clone of the stream socket.
    send_errors: Arc<SendErrors>,
    rtt_us: Option<u64>,
    /// The heartbeat waiting for its ack: seq, and when it went out (µs, stream clock).
    hb_sent: Option<(u32, u64)>,
    prev_half_sink: SinkStats,
    half_start: Option<Instant>,
    sec_start: Option<Instant>,
}

impl Meter {
    fn bump(&mut self, f: impl Fn(&mut Counters)) {
        f(&mut self.half);
        f(&mut self.sec);
        f(&mut self.total);
    }

    /// A complete frame from the assembler: FEC-recovered units, first unit to complete.
    fn frame(&mut self, fec: u64, latency_us: u64) {
        self.bump(|c| {
            c.frames += 1;
            c.fec += fec;
            c.latency_sum_us += latency_us;
        });
    }

    fn corrupt_frame(&mut self) {
        self.bump(|c| c.corrupt += 1);
    }

    fn av_bytes(&mut self, n: u64) {
        self.bump(|c| c.av_bytes += n);
    }

    /// Packets lost and received, as reported to congestion control.
    fn packets(&mut self, lost: u64, received: u64) {
        self.bump(|c| {
            c.lost += lost;
            c.received += received;
        });
    }

    /// Packets lost and received over the whole session.
    fn total_packets(&self) -> (u64, u64) {
        (self.total.lost, self.total.received)
    }

    fn idr_requested(&mut self) {
        self.idr_requests += 1;
    }

    /// A heartbeat went out as `seq` at `now_us`; its ack gives the round trip.
    fn heartbeat_sent(&mut self, seq: u32, now_us: u64) {
        self.hb_sent = Some((seq, now_us));
    }

    /// The console acknowledged data message `seq` at `now_us`.
    fn acked(&mut self, seq: u32, now_us: u64) {
        if let Some((hb, sent)) = self.hb_sent
            && hb == seq
        {
            self.rtt_us = Some(now_us.saturating_sub(sent));
            self.hb_sent = None;
        }
    }

    fn rtt_ms(&self) -> Option<f32> {
        self.rtt_us.map(|u| u as f32 / 1000.0)
    }

    fn read_timeout_set(&mut self) {
        self.timeout_sets += 1;
    }

    fn send_overflow(&mut self) {
        self.send_overflows += 1;
    }

    /// Sends one stream datagram; a failure is counted, not returned (see [`SendErrors::send`]).
    fn send(&self, sock: &UdpSocket, datagram: &[u8]) {
        self.send_errors.send(sock, datagram);
    }

    /// Where the input thread, which sends on a clone of the stream socket, counts its errors.
    fn input_send_errors(&self) -> Arc<SendErrors> {
        self.send_errors.clone()
    }

    /// A new stream: its assembler counts IDR-wait skips from zero, and no heartbeat is out.
    fn stream_started(&mut self) {
        self.asm_base = self.asm_skipped;
        self.hb_sent = None;
    }

    /// The current stream's assembler has skipped `n` frames waiting for an IDR.
    fn stream_asm_skipped(&mut self, n: u64) {
        self.asm_skipped = self.asm_base + n;
    }

    /// ~2 Hz `SessionStats`.
    fn stats(&mut self, sh: &Shared, now: Instant) -> SessionStats {
        let dt = self.half_start.map_or(0.5, |t| now.duration_since(t).as_secs_f32()).max(1e-3);
        self.half_start = Some(now);
        let c = std::mem::take(&mut self.half);
        let sink = sh.stats();
        let d = sink.since(&self.prev_half_sink);
        self.prev_half_sink = sink;
        let shown = if sink.frames_presented > 0 { d.frames_presented } else { d.frames_decoded };
        let pkts = c.lost + c.received;
        SessionStats {
            rtt_ms: self.rtt_ms().unwrap_or(0.0),
            fps_net: c.frames as f32 / dt,
            fps_presented: shown as f32 / dt,
            fps_generated: d.frames_generated as f32 / dt,
            mbps: c.av_bytes as f32 * 8.0 / dt / 1e6,
            loss_pct: if pkts > 0 { c.lost as f32 * 100.0 / pkts as f32 } else { 0.0 },
            frames_dropped: drops(sh) + sink.frames_dropped,
            assembly_ms: if c.frames > 0 { c.latency_sum_us as f32 / c.frames as f32 / 1000.0 } else { 0.0 },
            decode_ms: d.avg_decode_us() as f32 / 1000.0,
            glass_ms: d.avg_glass_us() as f32 / 1000.0,
            framegen_behind: sink.framegen_behind,
        }
    }

    fn report(&mut self, sh: &Shared, now: Instant, last: bool, audio: AudioStats) -> Report {
        let interval = self.sec_start.map_or(Duration::from_secs(1), |t| now.duration_since(t));
        self.sec_start = Some(now);
        Report {
            interval,
            net: std::mem::take(&mut self.sec),
            total: self.total,
            sink: sh.stats(),
            audio,
            dropped_late: 0,
            dropped_pool: sh.dropped_pool.load(Ordering::Relaxed),
            dropped_gated: sh.dropped_gated.load(Ordering::Relaxed),
            idr_requests: self.idr_requests,
            assembler_skipped_waiting_idr: self.asm_skipped,
            timeout_sets: self.timeout_sets,
            send_overflows: self.send_overflows,
            send_errors: self.send_errors.count.load(Ordering::Relaxed),
            last_send_errno: self.send_errors.last_errno(),
            // Filled in by the event queue when the report is pushed.
            event_ring_drops: 0,
            event_ring_spills: 0,
            first_presented_ms: sh.first_presented_ms(),
            first_decoded_ms: sh.first_decoded_ms(),
            last,
        }
    }
}

/// Failed sends on the stream socket. Counted, not fatal: a transient ENOBUFS on Wi-Fi must
/// not end the session.
#[derive(Default)]
struct SendErrors {
    count: AtomicU64,
    /// Raw OS error of the latest failure; 0 = none (or not an OS error).
    last_errno: AtomicI32,
}

impl SendErrors {
    /// Sends one datagram on the connected socket; a failure is counted, not returned.
    fn send(&self, sock: &UdpSocket, datagram: &[u8]) {
        // TODO: fail fast (ConnectionLost) on ENETDOWN / ENETUNREACH / EHOSTUNREACH that persist
        // for more than 500 ms with nothing received, instead of waiting out LINK_SILENT_US.
        if let Err(e) = sock.send(datagram) {
            self.record(&e);
        }
    }

    fn record(&self, e: &io::Error) {
        self.count.fetch_add(1, Ordering::Relaxed);
        self.last_errno.store(e.raw_os_error().unwrap_or(0), Ordering::Relaxed);
    }

    fn last_errno(&self) -> Option<i32> {
        Some(self.last_errno.load(Ordering::Relaxed)).filter(|&n| n != 0)
    }
}

fn drops(sh: &Shared) -> u64 {
    sh.dropped_pool.load(Ordering::Relaxed)
        + sh.dropped_gated.load(Ordering::Relaxed)
}

/// Everything an attempt needs that outlives it.
struct Ctx<'a> {
    cfg: &'a SessionConfig,
    tuning: &'a Tuning,
    inner: &'a Arc<Inner>,
    pipe: &'a Pipeline,
    audio: Box<dyn AudioSink>,
    meter: Meter,
    cmd_rx: Option<Receiver<CtrlCmd>>,
    console: Console,
    packetizer: MicPacketizer,
    /// When this attempt's stream came up (Streaming sent).
    streaming_at: Option<Instant>,
    /// A passcode request at login is put to the person; false, it ends the attempt.
    ask_passcode: bool,
    /// This session's login needed the passcode. A step-down restart would ask again and end
    /// the session, so such a session never steps down by itself.
    passcode_login: bool,
    probe: Probe,
    /// Set when the console is reached through PSN instead of the LAN.
    remote: Option<remote::State>,
    v: bool,
}

pub(crate) fn run(
    cfg: SessionConfig,
    video: Box<dyn VideoSink + Send>,
    audio: Box<dyn AudioSink>,
    tuning: Tuning,
    inner: Arc<Inner>,
    cmd_rx: Receiver<CtrlCmd>,
    link: Option<remote::RemoteLink>,
) {
    let base = Instant::now();
    let result = match Pipeline::new(video, base, inner.clone()) {
        Err(e) => Err(SessionError::Other(e)),
        Ok(mut pipe) => {
            let mut cx = Ctx {
                cfg: &cfg,
                tuning: &tuning,
                inner: &inner,
                pipe: &pipe,
                audio,
                meter: Meter::default(),
                cmd_rx: Some(cmd_rx),
                console: Console::Ps5,
                packetizer: MicPacketizer::new(true),
                streaming_at: None,
                ask_passcode: true,
                passcode_login: false,
                probe: Probe::Pending,
                remote: link.map(remote::State::new),
                v: tuning.verbose,
            };
            let r = session(&mut cx);
            let Ctx { mut meter, audio, .. } = cx;
            pipe.finish();
            inner.events.push_report(meter.report(&pipe.shared, Instant::now(), true, audio.stats()));
            r
        }
    };
    inner.ended.store(true, Ordering::SeqCst);
    inner.events.push(SessionEvent::Ended { error: result.err() });
}

fn session(cx: &mut Ctx<'_>) -> Result<(), SessionError> {
    if cx.remote.is_some() {
        return remote::session(cx);
    }
    let host = match reach(cx) {
        Ok(h) => h,
        Err(Fail::Stopped) => return Ok(()),
        Err(Fail::Err(e)) => return Err(e),
        Err(Fail::Rejected(e)) => return Err(SessionError::Other(e)),
        Err(Fail::NoVideo) => return Err(SessionError::Other("no video".into())),
        Err(Fail::StepDown | Fail::NewPicture | Fail::Passcode) => unreachable!("reach() never returns these"),
    };
    cx.console = host.console();
    cx.inner.ps4.store(cx.console == Console::Ps4, Ordering::Relaxed);
    cx.packetizer = MicPacketizer::new(cx.console == Console::Ps5);
    let cfg = cx.cfg;
    let mut policy = Policy::new(cfg, cx.console, cx.v);
    loop {
        if cx.inner.stop.load(Ordering::SeqCst) {
            return Ok(());
        }
        if let Some(p) = cx.inner.take_picture() {
            policy.set_picture(p);
        }
        // Each attempt that comes up says so, at the size it got.
        cx.streaming_at = None;
        let (level, codec, retry) = policy.attempt();
        cx.ask_passcode = policy.ask_passcode();
        let r = attempt(cx, level, codec, retry);
        let up_for = cx.streaming_at.map(|t| t.elapsed());
        match policy.after(r, up_for, Instant::now()) {
            Next::End(r) => return r,
            Next::Fallback(wait) => {
                if !wait_unless_stopped(cx.inner, wait) {
                    return Ok(());
                }
            }
            Next::Reconnect(wait) => {
                cx.inner.events.push(SessionEvent::Reconnecting);
                if !wait_unless_stopped(cx.inner, wait) {
                    return Ok(());
                }
                // Put to rest (from the console itself, or it slept while we waited): an ending, not a drop.
                if discovery::probe(cfg.host, Duration::from_secs(1)).ok().flatten().is_some_and(|h| h.state == HostState::Standby) {
                    log!(cx.v, "console went to rest");
                    return Ok(());
                }
            }
        }
    }
}

/// Sleeps for `d`; false if `stop()` came first.
fn wait_unless_stopped(inner: &Inner, d: Duration) -> bool {
    let until = Instant::now() + d;
    while Instant::now() < until {
        if inner.stop.load(Ordering::SeqCst) {
            return false;
        }
        thread::sleep(Duration::from_millis(50).min(until.saturating_duration_since(Instant::now())));
    }
    !inner.stop.load(Ordering::SeqCst)
}

/// The wake credential: the regist key's ASCII bytes up to the NUL, read as hex.
fn wake_credential(regist_key: &[u8; 16]) -> Option<u64> {
    let len = regist_key.iter().position(|&b| b == 0).unwrap_or(16);
    u64::from_str_radix(std::str::from_utf8(&regist_key[..len]).ok()?, 16).ok()
}

/// Waits the whole `timeout` even after the console answers: the wake loop is paced by it.
fn find(ip: IpAddr, timeout: Duration) -> Option<Host> {
    discovery::discover(Some(ip), timeout).ok()?.into_iter().find(|h| h.addr == ip)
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
fn reach(cx: &Ctx<'_>) -> Result<Host, Fail> {
    let ip = cx.cfg.host;
    let stop = || cx.inner.stop.load(Ordering::SeqCst);
    let mut host = None;
    for _ in 0..3 {
        if stop() {
            return Err(Fail::Stopped);
        }
        host = discovery::probe(ip, Duration::from_secs(1)).ok().flatten();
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
                        let _ = discovery::wakeup(ip, console, cred);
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
                discovery::wakeup(ip, host.console(), cred).map_err(|_| SessionError::CannotWake)?;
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
        tcp.set_read_timeout(Some(left)).map_err(|e| other(e.to_string()))?;
        match tcp.read(&mut chunk) {
            Ok(0) => return Err(other("session: connection closed before response")),
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {}
            Err(e) => return Err(other(format!("session receive: {e}"))),
        }
    }
}

/// Session init over HTTP, then ctrl login until a session id (or fallback) is set.
/// The bool: the console asked for the passcode during login.
fn open_session(cx: &Ctx<'_>, codec: ProtoCodec) -> Result<(Target, RpCrypt, Ctrl, TcpStream, bool), Fail> {
    let ip = cx.cfg.host;
    let mut target = if cx.console == Console::Ps5 { Target::Ps5_1 } else { Target::Ps4_10 };
    let addr = SocketAddr::new(ip, session::PORT);
    let host_str = ip.to_string();
    let mut nonce = None;
    let mut busy_left = BUSY_RETRIES;
    let mut tries = 0;
    while tries < session::MAX_INIT_REQUESTS {
        if cx.inner.stop.load(Ordering::SeqCst) {
            return Err(Fail::Stopped);
        }
        tries += 1;
        let req = session::init_request(target, &host_str, &cx.cfg.regist_key).map_err(|e| other(e.to_string()))?;
        match http_exchange(addr, &req, target)? {
            InitResult::Ok { nonce: n, .. } => {
                log!(cx.v, "session init ok (target {target:?})");
                nonce = Some(n);
                break;
            }
            InitResult::VersionMismatch { server_target } => target = server_target,
            // 403 0x80108b10 "in use": another Remote Play session is active.
            // (0x80108b13 is what a PS5 answers while its Pair Device / Link Device screen is
            // open; it is not mapped to Busy since closing that screen fixes it.)
            InitResult::Failed { reason: session::reason::IN_USE, .. } if busy_left > 0 => {
                busy_left -= 1;
                tries -= 1;
                log!(cx.v, "console busy (a session closing?); retrying");
                if !wait_unless_stopped(cx.inner, BUSY_RETRY_WAIT) {
                    return Err(Fail::Stopped);
                }
            }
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
    let rpcrypt = session::init_rpcrypt(target, &nonce, &cx.cfg.rp_key).map_err(|e| other(e.to_string()))?;

    thread::sleep(session::CTRL_CONNECT_DELAY);
    let did = session::make_did(&random()?);
    let mut ctrl = Ctrl::new(
        CtrlConfig {
            target,
            host: host_str,
            regist_key: cx.cfg.regist_key,
            did,
            codec,
            // DualSense mode is the only way the
            // PS5 sends rumble (as haptics audio) and adaptive-trigger effects.
            enable_dualsense: true,
            enable_keyboard: false,
        },
        rpcrypt.clone(),
    );
    let req = ctrl.connect_request().map_err(|e| other(e.to_string()))?;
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
    Ok((target, rpcrypt, ctrl, tcp, asked))
}

/// How long ctrl login may take.
#[derive(Clone, Copy)]
struct LoginLimits {
    /// For the session id, from the start and again after a passcode is sent (10 s).
    session_id: Duration,
    /// For the person to type the passcode, per request.
    passcode: Duration,
    /// False: a passcode request ends the login with [`Fail::Passcode`].
    ask_passcode: bool,
}

impl LoginLimits {
    const DEFAULT: Self = Self { session_id: session::CTRL_SESSION_ID_TIMEOUT, passcode: PASSCODE_WAIT, ask_passcode: true };
}

/// Ctrl login on a connected ctrl socket (request already sent) until a session id (or the
/// fallback) is set. True: the console asked for the passcode on the way.
fn ctrl_login(ctrl: &mut Ctrl, tcp: &mut impl CtrlIo, inner: &Inner, v: bool, limits: LoginLimits) -> Result<bool, Fail> {
    let r = login_loop(ctrl, tcp, inner, v, limits);
    // Whatever ended the login, a passcode typed now has nowhere to go.
    *lock(&inner.passcode) = passcode::Slot::Idle;
    r
}

/// Where ctrl login is.
enum Phase {
    /// Waiting for the session id (or a passcode request).
    Starting,
    /// The console asked for the passcode; the person has until `until`.
    Asking { until: Instant },
    /// A passcode went out; waiting for the session id (or another request).
    Sent,
}

fn login_loop(ctrl: &mut Ctrl, tcp: &mut impl CtrlIo, inner: &Inner, v: bool, limits: LoginLimits) -> Result<bool, Fail> {
    let start = Instant::now();
    let mut phase = Phase::Starting;
    let mut deadline = start + limits.session_id;
    let mut chunk = [0u8; 1024];
    while ctrl.session_id().is_none() {
        if inner.stop.load(Ordering::SeqCst) {
            return Err(Fail::Stopped);
        }
        let now = Instant::now();
        match phase {
            Phase::Asking { until } => {
                let typed = lock(&inner.passcode).take();
                if let Some(p) = typed {
                    ctrl.send_login_pin(p.bytes()).map_err(|e| other(e.to_string()))?;
                    log!(v, "[{:>5} ms] ctrl passcode sent", start.elapsed().as_millis());
                    phase = Phase::Sent;
                    deadline = now + limits.session_id;
                } else if now >= until {
                    return Err(other(format!(
                        "The console asked for its login passcode and none was entered within {}. \
                         Connect again to enter it.",
                        wait_text(limits.passcode)
                    )));
                }
            }
            Phase::Starting | Phase::Sent if now >= deadline => {
                return Err(other(format!("ctrl: no session id within {} s", limits.session_id.as_secs())));
            }
            _ => {}
        }
        // Heartbeat replies, the passcode and feature messages.
        let out = ctrl.take_outgoing();
        if !out.is_empty() {
            tcp.write_all(&out).map_err(|e| other(format!("ctrl send: {e}")))?;
        }
        tcp.set_read_timeout(Some(LOGIN_POLL)).map_err(|e| other(e.to_string()))?;
        match tcp.read(&mut chunk) {
            Ok(0) => return Err(other("ctrl: console closed the connection")),
            Ok(n) => {
                for ev in ctrl.feed(&chunk[..n]).map_err(|e| other(e.to_string()))? {
                    log!(v, "[{:>5} ms] ctrl {}", start.elapsed().as_millis(), ev.summary());
                    match ev {
                        CtrlEvent::InvalidSessionId => {
                            let id = ctrl::fallback_session_id(start.elapsed().as_secs() as i64, &random()?);
                            ctrl.set_fallback_session_id(id);
                            log!(v, "invalid session id from console, using fallback");
                        }
                        // The console asks again on LOGIN = 1 alone; a repeated
                        // LOGIN_PIN_REQ while already asking is the same request.
                        CtrlEvent::LoginPinRequest | CtrlEvent::Login { success: false, pin_requested_again: true }
                            if !matches!(phase, Phase::Asking { .. }) =>
                        {
                            if !limits.ask_passcode {
                                return Err(Fail::Passcode);
                            }
                            let wrong = matches!(phase, Phase::Sent);
                            *lock(&inner.passcode) = passcode::Slot::Wanted;
                            inner.events.push(SessionEvent::PasscodeNeeded { wrong });
                            phase = Phase::Asking { until: Instant::now() + limits.passcode };
                        }
                        _ => {}
                    }
                }
                let out = ctrl.take_outgoing();
                if !out.is_empty() {
                    tcp.write_all(&out).map_err(|e| other(format!("ctrl send: {e}")))?;
                }
            }
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {}
            Err(e) => return Err(other(format!("ctrl receive: {e}"))),
        }
    }
    // Still Starting: no passcode request came.
    Ok(!matches!(phase, Phase::Starting))
}

/// "3 minutes", "20 seconds".
fn wait_text(d: Duration) -> String {
    match d.as_secs() {
        s if s >= 120 && s % 60 == 0 => format!("{} minutes", s / 60),
        s => format!("{s} seconds"),
    }
}

fn apply_cmd(ctrl: &mut Ctrl, c: CtrlCmd) {
    match c {
        CtrlCmd::Mic(MicCmd::Connect) => ctrl.send_mic_connect(),
        CtrlCmd::Mic(MicCmd::Toggle { muted }) => ctrl.send_mic_toggle(muted),
        CtrlCmd::GotoBed => ctrl.send_goto_bed(),
    }
}

/// Ctrl thread: heartbeats and queued commands until `done`; sets `done` itself if the console
/// hangs up. Hands the command receiver back for the next attempt.
fn spawn_ctrl(
    mut ctrl: Ctrl,
    mut tcp: impl CtrlIo,
    done: Arc<AtomicBool>,
    cmds: Receiver<CtrlCmd>,
    v: bool,
) -> io::Result<JoinHandle<Receiver<CtrlCmd>>> {
    thread::Builder::new().name("rp-ctrl".into()).spawn(move || {
        let start = Instant::now();
        let _ = tcp.set_read_timeout(Some(Duration::from_millis(20)));
        let mut chunk = [0u8; 1024];
        loop {
            let stopping = done.load(Ordering::Acquire);
            for c in cmds.try_iter() {
                apply_cmd(&mut ctrl, c);
            }
            if !stopping {
                match tcp.read(&mut chunk) {
                    Ok(0) => {
                        log!(v, "ctrl: console closed the connection");
                        done.store(true, Ordering::Release);
                    }
                    Ok(n) => match ctrl.feed(&chunk[..n]) {
                        Ok(evs) => {
                            for ev in evs.iter().filter(|e| !matches!(e, CtrlEvent::HeartbeatRequest)) {
                                log!(v, "[{:>5} ms] ctrl {}", start.elapsed().as_millis(), ev.summary());
                            }
                        }
                        Err(e) => {
                            log!(v, "ctrl: {e}");
                            done.store(true, Ordering::Release);
                        }
                    },
                    Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {}
                    Err(e) => {
                        log!(v, "ctrl receive: {e}");
                        done.store(true, Ordering::Release);
                    }
                }
            }
            let out = ctrl.take_outgoing();
            if !out.is_empty() && tcp.write_all(&out).is_err() {
                done.store(true, Ordering::Release);
            }
            if stopping || done.load(Ordering::Acquire) {
                break;
            }
        }
        // Graceful close: half-close our side so the final queued messages (e.g. GOTO_BED) are
        // delivered, then drain briefly. Closing with unread input can make the stack send RST
        // and discard data still in flight.
        tcp.finish_writes();
        let _ = tcp.set_read_timeout(Some(Duration::from_millis(50)));
        let drain_until = Instant::now() + Duration::from_millis(300);
        while Instant::now() < drain_until {
            match tcp.read(&mut chunk) {
                Ok(0) => break,
                Ok(_) => {}
                Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {}
                Err(_) => break,
            }
        }
        cmds
    })
}

fn attempt(cx: &mut Ctx<'_>, level: Level, codec: ProtoCodec, retry: bool) -> Result<(), Fail> {
    if cx.remote.is_some() {
        let opened = remote::open(cx, codec)?;
        return run_opened(cx, opened, level, codec, retry);
    }
    let opened = open_session(cx, codec)?;
    run_opened(cx, opened, level, codec, retry)
}

/// The stream on an open session, with its ctrl thread.
fn run_opened(
    cx: &mut Ctx<'_>,
    (target, rpcrypt, ctrl, tcp, asked): (Target, RpCrypt, Ctrl, impl CtrlIo, bool),
    level: Level,
    codec: ProtoCodec,
    retry: bool,
) -> Result<(), Fail> {
    cx.passcode_login |= asked;
    // Asked for while logging in: restart now rather than stream the old picture first.
    if cx.remote.is_none() && cx.inner.picture_pending.load(Ordering::SeqCst) {
        return Err(Fail::NewPicture);
    }
    let session_id = ctrl.session_id().ok_or_else(|| other("no session id"))?.to_string();
    if retry {
        // A new console session has never seen MIC_CONNECT.
        let replay = lock(&cx.inner.mic).replay();
        cx.inner.send_cmds(replay.into_iter().map(CtrlCmd::Mic));
    }
    let done = Arc::new(AtomicBool::new(false));
    let rx_cmds = match cx.cmd_rx.take() {
        Some(r) => r,
        None => {
            let (tx, rx) = mpsc::channel();
            *lock(&cx.inner.cmd_tx) = tx;
            rx
        }
    };
    let ctrl_thread = spawn_ctrl(ctrl, tcp, done.clone(), rx_cmds, cx.v).map_err(|e| other(format!("spawn: {e}")))?;
    let r = stream(cx, target, rpcrypt, session_id, level, codec, &done);
    done.store(true, Ordering::Release);
    cx.cmd_rx = ctrl_thread.join().ok();
    log!(cx.v, "ctrl closed");
    r
}

/// Work recorded during `handle_datagram` (whose events borrow the datagram) and done after it.
enum Pending {
    Connected,
    Disconnected(TakionError),
    Data(Vec<u8>),
    Corrupt(u16, u16),
    RequestIdr,
}

/// Frame sink state, split from the assembler so both can be borrowed at once.
struct Out<'a> {
    pipe: &'a Pipeline,
    /// Every event this stream pushes goes here: lock-free, in order with the session
    /// thread's other events (the ring is handed back when `Rx` drops, before `run` goes on).
    events: EventTx,
    meter: &'a mut Meter,
    codec: ProtoCodec,
    t0: Instant,
    profiles: Vec<VideoProfile>,
    cur_profile: Option<u8>,
    pending: Vec<Pending>,
    /// Size of the first frame's profile, once video arrived.
    got_video: Option<(u32, u32)>,
    /// The connection verdict's measurement.
    check: netcheck::Window,
    v: bool,
}

impl Out<'_> {
    fn switch_profile(&mut self, idx: u8) {
        if self.cur_profile == Some(idx) {
            return;
        }
        if let Some(p) = self.profiles.get(idx as usize) {
            log!(self.v, "video profile {idx} {}x{}", p.width, p.height);
            if !self.pipe.configure(to_media(self.codec), &p.header) {
                log!(self.v, "decode queue full; video header dropped");
            }
        }
        self.cur_profile = Some(idx);
    }

    fn on_frame_event(&mut self, now_us: u64, ev: FrameEvent<'_>) {
        match ev {
            FrameEvent::Frame(f) => {
                self.check.frame(now_us);
                // As videoreceiver.c: the profile's codec header on every profile switch.
                self.switch_profile(f.adaptive_stream_index);
                if self.got_video.is_none() {
                    log!(
                        self.v,
                        "first frame assembled at {} ms after takion start (idr {:?}, {} B)",
                        now_us / 1000,
                        f.is_idr,
                        f.data.len()
                    );
                    let p = self.profiles.get(f.adaptive_stream_index as usize);
                    self.got_video = Some(p.map_or((0, 0), |p| (p.width, p.height)));
                }
                self.pipe.frame(f.data, f.frame_index, f.is_idr, self.t0 + Duration::from_micros(f.first_unit_us));
                let lat = now_us.saturating_sub(f.first_unit_us);
                let fec = f.recovered_by_fec as u64;
                self.meter.frame(fec, lat);
            }
            FrameEvent::CorruptFrame { from, to } => {
                self.meter.corrupt_frame();
                self.pending.push(Pending::Corrupt(from, to));
            }
            FrameEvent::RequestIdr => self.pending.push(Pending::RequestIdr),
        }
    }
}

/// Audio and haptics AV packets. Each gets its own [`AudioReceiver`]:
/// their frame indexes are independent sequences, and one
/// shared window would drop frames of the other. Haptics stays out of the loss accounting.
struct AvAudio {
    audio: AudioReceiver,
    haptics: AudioReceiver,
    haptics_stats: PacketStats,
    /// DualSense haptics audio turned into rumble: with DualSense on, the PS5's only rumble path.
    rumble: HapticsRumble,
    /// The pad's own actuators (DualSense on USB); takes the haptics frames instead of `rumble`.
    actuators: HapticsOut,
}

impl AvAudio {
    fn new(actuators: HapticsOut) -> Self {
        Self {
            audio: AudioReceiver::new(),
            haptics: AudioReceiver::new(),
            haptics_stats: PacketStats::new(),
            rumble: HapticsRumble::new(),
            actuators,
        }
    }

    /// One audio or haptics packet; returns a rumble to apply.
    fn push(&mut self, now_us: u64, h: &AvHeader, data: &[u8], stats: &mut PacketStats, sink: &mut dyn AudioSink) -> Option<Rumble> {
        let mut rumble = self.rumble.tick(now_us);
        if h.is_haptics {
            let (r, out) = (&mut self.rumble, &mut self.actuators);
            // Frames the actuators take never become rumble; a rumble already running ends by `tick`.
            let _ = self.haptics.push(h, data, &mut self.haptics_stats, &mut |f| {
                if !out.push(f.data) {
                    rumble = r.push(now_us, f.data).or(rumble);
                }
            });
        } else {
            let _ = self.audio.push(h, data, stats, &mut |f| sink.push(f.frame_index, f.data));
        }
        rumble
    }

    /// Any other packet: ends a rumble once haptics frames stop.
    fn tick(&mut self, now_us: u64) -> Option<Rumble> {
        self.rumble.tick(now_us)
    }
}

/// The stream socket's read timeout, set only when the current one would oversleep the wait
/// or is under half of it. A timeout is set to three quarters of the wait (whole
/// milliseconds), so a countdown to a deadline re-sets about once per factor of 4/3, not once
/// per ms, and a recv-paced loop mostly reuses it: one syscall per datagram (the recv)
/// instead of two. Waking early is harmless; the loop re-checks its timers. Oversleeping is
/// not, so the timeout never exceeds the wait (but for the floor).
#[derive(Default)]
struct ReadTimeout(Option<Duration>);

impl ReadTimeout {
    const FLOOR_US: u64 = 200;

    /// The timeout to set for a wait of `wait_us`, or None if the socket already has it.
    fn update(&mut self, wait_us: u64) -> Option<Duration> {
        let wait_us = wait_us.max(Self::FLOOR_US);
        if let Some(cur) = self.0 {
            let cur_us = cur.as_micros() as u64;
            if cur_us <= wait_us && cur_us * 2 >= wait_us {
                return None;
            }
        }
        let d = Duration::from_micros((wait_us * 3 / 4 / 1000 * 1000).max(Self::FLOOR_US));
        self.0 = Some(d);
        Some(d)
    }
}

/// The rx side: socket + everything AV packets touch. Doubles as the Takion sink.
struct Rx<'a> {
    sock: UdpSocket,
    now_us: u64,
    header_ready: bool,
    asm: FrameAssembler,
    audio: AvAudio,
    audio_sink: &'a mut dyn AudioSink,
    pstats: PacketStats,
    out: Out<'a>,
}

impl Rx<'_> {
    fn on_av(&mut self, h: &AvHeader, data: &[u8]) {
        self.out.meter.av_bytes(data.len() as u64);
        let now = self.now_us;
        let rumble = if h.is_video {
            self.audio.tick(now)
        } else {
            self.audio.push(now, h, data, &mut self.pstats, &mut *self.audio_sink)
        };
        if let Some(r) = rumble {
            self.out.events.push(SessionEvent::Rumble(r));
        }
        if !h.is_video {
            return;
        }
        if !self.header_ready {
            return;
        }
        let out = &mut self.out;
        self.asm.push(now, h, data, &mut self.pstats, &mut |ev| out.on_frame_event(now, ev));
    }

    fn asm_skipped_into_meter(&mut self) {
        self.out.meter.stream_asm_skipped(self.asm.stats.frames_skipped_waiting_idr);
    }

    fn poll_assembler(&mut self, now: u64) {
        let out = &mut self.out;
        self.asm.poll(now, &mut |ev| out.on_frame_event(now, ev));
    }
}

impl TakionSink for Rx<'_> {
    fn transmit(&mut self, datagram: &[u8]) {
        self.out.meter.send(&self.sock, datagram);
    }

    fn event(&mut self, event: TakionEvent<'_>) {
        let out = &mut self.out;
        match event {
            TakionEvent::Connected => out.pending.push(Pending::Connected),
            TakionEvent::Disconnected(e) => out.pending.push(Pending::Disconnected(e)),
            TakionEvent::Data { data_type: DataType::Protobuf, data, .. } => out.pending.push(Pending::Data(data.to_vec())),
            TakionEvent::Data { data_type: DataType::Rumble, data, .. } => {
                if let Some(r) = Rumble::parse(data) {
                    out.events.push(SessionEvent::Rumble(r));
                }
            }
            TakionEvent::Data { data_type: DataType::TriggerEffects, data, .. } => {
                if let Some(t) = TriggerEffects::parse(data) {
                    out.events.push(SessionEvent::Triggers(t));
                }
            }
            TakionEvent::Data { .. } => {}
            TakionEvent::DataAck { seq_num } => out.meter.acked(seq_num, self.now_us),
            TakionEvent::Av { header, data } => self.on_av(&header, data),
        }
    }
}

/// One data message; its seq, or None if it went out but cannot be resent.
///
/// `Takion::send_data` transmits before it files the datagram for resend, so `Overflow` (the
/// resend buffer is full of unacknowledged data) means the datagram did go out. That is not
/// worth ending the stream for: it is counted, and a link that really is dead ends through
/// `LINK_SILENT_US` or the loss watch. Every other error ends the stream as before.
fn send(takion: &mut Takion<GkCrypt>, rx: &mut Rx<'_>, now: u64, m: &DataMessage) -> Result<Option<u32>, Fail> {
    let r = takion.send_data(now, m.chunk_flags, m.channel, &m.payload, rx);
    sent(r, rx.out.meter)
}

fn sent(r: Result<u32, TakionError>, meter: &mut Meter) -> Result<Option<u32>, Fail> {
    match r {
        Ok(seq) => Ok(Some(seq)),
        Err(TakionError::Overflow) => {
            meter.send_overflow();
            Ok(None)
        }
        Err(e) => Err(other(format!("takion send: {e}"))),
    }
}

/// Transmit-only Takion sink for the input thread.
struct SockSink {
    sock: UdpSocket,
    errors: Arc<SendErrors>,
}

impl TakionSink for SockSink {
    fn transmit(&mut self, datagram: &[u8]) {
        self.errors.send(&self.sock, datagram);
    }
    fn event(&mut self, _: TakionEvent<'_>) {}
}

/// Stops and joins the input thread on every exit from `stream`, early returns included.
struct InputGuard {
    stop: Arc<AtomicBool>,
    inner: Arc<Inner>,
    h: Option<JoinHandle<()>>,
}

impl Drop for InputGuard {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.inner.input_cv.notify_all();
        if let Some(h) = self.h.take() {
            let _ = h.join();
        }
    }
}

/// Input thread: polls the FeedbackSender, sleeping until its next wake or a new state. It sends
/// through `tx`, which shares only the local crypto with the receive thread's Takion.
fn spawn_input(
    tx: FeedbackTx<GkCrypt>,
    mut sink: SockSink,
    inner: Arc<Inner>,
    version: StateVersion,
    t0: Instant,
    stop: Arc<AtomicBool>,
) -> io::Result<JoinHandle<()>> {
    thread::Builder::new().name("rp-input".into()).spawn(move || {
        crate::qos::set_current(crate::qos::Qos::UserInteractive);
        let now = || t0.elapsed().as_micros() as u64;
        let mut fs = FeedbackSender::new(version, now());
        // The queue outlives streams: start from where the pad is now, not a replay of presses
        // made during connect or a reconnect.
        let latest = lock(&inner.controller).take_latest();
        if let Some(st) = latest {
            fs.set_state(&st, now());
        }
        loop {
            // Copy out under the lock, record outside it: one history event per edge, in order.
            let mut batch = lock(&inner.controller).take();
            while let Some(st) = batch.pop() {
                fs.set_state(&st, now());
            }
            let t = now();
            if fs.next_wake_us(t) <= t {
                for p in fs.poll(t) {
                    match p {
                        OutgoingFeedback::State { seq, .. } => tx.send_state(seq, p.payload(), &mut sink),
                        OutgoingFeedback::History { seq, event_count, .. } => {
                            tx.send_history(seq, event_count, p.payload(), &mut sink)
                        }
                    };
                }
            }
            let c = lock(&inner.controller);
            if stop.load(Ordering::Relaxed) || inner.stop.load(Ordering::Relaxed) {
                break;
            }
            if c.is_empty() {
                let t = now();
                let wait = fs.next_wake_us(t).saturating_sub(t).clamp(500, 200_000);
                let _ = inner.input_cv.wait_timeout(c, Duration::from_micros(wait));
            }
        }
    })
}

fn stream(
    cx: &mut Ctx<'_>,
    target: Target,
    rpcrypt: RpCrypt,
    session_id: String,
    level: Level,
    codec: ProtoCodec,
    ctrl_done: &AtomicBool,
) -> Result<(), Fail> {
    let cfg = cx.cfg;
    let v = cx.v;
    let Level { height, kbps: bitrate } = level;
    let width = cx.tuning.width.filter(|_| height == cfg.height).unwrap_or(height * 16 / 9);
    let fps = cfg.fps.max(1);
    if let Probe::Pending = cx.probe {
        let t = Instant::now();
        let (tag, rng) = (u32::from_le_bytes(random()?), u64::from_le_bytes(random()?));
        match probe::run(cfg.host, &cx.inner.stop, ctrl_done, tag, rng) {
            Outcome::Measured(r) => {
                log!(v, "senkusha: rtt {} us, mtu in {} out {}, pings {}/{}, {} ms", r.rtt_us, r.mtu_in, r.mtu_out, r.pings_ok, r.pings_sent, t.elapsed().as_millis());
                cx.probe = Probe::Measured(r);
            }
            Outcome::Failed(e) => {
                log!(v, "senkusha failed ({e}); using defaults");
                cx.probe = Probe::Failed;
            }
            Outcome::Aborted(e) => log!(v, "senkusha cut short ({e}); using defaults for this attempt"),
        }
        if cx.inner.stop.load(Ordering::Acquire) {
            return Err(Fail::Stopped);
        }
    }
    let probe = cx.probe.result();
    let net = probe.unwrap_or_else(SenkushaResult::fallback);
    // The launch spec takes mtu_in; BIG uses min(in, out).
    let path_mtu = net.mtu_in.min(net.mtu_out);
    let handshake_key: [u8; 16] = random()?;
    let ecdh = loop {
        if let Ok(e) = Ecdh::from_private_bytes(&random()?) {
            break e;
        }
    };
    let mut hs = StreamHandshake::new(HandshakeConfig {
        session_id,
        launch_spec: LaunchSpec {
            target,
            width,
            height,
            max_fps: fps,
            codec,
            bw_kbps_sent: bitrate,
            mtu: net.mtu_in,
            rtt_ms: (net.rtt_us / 1000).max(1) as u32,
        },
        handshake_key,
        ecdh,
        rpcrypt,
        enable_dualsense: true,
        verify_bang_sig: true,
    });

    let via_psn = cx.remote.is_some();
    let sock = match cx.remote.as_mut() {
        // Through PSN the stream runs on the socket the second hole was punched with.
        Some(r) => r.take_data().ok_or_else(|| other("no stream connection through PSN"))?,
        None => {
            let ip = cfg.host;
            let any: IpAddr = if ip.is_ipv6() { Ipv6Addr::UNSPECIFIED.into() } else { Ipv4Addr::UNSPECIFIED.into() };
            let sock = UdpSocket::bind((any, 0)).map_err(|e| other(format!("udp bind: {e}")))?;
            sock.connect((ip, session::STREAM_PORT)).map_err(|e| other(format!("udp connect: {e}")))?;
            sock
        }
    };
    if let Err(e) = rp_net::mark_stream_socket(&sock) {
        log!(v, "wifi priority not set: {e}");
    }
    // A VPN on the route is only worth turning off when the console is reachable without it:
    // through PSN, or on the same subnet as a Wi-Fi or Ethernet link. A tunnel back home is
    // the only way in, so it stays unnamed.
    let vpn = rp_net::tunnel_interface(&sock).filter(|_| via_psn || rp_net::on_physical_lan(cfg.host));
    if let Some(name) = &vpn {
        log!(v, "stream goes through VPN interface {name}");
    }
    let input_sock = sock.try_clone().map_err(|e| other(format!("udp clone: {e}")))?;
    let tag: [u8; 4] = random()?;
    let takion_version = stream::takion_version(target);
    // Owned by this (receive) thread; the input thread gets a `feedback_tx` handle.
    let mut takion: Takion<GkCrypt> = Takion::new(TakionConfig::new(u32::from_le_bytes(tag) | 1, takion_version as u8))
        .map_err(|e| other(format!("takion: {e}")))?;
    let feedback_version = if target.is_ps5() || takion_version > 9 { StateVersion::V12 } else { StateVersion::V9 };

    let t0 = Instant::now();
    let inner = cx.inner.clone();
    let pipe = cx.pipe;
    let deadline_us = cx.tuning.deadline_us.unwrap_or(2 * SECOND_US / fps as u64);
    cx.meter.stream_started();
    let mut rx = Rx {
        sock,
        now_us: 0,
        header_ready: false,
        asm: FrameAssembler::new(FrameAssemblerConfig { codec: Some(codec), deadline_us, ..Default::default() }),
        audio: AvAudio::new(if cx.tuning.no_audio { HapticsOut::off() } else { HapticsOut::open(cx.inner.audio.clone()) }),
        audio_sink: &mut *cx.audio,
        pstats: PacketStats::new(),
        out: Out {
            pipe,
            events: inner.events.ring_tx(),
            meter: &mut cx.meter,
            codec,
            t0,
            profiles: vec![],
            cur_profile: None,
            pending: vec![],
            got_video: None,
            check: netcheck::Window::new(fps),
            v,
        },
    };
    let now = || t0.elapsed().as_micros() as u64;
    let at = |us: u64| t0 + Duration::from_micros(us);
    log!(v, "stream: {width}x{height}@{fps} {codec:?} {bitrate} kbps");
    takion.connect(now(), &mut rx);

    let hs_deadline = now() + HANDSHAKE_TIMEOUT_US;
    let mut connected = false;
    let mut video_deadline: Option<u64> = None;
    let mut cc: Option<CongestionControl> = None;
    let mut next_hb: Option<u64> = None;
    let mut next_stats = now() + STATS_US;
    let probe_rtt_ms = probe.map(|r| r.rtt_us as f32 / 1000.0);
    let mut next_report = now() + SECOND_US;
    let mut pacer = IdrPacer::default();
    let mut buf = [0u8; 2048];
    let mut ended_by_console = false;
    let mut mic_frames: Vec<[u8; 40]> = Vec::with_capacity(crate::MIC_QUEUE);
    let input_stop = Arc::new(AtomicBool::new(false));
    let mut input = InputGuard { stop: input_stop.clone(), inner: inner.clone(), h: None };
    let mut input_sock = Some(input_sock);
    let mut result: Result<(), Fail> = Ok(());
    // Loss watch from the stream connecting; the last time any datagram came in.
    let mut watch: Option<LossWatch> = None;
    let mut last_rx_us = 0;
    // The socket itself failed: nothing more can be sent on it.
    let mut sock_failed = false;
    let mut read_timeout = ReadTimeout::default();

    // Every exit sets `result` and breaks, never `?` or `return`: the teardown after the loop
    // must run, or the console keeps our session and answers the reconnect with Busy.
    // A full resend buffer is not an exit: see `send`.
    // TODO: move the loop body into a fn returning Result so `?` is safe again and this goes.
    // Labels and locals are hygienic in macro_rules!, so both are passed in.
    macro_rules! try_break {
        ($result:ident, $label:lifetime, $e:expr) => {
            match $e {
                Ok(v) => v,
                Err(e) => {
                    $result = Err(e);
                    break $label;
                }
            }
        };
    }
    'outer: loop {
        let t = now();
        rx.now_us = t;
        rx.out.events.flush();
        if ctrl_done.load(Ordering::Acquire) {
            result = Err(if connected {
                Fail::Err(SessionError::ConnectionLost)
            } else {
                other("ctrl ended during the stream handshake")
            });
            break;
        }
        if !connected && t >= hs_deadline {
            result = Err(Fail::Rejected(format!("stream handshake timed out (takion {:?})", takion.state())));
            break;
        }
        if rx.out.got_video.is_some() {
            video_deadline = None;
        }
        if video_deadline.is_some_and(|d| t >= d) {
            result = Err(Fail::NoVideo);
            break;
        }
        if inner.stop.load(Ordering::SeqCst) {
            if !connected {
                result = Err(Fail::Stopped);
            }
            log!(v, "stop requested; ending stream");
            break;
        }
        if cx.remote.is_none() && inner.picture_pending.load(Ordering::Relaxed) {
            log!(v, "picture change requested; restarting the stream");
            result = Err(Fail::NewPicture);
            break;
        }
        if takion.poll_timeout().is_some_and(|d| t >= d) {
            takion.handle_timeout(t, &mut rx);
        }
        rx.poll_assembler(t);
        if let Some(c) = cc.as_mut()
            && let Some(p) = c.poll(t, &mut rx.pstats)
        {
            let (lost, received) = (p.lost as u64, p.received as u64);
            rx.out.meter.packets(lost, received);
            takion.send_congestion(&p, &mut rx);
            if watch.as_mut().is_some_and(|w| w.feed(t, lost, received)) {
                result = Err(Fail::StepDown);
                break;
            }
        }
        if let Some(hb) = next_hb
            && t >= hb
        {
            // Without a seq the ack cannot be matched: no RTT sample from this one.
            if let Some(seq) = try_break!(result, 'outer, send(&mut takion, &mut rx, t, &stream::heartbeat())) {
                rx.out.meter.heartbeat_sent(seq, t);
            }
            next_hb = Some(hb + SECOND_US);
        }
        if connected {
            let sh = &pipe.shared;
            let needed = sh.sink_needs_idr.load(Ordering::Relaxed) || sh.gate.waiting();
            if pacer.poll(at(t), needed) {
                rx.out.pending.push(Pending::RequestIdr);
            }
            // Mic: drain what the app pushed, sealed here on the Takion thread. Closed, the
            // queue is empty (muting clears it, pushes are refused), so skip its lock.
            if inner.mic_open.load(Ordering::Relaxed) {
                mic_frames.extend(lock(&inner.mic_q).drain(..));
            }
            for f in mic_frames.drain(..) {
                if inner.mic_open.load(Ordering::Relaxed)
                    && let Some(p) = cx.packetizer.push(&f)
                {
                    takion.send_mic(p, &mut rx);
                }
            }
        }
        let (lost, received) = rx.out.meter.total_packets();
        if t >= next_stats
            && let Some((loss, jitter)) = rx.out.check.poll(t, lost, received)
        {
            // Senkusha's ping RTT; the heartbeat estimate includes the console's reply delay.
            let rtt = probe_rtt_ms.or(rx.out.meter.rtt_ms());
            let link = Link::from_u8(inner.link.load(Ordering::Relaxed));
            let mut c = netcheck::verdict(rtt, path_mtu, loss, jitter, link);
            if vpn.is_some() {
                c = c.through_vpn();
            }
            log!(v, "netcheck: {:?} {:?} rtt {:?} ms loss {:.2}% jitter {:.2} ms: {}", c.grade, c.fix, c.rtt_ms, c.loss_pct, c.jitter_ms, c.advice);
            rx.out.events.push(SessionEvent::NetCheck(c));
        }
        if t >= next_stats {
            rx.asm_skipped_into_meter();
            let s = rx.out.meter.stats(&pipe.shared, at(t));
            rx.out.events.push(SessionEvent::Stats(s));
            next_stats += STATS_US;
        }
        if t >= next_report {
            let a = rx.audio_sink.stats();
            log!(v, "{a}");
            let r = rx.out.meter.report(&pipe.shared, at(t), false, a);
            rx.out.events.push_report(r);
            next_report += SECOND_US;
        }

        // Sleep in recv until the earliest timer.
        let mut wake = [
            takion.poll_timeout(),
            rx.asm.next_deadline(),
            cc.as_ref().map(|c| c.next_timeout()),
            next_hb,
            video_deadline,
            Some(next_stats),
            (!connected).then_some(hs_deadline),
        ]
        .into_iter()
        .flatten()
        .min()
        .unwrap_or(t + 100_000);
        if connected && inner.mic_open.load(Ordering::Relaxed) {
            wake = wake.min(t + 5_000);
        }
        let wait = wake.saturating_sub(now()).clamp(ReadTimeout::FLOOR_US, 100_000);
        if let Some(d) = read_timeout.update(wait) {
            rx.out.meter.read_timeout_set();
            try_break!(result, 'outer, rx.sock.set_read_timeout(Some(d)).map_err(|e| other(e.to_string())));
        }
        let got = rx.sock.recv(&mut buf);
        match got {
            Ok(n) => {
                rx.now_us = now();
                last_rx_us = rx.now_us;
                takion.handle_datagram(rx.now_us, &mut buf[..n], &mut rx);
            }
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {
                let quiet = now().saturating_sub(last_rx_us);
                if connected && quiet > LINK_SILENT_US {
                    log!(v, "nothing from the console for {} ms; link lost", quiet / 1000);
                    result = Err(Fail::Err(SessionError::ConnectionLost));
                    break;
                }
            }
            Err(e) => {
                sock_failed = true;
                log!(v, "udp receive: {e}");
                result = Err(if connected { Fail::Err(SessionError::ConnectionLost) } else { other(format!("udp receive: {e}")) });
                break;
            }
        }

        // Act on what the datagram produced; set_crypt can add more (postponed AV).
        while !rx.out.pending.is_empty() {
            let t = now();
            for p in std::mem::take(&mut rx.out.pending) {
                match p {
                    Pending::Connected => {
                        log!(v, "takion connected; sending BIG");
                        let big = try_break!(result, 'outer, hs.start().map_err(|e| other(e.to_string())));
                        try_break!(
                            result,
                            'outer,
                            takion
                                .send_data_fragmented(t, path_mtu as usize, big.channel, &big.payload, &mut rx)
                                .map_err(|e| other(format!("send BIG: {e}")))
                        );
                        cc = Some(CongestionControl::new(t, PACKET_LOSS_MAX));
                    }
                    Pending::Disconnected(e) => {
                        let msg = format!("takion disconnected: {e}");
                        log!(v, "{msg}");
                        result = Err(if connected { Fail::Err(SessionError::ConnectionLost) } else { Fail::Rejected(msg) });
                        break 'outer;
                    }
                    Pending::Corrupt(from, to) => {
                        try_break!(result, 'outer, send(&mut takion, &mut rx, t, &stream::corrupt_frame(from as u32, to as u32)));
                    }
                    Pending::RequestIdr => {
                        rx.out.meter.idr_requested();
                        try_break!(result, 'outer, send(&mut takion, &mut rx, t, &stream::idr_request()));
                    }
                    Pending::Data(d) => {
                        let evs = match hs.handle_data(&d) {
                            Ok(evs) => evs,
                            Err(StreamError::RemoteDisconnect(reason)) => {
                                log!(v, "console disconnected the stream: {reason}");
                                ended_by_console = true;
                                result = Err(if connected {
                                    other(format!("the console ended the stream: {reason}"))
                                } else {
                                    Fail::Rejected(format!("console disconnected: {reason}"))
                                });
                                break 'outer;
                            }
                            Err(e) => {
                                result = Err(Fail::Rejected(e.to_string()));
                                break 'outer;
                            }
                        };
                        // Profiles first, so AV released by set_crypt can be assembled. The
                        // decoder is configured now, before the first frame, so its session is
                        // ready when the IDR arrives.
                        for ev in &evs {
                            if let StreamEvent::StreamInfo(si) = ev {
                                for (i, p) in si.video_profiles.iter().enumerate() {
                                    log!(v, "STREAMINFO profile {i}: {}x{} header {} B", p.width, p.height, p.header.len());
                                }
                                rx.out.profiles = si.video_profiles.clone();
                                rx.out.cur_profile = None;
                                rx.out.switch_profile(0);
                                rx.header_ready = true;
                                match rx.audio_sink.configure(&si.audio_header) {
                                    Ok(f) => log!(v, "STREAMINFO audio: {f:?}"),
                                    Err(e) => eprintln!("rp-core: audio configure failed, continuing without sound: {e}"),
                                }
                            }
                        }
                        for ev in evs {
                            match ev {
                                StreamEvent::Send(m) => {
                                    try_break!(result, 'outer, send(&mut takion, &mut rx, t, &m));
                                }
                                StreamEvent::CryptReady { local, remote } => {
                                    log!(v, "BANG accepted; crypto installed");
                                    takion.set_crypt(*local, *remote, &mut rx);
                                }
                                StreamEvent::StreamInfo(_) => {}
                                StreamEvent::Connected => {
                                    log!(v, "stream connected at {} ms after takion start", t / 1000);
                                    connected = true;
                                    // Only with a lower level to go to, and a login that restarts unattended.
                                    if !cx.passcode_login && cx.remote.is_none() && resilience::lower(level).is_some() {
                                        watch = Some(LossWatch::new(t));
                                    }
                                    pipe.shared.mark_connected(at(t));
                                    next_hb = Some(t + SECOND_US);
                                    // Ask for an IDR now instead of waiting ~1.5 s for the first.
                                    if pacer.connected(at(t)) {
                                        rx.out.meter.idr_requested();
                                        try_break!(result, 'outer, send(&mut takion, &mut rx, t, &stream::idr_request()));
                                    }
                                    if height > 1080 {
                                        video_deadline = Some(t + NO_VIDEO_US);
                                    } else if cx.streaming_at.is_none() {
                                        cx.streaming_at = Some(Instant::now());
                                        let (w, h) = rx.out.profiles.first().map_or((width, height), |p| (p.width, p.height));
                                        rx.out.events.push(SessionEvent::Streaming { width: w, height: h, codec: to_public(codec), hdr: codec == ProtoCodec::H265Hdr });
                                    }
                                    if let Some(s) = input_sock.take() {
                                        // Controller feedback; without it the stream still plays.
                                        let sink = SockSink { sock: s, errors: rx.out.meter.input_send_errors() };
                                        match spawn_input(takion.feedback_tx(), sink, inner.clone(), feedback_version, t0, input_stop.clone()) {
                                            Ok(h) => input.h = Some(h),
                                            Err(e) => log!(v, "input thread: {e}"),
                                        }
                                    }
                                }
                                // Heartbeats (3) are routine; log the rest.
                                StreamEvent::Other(m) if m.r#type == 3 => {}
                                StreamEvent::Other(m) => log!(v, "stream message type {}", m.r#type),
                            }
                        }
                    }
                }
            }
        }
        // Above 1080p: Streaming goes out with the first frame, so a silent fallback never shows the refused size.
        if let Some((w, h)) = rx.out.got_video
            && cx.streaming_at.is_none()
        {
            cx.streaming_at = Some(Instant::now());
            rx.out.events.push(SessionEvent::Streaming { width: w, height: h, codec: to_public(codec), hdr: codec == ProtoCodec::H265Hdr });
        }
    }

    drop(input);
    // Best effort even after a drop, so the console does not hold a stale session of ours and
    // answer the reconnect with "in use".
    if connected && !ended_by_console && !sock_failed {
        let t = now();
        let _ = send(&mut takion, &mut rx, t, &stream::disconnect());
        thread::sleep(Duration::from_millis(50));
    }
    takion.close();
    rx.asm_skipped_into_meter();
    result
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use super::*;

    #[test]
    fn a_full_resend_buffer_is_counted_not_fatal() {
        let mut m = Meter::default();
        assert!(matches!(sent(Ok(7), &mut m), Ok(Some(7))));
        assert!(matches!(sent(Err(TakionError::Overflow), &mut m), Ok(None)));
        assert_eq!(m.send_overflows, 1);
        // Anything else ends the stream with the same Fail as before.
        let e = sent(Err(TakionError::Disconnected), &mut m).unwrap_err();
        assert!(matches!(e, Fail::Err(SessionError::Other(ref s)) if s == &format!("takion send: {}", TakionError::Disconnected)));
        assert_eq!(m.send_overflows, 1);
    }

    #[test]
    fn send_errors_keep_the_count_and_the_latest_errno() {
        let e = SendErrors::default();
        assert_eq!((e.count.load(Ordering::Relaxed), e.last_errno()), (0, None));
        e.record(&io::Error::from_raw_os_error(55));
        e.record(&io::Error::from_raw_os_error(51));
        assert_eq!((e.count.load(Ordering::Relaxed), e.last_errno()), (2, Some(51)));
        // Not an OS error: counted, errno unknown.
        e.record(&io::Error::other("x"));
        assert_eq!((e.count.load(Ordering::Relaxed), e.last_errno()), (3, None));
    }

    #[test]
    fn read_timeout_never_oversleeps_and_is_set_rarely() {
        let us = Duration::from_micros;
        let mut rt = ReadTimeout::default();
        // First call always sets: three quarters of the wait in whole ms, never under the floor.
        assert_eq!(rt.update(200), Some(us(200)));
        assert_eq!(rt.update(300), None);
        assert_eq!(rt.update(100_000), Some(us(75_000)));
        // Within [wait / 2, wait]: reused.
        assert_eq!(rt.update(150_000), None);
        assert_eq!(rt.update(75_000), None);
        // Would oversleep: re-set.
        assert_eq!(rt.update(74_999), Some(us(56_000)));

        // A shrinking wait never leaves the timeout above it (floor aside).
        let mut rt = ReadTimeout::default();
        let mut cur = 0;
        for wait in (200..=100_000u64).rev() {
            if let Some(d) = rt.update(wait) {
                cur = d.as_micros() as u64;
            }
            assert!(cur <= wait, "timeout {cur} us oversleeps a {wait} us wait");
        }

        // A countdown from 100 ms in 1 ms steps re-sets O(log) times, not every ms.
        let mut rt = ReadTimeout::default();
        let sets = (200..=100_000u64).rev().step_by(1000).filter(|&w| rt.update(w).is_some()).count();
        assert!(sets <= 12, "{sets} sets over a 100 ms countdown");

        // A growing wait re-sets once it passes double the current timeout.
        let mut rt = ReadTimeout::default();
        assert_eq!(rt.update(10_000), Some(us(7_000)));
        assert_eq!(rt.update(14_000), None);
        assert_eq!(rt.update(14_001), Some(us(10_000)));
    }

    /// One audio or haptics packet: a single 120-byte unit, no FEC.
    fn pkt(frame_index: u16, haptics: bool, amp: i16) -> (AvHeader, Vec<u8>) {
        let h = AvHeader {
            frame_index,
            units_in_frame_total: 1,
            units_in_frame_fec: (120 << 8) | 1,
            codec: rp_proto::av::AUDIO_CODEC,
            is_haptics: haptics,
            ..Default::default()
        };
        let d = (0..30).flat_map(|_| [amp.to_le_bytes(), amp.to_le_bytes()].concat()).collect();
        (h, d)
    }

    #[test]
    fn audio_and_haptics_indexes_do_not_interfere() {
        let mut a = AvAudio::new(HapticsOut::off());
        let mut stats = PacketStats::new();
        let mut sink = rp_audio::NullAudioSink::new();
        let mut rumbles = vec![];
        // Audio far ahead of haptics, then haptics far ahead of audio: both streams get through.
        for i in 0..6u16 {
            let (h, d) = pkt(5000 + i, false, 0);
            rumbles.extend(a.push(i as u64 * 10_000, &h, &d, &mut stats, &mut sink));
            let (h, d) = pkt(10 + i, true, 8000);
            rumbles.extend(a.push(i as u64 * 10_000 + 5_000, &h, &d, &mut stats, &mut sink));
        }
        for i in 6..9u16 {
            let (h, d) = pkt(300 + i, true, 8000);
            rumbles.extend(a.push(i as u64 * 10_000, &h, &d, &mut stats, &mut sink));
            let (h, d) = pkt(5000 + i, false, 0);
            rumbles.extend(a.push(i as u64 * 10_000 + 5_000, &h, &d, &mut stats, &mut sink));
        }
        // Unconfigured, the null sink counts pushes as push_dropped: that still proves delivery.
        let st = sink.stats();
        assert_eq!(st.frames_in + st.push_dropped, 9, "every audio frame reached the sink");
        assert_eq!(rumbles.len(), 3, "9 haptics frames make 3 rumbles: {rumbles:?}");
        assert!(rumbles.iter().all(|r| r.left == 62 && r.right == 62), "{rumbles:?}");
    }

    // Ctrl login against a fake console on a local TCP socket.

    use rp_proto::ctrl::msg;
    use std::net::TcpListener;

    struct ChanSink(Mutex<mpsc::Sender<SessionEvent>>);

    impl crate::EventSink for ChanSink {
        fn on_event(&self, e: SessionEvent) {
            let _ = self.0.lock().unwrap().send(e);
        }
    }

    fn test_inner() -> (Arc<Inner>, Receiver<SessionEvent>) {
        let (tx, rx) = mpsc::channel();
        let q = crate::events::spawn(Arc::new(ChanSink(Mutex::new(tx))), None);
        let (cmd_tx, _) = mpsc::channel();
        let (mic, _) = crate::mic::MicState::new(false);
        let audio = rp_audio::NullAudioSink::new();
        (Arc::new(Inner::new(q, cmd_tx, mic, audio.control())), rx)
    }

    fn login_crypt() -> RpCrypt {
        RpCrypt::init_auth(Target::Ps5_1, &[3; 16], &[5; 16]).unwrap()
    }

    /// The console's end: its own counters, frames from `ctrl::encode_message`.
    struct FakeConsole {
        s: TcpStream,
        rp: RpCrypt,
        tx_ctr: u64,
        rx_ctr: u64,
        buf: Vec<u8>,
    }

    impl FakeConsole {
        fn send(&mut self, t: u16, p: &[u8]) {
            let f = ctrl::encode_message(&self.rp, &mut self.tx_ctr, t, p);
            self.s.write_all(&f).unwrap();
        }

        fn recv(&mut self) -> (u16, Vec<u8>) {
            let mut chunk = [0u8; 1024];
            loop {
                if self.buf.len() >= 8 {
                    let size = u32::from_be_bytes(self.buf[..4].try_into().unwrap()) as usize;
                    if self.buf.len() >= 8 + size {
                        let t = u16::from_be_bytes([self.buf[4], self.buf[5]]);
                        let mut p = self.buf[8..8 + size].to_vec();
                        self.buf.drain(..8 + size);
                        if size > 0 {
                            self.rp.decrypt(self.rx_ctr, &mut p);
                            self.rx_ctr += 1;
                        }
                        return (t, p);
                    }
                }
                let n = self.s.read(&mut chunk).expect("client message within 5 s");
                assert!(n > 0, "client closed the ctrl connection");
                self.buf.extend_from_slice(&chunk[..n]);
            }
        }

        fn recv_until(&mut self, t: u16) -> Vec<u8> {
            loop {
                let (mt, p) = self.recv();
                if mt == t {
                    return p;
                }
            }
        }

        fn session_id(&mut self) {
            let mut sid = vec![0x4a];
            sid.extend_from_slice(b"ABCDEFGHIJKLMNOPQRSTUVWXYZ0123");
            self.send(msg::SESSION_ID, &sid);
        }
    }

    type LoginResult = Result<(), String>;

    /// Starts `ctrl_login` on its own thread against a fake console that has answered the ctrl
    /// request with HTTP 200 and then asks for the passcode.
    fn login_with_passcode_request(inner: &Arc<Inner>, limits: LoginLimits) -> (FakeConsole, JoinHandle<LoginResult>) {
        let l = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = l.local_addr().unwrap();
        let i = inner.clone();
        let client = thread::spawn(move || {
            let cfg = CtrlConfig {
                target: Target::Ps5_1,
                host: "127.0.0.1".into(),
                regist_key: *b"12345678\0\0\0\0\0\0\0\0",
                did: session::make_did(&[9; 16]),
                codec: ProtoCodec::H265,
                enable_dualsense: true,
                enable_keyboard: false,
            };
            let mut ctrl = Ctrl::new(cfg, login_crypt());
            ctrl.connect_request().unwrap();
            let mut tcp = TcpStream::connect(addr).unwrap();
            match ctrl_login(&mut ctrl, &mut tcp, &i, false, limits) {
                Ok(true) if ctrl.session_id().is_some() => Ok(()),
                Ok(_) if ctrl.session_id().is_some() => Err("passcode asked but not reported".into()),
                Ok(_) => Err("no session id".into()),
                Err(Fail::Stopped) => Err("stopped".into()),
                Err(Fail::Passcode) => Err("passcode on restart".into()),
                Err(Fail::Err(e)) => Err(e.to_string()),
                Err(_) => Err("other failure".into()),
            }
        });
        let (s, _) = l.accept().unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        // The PS5 request consumed local counters 0..=4.
        let mut c = FakeConsole { s, rp: login_crypt(), tx_ctr: 0, rx_ctr: 5, buf: Vec::new() };
        c.s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n").unwrap();
        c.send(msg::LOGIN_PIN_REQ, &[]);
        (c, client)
    }

    fn next_passcode_event(rx: &Receiver<SessionEvent>) -> bool {
        loop {
            match rx.recv_timeout(Duration::from_secs(3)).expect("an event") {
                SessionEvent::PasscodeNeeded { wrong } => return wrong,
                SessionEvent::Ended { .. } => panic!("ended"),
                _ => {}
            }
        }
    }

    const LONG: LoginLimits = LoginLimits { session_id: Duration::from_millis(300), passcode: Duration::from_secs(10), ask_passcode: true };

    #[test]
    fn passcode_request_then_submit_starts_the_session() {
        let (inner, rx) = test_inner();
        let (mut console, client) = login_with_passcode_request(&inner, LONG);
        assert!(!next_passcode_event(&rx), "first request is not 'wrong'");
        // Longer than the session-id limit: that timeout must not run while the person types.
        thread::sleep(Duration::from_millis(600));
        console.send(msg::HEARTBEAT_REQ, &[]);
        console.recv_until(msg::HEARTBEAT_REP);
        assert!(inner.submit_passcode("12x4").is_err());
        inner.submit_passcode("0429").unwrap();
        assert_eq!(console.recv_until(msg::LOGIN_PIN_REP), b"0429");
        console.send(msg::LOGIN, &[0]);
        console.session_id();
        assert_eq!(client.join().unwrap(), Ok(()));
        assert!(inner.submit_passcode("0429").is_err(), "nothing pending after login");
    }

    #[test]
    fn wrong_passcode_asks_again_once() {
        let (inner, rx) = test_inner();
        let (mut console, client) = login_with_passcode_request(&inner, LONG);
        assert!(!next_passcode_event(&rx));
        inner.submit_passcode("1111").unwrap();
        assert_eq!(console.recv_until(msg::LOGIN_PIN_REP), b"1111");
        // The console re-asks on LOGIN = 1; a console may also repeat the request. One prompt only.
        console.send(msg::LOGIN, &[1]);
        console.send(msg::LOGIN_PIN_REQ, &[]);
        assert!(next_passcode_event(&rx), "second request says the last one was wrong");
        inner.submit_passcode("2222").unwrap();
        assert_eq!(console.recv_until(msg::LOGIN_PIN_REP), b"2222");
        console.send(msg::LOGIN, &[0]);
        console.session_id();
        assert_eq!(client.join().unwrap(), Ok(()));
        let extra: Vec<_> = rx.try_iter().filter(|e| matches!(e, SessionEvent::PasscodeNeeded { .. })).collect();
        assert!(extra.is_empty(), "{extra:?}");
    }

    #[test]
    fn stop_cancels_the_passcode_wait() {
        let (inner, rx) = test_inner();
        let (_console, client) = login_with_passcode_request(&inner, LONG);
        next_passcode_event(&rx);
        let t = Instant::now();
        inner.stop.store(true, Ordering::SeqCst);
        assert_eq!(client.join().unwrap(), Err("stopped".into()));
        assert!(t.elapsed() < Duration::from_secs(1), "{:?}", t.elapsed());
        assert!(inner.submit_passcode("1234").is_err());
    }

    #[test]
    fn passcode_request_on_a_reconnect_ends_at_once() {
        let (inner, rx) = test_inner();
        let limits = LoginLimits { ask_passcode: false, ..LONG };
        let (_console, client) = login_with_passcode_request(&inner, limits);
        let t = Instant::now();
        assert_eq!(client.join().unwrap(), Err("passcode on restart".into()));
        assert!(t.elapsed() < Duration::from_secs(2), "{:?}", t.elapsed());
        assert!(rx.try_iter().all(|e| !matches!(e, SessionEvent::PasscodeNeeded { .. })), "no prompt");
        assert!(inner.submit_passcode("1234").is_err());
    }

    #[test]
    fn passcode_wait_expires_with_a_plain_error() {
        let (inner, rx) = test_inner();
        let limits = LoginLimits { session_id: Duration::from_millis(100), passcode: Duration::from_millis(500), ask_passcode: true };
        let (_console, client) = login_with_passcode_request(&inner, limits);
        next_passcode_event(&rx);
        let t = Instant::now();
        let e = client.join().unwrap().unwrap_err();
        assert!(t.elapsed() >= Duration::from_millis(350), "{:?}", t.elapsed());
        assert!(e.contains("passcode") && !e.contains("PIN"), "{e}");
        assert!(inner.submit_passcode("1234").is_err(), "nothing pending after the wait ended");
    }
}
