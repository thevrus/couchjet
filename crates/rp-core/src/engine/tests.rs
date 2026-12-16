use std::sync::{Mutex, mpsc};
use std::io::Read;
use super::*;
use rp_proto::ctrl::CtrlConfig;
use std::io::Write;
use std::net::{Ipv4Addr, TcpStream};

/// A `Fail` as text, so the table below can compare it.
fn shown(r: Result<(), Fail>) -> String {
    match r {
        Ok(()) => "Ok".into(),
        Err(Fail::Rejected(s)) => format!("Rejected({s})"),
        Err(Fail::NoVideo) => "NoVideo".into(),
        Err(Fail::Stopped) => "Stopped".into(),
        Err(Fail::StepDown) => "StepDown".into(),
        Err(Fail::NewPicture) => "NewPicture".into(),
        Err(Fail::Passcode) => "Passcode".into(),
        Err(Fail::Fatal(s)) => format!("fatal({s})"),
        Err(Fail::Err(SessionError::ConnectionLost)) => "ConnectionLost".into(),
        Err(Fail::Err(SessionError::Other(s))) => format!("other({s})"),
        Err(Fail::Err(e)) => format!("Err({e})"),
    }
}

/// Every way a stream ends, connected and not: the `Fail` each exit of the loop gave before
/// `End` existed (strings as that code built them), and whether the teardown sends a
/// DISCONNECT (`connected && !ended_by_console && !sock_failed`).
#[test]
fn every_end_maps_to_the_fail_and_disconnect_it_had_before() {
    let state = rp_proto::takion::TakionState::InitSent { tries: 2, deadline_us: 7 };
    let bad = TakionError::Disconnected;
    let rows: Vec<(End, bool, &str, bool)> = vec![
        (End::Stopped { connected: true }, true, "Ok", true),
        (End::Stopped { connected: false }, false, "Stopped", false),
        (End::NewPicture, true, "NewPicture", true),
        (End::NewPicture, false, "NewPicture", false),
        (End::StepDown, true, "StepDown", true),
        (End::NoVideo, true, "NoVideo", true),
        (End::HandshakeTimeout(state), false, "Rejected(stream handshake timed out (takion InitSent { tries: 2, deadline_us: 7 }))", false),
        (End::CtrlEnded { connected: true }, true, "ConnectionLost", true),
        (End::CtrlEnded { connected: false }, false, "other(ctrl ended during the stream handshake)", false),
        (End::LinkSilent { quiet_us: 3_000_001 }, true, "ConnectionLost", true),
        (End::TakionClosed { err: bad, connected: true }, true, "ConnectionLost", true),
        (End::TakionClosed { err: bad, connected: false }, false, "Rejected(takion disconnected: disconnected)", false),
        (End::ConsoleClosed { reason: "bye".into(), connected: true }, true, "other(the console ended the stream: bye)", false),
        (End::ConsoleClosed { reason: "bye".into(), connected: false }, false, "Rejected(console disconnected: bye)", false),
        (End::Handshake(StreamError::BadSignature), false, "Rejected(stream: BadSignature)", false),
        (End::Handshake(StreamError::Decode), true, "Rejected(stream: Decode)", true),
        (End::BigBuild(StreamError::LaunchSpecTooLong), false, "fatal(stream: LaunchSpecTooLong)", false),
        (End::Send { what: "send BIG", err: bad }, false, "other(send BIG: disconnected)", false),
        (End::Send { what: "takion send", err: TakionError::InvalidMac }, true, "other(takion send: MAC mismatch)", true),
        (End::Send { what: "takion send", err: bad }, false, "other(takion send: disconnected)", false),
        (End::RecvFailed { msg: "refused".into(), connected: true }, true, "ConnectionLost", false),
        (End::RecvFailed { msg: "refused".into(), connected: false }, false, "other(udp receive: refused)", false),
        (End::Shell("bad timeout".into()), true, "other(bad timeout)", true),
        (End::Shell("bad timeout".into()), false, "other(bad timeout)", false),
        (End::Setup("takion: invalid data".into()), false, "fatal(takion: invalid data)", false),
    ];
    for (end, connected, fail, disconnect) in rows {
        let row = format!("{end:?} connected={connected}");
        assert_eq!(end.owes_disconnect(connected), disconnect, "{row}");
        assert_eq!(shown(end.into_result()), fail, "{row}");
    }
}

