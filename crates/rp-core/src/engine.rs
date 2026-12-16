//! The session loop, moved from `rp stream`: wake if in standby -> session init -> ctrl (own
//! thread, heartbeats) -> Takion + stream handshake on one blocking UDP rx thread -> frame
//! assembly -> decode thread (pool) -> congestion reports -> clean DISCONNECT. Never logs key
//! material.

use crate::mic::MicCmd;
use crate::netcheck::{self, Link, NetCheck};
use crate::pipeline::{PipeStats, Pipeline};
use crate::stream::io::NetSample;
use crate::stream::link::LinkConfig;
#[cfg(test)]
use crate::stream::link::LinkMeter;
use crate::stream::media_rx::MediaConfig;
#[cfg(test)]
use crate::stream::media_rx::NetMeter;
#[cfg(test)]
use crate::stream::STATS_US;
use crate::stream::{recording, End, Ended, Halt, Input, Step, Stream, StreamConfig};
use probe::{Outcome, Probe};
use resilience::Level;
use rp_proto::senkusha::SenkushaResult;
use crate::{Counters, CtrlCmd, Inner, Report, SessionConfig, SessionError, SessionEvent, SessionStats, Tuning};
use rp_audio::{AudioSink, AudioStats, HapticsOut};
use rp_media::{SinkStats, VideoSink};
use rp_proto::controller::StateVersion;
use rp_proto::ctrl::{self, Ctrl, CtrlConfig, CtrlEvent};
use rp_proto::discovery::{Console, Host, HostState};
use rp_proto::ecdh::Ecdh;
#[cfg(test)]
use rp_proto::gkcrypt::GkCrypt;
use rp_proto::mic::MicPacketizer;
use rp_proto::rpcrypt::RpCrypt;
use rp_proto::session::{self, InitResult};
use rp_proto::stream::{self, Codec as ProtoCodec, LaunchSpec};
#[cfg(test)]
use rp_proto::stream::StreamError;
#[cfg(test)]
use rp_proto::takion::{Takion, TakionConfig, TakionError};
use rp_proto::target::Target;
use std::io::{self, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const SECOND_US: u64 = 1_000_000;
/// Above 1080p: no video this long after the stream connected means restart at 1080p.
const NO_VIDEO_US: u64 = 3 * SECOND_US;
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

mod live_io;
pub(crate) mod policy;
pub(crate) mod remote;
mod read_timeout;
mod probe;
mod resilience;
use live_io::LiveIo;
use policy::{Next, Policy};
use read_timeout::ReadTimeout;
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
    /// A local failure no retry in this session can change: our own encoding or setup broke on
    /// the session's fixed inputs (OS resources such as fds can free up, so those stay `other`). Ends the session at once with [`SessionError::Other`], the same
    /// error the person saw before this kind existed; only the reconnect retries stop.
    Fatal(String),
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
            Fail::Rejected(e) | Fail::Fatal(e) => e.clone(),
            Fail::NoVideo => "no video within 3 s".into(),
            Fail::Stopped | Fail::StepDown | Fail::NewPicture | Fail::Passcode => "ended early".into(),
        }
    }
}

/// A failure the console or the network may not repeat: the reconnect budget may retry it.
fn other(s: impl Into<String>) -> Fail {
    Fail::Err(SessionError::Other(s.into()))
}

/// A failure no retry in this session can change; see [`Fail::Fatal`].
fn fatal(s: impl Into<String>) -> Fail {
    Fail::Fatal(s.into())
}

fn random<const N: usize>() -> Result<[u8; N], Fail> {
    let mut b = [0u8; N];
    getrandom::fill(&mut b).map_err(|e| fatal(format!("random: {e}")))?;
    Ok(b)
}

fn to_media(c: ProtoCodec) -> rp_media::Codec {
    match c {
        ProtoCodec::H264 => rp_media::Codec::H264,
        ProtoCodec::H265 => rp_media::Codec::H265,
        ProtoCodec::H265Hdr => rp_media::Codec::H265Hdr,
    }
}

