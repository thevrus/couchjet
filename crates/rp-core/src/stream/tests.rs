use super::*;

mod watchdog {
    use super::*;

    const HS: u64 = 10_000_000;
    const SILENT: u64 = 3_000_000;
    const NO_VIDEO: u64 = 3_000_000;

    #[test]
    fn handshake_deadline_trips_only_before_connect() {
        let mut w = Watchdog::new(100, HS, SILENT);
        assert_eq!(w.next_deadline(), Some(100 + HS));
        assert_eq!(w.check(100 + HS - 1), None);
        assert_eq!(w.check(100 + HS), Some(Trip::HandshakeTimeout));
        w.connected(200, None);
        assert_eq!(w.check(100 + HS), None);
        assert_eq!(w.next_deadline(), None);
    }

    #[test]
    fn no_video_trips_at_its_deadline_unless_video_came() {
        let mut w = Watchdog::new(0, HS, SILENT);
        w.connected(1_000, Some(NO_VIDEO));
        assert_eq!(w.next_deadline(), Some(1_000 + NO_VIDEO));
        assert_eq!(w.check(1_000 + NO_VIDEO - 1), None);
        assert_eq!(w.check(1_000 + NO_VIDEO), Some(Trip::NoVideo));
        w.video();
        assert_eq!(w.check(1_000 + NO_VIDEO), None);
        assert_eq!(w.next_deadline(), None);
    }

    #[test]
    fn up_to_1080p_there_is_no_video_deadline() {
        let mut w = Watchdog::new(0, HS, SILENT);
        w.connected(1_000, None);
        assert_eq!(w.check(u64::MAX), None);
    }

    #[test]
    fn silence_trips_only_when_connected_and_strictly_past_the_limit() {
        let mut w = Watchdog::new(0, HS, SILENT);
        assert_eq!(w.idle(SILENT + 1), None, "not connected yet");
        w.datagram(500);
        w.connected(500, None);
        assert_eq!(w.idle(500 + SILENT), None);
        assert_eq!(w.idle(500 + SILENT + 1), Some(Trip::LinkSilent { quiet_us: SILENT + 1 }));
        w.datagram(500 + SILENT);
        assert_eq!(w.idle(500 + SILENT + 1), None);
    }

    /// A thread suspended past the limit with datagrams queued: `check` never judges silence,
    /// and the datagram read after the wake comes before any `idle` call.
    #[test]
    fn a_long_gap_is_not_silence_until_a_wait_times_out() {
        let mut w = Watchdog::new(0, HS, SILENT);
        w.datagram(10);
        w.connected(10, None);
        let woke = 60_000_000;
        assert_eq!(w.check(woke), None);
        w.datagram(woke);
        assert_eq!(w.idle(woke + 1_000), None);
    }

    /// The handshake deadline comes before no video, and silence is judged apart from both.
    #[test]
    fn precedence_handshake_before_no_video_and_silence_is_separate() {
        let mut w = Watchdog::new(0, HS, SILENT);
        assert_eq!(w.check(HS), Some(Trip::HandshakeTimeout));
        w.datagram(0);
        w.connected(0, Some(NO_VIDEO));
        // Quiet since connect and no frame: `check` reports no video, `idle` reports silence.
        let t = NO_VIDEO + 1;
        assert_eq!(w.check(t), Some(Trip::NoVideo));
        assert_eq!(w.idle(t), Some(Trip::LinkSilent { quiet_us: t }));
    }
}

// Stream through `step`, against `FakeConsole`, with scripted inputs and a recording `StreamIo`.

use super::fake_console::{config, FakeConsole, MTU};
use rp_proto::mic::MicPacketizer;

/// One `StreamIo` call, in order. Transmits are kept raw and named by the console when read.
#[derive(Debug)]
enum Call {
    Tx(Vec<u8>),
    Frame,
    Audio(u16),
    Configure,
    Event(String),
    Sample { end: bool, idr_requests: u64 },
    Connected(u64),
    Closing,
    Mic,
}

/// Records every call; scripts `needs_idr` and the mic.
#[derive(Default)]
struct ScriptIo {
    calls: Vec<Call>,
    needs_idr: bool,
    /// Frames the app pushed since the last poll, and whether the mic is open.
    mic_frames: usize,
    mic_open: bool,
    packetizer: Option<MicPacketizer>,
}