/// What `fatal` marks hangs on the target alone, not on the nonce or tag. The target can come
/// from the console's version answer, but only as a known target, so a retry meets the same result.
#[test]
fn fatal_encoding_and_takion_failures_hang_on_the_target_alone() {
    for nonce in [[0u8; 16], [0x5a; 16], [0xff; 16]] {
        assert!(session::init_rpcrypt(Target::Ps4Unknown, &nonce, &[1; 16]).is_err());
        assert!(session::init_rpcrypt(Target::Ps5_1, &nonce, &[1; 16]).is_ok());
    }
    assert!(session::init_request(Target::Ps5Unknown, "10.0.0.2", &[0; 16]).is_err());
    for t in [Target::Ps4_8, Target::Ps4_9, Target::Ps4_10, Target::Ps5_1] {
        assert!(session::init_request(t, "10.0.0.2", &[0; 16]).is_ok(), "{t:?}");
        for tag in [1, 0xdead_beef] {
            assert!(Takion::<GkCrypt>::new(TakionConfig::new(tag, t.av_version())).is_ok(), "{t:?}");
        }
    }
}

const PATH: PathFacts = PathFacts { probe_rtt_ms: None, mtu: 1454, through_vpn: false, link: Link::Unknown };

fn no_pipe() -> PipeStats {
    PipeStats { sink: SinkStats::default(), dropped_pool: 0, dropped_gated: 0, first_presented_ms: None, first_decoded_ms: None }
}

/// A teardown sample: folds `net` and `untracked` in and composes nothing.
fn fold(m: &mut Meter, net: Counters, untracked: u64) {
    let s = NetSample { now_us: 0, stream_end: true, net, rtt_us: None, idr_requests: 0, asm_skipped: 0, untracked, netcheck: None };
    let c = m.compose(&s, &PATH, no_pipe, AudioStats::default);
    assert!(c.netcheck.is_none() && c.stats.is_none() && c.report.is_none());
}

#[test]
fn untracked_sends_add_up_across_streams() {
    let mut m = Meter::default();
    m.stream_started();
    fold(&mut m, Counters::default(), 2);
    fold(&mut m, Counters::default(), 3);
    m.stream_started();
    fold(&mut m, Counters::default(), 4);
    assert_eq!(m.send_overflows, 7);
}

/// Each counter that ends a frame's way to the screen lands in one cause only: powers of two
/// make any double count or miss show in the sums.
#[test]
fn each_drop_counter_maps_to_one_cause() {
    let net = Counters { corrupt: 1, concealed: 2, ..Default::default() };
    let sink = SinkStats {
        dropped_superseded: 8,
        dropped_waiting_idr: 16,
        dropped_by_decoder: 32,
        dropped_no_drawable: 64,
        frames_dropped: 8 + 16 + 32 + 64,
        // Counted apart by the sink, never as drops.
        skipped_hidden: 1 << 20,
        framegen_left_out: 1 << 21,
        ..Default::default()
    };
    let p = PipeStats { sink, dropped_pool: 128, dropped_gated: 256, ..no_pipe() };
    let d = DropSplit::of(&net, 4, &p);
    assert_eq!(d, DropSplit { network: 1 + 2 + 4, late: 8, display: 16 + 32 + 64 + 128 + 256 });
    assert_eq!(d.total(), 511);
}

/// With no network loss the total is what `frames_dropped` was before the split: the pipeline's
/// drops plus the sink's.
#[test]
fn without_network_loss_the_total_is_the_old_frames_dropped() {
    let sink = SinkStats { dropped_superseded: 5, dropped_no_drawable: 3, frames_dropped: 8, ..Default::default() };
    let p = PipeStats { sink, dropped_pool: 2, dropped_gated: 1, ..no_pipe() };
    let d = DropSplit::of(&Counters::default(), 0, &p);
    assert_eq!((d.network, d.late, d.display), (0, 5, 6));
    assert_eq!(d.total(), p.drops() + sink.frames_dropped);
}