/// What the netcheck verdict needs besides the sample.
#[derive(Clone, Copy)]
struct PathFacts {
    /// Senkusha's ping RTT, when it measured one.
    probe_rtt_ms: Option<f32>,
    /// min(mtu_in, mtu_out).
    mtu: u32,
    through_vpn: bool,
    link: Link,
}

impl PathFacts {
    fn verdict(&self, heartbeat_rtt_ms: Option<f32>, loss_pct: f32, jitter_ms: f32) -> NetCheck {
        // Senkusha's ping RTT; the heartbeat estimate includes the console's reply delay.
        let c = netcheck::verdict(self.probe_rtt_ms.or(heartbeat_rtt_ms), self.mtu, loss_pct, jitter_ms, self.link);
        if self.through_vpn { c.through_vpn() } else { c }
    }
}

/// What one sample became, in emission order: NetCheck, Stats, Report.
#[derive(Default)]
struct Composed {
    netcheck: Option<NetCheck>,
    stats: Option<SessionStats>,
    report: Option<Report>,
}

fn add(c: &mut Counters, d: &Counters) {
    c.frames += d.frames;
    c.fec += d.fec;
    c.corrupt += d.corrupt;
    c.concealed += d.concealed;
    c.lost += d.lost;
    c.received += d.received;
    c.av_bytes += d.av_bytes;
    c.latency_sum_us += d.latency_sum_us;
}

/// The frames not shown since the session began, by cause, so the overlay can tell the network
/// from this device. Every counter that ends a frame's way to the screen lands in exactly one.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct DropSplit {
    /// Corrupt reports (incomplete, unrecoverable by FEC, or a frame-index gap), H.265 frames
    /// concealed because they predict from a lost picture, and frames the assembler skipped
    /// while waiting for an IDR after a loss.
    pub network: u64,
    /// Decoded frames replaced by a newer one before the display asked for a picture.
    pub late: u64,
    /// The pipeline's pool and IDR-gate drops, and the sink's other drops (waiting for an
    /// IDR, skipped by the decoder, no drawable in time).
    pub display: u64,
}

impl DropSplit {
    /// `total`: the session's network counters; `asm_skipped`: its assembler skips.
    pub(crate) fn of(total: &Counters, asm_skipped: u64, p: &PipeStats) -> Self {
        let sink = &p.sink;
        let late = sink.dropped_superseded;
        Self {
            network: total.corrupt + total.concealed + asm_skipped,
            late,
            // Whatever else the sink counts as dropped, so a new reason there still adds up.
            display: p.drops() + sink.frames_dropped.saturating_sub(late),
        }
    }

    pub(crate) fn total(&self) -> u64 {
        self.network + self.late + self.display
    }
}

/// The session's counters, kept across attempts. Folds each stream's [`NetSample`]s and
/// composes them with the sink side into `Stats`, `Report` and `NetCheck`.
#[derive(Default)]
struct Meter {
    half: Counters,
    sec: Counters,
    total: Counters,
    idr_requests: u64,
    /// `idr_requests` when the current stream started.
    idr_base: u64,
    asm_skipped: u64,
    /// `asm_skipped` when the current stream started.
    asm_base: u64,
    /// `set_read_timeout` calls on the stream socket (see [`ReadTimeout`]).
    timeout_sets: u64,
    /// Data messages that went out but found the resend buffer full: earlier streams' Takion
    /// counts, and the current one's (see [`Takion::untracked`]).
    send_overflows: u64,
    /// `send_overflows` when the current stream started.
    overflow_base: u64,
    /// Shared with the stream and the input thread, which send on the stream socket.
    send_errors: Arc<SendErrors>,
    /// The latest heartbeat round trip of any stream.
    rtt_us: Option<u64>,
    prev_half_sink: SinkStats,
    /// When the last stats sample and the last report were taken (µs, session clock).
    half_start_us: Option<u64>,
    sec_start_us: Option<u64>,
    /// The current stream's 0.5 s samples; every second one carries the 1 Hz report.
    samples: u64,
}

impl Meter {
    /// A new stream: its counts start from zero.
    fn stream_started(&mut self) {
        self.idr_base = self.idr_requests;
        self.asm_base = self.asm_skipped;
        self.overflow_base = self.send_overflows;
        self.samples = 0;
    }