impl StreamIo for ScriptIo {
    fn transmit(&mut self, datagram: &[u8]) {
        self.calls.push(Call::Tx(datagram.to_vec()));
    }
    fn frame(&mut self, _: &rp_proto::frame::Frame<'_>) {
        self.calls.push(Call::Frame);
    }
    fn audio(&mut self, frame_index: u16, _: &[u8]) {
        self.calls.push(Call::Audio(frame_index));
    }
    fn configure(&mut self, _: io::Configure<'_>) {
        self.calls.push(Call::Configure);
    }
    fn event(&mut self, ev: SessionEvent) {
        self.calls.push(Call::Event(match ev {
            SessionEvent::Streaming { width, height, .. } => format!("Streaming {width}x{height}"),
            e => format!("{e:?}"),
        }));
    }
    fn sample(&mut self, s: &NetSample) {
        self.calls.push(Call::Sample { end: s.stream_end, idr_requests: s.idr_requests });
    }
    fn connected(&mut self, now_us: u64, _: InputTx) {
        self.calls.push(Call::Connected(now_us));
    }
    fn closing(&mut self) {
        self.calls.push(Call::Closing);
    }
    fn needs_idr(&self) -> bool {
        self.needs_idr
    }
    fn mic(&mut self, out: &mut Vec<MicPacket>) -> bool {
        self.calls.push(Call::Mic);
        let p = self.packetizer.get_or_insert_with(|| MicPacketizer::new(true));
        for _ in 0..std::mem::take(&mut self.mic_frames) {
            out.extend(p.push(&[0x11; 40]));
        }
        self.mic_open
    }
}

const SILENT: u64 = LINK_SILENT_US;
/// When the scripted handshake finishes.
const UP: u64 = 4_000;

fn stream_config(height: u32) -> StreamConfig {
    StreamConfig {
        link: config(MTU),
        media: MediaConfig { codec: ProtoCodec::H265, fps: 60, deadline_us: 33_000, start_us: 0, verbose: false, drop_frame_every: None, idr_wait_on_loss: false },
        // As the engine sets it: a no-video deadline above 1080p.
        no_video_us: (height > 1080).then_some(3 * SECOND_US),
        step_down: false,
        asked: (height * 16 / 9, height),
        input_version: StateVersion::V12,
    }
}

/// A started stream, the console it talks to, and what reached `io`.
struct Run {
    s: Stream,
    io: ScriptIo,
    console: FakeConsole,
}

impl Run {
    fn new(height: u32) -> Self {
        Self::with(stream_config(height))
    }

    fn with(cfg: StreamConfig) -> Self {
        let mut r = Self { s: Stream::new(cfg).unwrap(), io: ScriptIo::default(), console: FakeConsole::new() };
        r.s.start(0, &mut r.io);
        assert_eq!(r.log(), ["INIT"]);
        r
    }

    /// Through STREAMINFO (at [`UP`]), with the log cleared.
    fn connected(height: u32) -> Self {
        let mut r = Self::new(height);
        r.through_bang();
        let d = r.console.streaminfo_of(height * 16 / 9, height);
        woke(r.feed(UP, d));
        assert!(r.s.link.is_connected());
        r.log();
        r
    }

    /// Takion up, BIG out, BANG in; the log cleared.
    fn through_bang(&mut self) {
        let d = self.console.init_ack();
        woke(self.feed(1_000, d));
        let d = self.console.cookie_ack();
        woke(self.feed(2_000, d));
        let d = self.console.bang(false);
        woke(self.feed(3_000, d));
        self.log();
    }

    fn step(&mut self, now_us: u64, input: Input<'_>) -> Step {
        self.s.step(now_us, input, &mut self.io)
    }

    fn feed(&mut self, now_us: u64, mut d: Vec<u8>) -> Step {
        self.step(now_us, Input::Datagram(&mut d))
    }

    fn tick(&mut self, now_us: u64, idle: bool) -> Step {
        self.step(now_us, Input::Tick { idle })
    }

    fn halt(&mut self, now_us: u64, h: Halt) -> Ended {
        ended(self.step(now_us, Input::Halt(h)))
    }