/// The stats carry the split since the session began, across a reconnect, and
/// `frames_dropped` stays their sum.
#[test]
fn stats_split_drops_across_streams_and_sum_to_frames_dropped() {
    let sample = |net, asm_skipped| NetSample { now_us: 0, stream_end: true, net, rtt_us: None, idr_requests: 0, asm_skipped, untracked: 0, netcheck: None };
    let mut m = Meter::default();
    m.stream_started();
    m.compose(&sample(Counters { corrupt: 2, concealed: 1, ..Default::default() }, 3), &PATH, no_pipe, AudioStats::default);
    m.stream_started();
    m.compose(&sample(Counters { corrupt: 1, ..Default::default() }, 4), &PATH, no_pipe, AudioStats::default);
    let sink = SinkStats { dropped_superseded: 6, dropped_no_drawable: 2, frames_dropped: 8, ..Default::default() };
    let s = m.stats(&PipeStats { sink, dropped_pool: 1, ..no_pipe() }, 1_000_000);
    assert_eq!((s.frames_lost_network, s.frames_late, s.frames_dropped_display), (2 + 1 + 3 + 1 + 4, 6, 3));
    assert_eq!(s.frames_dropped, s.frames_lost_network + s.frames_late + s.frames_dropped_display);
}

/// Stats and report intervals run on the session clock, so they stay right across a
/// reconnect and for the final report, which `run` takes after the last stream ended.
#[test]
fn meter_intervals_span_streams_on_the_session_clock() {
    let p = no_pipe();
    let a = AudioStats::default();
    let frames = |n| Counters { frames: n, ..Default::default() };
    let mut m = Meter::default();
    // First stream: the first report has no start yet, so it says 1 s.
    m.stream_started();
    assert_eq!(m.report(&p, 2_000_000, false, a).interval, Duration::from_secs(1));
    assert_eq!(m.report(&p, 3_000_000, false, a).interval, Duration::from_secs(1));
    fold(&mut m, frames(1), 0);
    assert_eq!(m.stats(&p, 3_000_000).fps_net, 2.0, "no sample yet: a 0.5 s window");
    // The link drops; the second stream comes up 4.5 s later.
    m.stream_started();
    fold(&mut m, frames(9), 0);
    assert_eq!(m.stats(&p, 7_500_000).fps_net, 2.0, "9 frames over the 4.5 s since the last sample");
    assert_eq!(m.report(&p, 7_500_000, false, a).interval, Duration::from_millis(4_500));
    // The final report, after the stream.
    assert_eq!(m.report(&p, 7_750_250, true, a).interval, Duration::from_micros(250_250));
}

/// The Meter before the split (58a1bce), verbatim but for its name and the two send helpers:
/// every counter bumped in place, with the netcheck window and both timers in the loop
/// ([`run_old`]). The reference for `the_split_meter_composes_what_the_old_one_did`.
#[derive(Default)]
struct OldMeter {
    half: Counters,
    sec: Counters,
    total: Counters,
    idr_requests: u64,
    asm_skipped: u64,
    asm_base: u64,
    timeout_sets: u64,
    send_overflows: u64,
    overflow_base: u64,
    send_errors: Arc<SendErrors>,
    rtt_us: Option<u64>,
    hb_sent: Option<(u32, u64)>,
    prev_half_sink: SinkStats,
    half_start_us: Option<u64>,
    sec_start_us: Option<u64>,
}

impl OldMeter {
    fn bump(&mut self, f: impl Fn(&mut Counters)) {
        f(&mut self.half);
        f(&mut self.sec);
        f(&mut self.total);
    }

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

    fn packets(&mut self, lost: u64, received: u64) {
        self.bump(|c| {
            c.lost += lost;
            c.received += received;
        });
    }