    fn read_timeout_set(&mut self) {
        self.timeout_sets += 1;
    }

    /// Where the stream and the input thread count failed sends on the stream socket.
    fn send_errors(&self) -> Arc<SendErrors> {
        self.send_errors.clone()
    }

    /// `s` merged with the sink side; `pipe` and `audio` are read only for what is due. A
    /// `stream_end` sample only folds the stream's last counts in.
    fn compose(&mut self, s: &NetSample, path: &PathFacts, pipe: impl Fn() -> PipeStats, audio: impl FnOnce() -> AudioStats) -> Composed {
        for c in [&mut self.half, &mut self.sec, &mut self.total] {
            add(c, &s.net);
        }
        if s.rtt_us.is_some() {
            self.rtt_us = s.rtt_us;
        }
        self.idr_requests = self.idr_base + s.idr_requests;
        self.asm_skipped = self.asm_base + s.asm_skipped;
        self.send_overflows = self.overflow_base + s.untracked;
        if s.stream_end {
            return Composed::default();
        }
        let netcheck = s.netcheck.map(|(loss, jitter)| path.verdict(self.rtt_ms(), loss, jitter));
        let stats = Some(self.stats(&pipe(), s.now_us));
        self.samples += 1;
        let report = self.samples.is_multiple_of(2).then(|| self.report(&pipe(), s.now_us, false, audio()));
        Composed { netcheck, stats, report }
    }

    fn rtt_ms(&self) -> Option<f32> {
        self.rtt_us.map(|u| u as f32 / 1000.0)
    }

    /// ~2 Hz `SessionStats`.
    fn stats(&mut self, p: &PipeStats, now_us: u64) -> SessionStats {
        let dt = self.half_start_us.map_or(0.5, |t| Duration::from_micros(now_us.saturating_sub(t)).as_secs_f32()).max(1e-3);
        self.half_start_us = Some(now_us);
        let c = std::mem::take(&mut self.half);
        let sink = p.sink;
        let d = sink.since(&self.prev_half_sink);
        self.prev_half_sink = sink;
        let shown = if sink.frames_presented > 0 { d.frames_presented } else { d.frames_decoded };
        let pkts = c.lost + c.received;
        let drops = DropSplit::of(&self.total, self.asm_skipped, p);
        SessionStats {
            rtt_ms: self.rtt_ms().unwrap_or(0.0),
            fps_net: c.frames as f32 / dt,
            fps_presented: shown as f32 / dt,
            fps_generated: d.frames_generated as f32 / dt,
            mbps: c.av_bytes as f32 * 8.0 / dt / 1e6,
            loss_pct: if pkts > 0 { c.lost as f32 * 100.0 / pkts as f32 } else { 0.0 },
            frames_dropped: drops.total(),
            frames_lost_network: drops.network,
            frames_late: drops.late,
            frames_dropped_display: drops.display,
            assembly_ms: if c.frames > 0 { c.latency_sum_us as f32 / c.frames as f32 / 1000.0 } else { 0.0 },
            decode_ms: d.avg_decode_us() as f32 / 1000.0,
            glass_ms: d.avg_glass_us() as f32 / 1000.0,
            framegen_behind: sink.framegen_behind,
        }
    }

