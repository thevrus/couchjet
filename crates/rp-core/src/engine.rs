//! The session loop, moved from `rp stream`: wake if in standby -> session init -> ctrl (own
//! thread, heartbeats) -> Takion + stream handshake on one blocking UDP rx thread -> frame
//! assembly -> decode thread (pool) -> congestion reports -> clean DISCONNECT. Never logs key
//! material.

use crate::events::EventBatch;
use crate::idr::IdrPacer;
use crate::mic::MicCmd;
use crate::netcheck::{self, Link, NetCheck};
use crate::pipeline::{PipeStats, Pipeline};
use crate::stream::{End, Trip, Watchdog};
use probe::{Outcome, Probe};
use resilience::{Level, LossWatch};
use rp_proto::senkusha::SenkushaResult;
use crate::{Codec, Counters, CtrlCmd, Inner, Report, SessionConfig, SessionError, SessionEvent, SessionStats, Tuning};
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
use std::io::{self, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::mpsc::Receiver;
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
mod read_timeout;
mod probe;
mod resilience;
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

fn to_public(c: ProtoCodec) -> Codec {
    match c {
        ProtoCodec::H264 => Codec::H264,
        ProtoCodec::H265 | ProtoCodec::H265Hdr => Codec::H265,
    }
}

/// One stream's network facts, handed from the stream to the session [`Meter`] every 0.5 s and
/// once at the teardown. Network facts only: [`Meter::compose`] merges in the sink side.
struct NetSample {
    now_us: u64,
    /// The stream's last sample, taken by the teardown: it only folds the last counts in.
    stream_end: bool,
    /// Since the previous sample.
    net: Counters,
    /// The latest heartbeat round trip this stream measured.
    rtt_us: Option<u64>,
    /// This stream so far.
    idr_requests: u64,
    asm_skipped: u64,
    /// Data messages Takion sent but could not file for resend (see [`Takion::untracked`]).
    untracked: u64,
    /// Loss % and jitter ms when the netcheck window closed in this sample.
    netcheck: Option<(f32, f32)>,
}

/// One stream's network counters. Fed from the rx thread per packet and per frame; hands over
/// a [`NetSample`] and nothing else.
struct NetMeter {
    /// Since the last sample.
    net: Counters,
    /// Packets lost and received this stream, for the netcheck window.
    lost: u64,
    received: u64,
    idr_requests: u64,
    rtt_us: Option<u64>,
    /// The heartbeat waiting for its ack: seq, and when it went out (µs, session clock).
    hb_sent: Option<(u32, u64)>,
    /// The connection verdict's measurement.
    check: netcheck::Window,
}

impl NetMeter {
    fn new(fps: u32) -> Self {
        Self { net: Counters::default(), lost: 0, received: 0, idr_requests: 0, rtt_us: None, hb_sent: None, check: netcheck::Window::new(fps) }
    }

    /// A complete frame from the assembler at `now_us`: FEC-recovered units, first unit to complete.
    fn frame(&mut self, now_us: u64, fec: u64, latency_us: u64) {
        self.check.frame(now_us);
        self.net.frames += 1;
        self.net.fec += fec;
        self.net.latency_sum_us += latency_us;
    }

    fn corrupt_frame(&mut self) {
        self.net.corrupt += 1;
    }

    fn av_bytes(&mut self, n: u64) {
        self.net.av_bytes += n;
    }

    /// Packets lost and received, as reported to congestion control.
    fn packets(&mut self, lost: u64, received: u64) {
        self.net.lost += lost;
        self.net.received += received;
        self.lost += lost;
        self.received += received;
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

    /// The sample at `now_us`, with this stream's assembler skips and untracked sends. The
    /// netcheck window is polled on the 0.5 s samples only, not at the teardown.
    fn sample(&mut self, now_us: u64, stream_end: bool, asm_skipped: u64, untracked: u64) -> NetSample {
        let netcheck = if stream_end { None } else { self.check.poll(now_us, self.lost, self.received) };
        NetSample {
            now_us,
            stream_end,
            net: std::mem::take(&mut self.net),
            rtt_us: self.rtt_us,
            idr_requests: self.idr_requests,
            asm_skipped,
            untracked,
            netcheck,
        }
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
    c.lost += d.lost;
    c.received += d.received;
    c.av_bytes += d.av_bytes;
    c.latency_sum_us += d.latency_sum_us;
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
        SessionStats {
            rtt_ms: self.rtt_ms().unwrap_or(0.0),
            fps_net: c.frames as f32 / dt,
            fps_presented: shown as f32 / dt,
            fps_generated: d.frames_generated as f32 / dt,
            mbps: c.av_bytes as f32 * 8.0 / dt / 1e6,
            loss_pct: if pkts > 0 { c.lost as f32 * 100.0 / pkts as f32 } else { 0.0 },
            frames_dropped: p.drops() + sink.frames_dropped,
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
    /// Every event this stream pushes goes here, flushed to the event thread once per loop
    /// pass. `Rx` drops (and so flushes) before `run` pushes anything after the stream, so the
    /// sink sees the stream's events in order with the session thread's others.
    events: EventBatch,
    net: NetMeter,
    codec: ProtoCodec,
    /// The session clock's base, for frame arrival instants.
    base: Instant,
    /// When this stream's Takion started (µs, session clock).
    start_us: u64,
    profiles: Vec<VideoProfile>,
    cur_profile: Option<u8>,
    pending: Vec<Pending>,
    /// Size of the first frame's profile, once video arrived.
    got_video: Option<(u32, u32)>,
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
                // As videoreceiver.c: the profile's codec header on every profile switch.
                self.switch_profile(f.adaptive_stream_index);
                if self.got_video.is_none() {
                    log!(
                        self.v,
                        "first frame assembled at {} ms after takion start (idr {:?}, {} B)",
                        now_us.saturating_sub(self.start_us) / 1000,
                        f.is_idr,
                        f.data.len()
                    );
                    let p = self.profiles.get(f.adaptive_stream_index as usize);
                    self.got_video = Some(p.map_or((0, 0), |p| (p.width, p.height)));
                }
                self.pipe.frame(f.data, f.frame_index, f.is_idr, self.base + Duration::from_micros(f.first_unit_us));
                let lat = now_us.saturating_sub(f.first_unit_us);
                let fec = f.recovered_by_fec as u64;
                self.net.frame(now_us, fec, lat);
            }
            FrameEvent::CorruptFrame { from, to } => {
                self.net.corrupt_frame();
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

/// The rx side: socket + everything AV packets touch. Doubles as the Takion sink.
struct Rx<'a> {
    sock: UdpSocket,
    /// Failed sends on `sock`, counted for the session's report.
    send_errors: Arc<SendErrors>,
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
        self.out.net.av_bytes(data.len() as u64);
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

    /// This stream's network facts at `now_us`, with its assembler skips and the sends `takion`
    /// cannot resend.
    fn sample(&mut self, now_us: u64, stream_end: bool, takion: &Takion<GkCrypt>) -> NetSample {
        self.out.net.sample(now_us, stream_end, self.asm.stats.frames_skipped_waiting_idr, takion.untracked())
    }

    fn poll_assembler(&mut self, now: u64) {
        let out = &mut self.out;
        self.asm.poll(now, &mut |ev| out.on_frame_event(now, ev));
    }
}

impl TakionSink for Rx<'_> {
    fn transmit(&mut self, datagram: &[u8]) {
        self.send_errors.send(&self.sock, datagram);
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
            TakionEvent::DataAck { seq_num } => out.net.acked(seq_num, self.now_us),
            TakionEvent::Av { header, data } => self.on_av(&header, data),
        }
    }
}

/// One data message; its seq.
///
/// A full resend buffer is not an error: Takion sends the message once without filing it for
/// resend and counts it in [`Takion::untracked`]. A link that really is dead ends through
/// `LINK_SILENT_US` or the loss watch.
fn send(takion: &mut Takion<GkCrypt>, rx: &mut Rx<'_>, now: u64, m: &DataMessage) -> Result<u32, End> {
    takion.send_data(now, m.chunk_flags, m.channel, &m.payload, rx).map_err(|err| End::Send { what: "takion send", err })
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
        self.inner.pad.wake();
        if let Some(h) = self.h.take() {
            let _ = h.join();
        }
    }
}

/// The session clock: µs since `base` (`Ctx::base`). One `Instant::now()` and a subtraction,
/// so it is fine per packet.
fn us_since(base: Instant) -> u64 {
    base.elapsed().as_micros() as u64
}

/// Input thread: polls the FeedbackSender, sleeping until its next wake or a new state. It sends
/// through `tx`, which shares only the local crypto with the receive thread's Takion.
fn spawn_input(
    tx: FeedbackTx<GkCrypt>,
    mut sink: SockSink,
    inner: Arc<Inner>,
    version: StateVersion,
    base: Instant,
    stop: Arc<AtomicBool>,
) -> io::Result<JoinHandle<()>> {
    thread::Builder::new().name("rp-input".into()).spawn(move || {
        crate::qos::set_current(crate::qos::Qos::UserInteractive);
        let now = || us_since(base);
        let mut fs = FeedbackSender::new(version, now());
        // The queue outlives streams: start from where the pad is now, not a replay of presses
        // made during connect or a reconnect.
        let latest = inner.pad.take_latest();
        if let Some(st) = latest {
            fs.set_state(&st, now());
        }
        loop {
            // Copy out under the lock, record outside it: one history event per edge, in order.
            let mut batch = inner.pad.take();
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
            let stopped = || stop.load(Ordering::Relaxed) || inner.stop.load(Ordering::Relaxed);
            let timeout = || {
                let t = now();
                Duration::from_micros(fs.next_wake_us(t).saturating_sub(t).clamp(500, 200_000))
            };
            if !inner.pad.wait(stopped, timeout) {
                break;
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
    let hs = StreamHandshake::new(HandshakeConfig {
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
    let mut takion: Takion<GkCrypt> = match Takion::new(TakionConfig::new(u32::from_le_bytes(tag) | 1, takion_version as u8)) {
        Ok(t) => t,
        Err(e) => return End::Setup(format!("takion: {e}")).into_result(),
    };
    let feedback_version = if target.is_ps5() || takion_version > 9 { StateVersion::V12 } else { StateVersion::V9 };

    let base = cx.base;
    let now = || us_since(base);
    let start_us = now();
    let inner = cx.inner.clone();
    let pipe = cx.pipe;
    let deadline_us = cx.tuning.deadline_us.unwrap_or(2 * SECOND_US / fps as u64);
    cx.meter.stream_started();
    let mut rx = Rx {
        sock,
        send_errors: cx.meter.send_errors(),
        now_us: start_us,
        header_ready: false,
        asm: FrameAssembler::new(FrameAssemblerConfig { codec: Some(codec), deadline_us, ..Default::default() }),
        audio: AvAudio::new(if cx.tuning.no_audio { HapticsOut::off() } else { HapticsOut::open(cx.inner.audio.clone()) }),
        audio_sink: &mut *cx.audio,
        pstats: PacketStats::new(),
        out: Out {
            pipe,
            events: inner.events.batch(),
            net: NetMeter::new(fps),
            codec,
            base,
            start_us,
            profiles: vec![],
            cur_profile: None,
            pending: vec![],
            got_video: None,
            v,
        },
    };
    log!(v, "stream: {width}x{height}@{fps} {codec:?} {bitrate} kbps");
    takion.connect(now(), &mut rx);

    let watchdog = Watchdog::new(now(), HANDSHAKE_TIMEOUT_US, LINK_SILENT_US);
    let next_stats = now() + STATS_US;
    let input = InputGuard { stop: Arc::new(AtomicBool::new(false)), inner: inner.clone(), h: None };
    let mut s = StreamLoop {
        v,
        base,
        start_us,
        width,
        height,
        codec,
        path: PathFacts { probe_rtt_ms: probe.map(|r| r.rtt_us as f32 / 1000.0), mtu: path_mtu, through_vpn: vpn.is_some(), link: Link::Unknown },
        feedback_version,
        lan: cx.remote.is_none(),
        // Only with a lower level to go to, and a login that restarts unattended.
        step_down: !cx.passcode_login && cx.remote.is_none() && resilience::lower(level).is_some(),
        ctrl_done,
        inner,
        pipe,
        packetizer: &mut cx.packetizer,
        streaming_at: &mut cx.streaming_at,
        meter: &mut cx.meter,
        takion,
        hs,
        rx,
        cc: None,
        watchdog,
        next_hb: None,
        next_stats,
        pacer: IdrPacer::default(),
        watch: None,
        read_timeout: ReadTimeout::default(),
        buf: [0u8; 2048],
        mic_frames: Vec::with_capacity(crate::mic::MIC_QUEUE),
        input,
        input_sock: Some(input_sock),
    };
    let end = loop {
        if let Err(end) = s.pass() {
            break end;
        }
    };
    s.close(end)
}

/// The stream loop's state: [`StreamLoop::pass`] is one turn of the loop and returns how the
/// stream ended, if it did; [`StreamLoop::close`] is the teardown that every end goes through.
struct StreamLoop<'a> {
    v: bool,
    /// The session clock's base.
    base: Instant,
    /// When this stream's Takion started (µs, session clock).
    start_us: u64,
    width: u32,
    height: u32,
    codec: ProtoCodec,
    path: PathFacts,
    feedback_version: StateVersion,
    /// The stream runs on the LAN, not through PSN.
    lan: bool,
    /// A loss watch runs once connected.
    step_down: bool,
    ctrl_done: &'a AtomicBool,
    inner: Arc<Inner>,
    pipe: &'a Pipeline,
    packetizer: &'a mut MicPacketizer,
    streaming_at: &'a mut Option<Instant>,
    /// The session's meter: folds this stream's samples.
    meter: &'a mut Meter,
    takion: Takion<GkCrypt>,
    hs: StreamHandshake,
    rx: Rx<'a>,
    cc: Option<CongestionControl>,
    watchdog: Watchdog,
    next_hb: Option<u64>,
    /// The next 0.5 s sample.
    next_stats: u64,
    pacer: IdrPacer,
    /// Loss watch from the stream connecting.
    watch: Option<LossWatch>,
    read_timeout: ReadTimeout,
    buf: [u8; 2048],
    mic_frames: Vec<[u8; 40]>,
    input: InputGuard,
    input_sock: Option<UdpSocket>,
}

impl StreamLoop<'_> {
    /// One turn of the loop: halts and deadlines, timer work, the event flush, one `recv`, and
    /// the work the datagram produced. `Err` is how the stream ended; [`Self::close`] follows.
    fn pass(&mut self) -> Result<(), End> {
        let v = self.v;
        let base = self.base;
        let now = || us_since(base);
        let t = now();
        self.rx.now_us = t;
        if self.ctrl_done.load(Ordering::Acquire) {
            return Err(End::CtrlEnded { connected: self.watchdog.is_connected() });
        }
        if self.rx.out.got_video.is_some() {
            self.watchdog.video();
        }
        if let Some(trip) = self.watchdog.check(t) {
            return Err(self.tripped(trip));
        }
        if self.inner.stop.load(Ordering::SeqCst) {
            log!(v, "stop requested; ending stream");
            return Err(End::Stopped { connected: self.watchdog.is_connected() });
        }
        if self.lan && self.inner.picture.pending() {
            log!(v, "picture change requested; restarting the stream");
            return Err(End::NewPicture);
        }
        if self.takion.poll_timeout().is_some_and(|d| t >= d) {
            self.takion.handle_timeout(t, &mut self.rx);
        }
        self.rx.poll_assembler(t);
        if let Some(c) = self.cc.as_mut()
            && let Some(p) = c.poll(t, &mut self.rx.pstats)
        {
            let (lost, received) = (p.lost as u64, p.received as u64);
            self.rx.out.net.packets(lost, received);
            self.takion.send_congestion(&p, &mut self.rx);
            if self.watch.as_mut().is_some_and(|w| w.feed(t, lost, received)) {
                return Err(End::StepDown);
            }
        }
        if let Some(hb) = self.next_hb
            && t >= hb
        {
            let seq = send(&mut self.takion, &mut self.rx, t, &stream::heartbeat())?;
            self.rx.out.net.heartbeat_sent(seq, t);
            self.next_hb = Some(hb + SECOND_US);
        }
        if self.watchdog.is_connected() {
            if self.pacer.poll(t, self.pipe.needs_idr()) {
                self.rx.out.pending.push(Pending::RequestIdr);
            }
            // Mic: drain what the app pushed, sealed here on the Takion thread. Closed, the
            // queue is empty (muting clears it, pushes are refused), so skip its lock.
            self.inner.mic.drain_into(&mut self.mic_frames);
            for f in self.mic_frames.drain(..) {
                if self.inner.mic.is_open()
                    && let Some(p) = self.packetizer.push(&f)
                {
                    self.takion.send_mic(p, &mut self.rx);
                }
            }
        }
        if t >= self.next_stats {
            let s = self.rx.sample(t, false, &self.takion);
            self.on_sample(&s);
            self.next_stats += STATS_US;
        }

        // Sleep in recv until the earliest timer.
        let mut wake = [
            self.takion.poll_timeout(),
            self.rx.asm.next_deadline(),
            self.cc.as_ref().map(|c| c.next_timeout()),
            self.next_hb,
            self.watchdog.next_deadline(),
            Some(self.next_stats),
        ]
        .into_iter()
        .flatten()
        .min()
        .unwrap_or(t + 100_000);
        if self.watchdog.is_connected() && self.inner.mic.is_open() {
            wake = wake.min(t + 5_000);
        }
        // Everything pushed since the last pass goes out before the loop sleeps in recv.
        self.rx.out.events.flush();
        let wait = wake.saturating_sub(now()).clamp(ReadTimeout::FLOOR_US, 100_000);
        if let Some(d) = self.read_timeout.update(wait) {
            self.meter.read_timeout_set();
            self.rx.sock.set_read_timeout(Some(d)).map_err(|e| End::Shell(e.to_string()))?;
        }
        let got = self.rx.sock.recv(&mut self.buf);
        match got {
            Ok(n) => {
                self.rx.now_us = now();
                self.watchdog.datagram(self.rx.now_us);
                self.takion.handle_datagram(self.rx.now_us, &mut self.buf[..n], &mut self.rx);
            }
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {
                if let Some(trip) = self.watchdog.idle(now()) {
                    if let Trip::LinkSilent { quiet_us } = trip {
                        log!(v, "nothing from the console for {} ms; link lost", quiet_us / 1000);
                    }
                    return Err(self.tripped(trip));
                }
            }
            Err(e) => {
                log!(v, "udp receive: {e}");
                return Err(End::RecvFailed { msg: e.to_string(), connected: self.watchdog.is_connected() });
            }
        }

        // Act on what the datagram produced; set_crypt can add more (postponed AV).
        while !self.rx.out.pending.is_empty() {
            let t = now();
            for p in std::mem::take(&mut self.rx.out.pending) {
                match p {
                    Pending::Connected => {
                        log!(v, "takion connected; sending BIG");
                        let big = self.hs.start().map_err(End::BigBuild)?;
                        self.takion
                            .send_data_fragmented(t, self.path.mtu as usize, big.channel, &big.payload, &mut self.rx)
                            .map_err(|err| End::Send { what: "send BIG", err })?;
                        self.cc = Some(CongestionControl::new(t, PACKET_LOSS_MAX));
                    }
                    Pending::Disconnected(err) => {
                        log!(v, "takion disconnected: {err}");
                        return Err(End::TakionClosed { err, connected: self.watchdog.is_connected() });
                    }
                    Pending::Corrupt(from, to) => {
                        send(&mut self.takion, &mut self.rx, t, &stream::corrupt_frame(from as u32, to as u32))?;
                    }
                    Pending::RequestIdr => {
                        self.rx.out.net.idr_requested();
                        send(&mut self.takion, &mut self.rx, t, &stream::idr_request())?;
                    }
                    Pending::Data(d) => self.on_data(t, &d)?,
                }
            }
        }
        // Above 1080p: Streaming goes out with the first frame, so a silent fallback never shows the refused size.
        if let Some((w, h)) = self.rx.out.got_video
            && self.streaming_at.is_none()
        {
            *self.streaming_at = Some(Instant::now());
            self.rx.out.events.push(SessionEvent::Streaming { width: w, height: h, codec: to_public(self.codec), hdr: self.codec == ProtoCodec::H265Hdr });
        }
        Ok(())
    }

    /// One protobuf message from the console: the stream handshake's input.
    fn on_data(&mut self, t: u64, d: &[u8]) -> Result<(), End> {
        let v = self.v;
        let evs = match self.hs.handle_data(d) {
            Ok(evs) => evs,
            Err(StreamError::RemoteDisconnect(reason)) => {
                log!(v, "console disconnected the stream: {reason}");
                return Err(End::ConsoleClosed { reason, connected: self.watchdog.is_connected() });
            }
            Err(e) => return Err(End::Handshake(e)),
        };
        // Profiles first, so AV released by set_crypt can be assembled. The
        // decoder is configured now, before the first frame, so its session is
        // ready when the IDR arrives.
        for ev in &evs {
            if let StreamEvent::StreamInfo(si) = ev {
                for (i, p) in si.video_profiles.iter().enumerate() {
                    log!(v, "STREAMINFO profile {i}: {}x{} header {} B", p.width, p.height, p.header.len());
                }
                self.rx.out.profiles = si.video_profiles.clone();
                self.rx.out.cur_profile = None;
                self.rx.out.switch_profile(0);
                self.rx.header_ready = true;
                match self.rx.audio_sink.configure(&si.audio_header) {
                    Ok(f) => log!(v, "STREAMINFO audio: {f:?}"),
                    Err(e) => eprintln!("rp-core: audio configure failed, continuing without sound: {e}"),
                }
            }
        }
        for ev in evs {
            match ev {
                StreamEvent::Send(m) => {
                    send(&mut self.takion, &mut self.rx, t, &m)?;
                }
                StreamEvent::CryptReady { local, remote } => {
                    log!(v, "BANG accepted; crypto installed");
                    self.takion.set_crypt(*local, *remote, &mut self.rx);
                }
                StreamEvent::StreamInfo(_) => {}
                StreamEvent::Connected => self.on_connected(t)?,
                // Heartbeats (3) are routine; log the rest.
                StreamEvent::Other(m) if m.r#type == 3 => {}
                StreamEvent::Other(m) => log!(v, "stream message type {}", m.r#type),
            }
        }
        Ok(())
    }

    /// The stream handshake finished.
    fn on_connected(&mut self, t: u64) -> Result<(), End> {
        let v = self.v;
        log!(v, "stream connected at {} ms after takion start", t.saturating_sub(self.start_us) / 1000);
        self.watchdog.connected(t, (self.height > 1080).then_some(NO_VIDEO_US));
        if self.step_down {
            self.watch = Some(LossWatch::new(t));
        }
        self.pipe.mark_connected(self.base + Duration::from_micros(t));
        self.next_hb = Some(t + SECOND_US);
        // Ask for an IDR now instead of waiting ~1.5 s for the first.
        if self.pacer.connected(t) {
            self.rx.out.net.idr_requested();
            send(&mut self.takion, &mut self.rx, t, &stream::idr_request())?;
        }
        if self.height <= 1080 && self.streaming_at.is_none() {
            *self.streaming_at = Some(Instant::now());
            let (w, h) = self.rx.out.profiles.first().map_or((self.width, self.height), |p| (p.width, p.height));
            self.rx.out.events.push(SessionEvent::Streaming { width: w, height: h, codec: to_public(self.codec), hdr: self.codec == ProtoCodec::H265Hdr });
        }
        if let Some(s) = self.input_sock.take() {
            // Controller feedback; without it the stream still plays.
            let sink = SockSink { sock: s, errors: self.rx.send_errors.clone() };
            match spawn_input(self.takion.feedback_tx(), sink, self.inner.clone(), self.feedback_version, self.base, self.input.stop.clone()) {
                Ok(h) => self.input.h = Some(h),
                Err(e) => log!(v, "input thread: {e}"),
            }
        }
        Ok(())
    }

    /// A 0.5 s sample composed with the sink side, as the live adapter will, and queued in the
    /// order NetCheck, Stats, Report.
    fn on_sample(&mut self, s: &NetSample) {
        let v = self.v;
        self.path.link = Link::from_u8(self.inner.link.load(Ordering::Relaxed));
        let (pipe, audio) = (self.pipe, &*self.rx.audio_sink);
        let c = self.meter.compose(s, &self.path, || pipe.stats(), || audio.stats());
        let events = &mut self.rx.out.events;
        if let Some(c) = c.netcheck {
            log!(v, "netcheck: {:?} {:?} rtt {:?} ms loss {:.2}% jitter {:.2} ms: {}", c.grade, c.fix, c.rtt_ms, c.loss_pct, c.jitter_ms, c.advice);
            events.push(SessionEvent::NetCheck(c));
        }
        if let Some(st) = c.stats {
            events.push(SessionEvent::Stats(st));
        }
        if let Some(r) = c.report {
            log!(v, "{}", r.audio);
            events.push_report(r);
        }
    }

    fn tripped(&self, trip: Trip) -> End {
        match trip {
            Trip::HandshakeTimeout => End::HandshakeTimeout(self.takion.state()),
            Trip::NoVideo => End::NoVideo,
            Trip::LinkSilent { quiet_us } => End::LinkSilent { quiet_us },
        }
    }

    /// The teardown, on every end: stop the input thread, a best-effort DISCONNECT when one is
    /// owed (even after a drop, so the console does not hold a stale session of ours and answer
    /// the reconnect with "in use"), close Takion, count, flush.
    fn close(mut self, end: End) -> Result<(), Fail> {
        drop(self.input);
        if end.owes_disconnect(self.watchdog.is_connected()) {
            let t = us_since(self.base);
            let _ = send(&mut self.takion, &mut self.rx, t, &stream::disconnect());
            thread::sleep(Duration::from_millis(50));
        }
        self.takion.close();
        // The stream's last counts; a `stream_end` sample composes into nothing.
        let s = self.rx.sample(us_since(self.base), true, &self.takion);
        let (pipe, audio) = (self.pipe, &*self.rx.audio_sink);
        self.meter.compose(&s, &self.path, || pipe.stats(), || audio.stats());
        // Dropping `rx` would flush too; this makes the order before `run`'s next push explicit.
        self.rx.out.events.flush();
        end.into_result()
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