    fn total_packets(&self) -> (u64, u64) {
        (self.total.lost, self.total.received)
    }

    fn idr_requested(&mut self) {
        self.idr_requests += 1;
    }

    fn heartbeat_sent(&mut self, seq: u32, now_us: u64) {
        self.hb_sent = Some((seq, now_us));
    }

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

    fn stream_untracked(&mut self, n: u64) {
        self.send_overflows = self.overflow_base + n;
    }

    fn stream_started(&mut self) {
        self.asm_base = self.asm_skipped;
        self.overflow_base = self.send_overflows;
        self.hb_sent = None;
    }

    fn stream_asm_skipped(&mut self, n: u64) {
        self.asm_skipped = self.asm_base + n;
    }

    fn stats(&mut self, p: &PipeStats, now_us: u64) -> SessionStats {
        let dt = self.half_start_us.map_or(0.5, |t| Duration::from_micros(now_us.saturating_sub(t)).as_secs_f32()).max(1e-3);
        self.half_start_us = Some(now_us);
        let c = std::mem::take(&mut self.half);
        let sink = p.sink;
        let d = sink.since(&self.prev_half_sink);
        self.prev_half_sink = sink;
        let shown = if sink.frames_presented > 0 { d.frames_presented } else { d.frames_decoded };
        let pkts = c.lost + c.received;
        // The split postdates this reference; it is checked on its own below.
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
            events_dropped: 0,
            send_errors: self.send_errors.count.load(Ordering::Relaxed),
            last_send_errno: self.send_errors.last_errno(),
            first_presented_ms: p.first_presented_ms,
            first_decoded_ms: p.first_decoded_ms,
            last,
        }
    }
}

/// What a stream does between two loop passes.
#[derive(Clone, Copy)]
enum Ev {
    Frame { fec: u64, latency_us: u64 },
    Corrupt,
    Bytes(u64),
    Packets { lost: u64, received: u64 },
    Idr,
    Heartbeat(u32),
    Ack(u32),
    TimeoutSet,
    SendError(i32),
    /// The assembler's and Takion's running counts for this stream.
    AsmSkipped(u64),
    Untracked(u64),
}

#[derive(Clone, Copy)]
enum Step {
    Start(u64),
    Ev(u64, Ev),
    /// One loop pass at this time: the timers are checked.
    Pass(u64),
    /// The teardown.
    End(u64),
    /// `run`'s final report.
    Final(u64),
}

struct Lcg(u64);

impl Lcg {
    fn below(&mut self, n: u64) -> u64 {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % n
    }
}

/// Three streams of 7 to 9 s with gaps between, passes 1 µs to 40 ms apart (some exactly on a
/// 0.5 s tick), counts after the last pass of each stream, and no heartbeat ack in the second
/// stream, so its stats and netcheck carry the first stream's round trip.
fn script(seed: u64) -> Vec<Step> {
    let mut r = Lcg(seed);
    let mut out = vec![];
    let mut t = 2_000_000 + r.below(1_000_000);
    let mut seq = 0u32;
    for stream in 0..3 {
        let start = t;
        out.push(Step::Start(t));
        let end = t + 7_000_000 + r.below(2_000_000);
        let (mut asm, mut untracked) = (0, 0);
        while t < end {
            t = if r.below(20) == 0 { start + ((t - start) / STATS_US + 1) * STATS_US } else { t + 1 + r.below(40_000) };
            for _ in 0..r.below(6) {
                let ev = match r.below(12) {
                    0..=3 => Ev::Frame { fec: r.below(3), latency_us: r.below(20_000) },
                    4 => Ev::Corrupt,
                    5 | 6 => Ev::Bytes(1 + r.below(1500)),
                    7 => Ev::Packets { lost: r.below(4), received: r.below(200) },
                    8 => {
                        asm += r.below(2);
                        Ev::AsmSkipped(asm)
                    }
                    9 => match r.below(5) {
                        0 => {
                            untracked += 1;
                            Ev::Untracked(untracked)
                        }
                        1 => Ev::Idr,
                        2 => Ev::TimeoutSet,
                        3 => Ev::SendError(50 + r.below(10) as i32),
                        _ => {
                            seq += 1;
                            Ev::Heartbeat(seq)
                        }
                    },
                    _ if stream == 1 => Ev::Idr,
                    _ => Ev::Ack(seq.saturating_sub(r.below(2) as u32)),
                };
                out.push(Step::Ev(t, ev));
            }
            out.push(Step::Pass(t));
        }
        for ev in [Ev::Frame { fec: 1, latency_us: 7_000 }, Ev::Packets { lost: 2, received: 90 }, Ev::Idr, Ev::AsmSkipped(asm + 3), Ev::Untracked(untracked + 2)] {
            out.push(Step::Ev(t, ev));
        }
        out.push(Step::End(t + 50_000));
        t += 500_000 + r.below(4_000_000);
    }
    out.push(Step::Final(t));
    out
}