    /// The calls since the last read, by name; datagrams as the console reads them.
    fn log(&mut self) -> Vec<String> {
        let mut out = vec![];
        for c in std::mem::take(&mut self.io.calls) {
            out.extend(match c {
                Call::Tx(d) => self.console.name(&d),
                Call::Frame => Some("frame".into()),
                Call::Audio(i) => Some(format!("audio {i}")),
                Call::Configure => Some("configure".into()),
                Call::Event(e) => Some(e),
                Call::Sample { end, idr_requests } => Some(format!("sample end={end} idr={idr_requests}")),
                Call::Connected(t) => Some(format!("connected at {t}")),
                Call::Closing => Some("closing".into()),
                Call::Mic => Some("mic".into()),
            });
        }
        out
    }

    fn sent(&mut self, name: &str) -> bool {
        self.log().iter().any(|c| c == name)
    }
}

fn ended(s: Step) -> Ended {
    match s {
        Step::Ended(e) => e,
        Step::Wake(w) => panic!("still running, wake at {w}"),
    }
}

fn woke(s: Step) -> u64 {
    match s {
        Step::Wake(w) => w,
        Step::Ended(e) => panic!("ended: {e:?}"),
    }
}

/// The handshake through `step`: STREAMINFO configures the decoder, `Streaming` goes out at
/// connect up to 1080p, then the connect-time IDR, and `io.connected` gets the input handle
/// after the datagram's work, with the connect time.
#[test]
fn the_handshake_through_step() {
    let mut r = Run::new(1080);
    let d = r.console.init_ack();
    woke(r.feed(1_000, d));
    assert_eq!(r.log(), ["COOKIE"]);
    let d = r.console.cookie_ack();
    woke(r.feed(2_000, d));
    assert_eq!(r.log(), ["Big"]);
    let d = r.console.bang(false);
    woke(r.feed(3_000, d));
    assert_eq!(r.log(), ["DATA_ACK"]);
    let d = r.console.streaminfo();
    woke(r.feed(UP, d));
    assert_eq!(
        r.log(),
        [
            "DATA_ACK",
            "configure",
            "configure",
            "StreamInfoAck",
            "ControllerConnection",
            "StreamInfo",
            "Streaming 1920x1080",
            "IdrRequest",
            "connected at 4000"
        ]
    );
    r.halt(UP + 1, Halt::Stop);
}

/// Section 7's precedence, row by row: which `End` a step gives when several exits are due at
/// once. Ctrl ended first; then the handshake deadline; no video, while the link is not silent;
/// stop; picture change; silence, on the next idle Tick only.
#[test]
fn exit_precedence() {
    // Before connect, at the handshake deadline.
    let late = HANDSHAKE_TIMEOUT_US;
    let mut r = Run::new(1080);
    assert_eq!(r.halt(late, Halt::CtrlEnded).end, End::CtrlEnded { connected: false });
    for h in [Halt::Stop, Halt::NewPicture] {
        let mut r = Run::new(1080);
        let end = r.halt(late, h.clone()).end;
        assert!(matches!(end, End::HandshakeTimeout(_)), "{h:?} at the handshake deadline: {end:?}");
    }

    // Above 1080p, no frame by the deadline, a datagram 2.9 s after connect: no video beats
    // stop and picture change; ctrl ended beats no video.
    let due = UP + 3 * SECOND_US;
    for (h, end) in [(Halt::CtrlEnded, End::CtrlEnded { connected: true }), (Halt::Stop, End::NoVideo), (Halt::NewPicture, End::NoVideo)] {
        let mut r = Run::connected(1440);
        let d = r.console.ack(0);
        woke(r.feed(UP + 2_900_000, d));
        assert_eq!(r.halt(due, h.clone()).end, end, "{h:?} with no video, link alive");
    }
    let mut r = Run::connected(1440);
    let d = r.console.ack(0);
    woke(r.feed(UP + 2_900_000, d));
    assert_eq!(ended(r.tick(due, false)).end, End::NoVideo, "a Tick ends on no video while the link is alive");

    // Silent past the limit, and no video too: ctrl ended, stop and picture change beat
    // silence; silence beats no video.
    let quiet = UP + SILENT + 1;
    for (h, end) in [
        (Halt::CtrlEnded, End::CtrlEnded { connected: true }),
        (Halt::Stop, End::Stopped { connected: true }),
        (Halt::NewPicture, End::NewPicture),
    ] {
        let mut r = Run::connected(1440);
        assert_eq!(r.halt(quiet, h.clone()).end, end, "{h:?} on a silent link");
    }
    let mut r = Run::connected(1440);
    woke(r.tick(quiet, false));
    assert_eq!(ended(r.tick(quiet, true)).end, End::LinkSilent { quiet_us: SILENT + 1 });
}