    fn report(&mut self, p: &PipeStats, now_us: u64, last: bool, audio: AudioStats) -> Report {
        let interval = self.sec_start_us.map_or(Duration::from_secs(1), |t| Duration::from_micros(now_us.saturating_sub(t)));
        self.sec_start_us = Some(now_us);
        Report {
            interval,
            net: std::mem::take(&mut self.sec),
            total: self.total,
            sink: p.sink,
            audio,
            dropped_late: 0,
            dropped_pool: p.dropped_pool,
            dropped_gated: p.dropped_gated,
            idr_requests: self.idr_requests,
            assembler_skipped_waiting_idr: self.asm_skipped,
            timeout_sets: self.timeout_sets,
            send_overflows: self.send_overflows,
            // Stamped by the event queue when the report enters it.
            events_dropped: 0,
            send_errors: self.send_errors.count.load(Ordering::Relaxed),
            last_send_errno: self.send_errors.last_errno(),
            first_presented_ms: p.first_presented_ms,
            first_decoded_ms: p.first_decoded_ms,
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

/// Everything an attempt needs that outlives it.
struct Ctx<'a> {
    cfg: &'a SessionConfig,
    tuning: &'a Tuning,
    inner: &'a Arc<Inner>,
    pipe: &'a Pipeline,
    /// The session clock: every stream's `now_us` is µs since this instant, the one the
    /// Pipeline counts from too.
    base: Instant,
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
    /// Streams recorded so far (`Tuning::record`).
    recorded: u32,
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
                base,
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
                recorded: 0,
                v: tuning.verbose,
            };
            let r = session(&mut cx);
            let Ctx { mut meter, audio, .. } = cx;
            pipe.finish();
            inner.events.push_report(meter.report(&pipe.stats(), us_since(base), true, audio.stats()));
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
        Err(Fail::Rejected(e) | Fail::Fatal(e)) => return Err(SessionError::Other(e)),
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
        if let Some(p) = cx.inner.picture.take() {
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
                if rp_net::discovery::probe(cfg.host, Duration::from_secs(1)).ok().flatten().is_some_and(|h| h.state == HostState::Standby) {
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
fn reach(cx: &Ctx<'_>) -> Result<Host, Fail> {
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
        let req = session::init_request(target, &host_str, &cx.cfg.regist_key).map_err(|e| fatal(e.to_string()))?;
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
    let rpcrypt = session::init_rpcrypt(target, &nonce, &cx.cfg.rp_key).map_err(|e| fatal(e.to_string()))?;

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
    inner.passcode.close();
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
                let typed = inner.passcode.take();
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
        match tcp.read_within(&mut chunk, LOGIN_POLL) {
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
                            inner.passcode.ask();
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
        let mut chunk = [0u8; 1024];
        loop {
            let stopping = done.load(Ordering::Acquire);
            for c in cmds.try_iter() {
                apply_cmd(&mut ctrl, c);
            }
            if !stopping {
                match tcp.read_within(&mut chunk, Duration::from_millis(20)) {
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
        let drain_until = Instant::now() + Duration::from_millis(300);
        while Instant::now() < drain_until {
            match tcp.read_within(&mut chunk, Duration::from_millis(50)) {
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
    if cx.remote.is_none() && cx.inner.picture.pending() {
        return Err(Fail::NewPicture);
    }
    let session_id = ctrl.session_id().ok_or_else(|| other("no session id"))?.to_string();
    if retry {
        // A new console session has never seen MIC_CONNECT.
        cx.inner.ctrl.send(cx.inner.mic.replay().into_iter().map(CtrlCmd::Mic));
    }
    let done = Arc::new(AtomicBool::new(false));
    let rx_cmds = cx.cmd_rx.take().unwrap_or_else(|| cx.inner.ctrl.reopen());
    let ctrl_thread = spawn_ctrl(ctrl, tcp, done.clone(), rx_cmds, cx.v).map_err(|e| other(format!("spawn: {e}")))?;
    let r = stream(cx, target, rpcrypt, session_id, level, codec, &done);
    done.store(true, Ordering::Release);
    cx.cmd_rx = ctrl_thread.join().ok();
    log!(cx.v, "ctrl closed");
    r
}

/// The session clock: µs since `base` (`Ctx::base`). One `Instant::now()` and a subtraction,
/// so it is fine per packet.
fn us_since(base: Instant) -> u64 {
    base.elapsed().as_micros() as u64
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
    let net = probe.unwrap_or_else(|| if cx.remote.is_some() { remote::unmeasured() } else { SenkushaResult::fallback() });
    // The launch spec takes mtu_in; BIG uses min(in, out).
    let path_mtu = net.mtu_in.min(net.mtu_out);
    let handshake_key: [u8; 16] = random()?;
    let ecdh = loop {
        if let Ok(e) = Ecdh::from_private_bytes(&random()?) {
            break e;
        }
    };
    let launch_spec = LaunchSpec {
        target,
        width,
        height,
        max_fps: fps,
        codec,
        bw_kbps_sent: bitrate,
        mtu: net.mtu_in,
        rtt_ms: (net.rtt_us / 1000).max(1) as u32,
    };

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
    let base = cx.base;
    let start_us = us_since(base);
    let deadline_us = cx.tuning.deadline_us.unwrap_or(2 * SECOND_US / fps as u64);
    // Owned by this (receive) thread; the input thread gets a `feedback_tx` handle.
    let mut s = match Stream::new(StreamConfig {
        link: LinkConfig {
            session_id,
            launch_spec,
            rpcrypt,
            handshake_key,
            ecdh,
            tag: u32::from_le_bytes(tag),
            takion_version: takion_version as u8,
            path_mtu: path_mtu as usize,
            verbose: v,
        },
        media: MediaConfig { codec, fps, deadline_us, start_us, verbose: v, drop_frame_every: cx.tuning.drop_frame_every, idr_wait_on_loss: cx.tuning.idr_wait_on_loss },
        no_video_us: (height > 1080).then_some(NO_VIDEO_US),
        // Only with a lower level to go to, and a login that restarts unattended.
        step_down: !cx.passcode_login && cx.remote.is_none() && resilience::lower(level).is_some(),
        asked: (width, height),
        input_version: if target.is_ps5() || takion_version > 9 { StateVersion::V12 } else { StateVersion::V9 },
    }) {
        Ok(s) => s,
        Err(end) => return end.into_result(),
    };
    if let Some(path) = &cx.tuning.record {
        cx.recorded += 1;
        let path = recording_path(path, cx.recorded);
        // Asked for explicitly, so a failure is said whatever the verbose flag; the stream goes on.
        let unix_ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
        match recording::Writer::create(&path, recording::RING_BYTES, unix_ms) {
            Ok(w) => {
                s.record(w);
                log!(v, "recording to {}", path.display());
            }
            Err(e) => eprintln!("recording: {}: {e}", path.display()),
        }
    }
    cx.meter.stream_started();
    let lan = cx.remote.is_none();
    let path = PathFacts { probe_rtt_ms: probe.map(|r| r.rtt_us as f32 / 1000.0), mtu: path_mtu, through_vpn: vpn.is_some(), link: Link::Unknown };
    let actuators = if cx.tuning.no_audio { HapticsOut::off() } else { HapticsOut::open(cx.inner.audio.clone()) };
    let mut io = LiveIo::new(
        live_io::Stream { sock: &sock, pipe: cx.pipe, base, path, inner: cx.inner.clone(), v },
        live_io::Session { audio: &mut *cx.audio, actuators, meter: &mut cx.meter, packetizer: &mut cx.packetizer, streaming_at: &mut cx.streaming_at },
        input_sock,
    );
    log!(v, "stream: {width}x{height}@{fps} {codec:?} {bitrate} kbps");
    let halts = Halts { ctrl_done, inner: cx.inner, lan };
    let ended = drive(&mut s, &mut io, &sock, halts, base);
    // The halts and the silence the driver saw, as the loop logged them.
    let line = match &ended.end {
        End::Stopped { .. } => Some("stop requested; ending stream".to_string()),
        End::NewPicture => Some("picture change requested; restarting the stream".to_string()),
        End::LinkSilent { quiet_us } => Some(format!("nothing from the console for {} ms; link lost", quiet_us / 1000)),
        _ => None,
    };
    if let Some(line) = line {
        log!(v, "{line}");
    }
    if ended.disconnect_sent {
        // Let the DISCONNECT leave before the console sees our next connect.
        thread::sleep(Duration::from_millis(50));
    }
    // Dropping `io` would flush too; this makes the order before `run`'s next push explicit.
    io.flush();
    ended.end.into_result()
}

/// The `n`-th stream's recording: `path` itself for the first, `<stem>-<n>.<ext>` after.
fn recording_path(path: &std::path::Path, n: u32) -> std::path::PathBuf {
    if n <= 1 {
        return path.to_path_buf();
    }
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let name = match path.extension() {
        Some(ext) => format!("{stem}-{n}.{}", ext.to_string_lossy()),
        None => format!("{stem}-{n}"),
    };
    path.with_file_name(name)
}

/// Where the driver learns that the world outside wants the stream to end.
struct Halts<'a> {
    ctrl_done: &'a AtomicBool,
    inner: &'a Inner,
    /// The stream runs on the LAN, not through PSN: only there does a picture change restart it.
    lan: bool,
}

impl Halts<'_> {
    /// In the order the stream ranks them: ctrl ended, stop, picture change.
    fn pending(&self) -> Option<Halt> {
        if self.ctrl_done.load(Ordering::Acquire) {
            Some(Halt::CtrlEnded)
        } else if self.inner.stop.load(Ordering::SeqCst) {
            Some(Halt::Stop)
        } else if self.lan && self.inner.picture.pending() {
            Some(Halt::NewPicture)
        } else {
            None
        }
    }
}

/// The IO shell around [`Stream::step`]: the clock, the halts, the per-pass event flush, the
/// read timeout and `recv`. Each pass is a Tick (or the halt that preempts it), then at most
/// one datagram. Its own failures go into the stream as halts, so every end comes out of a step.
fn drive(s: &mut Stream, io: &mut LiveIo<'_>, sock: &UdpSocket, halts: Halts<'_>, base: Instant) -> Ended {
    let now = || us_since(base);
    let mut read_timeout = ReadTimeout::default();
    let mut buf = [0u8; 2048];
    let mut idle = false;
    s.start(now(), io);
    loop {
        let input = halts.pending().map_or(Input::Tick { idle }, Input::Halt);
        let wake = match s.step(now(), input, io) {
            Step::Wake(w) => w,
            Step::Ended(e) => return e,
        };
        // Everything pushed since the last pass goes out before the loop sleeps in recv.
        io.flush();
        let wait = wake.saturating_sub(now()).clamp(ReadTimeout::FLOOR_US, 100_000);
        if let Some(d) = read_timeout.update(wait) {
            io.read_timeout_set();
            if let Err(e) = sock.set_read_timeout(Some(d))
                && let Step::Ended(e) = s.step(now(), Input::Halt(Halt::Shell(e.to_string())), io)
            {
                return e;
            }
        }
        let step = match sock.recv(&mut buf) {
            Ok(n) => {
                idle = false;
                s.step(now(), Input::Datagram(&mut buf[..n]), io)
            }
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {
                idle = true;
                continue;
            }
            Err(e) => {
                log!(io.verbose(), "udp receive: {e}");
                s.step(now(), Input::Halt(Halt::RecvFailed(e.to_string())), io)
            }
        };
        if let Step::Ended(e) = step {
            return e;
        }
    }
}

impl End {
    /// The attempt's result. The one place a stream's end becomes a [`Fail`].
    fn into_result(self) -> Result<(), Fail> {
        let lost = || Fail::Err(SessionError::ConnectionLost);
        Err(match self {
            End::Stopped { connected: true } => return Ok(()),
            End::Stopped { connected: false } => Fail::Stopped,
            End::NewPicture => Fail::NewPicture,
            End::StepDown => Fail::StepDown,
            End::NoVideo => Fail::NoVideo,
            End::HandshakeTimeout(state) => Fail::Rejected(format!("stream handshake timed out (takion {state:?})")),
            End::CtrlEnded { connected: true }
            | End::LinkSilent { .. }
            | End::TakionClosed { connected: true, .. }
            | End::RecvFailed { connected: true, .. } => lost(),
            End::CtrlEnded { connected: false } => other("ctrl ended during the stream handshake"),
            End::TakionClosed { err, connected: false } => Fail::Rejected(format!("takion disconnected: {err}")),
            End::ConsoleClosed { reason, connected: true } => other(format!("the console ended the stream: {reason}")),
            End::ConsoleClosed { reason, connected: false } => Fail::Rejected(format!("console disconnected: {reason}")),
            End::Handshake(e) => Fail::Rejected(e.to_string()),
            End::BigBuild(e) => fatal(e.to_string()),
            End::Send { what, err } => other(format!("{what}: {err}")),
            End::RecvFailed { msg, connected: false } => other(format!("udp receive: {msg}")),
            End::Shell(msg) => other(msg),
            End::Setup(msg) => fatal(msg),
        })
    }
}

#[cfg(test)]
mod tests;