fn pipe_at(t: u64) -> PipeStats {
    let k = t / 7_000;
    let sink = SinkStats { frames_submitted: k, frames_decoded: k, frames_presented: k - k / 50, frames_dropped: k / 50, decode_errors: k / 900, ..Default::default() };
    PipeStats { sink, dropped_pool: k / 300, dropped_gated: k / 400, first_presented_ms: Some(812.5), first_decoded_ms: Some(790.25) }
}

fn audio_at(t: u64) -> AudioStats {
    AudioStats { frames_in: t / 20_000, frames_played: t / 20_100, underruns: t / 3_000_000, buffered_ms: (t % 40) as f32, target_ms: 30.0, ..Default::default() }
}

/// What a run emitted: every line as `"{pass time} {value:?}"`, and each report's pass time and
/// interval.
#[derive(Default)]
struct Run {
    lines: Vec<String>,
    reports: Vec<(u64, Duration)>,
}

impl Run {
    fn report(&mut self, t: u64, r: Report) {
        self.reports.push((t, r.interval));
        self.lines.push(format!("{t} {r:?}"));
    }
}

/// The loop at 58a1bce: the stats timer and the report timer started together, the netcheck
/// polled with the session's packet totals, the stream's counts pulled in on stats and at the
/// teardown.
fn run_old(steps: &[Step], path: &PathFacts) -> Run {
    let mut m = OldMeter::default();
    let mut out = Run::default();
    let (mut next_stats, mut next_report, mut window) = (0, 0, netcheck::Window::new(60));
    let (mut asm, mut untracked) = (0, 0);
    for &step in steps {
        match step {
            Step::Start(t) => {
                m.stream_started();
                (next_stats, next_report, window) = (t + STATS_US, t + SECOND_US, netcheck::Window::new(60));
                (asm, untracked) = (0, 0);
            }
            Step::Ev(t, ev) => match ev {
                Ev::Frame { fec, latency_us } => {
                    window.frame(t);
                    m.frame(fec, latency_us);
                }
                Ev::Corrupt => m.corrupt_frame(),
                Ev::Bytes(n) => m.av_bytes(n),
                Ev::Packets { lost, received } => m.packets(lost, received),
                Ev::Idr => m.idr_requested(),
                Ev::Heartbeat(seq) => m.heartbeat_sent(seq, t),
                Ev::Ack(seq) => m.acked(seq, t),
                Ev::TimeoutSet => m.read_timeout_set(),
                Ev::SendError(errno) => m.send_errors.record(&io::Error::from_raw_os_error(errno)),
                Ev::AsmSkipped(n) => asm = n,
                Ev::Untracked(n) => untracked = n,
            },
            Step::Pass(t) => {
                let (lost, received) = m.total_packets();
                if t >= next_stats
                    && let Some((loss, jitter)) = window.poll(t, lost, received)
                {
                    let rtt = path.probe_rtt_ms.or(m.rtt_ms());
                    let mut c = netcheck::verdict(rtt, path.mtu, loss, jitter, path.link);
                    if path.through_vpn {
                        c = c.through_vpn();
                    }
                    out.lines.push(format!("{t} {c:?}"));
                }
                if t >= next_stats {
                    m.stream_asm_skipped(asm);
                    m.stream_untracked(untracked);
                    out.lines.push(format!("{t} {:?}", m.stats(&pipe_at(t), t)));
                    next_stats += STATS_US;
                }
                if t >= next_report {
                    out.report(t, m.report(&pipe_at(t), t, false, audio_at(t)));
                    next_report += SECOND_US;
                }
            }
            Step::End(_) => {
                m.stream_asm_skipped(asm);
                m.stream_untracked(untracked);
            }
            Step::Final(t) => out.report(t, m.report(&pipe_at(t), t, true, audio_at(t))),
        }
    }
    out
}