/// Section 13, change 1: silence is judged on the next idle Tick, after that pass's halts. A
/// stop that comes during the last silent wait ends as stopped (`Ok` for the person), not as a
/// lost link. A Tick that was not idle never judges silence, however long the gap.
#[test]
fn a_stop_after_a_silent_wait_ends_as_stopped_not_lost() {
    let quiet = UP + SILENT + 1;
    let mut r = Run::connected(1080);
    // The wait timed out; the driver sees the stop before it Ticks with `idle`.
    assert_eq!(r.halt(quiet, Halt::Stop), Ended { end: End::Stopped { connected: true }, disconnect_sent: true });

    let mut r = Run::connected(1080);
    let woke_at = UP + 60 * SECOND_US;
    woke(r.tick(woke_at, false));
    let d = r.console.ack(0);
    woke(r.feed(woke_at + 1, d));
    woke(r.tick(woke_at + 2, true));
    assert_eq!(ended(r.tick(woke_at + 1 + SILENT + 1, true)).end, End::LinkSilent { quiet_us: SILENT + 1 });
}

/// Section 13, change 1, second half: silence beats no video. Above 1080p, a console that goes
/// quiet at connect trips both 3 s limits; it must end as a lost link, not as a restart at
/// 1080p.
#[test]
fn silence_beats_no_video() {
    let mut r = Run::connected(1440);
    let quiet = UP + SILENT + 1;
    woke(r.tick(quiet, false));
    assert_eq!(ended(r.tick(quiet, true)).end, End::LinkSilent { quiet_us: SILENT + 1 });
}

/// Section 13, change 2: an IDR ask the pacer raises on a Tick goes out in that Tick, not with
/// the next datagram's work.
#[test]
fn a_paced_idr_ask_goes_out_in_the_same_tick() {
    let mut r = Run::connected(1080);
    r.io.needs_idr = true;
    // The connect-time IDR went out at UP; the pacer allows the next 250 ms later.
    woke(r.tick(UP + 100_000, false));
    assert!(!r.sent("IdrRequest"));
    assert_eq!(r.s.link.facts().idr_requests, 1);
    // Counted by the link as it sends; a Takion resend of the first one is not counted.
    woke(r.tick(UP + 250_000, false));
    assert_eq!(r.s.link.facts().idr_requests, 2, "sent within the Tick that raised it");
    assert!(r.sent("IdrRequest"));
    r.halt(UP + 300_000, Halt::Stop);
    let log = r.log();
    assert_eq!(log.last().map(String::as_str), Some("sample end=true idr=2"), "Link counted both: {log:?}");
}

/// Section 13, change 3: the teardown closes Takion itself, so the driver's 50 ms linger after
/// a DISCONNECT comes after the close.
#[test]
fn takion_is_closed_before_the_linger() {
    let mut r = Run::connected(1080);
    let e = r.halt(UP + 1, Halt::Stop);
    assert!(e.disconnect_sent);
    assert_eq!(r.s.link.state(), TakionState::Closed, "closed by the step that ended the stream");
}