/// The same steps through the split: per stream, a `NetMeter` (media) and a `LinkMeter`
/// (heartbeat round trip, IDR requests) make the samples the session `Meter` composes, as
/// `Stream` and `LiveIo::sample` do.
fn run_new(steps: &[Step], path: &PathFacts) -> Run {
    let mut m = Meter::default();
    let errors = m.send_errors();
    let mut out = Run::default();
    let (mut next_stats, mut net, mut link) = (0, NetMeter::new(60), LinkMeter::default());
    let (mut asm, mut untracked) = (0, 0);
    for &step in steps {
        match step {
            Step::Start(t) => {
                m.stream_started();
                (next_stats, net, link) = (t + STATS_US, NetMeter::new(60), LinkMeter::default());
                (asm, untracked) = (0, 0);
            }
            Step::Ev(t, ev) => match ev {
                Ev::Frame { fec, latency_us } => net.frame(t, fec, latency_us),
                Ev::Corrupt => net.corrupt_frame(),
                Ev::Bytes(n) => net.av_bytes(n),
                Ev::Packets { lost, received } => net.packets(lost, received),
                Ev::Idr => link.idr_requested(),
                Ev::Heartbeat(seq) => link.heartbeat_sent(seq, t),
                Ev::Ack(seq) => link.acked(seq, t),
                Ev::TimeoutSet => m.read_timeout_set(),
                Ev::SendError(errno) => errors.record(&io::Error::from_raw_os_error(errno)),
                Ev::AsmSkipped(n) => asm = n,
                Ev::Untracked(n) => untracked = n,
            },
            Step::Pass(t) => {
                if t >= next_stats {
                    let s = net.sample(t, false, asm, link.facts(untracked));
                    let c = m.compose(&s, path, || pipe_at(t), || audio_at(t));
                    out.lines.extend(c.netcheck.map(|c| format!("{t} {c:?}")));
                    out.lines.extend(c.stats.map(|s| format!("{t} {s:?}")));
                    if let Some(r) = c.report {
                        out.report(t, r);
                    }
                    next_stats += STATS_US;
                }
            }
            Step::End(t) => {
                let s = net.sample(t, true, asm, link.facts(untracked));
                let c = m.compose(&s, path, || pipe_at(t), || audio_at(t));
                assert!(c.netcheck.is_none() && c.stats.is_none() && c.report.is_none(), "a teardown sample composes nothing");
            }
            Step::Final(t) => out.report(t, m.report(&pipe_at(t), t, true, audio_at(t))),
        }
    }
    out
}

/// PR 3a's equivalence check: the same counter sequence through the Meter of 58a1bce and its
/// loop, and through `NetMeter` samples composed by the session `Meter`, gives the same
/// NetCheck, Stats and Report values (every field, by their `Debug` text), on the same passes
/// and in the same order. Passes here are never 0.5 s late, so both timers of the old loop
/// fire on the same pass: section 13's change 5 does not show.
#[test]
fn the_split_meter_composes_what_the_old_one_did() {
    let paths = [PATH, PathFacts { probe_rtt_ms: Some(4.25), mtu: 1240, through_vpn: true, link: Link::WiFi }, PathFacts { link: Link::Wired, ..PATH }];
    for seed in 1..=24 {
        let steps = script(seed);
        let path = &paths[seed as usize % paths.len()];
        let (old, new) = (run_old(&steps, path).lines, run_new(&steps, path).lines);
        let count = |v: &[String], what: &str| v.iter().filter(|l| l.contains(what)).count();
        assert_eq!(count(&old, "NetCheck"), 3, "seed {seed}: one netcheck per stream");
        assert!(count(&old, "Report {") >= 3 * 7, "seed {seed}: {} reports", count(&old, "Report {"));
        assert!(count(&old, "last: true") == 1);
        assert_eq!(old.len(), new.len(), "seed {seed}");
        for (i, (o, n)) in old.iter().zip(&new).enumerate() {
            assert_eq!(o, n, "seed {seed}, line {i}");
        }
    }
}