/// Every `End` a script can reach through `step`: its value, whether a DISCONNECT went out, and
/// the teardown in order: `closing` first, then the DISCONNECT when owed, then the last
/// sample. Nothing reaches `io` after that, and a later step returns the same end.
#[test]
fn every_reachable_end_tears_down_in_order() {
    type Script = fn(&mut Run) -> Step;
    let quiet = UP + SILENT + 1;
    let rows: Vec<(&str, bool, Script, End, bool)> = vec![
        ("stop", true, |r| r.step(UP + 1, Input::Halt(Halt::Stop)), End::Stopped { connected: true }, true),
        ("stop", false, |r| r.step(3_001, Input::Halt(Halt::Stop)), End::Stopped { connected: false }, false),
        ("picture", true, |r| r.step(UP + 1, Input::Halt(Halt::NewPicture)), End::NewPicture, true),
        ("ctrl", true, |r| r.step(UP + 1, Input::Halt(Halt::CtrlEnded)), End::CtrlEnded { connected: true }, true),
        ("ctrl", false, |r| r.step(3_001, Input::Halt(Halt::CtrlEnded)), End::CtrlEnded { connected: false }, false),
        (
            "recv",
            true,
            |r| r.step(UP + 1, Input::Halt(Halt::RecvFailed("refused".into()))),
            End::RecvFailed { msg: "refused".into(), connected: true },
            false,
        ),
        (
            "recv",
            false,
            |r| r.step(3_001, Input::Halt(Halt::RecvFailed("refused".into()))),
            End::RecvFailed { msg: "refused".into(), connected: false },
            false,
        ),
        ("shell", true, |r| r.step(UP + 1, Input::Halt(Halt::Shell("bad timeout".into()))), End::Shell("bad timeout".into()), true),
        ("shell", false, |r| r.step(3_001, Input::Halt(Halt::Shell("bad timeout".into()))), End::Shell("bad timeout".into()), false),
        ("silence", true, |r| r.tick(UP + SILENT + 1, true), End::LinkSilent { quiet_us: SILENT + 1 }, true),
        ("no video", true, |r| r.tick(UP + 2 * SECOND_US, false), End::NoVideo, true),
        (
            "console",
            true,
            |r| {
                let d = r.console.disconnect();
                r.feed(UP + 1, d)
            },
            End::ConsoleClosed { reason: "Client Disconnecting".into(), connected: true },
            false,
        ),
        ("handshake deadline", false, |r| r.tick(HANDSHAKE_TIMEOUT_US, false), End::HandshakeTimeout(TakionState::Connected), false),
    ];
    for (what, connected, script, end, disconnect) in rows {
        let row = format!("{what} connected={connected}");
        let mut r = if !connected {
            let mut r = Run::new(1080);
            r.through_bang();
            r
        } else if what == "no video" {
            // A 1 s no-video deadline is not what the engine sets, but trips the same way.
            let mut r = Run::with(StreamConfig { no_video_us: Some(SECOND_US), ..stream_config(1440) });
            r.through_bang();
            let d = r.console.streaminfo_of(2560, 1440);
            woke(r.feed(UP, d));
            r.log();
            r
        } else {
            Run::connected(1080)
        };
        let e = ended(script(&mut r));
        assert_eq!(e, Ended { end, disconnect_sent: disconnect }, "{row}");
        let log = r.log();
        let closing = log.iter().position(|c| c == "closing").unwrap_or_else(|| panic!("{row}: {log:?}"));
        let idr = u64::from(connected);
        let mut want = vec!["closing".to_string()];
        if disconnect {
            want.push("Disconnect".into());
        }
        want.push(format!("sample end=true idr={idr}"));
        assert_eq!(log[closing..], want, "{row}: {log:?}");
        assert!(!log[..closing].contains(&"Disconnect".to_string()), "{row}: {log:?}");
        assert_eq!(r.s.link.state(), TakionState::Closed, "{row}");
        assert_eq!(r.tick(quiet + 10 * SECOND_US, true), Step::Ended(e), "{row}: the end is stored");
        assert_eq!(r.log(), Vec::<String>::new(), "{row}: nothing after the teardown");
    }

    // A bad BANG ends the stream before connect: rejected, no DISCONNECT.
    let mut r = Run::new(1080);
    let d = r.console.init_ack();
    woke(r.feed(1_000, d));
    let d = r.console.cookie_ack();
    woke(r.feed(2_000, d));
    let d = r.console.bang(true);
    assert_eq!(ended(r.feed(3_000, d)), Ended { end: End::Handshake(StreamError::BadSignature), disconnect_sent: false });

    // Takion will not construct: the stream never starts.
    let cfg = StreamConfig { link: LinkConfig { takion_version: 0, ..config(MTU) }, ..stream_config(1080) };
    assert!(matches!(Stream::new(cfg), Err(End::Setup(m)) if m.starts_with("takion: ")));
}

/// Audio that arrives after Takion connects but before the keys exist is held by Takion and
/// released when BANG installs them, inside the step of the BANG datagram.
#[test]
fn postponed_av_is_released_by_the_keys_in_the_bang_step() {
    let mut r = Run::new(1080);
    let d = r.console.init_ack();
    woke(r.feed(1_000, d));
    let d = r.console.cookie_ack();
    woke(r.feed(2_000, d));
    r.log();
    // The console has its keys once it sends BANG; its audio overtakes the BANG.
    let bang = r.console.bang(false);
    let a1 = r.console.audio(1);
    let a2 = r.console.audio(2);
    woke(r.feed(2_500, a1));
    woke(r.feed(2_600, a2));
    assert_eq!(r.log(), Vec::<String>::new(), "postponed: no keys yet");
    woke(r.feed(3_000, bang));
    assert_eq!(r.log(), ["DATA_ACK", "audio 1", "audio 2"], "released by set_crypt, in order, in the BANG's step");
    r.halt(3_001, Halt::Stop);
}

/// The mic is polled only once connected; what it yields is sealed and sent in that Tick, and
/// while it is open the stream wakes within 5 ms.
#[test]
fn the_mic_is_sent_once_connected_and_polled_every_5_ms_while_open() {
    let mut r = Run::new(1080);
    r.io.mic_open = true;
    r.io.mic_frames = 2;
    r.through_bang();
    woke(r.tick(3_500, false));
    assert!(!r.sent("mic"), "not before connect");
    let d = r.console.streaminfo();
    woke(r.feed(UP, d));
    r.log();
    let t = UP + 1_000;
    let wake = woke(r.tick(t, false));
    let log = r.log();
    let mic = log.iter().position(|c| c == "mic").expect("polled");
    assert_eq!(log[mic + 1..].iter().filter(|c| c.starts_with("packet")).count(), 2, "{log:?}");
    assert!(wake <= t + MIC_POLL_US, "wake {wake}");
    r.io.mic_open = false;
    let wake = woke(r.tick(t + 1, false));
    assert!(wake > t + 1 + MIC_POLL_US, "closed: no 5 ms poll ({wake})");
    r.halt(t + 2, Halt::Stop);
}

/// ADR-2: nothing under `stream/` reads the clock.
#[test]
fn the_stream_reads_no_clock() {
    for (name, src) in [
        ("mod.rs", include_str!("mod.rs")),
        ("io.rs", include_str!("io.rs")),
        ("link.rs", include_str!("link.rs")),
        ("media_rx.rs", include_str!("media_rx.rs")),
        ("loss_watch.rs", include_str!("loss_watch.rs")),
    ] {
        assert!(!src.contains(concat!("Instant", "::now")) && !src.contains(concat!("SystemTime", "::now")), "{name}");
    }
}

mod recorded {
    use super::*;
    use crate::stream::fake_console::{AUDIO_UNIT, CLIENT_KEY, HK};
    use recording::{Reader, Record, Writer};
    use rp_proto::ecdh::Ecdh;
    use rp_proto::gkcrypt::{gen_gmac_key, gen_key_iv, INDEX_LOCAL, INDEX_REMOTE};
    use rp_proto::rpcrypt::RpCrypt;
    use rp_proto::target::Target;

    /// The session's rpcrypt inputs in this test: bytes no recording could hold by chance.
    const NONCE: [u8; 16] = [0x3c, 0x91, 0x0e, 0xd7, 0x5a, 0x22, 0xf8, 0x61, 0xb4, 0x09, 0x7d, 0xe3, 0x48, 0xa6, 0x1f, 0xc2];
    const MORNING: [u8; 16] = [0xd5, 0x6e, 0x13, 0xa8, 0x77, 0x0c, 0xb9, 0x42, 0xe1, 0x5f, 0x2b, 0x96, 0x04, 0xcd, 0x8a, 0x31];
    /// FakeConsole's private ECDH key.
    const CONSOLE_KEY: [u8; 32] = [9; 32];

    /// One video unit: padding word 0, then an H.265 IDR slice start. Not zeros, so a recording
    /// that kept its ciphertext would differ.
    const VIDEO_UNIT: [u8; 24] = [
        0, 0, 0, 0, 0, 1, 0x26, 0x01, 0xaf, 0x11, 0x5c, 0xe3, 0x70, 0x9d, 0x42, 0xb8, 0x16, 0xf1, 0x2a, 0x6c, 0xd4, 0x83, 0x57, 0x0e,
    ];

    /// A scripted session recorded through the tap: handshake, a video frame, audio, the
    /// decoder asking for an IDR, a stop. Returns the file's bytes and every datagram the console sent.
    fn record_a_session(path: &std::path::Path) -> (Vec<u8>, Vec<Vec<u8>>) {
        let (mut r, mut wire) = recorded_run(path, 33_000);
        let d = r.console.video(1, &VIDEO_UNIT);
        wire.push(d.clone());
        woke(r.feed(UP + 500, d));
        r.io.needs_idr = true;
        for i in 0..20u16 {
            let t = UP + 1_000 + i as u64 * 20_000;
            let d = r.console.audio(i);
            wire.push(d.clone());
            woke(r.feed(t, d));
            woke(r.tick(t + 1, false));
        }
        r.halt(UP + 500_000, Halt::Stop);
        (std::fs::read(path).unwrap(), wire)
    }