/// Section 13's change 5. One pass comes 2.3 s late, mid-stream, so both loops catch up over
/// the next passes. The old loop's report timer fires on the first catch-up passes; the split
/// puts the report on every second sample, so a report can come one pass later. The reports
/// differ only in which pass carries them: as many reports, the same total of their
/// intervals, and the same NetCheck and Stats lines.
#[test]
fn after_a_stall_the_report_rides_the_even_sample() {
    let mut moved = 0;
    for seed in 1..=24 {
        let mut steps = script(seed);
        // The first pass 4 s into the first stream comes 2.3 s late; everything after shifts.
        let Step::Start(start) = steps[0] else { panic!("a script starts with a stream") };
        let at = steps.iter().position(|s| matches!(*s, Step::Pass(t) if t >= start + 4_000_000)).unwrap();
        for s in &mut steps[at..] {
            let t = match s {
                Step::Start(t) | Step::Ev(t, _) | Step::Pass(t) | Step::End(t) | Step::Final(t) => t,
            };
            *t += 2_300_000;
        }
        let (old, new) = (run_old(&steps, &PATH), run_new(&steps, &PATH));
        assert_eq!(old.reports.len(), new.reports.len(), "seed {seed}: report count");
        let sum = |r: &[(u64, Duration)]| r.iter().map(|&(_, d)| d).sum::<Duration>();
        assert_eq!(sum(&old.reports), sum(&new.reports), "seed {seed}: total of report intervals");
        let not_reports = |r: &Run| r.lines.iter().filter(|l| !l.contains("Report {")).cloned().collect::<Vec<_>>();
        assert_eq!(not_reports(&old), not_reports(&new), "seed {seed}: NetCheck and Stats lines");
        let passes = |r: &Run| r.reports.iter().map(|&(t, _)| t).collect::<Vec<_>>();
        moved += usize::from(passes(&old) != passes(&new));
    }
    assert!(moved > 0, "a 2.3 s stall moves some report to a later pass");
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
    assert!(inner.passcode.submit("12x4").is_err());
    inner.passcode.submit("0429").unwrap();
    assert_eq!(console.recv_until(msg::LOGIN_PIN_REP), b"0429");
    console.send(msg::LOGIN, &[0]);
    console.session_id();
    assert_eq!(client.join().unwrap(), Ok(()));
    assert!(inner.passcode.submit("0429").is_err(), "nothing pending after login");
}

#[test]
fn wrong_passcode_asks_again_once() {
    let (inner, rx) = test_inner();
    let (mut console, client) = login_with_passcode_request(&inner, LONG);
    assert!(!next_passcode_event(&rx));
    inner.passcode.submit("1111").unwrap();
    assert_eq!(console.recv_until(msg::LOGIN_PIN_REP), b"1111");
    // The console re-asks on LOGIN = 1; a console may also repeat the request. One prompt only.
    console.send(msg::LOGIN, &[1]);
    console.send(msg::LOGIN_PIN_REQ, &[]);
    assert!(next_passcode_event(&rx), "second request says the last one was wrong");
    inner.passcode.submit("2222").unwrap();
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
    assert!(inner.passcode.submit("1234").is_err());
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
    assert!(inner.passcode.submit("1234").is_err());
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
    assert!(inner.passcode.submit("1234").is_err(), "nothing pending after the wait ended");
}