    /// A stream recording to `path`, with an assembly deadline of `deadline_us`, through the
    /// handshake and STREAMINFO (at `UP`). Returns it and the datagrams the console sent.
    fn recorded_run(path: &std::path::Path, deadline_us: u64) -> (Run, Vec<Vec<u8>>) {
        let mut cfg = stream_config(1080);
        cfg.link.rpcrypt = RpCrypt::init_auth(Target::Ps5_1, &NONCE, &MORNING).unwrap();
        cfg.media.deadline_us = deadline_us;
        let mut s = Stream::new(cfg).unwrap();
        s.record(Writer::create(path, recording::RING_BYTES, 0).unwrap());
        let mut r = Run { s, io: ScriptIo::default(), console: FakeConsole::new() };
        r.s.start(0, &mut r.io);
        let mut wire = vec![];
        for (t, step) in [(1_000, 0), (2_000, 1), (3_000, 2), (UP, 3)] {
            // The console reads what the client sent before it answers (it learns the tag from INIT).
            r.log();
            let d = match step {
                0 => r.console.init_ack(),
                1 => r.console.cookie_ack(),
                2 => r.console.bang(false),
                _ => r.console.streaminfo(),
            };
            wire.push(d.clone());
            woke(r.feed(t, d));
        }
        (r, wire)
    }

    /// Stops `r` at `t`, then replays the file it recorded to `path`, which it removes.
    fn stop_and_replay(mut r: Run, t: u64, path: &std::path::Path) -> recording::Replay {
        r.halt(t, Halt::Stop);
        let file = std::fs::read(path).unwrap();
        let _ = std::fs::remove_file(path);
        recording::replay(&mut Reader::new(&file[..]).unwrap(), &mut ScriptIo::default()).unwrap()
    }

    fn contains(hay: &[u8], needle: &[u8]) -> bool {
        hay.windows(needle.len()).any(|w| w == needle)
    }

    /// Section 8.1: a recording holds decrypted messages and step inputs, never key material.
    /// No 8-byte window of any secret this session used is in the file, and no datagram the
    /// console sent (raw, MAC'd or encrypted) is either.
    #[test]
    fn a_recording_holds_no_key_material_and_no_raw_datagrams() {
        let path = std::env::temp_dir().join(format!("rp-core-{}-keys.rprec", std::process::id()));
        let (file, wire) = record_a_session(&path);
        let _ = std::fs::remove_file(&path);
        let client_pub = Ecdh::from_private_bytes(&CLIENT_KEY).unwrap().public_key().to_vec();
        let shared = Ecdh::from_private_bytes(&CONSOLE_KEY).unwrap().derive_secret(&client_pub).unwrap();
        // Both directions' stream keys as GkCrypt derives them, and their first GMAC key.
        let (local_key, local_iv) = gen_key_iv(INDEX_LOCAL, &HK, &shared);
        let (remote_key, remote_iv) = gen_key_iv(INDEX_REMOTE, &HK, &shared);
        let (local_mac, remote_mac) = (gen_gmac_key(0, &local_key, &local_iv), gen_gmac_key(0, &remote_key, &remote_iv));
        let secrets: [(&str, &[u8]); 12] = [
            ("client key base", &local_key),
            ("client IV", &local_iv),
            ("client MAC key", &local_mac),
            ("console key base", &remote_key),
            ("console IV", &remote_iv),
            ("console MAC key", &remote_mac),
            ("handshake key", &HK),
            ("client ECDH private key", &CLIENT_KEY),
            ("console ECDH private key", &CONSOLE_KEY),
            ("ECDH shared secret", &shared),
            ("rpcrypt nonce", &NONCE),
            ("rpcrypt morning", &MORNING),
        ];
        for (name, key) in secrets {
            for w in key.windows(8) {
                assert!(!contains(&file, w), "the recording holds part of the {name}");
            }
        }
        for d in &wire {
            assert!(!contains(&file, &d[..d.len().min(24)]), "the recording holds a raw datagram");
            if d.len() >= 0x14 + 16 {
                assert!(!contains(&file, &d[0x14..0x14 + 16]), "the recording holds an encrypted payload");
            }
        }
        // Not vacuous: the session's media is in the file.
        let mut r = Reader::new(&file[..]).unwrap();
        let mut kinds = vec![];
        while let Some((_, rec)) = r.next_record().unwrap() {
            kinds.push(match rec {
                Record::Start(_) => "start",
                Record::Info(_) => "info",
                Record::Connected => "connected",
                Record::Av { header, data } if header.is_video => {
                    assert_eq!(data, VIDEO_UNIT, "the decrypted video unit, not its ciphertext");
                    "video"
                }
                Record::Av { data, .. } => {
                    assert_eq!(data, [0; AUDIO_UNIT], "the decrypted audio, not its ciphertext");
                    "av"
                }
                Record::NeedsIdr(_) => "needs_idr",
                Record::Poll => "poll",
                Record::Ask(_) => "ask",
                Record::End(_) => "end",
            });
        }
        assert_eq!(&kinds[..4], ["start", "info", "connected", "ask"], "{kinds:?}");
        assert_eq!(kinds.iter().filter(|k| **k == "av").count(), 20);
        assert_eq!(kinds.iter().filter(|k| **k == "video").count(), 1);
        assert!(kinds.contains(&"needs_idr") && kinds.last() == Some(&"end"), "{kinds:?}");
    }

    /// The live tap and the replay agree: the same asks and the same audio, from the file alone.
    #[test]
    fn a_recorded_session_replays_to_what_it_did_live() {
        let path = std::env::temp_dir().join(format!("rp-core-{}-replay.rprec", std::process::id()));
        let (file, _) = record_a_session(&path);
        let _ = std::fs::remove_file(&path);
        let mut io = ScriptIo::default();
        let out = recording::replay(&mut Reader::new(&file[..]).unwrap(), &mut io).unwrap();
        out.check().unwrap();
        assert_eq!(out.av, 21);
        assert!(out.idr_asks >= 2, "the connect-time IDR and a paced one: {out:?}");
        assert_eq!(io.calls.iter().filter(|c| matches!(c, Call::Audio(_))).count(), 20);
    }

    /// Live, the assembly deadline fires at the next Tick, not at the deadline itself: a unit
    /// that arrives in between still completes its frame, and the replay must agree. Unit 0 at
    /// 1 ms, unit 1 at 18 ms, a 16 ms deadline, and the driver's Tick late at 20 ms.
    #[test]
    fn a_unit_after_the_deadline_but_before_the_tick_completes_its_frame_on_replay_too() {
        let path = std::env::temp_dir().join(format!("rp-core-{}-late.rprec", std::process::id()));
        let (mut r, _) = recorded_run(&path, 16_000);
        let d = r.console.video_unit(1, 1, (0, 2), &VIDEO_UNIT);
        woke(r.feed(UP + 1_000, d));
        let d = r.console.video_unit(2, 1, (1, 2), &[0x5a; 24]);
        woke(r.feed(UP + 18_000, d));
        woke(r.tick(UP + 20_000, false));
        let out = stop_and_replay(r, UP + 30_000, &path);
        assert_eq!(out.end.map(|e| (e.frames, e.corrupt)), Some((1, 0)), "live: the frame completed");
        out.check().unwrap();
        assert_eq!((out.net.frames, out.net.corrupt, out.corrupt_asks), (1, 0, 0));
    }

    /// The IDR pacer fires on Ticks. In a `needs_idr` window longer than its 250 ms with no AV
    /// at all, the replay asks as often as the live run did, at the same Ticks.
    #[test]
    fn idr_asks_match_through_a_long_needs_idr_window_with_no_av() {
        let path = std::env::temp_dir().join(format!("rp-core-{}-idr-window.rprec", std::process::id()));
        let (mut r, _) = recorded_run(&path, 33_000);
        r.io.needs_idr = true;
        for i in 1..=40 {
            woke(r.tick(UP + i * 20_000, false));
        }
        r.io.needs_idr = false;
        woke(r.tick(UP + 820_000, false));
        let out = stop_and_replay(r, UP + 900_000, &path);
        out.check().unwrap();
        // The connect-time ask and three paced ones (at about 250, 500 and 750 ms).
        assert_eq!((out.recorded_idr_asks, out.idr_asks), (4, 4), "{out:?}");
        assert_eq!(out.av, 0);
    }

    /// ADR-2 for the recorder too: the caller passes the wall clock in.
    #[test]
    fn the_recorder_reads_no_clock() {
        let src = include_str!("recording.rs");
        assert!(!src.contains(concat!("Instant", "::now")) && !src.contains(concat!("SystemTime", "::now")));
    }
}
