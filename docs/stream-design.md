# Stream module: design spec

Status: design only. Nothing in the repo was edited. Revision 3 (user decisions and two isolated reviews applied).
Date: 2026-12-01.
Base: origin/main at e462720 (batch-overflow, shared-leaks and `Fail::Fatal` landed). Every `file:line` reference below is to that commit.

## 1. Conclusion

`stream()` becomes setup plus a 40-line IO driver. Everything between the socket and the sinks moves into `Stream`, which owns a `Link` and a `MediaRx` and reaches the outside world only through `StreamIo`.

The plan grew from five PRs to seven (numbered 1, 2, 3a, 3b, 4, 5, 6). The reasons are in section 10.

## 2. Decisions

Made by the user. Not open.

1. Stream has two layers: Link and MediaRx.
2. `StreamIo` is the single seam to the outside world.
3. A Recording holds decrypted messages, never raw UDP or key material.
4. Controller input stays on its own thread. Stream hands the live adapter a `FeedbackTx` in `connected()`; `step` never carries pad state.
5. The live adapter composes `Stats`, `Report` and `NetCheck` from a `NetSample`. Stream reports network facts only.
6. One µs clock per session, on the Pipeline's base instant.
7. Recordings are made only behind a CLI flag and never go in git. CI replays a synthetic recording from a seeded generator.
8. rp-bench is a separate crate.
9. `MediaConfig` and `LinkConfig` carry a `verbose` flag for `log!`.
10. `LiveIo` stamps `cx.streaming_at` when it sees the `Streaming` event.
11. Watchdog is a private type in `stream/mod.rs`, not a module, and lands with the safe-exits PR.

## 3. Current structure

### 3.1 Map of `stream()` (`crates/rp-core/src/engine.rs:1210-1654`)

| Phase | Lines | What it does |
| --- | --- | --- |
| Probe | 1224-1245 | Senkusha once per session (`probe::run`), result kept in `Ctx::probe`. |
| Handshake setup | 1246-1269 | Random handshake key and ECDH key, `StreamHandshake::new`. |
| Socket adoption | 1271-1293 | Bind and connect (LAN) or `take_data()` (PSN), then rp-net policy: `mark_stream_socket`, `tunnel_interface`, `on_physical_lan`. Clone for the input thread. |
| Takion and state | 1294-1354 | `Takion::new`, per-stream `t0` (1301), `Rx { sock, asm, audio, out: Out { .. } }`, about 20 loop locals, `takion.connect` (sends INIT at 1331). |
| Loop, top half | 1372-1470 | Halts and deadlines (1374-1404), Takion resend timer, assembler deadline, congestion report and loss watch, heartbeat, IDR pacer, mic drain, netcheck, stats (2 Hz), report (1 Hz). |
| Loop, sleep | 1471-1516 | Min of seven deadlines, mic cap of 5 ms, event flush (1488), `ReadTimeout::update`, `recv`. |
| Loop, bottom half | 1518-1640 | `Pending` work recorded during `handle_datagram`: BIG on Takion connect, the stream handshake, crypto install, STREAMINFO, `Connected` (loss watch, heartbeat timer, first IDR, input thread), corrupt and IDR sends, `Streaming` event. |
| Teardown | 1641-1653 | Join input thread, DISCONNECT if owed, 50 ms sleep, `takion.close()`, counts into the meter, flush. |

### 3.2 Who owns what

| State | Owner today | Lifetime |
| --- | --- | --- |
| `Takion<GkCrypt>`, `StreamHandshake`, `CongestionControl`, `next_hb`, `hs_deadline` | locals of `stream()` | stream |
| `FrameAssembler`, `AvAudio` (1004), `PacketStats` | `Rx` (1049) | stream |
| profiles, `got_video`, `pending`, `netcheck::Window`, `EventBatch` | `Out` (937) | stream |
| `IdrPacer`, `LossWatch`, `ReadTimeout`, `video_deadline`, `last_rx_us`, `connected`, `ended_by_console`, `sock_failed`, `result` | locals | stream |
| `Meter` (160), `MicPacketizer`, `AudioSink`, `streaming_at` (369), `probe` | `Ctx` (358) | session |
| stop, picture, mic queue, pad queue, link kind | `Inner` parts (`lib.rs:266`) | session, cross-thread |
| decode queue, IDR gate, sink stats | `Pipeline` (`needs_idr`, `stats`, `mark_connected`, `pipeline.rs:248-260`) | session, cross-thread |
| ctrl ended | `ctrl_done: &AtomicBool` | attempt |

`Rx` is both the Takion sink and the owner of everything AV touches because `Takion` is mutably borrowed during its callback (`takion.rs:808-815`). That is also why `Pending` (928) exists.

### 3.3 Every exit

Before the loop `?` is safe, because nothing has connected: 1226, 1239 (`Stopped` after the probe), 1246, 1248, 1274, 1278, 1279, 1293, 1294, 1297. Since e462720 two kinds of these are `fatal(..)`: `random()` (139) and `Takion::new` (1298, `fatal("takion: ..")`). The socket ones stay `other(..)`.

Inside the loop every exit sets `result` and breaks so the teardown runs (`try_break!`, 1360-1370; the TODO at 1358 asks for the loop body to become a function).

| # | Line | Cause | Result when connected | Result before connected | DISCONNECT |
| --- | --- | --- | --- | --- | --- |
| 1 | 1374 | ctrl thread ended | `ConnectionLost` | `other("ctrl ended during the stream handshake")` | if connected |
| 2 | 1382 | handshake deadline (10 s) | n/a | `Rejected` | no |
| 3 | 1389 | no video in 3 s above 1080p | `NoVideo` | n/a | yes |
| 4 | 1393 | stop | `Ok(())` | `Stopped` | if connected |
| 5 | 1400 | picture change (LAN only) | `NewPicture` | `NewPicture` | if connected |
| 6 | 1415 | loss watch | `StepDown` | n/a | yes |
| 7 | 1423 | heartbeat send error | `other("takion send: ..")` | n/a | yes |
| 8 | 1492 | `set_read_timeout` error | `other` | `other` | if connected |
| 9 | 1503 | silent for 3 s on a recv timeout | `ConnectionLost` | n/a | yes |
| 10 | 1510 | recv error | `ConnectionLost` | `other("udp receive: ..")` | never (`sock_failed`) |
| 11a | 1524 | BIG build error (`hs.start()`) | n/a | `fatal(..)` | no |
| 11b | 1529 | BIG send error | n/a | `other("send BIG: ..")` | no |
| 12 | 1534 | Takion disconnected | `ConnectionLost` | `Rejected` | if connected |
| 13 | 1541, 1545 | corrupt or IDR send error | `other` | `other` | if connected |
| 14 | 1550 | console DISCONNECT | `other("the console ended the stream: ..")` | `Rejected` | never (`ended_by_console`) |
| 15 | 1561 | handshake error (a bad BANG through `on_bang`, `rp-proto/src/media/stream.rs:277`). An undecodable message is not an exit: it is dropped (`rp-proto/src/media/stream.rs:259-262`) | `Rejected` | `Rejected` | if connected |
| 16 | 1586, 1605 | handshake reply or first IDR send error | `other` | `other` | if connected |

The DISCONNECT rule is one line: `connected && !ended_by_console && !sock_failed` (1644). After c0c3e6d a send error is no longer a full resend buffer; it is a closed Takion or a MAC failure.

"Connected" means the stream handshake finished (`StreamEvent::Connected`, 1593). A stream that got through Takion INIT and COOKIE and sent BIG but never saw BANG leaves without a DISCONNECT. The spec keeps that (section 13).

### 3.4 Current and proposed

```mermaid
flowchart TB
  subgraph Now["Now: engine.rs stream(), 445 lines, no test calls it"]
    S["stream(): socket + clock + 20 locals + loop + teardown"]
    S --> TK["Takion, StreamHandshake, CongestionControl (rp-proto)"]
    S --> RX["Rx / Out / AvAudio / Pending"]
    S --> MT["Meter"]
    RX --> PIPE["Pipeline"]
    RX --> AS["AudioSink, HapticsOut"]
    RX --> EB["EventBatch"]
    S --> IN["Inner: stop, picture, mic, pad, link"]
    MT --> PIPE
  end
```

```mermaid
flowchart TB
  subgraph Shell["IO shell (engine.rs, engine/live_io.rs)"]
    SETUP["stream(): probe, keys, socket adoption (rp-net)"]
    DRV["drive(): clock, halts, ReadTimeout, recv, flush, 50 ms linger"]
    LIVE["LiveIo: Pipeline, AudioSink, HapticsOut, EventBatch, MicIn + packetizer, session Meter, rp-input thread"]
  end
  subgraph Core["Stream (crates/rp-core/src/stream/), no IO, no clock"]
    ST["Stream::step(now_us, Input) -> Step, with a private Watchdog"]
    ST --> LK["Link: Takion, handshake, heartbeat, congestion send, DISCONNECT"]
    ST --> MR["MediaRx: assembly, FEC, audio and haptics split, IDR and corrupt asks, counters"]
    ST -. tap .-> REC["recording::Writer"]
  end
  DRV -->|"Tick / Datagram / Halt"| ST
  LK -->|"decrypted AV, StreamInfo"| MR
  ST -->|StreamIo| LIVE
  RB["rp-bench: recording::Reader"] -->|"decrypted AV, StreamInfo, needs_idr"| MR
  MR -->|StreamIo| CNT["CountIo (rp-bench) / ScriptIo (tests)"]
```

## 4. Module layout

```
crates/rp-core/src/stream/mod.rs        Stream, Input, Halt, Step, End, Watchdog (private)
crates/rp-core/src/stream/io.rs         StreamIo, Configure, NetSample, InputTx
crates/rp-core/src/stream/link.rs       Link, LinkConfig, LinkEvent
crates/rp-core/src/stream/media_rx.rs   MediaRx, MediaConfig, Ask
crates/rp-core/src/stream/recording.rs  Writer, Reader, Record, replay
crates/rp-core/src/engine/live_io.rs    LiveIo, drive(), the rp-input thread and its InputGuard
crates/rp-bench/                        replay binary, CountIo, generator, golden counters
```

Two name clashes to handle on the way in. `engine.rs` imports `rp_proto::stream` as `stream`; it becomes `proto_stream` there. `Link` is already rp-core's public wired/Wi-Fi enum (`netcheck.rs:8`, read at `engine.rs:1448`); the new type is always written `stream::Link` and never glob-imported.

The `log!` macro (`engine.rs:71`) moves to the crate root so `stream/` can use it.

## 5. Interfaces

### 5.1 Stream

```rust
pub(crate) struct Stream { /* link, media, watchdog, loss watch, timers, recorder tap, state */ }

pub(crate) struct StreamConfig {
    pub link: LinkConfig,
    pub media: MediaConfig,
    /// Some(NO_VIDEO_US) above 1080p.
    pub no_video_us: Option<u64>,
    /// A LossWatch runs: LAN, a lower level exists, the login needed no passcode.
    pub step_down: bool,
    /// Size to announce when STREAMINFO carried no profile.
    pub asked: (u32, u32),
    pub hdr: bool,
}

pub(crate) enum Input<'a> {
    /// Run whatever is due. `idle`: the wait before this Tick ended with nothing received.
    Tick { idle: bool },
    /// One datagram from the stream socket. Decrypted in place.
    Datagram(&'a mut [u8]),
    /// The world outside asks the stream to end.
    Halt(Halt),
}

#[derive(Clone)]
pub(crate) enum Halt { Stop, NewPicture, CtrlEnded, RecvFailed(String), Shell(String) }

pub(crate) enum Step {
    /// Call again with Tick at this time, or sooner with a Datagram.
    Wake(u64),
    /// Terminal. The teardown has already run through `io`.
    Ended(Ended),
}

#[derive(Clone)]
pub(crate) struct Ended { pub end: End, pub disconnect_sent: bool }

impl Stream {
    /// No IO and no randomness: keys, tag and MTU arrive in the config.
    pub(crate) fn new(cfg: StreamConfig, tap: Option<recording::Writer>) -> Result<Self, End>;
    /// Sends INIT.
    pub(crate) fn start(&mut self, now_us: u64, io: &mut impl StreamIo);
    pub(crate) fn step(&mut self, now_us: u64, input: Input<'_>, io: &mut impl StreamIo) -> Step;
}
```

`now_us` is an opaque monotonic µs value. Stream only compares and subtracts it.

`Stream::new` fails only when `Link::new` does, and that fails only through `Takion::new` (`engine.rs:1298`). The error is `End::Setup("takion: ..")`, which maps to `Fail::Fatal` as today.

What it hides: the order of work inside a pass, the seven deadlines and their minimum, the 5 ms mic cap, when `Streaming` is announced (at connect up to 1080p, at the first frame above, once per stream), the loss watch, the Watchdog, the precedence of simultaneous exits, the `End` to `Fail` table, and the teardown.

Once per `Tick`, Stream reads `io.needs_idr()`, writes the edge to the recorder tap when it changed, and passes the value to `MediaRx::poll`. MediaRx never calls `needs_idr` itself.

Deletion test: without `Stream`, the driver must call Link and MediaRx in the right order itself, and the exit and teardown rules return to the one function that owns a socket. That is today's untested 445 lines. It earns its place.

#### Watchdog (private to `stream/mod.rs`)

```rust
enum Trip { HandshakeTimeout, NoVideo, LinkSilent { quiet_us: u64 } }

impl Watchdog {
    fn new(now_us: u64, handshake_us: u64, silent_us: u64) -> Self;
    fn datagram(&mut self, now_us: u64);
    fn connected(&mut self, now_us: u64, no_video_us: Option<u64>);
    fn video(&mut self);
    /// Handshake and no-video deadlines. Every Tick.
    fn check(&self, now_us: u64) -> Option<Trip>;
    /// Silence. Only on `Tick { idle: true }`.
    fn idle(&self, now_us: u64) -> Option<Trip>;
    fn next_deadline(&self) -> Option<u64>;
}
```

The silence rule, stated once: silence is judged only on `Input::Tick { idle: true }`. The driver sets `idle` when its last `recv` timed out, and to false on the first Tick and after a Datagram. This keeps today's behaviour for a suspended thread: the check lives in the recv-timeout arm (1501-1507), so after more than 3 s asleep with datagrams queued in the socket (an iPad returning from the background) the next `recv` succeeds and the stream lives. Judging silence on every Tick would end it.

It is a type and not a module because it is about 40 lines with one caller. It is a type and not three `if`s because its exits become a table test with no handshake, and the TODO at `engine.rs:340` (fail fast when sends fail and nothing arrives for 500 ms) is a fourth input to the same rule.

### 5.2 StreamIo

```rust
pub trait StreamIo {
    // Out, per packet or per frame. No implementation may allocate, lock or log here.
    fn transmit(&mut self, datagram: &[u8]);
    /// A complete access unit, borrowed from the assembler. `first_unit_us` is on the step clock.
    fn frame(&mut self, f: &rp_proto::frame::Frame<'_>);
    fn audio(&mut self, frame_index: u16, opus: &[u8]);
    /// The pad's own actuators took the haptics frame. False: MediaRx turns it into rumble.
    fn haptics(&mut self, pcm: &[u8]) -> bool { false }

    // Out, rare.
    fn configure(&mut self, c: Configure<'_>);          // Video { codec, header } | Audio { header }
    fn event(&mut self, ev: SessionEvent);              // Rumble, Triggers, Streaming
    /// Network facts every 0.5 s and once at teardown.
    fn sample(&mut self, s: &NetSample);
    /// The stream handshake finished. `input` is the controller thread's send handle.
    fn connected(&mut self, now_us: u64, input: InputTx);
    /// Teardown starts: stop sending input. Called before the DISCONNECT.
    fn closing(&mut self);

    // In.
    /// The decoder side wants an IDR (sink request or a closed gate).
    fn needs_idr(&self) -> bool { false }
    /// Mic packets since the last call, ready to seal. True while the mic is open, so Stream
    /// polls again within 5 ms. Yields nothing while closed.
    fn mic(&mut self, out: &mut Vec<MicPacket>) -> bool;
}

pub struct NetSample {
    pub now_us: u64,
    /// The stream's last sample, sent from the teardown.
    pub stream_end: bool,
    /// Since the previous sample.
    pub net: Counters,
    pub rtt_us: Option<u64>,
    /// This stream so far.
    pub idr_requests: u64,
    pub asm_skipped: u64,
    pub untracked: u64,
    /// Loss % and jitter ms when the netcheck window closed in this sample.
    pub netcheck: Option<(f32, f32)>,
}

pub struct InputTx { pub feedback: FeedbackTx<GkCrypt>, pub version: StateVersion }
```

Eleven methods: the glossary's five (`frame`, `configure`, `audio`, `event`, `transmit`) and six more. Only `haptics` and `needs_idr` have defaults. `connected`, `closing` and `mic` have none, so an adapter cannot forget the input thread or the mic by omission.

Notes on the trait:

- The clock is not on `StreamIo`. Time is an argument of `step`, which is ADR-2's explicit clock. Today's loop reads `now()` four times per pass (1372, 1489, 1497, 1519); Stream uses one value per step. The difference is microseconds.
- `connected()` is how input comes in through the seam. `LiveIo` spawns `rp-input` with the `FeedbackTx`; `ScriptIo` keeps it and sends states by hand. `LiveIo::closing()` stops and joins the thread, and `InputGuard`'s `Drop` (`engine.rs:1145`) stays inside `LiveIo` as the backstop for a panic or an adapter dropped without `closing()`.
- `sample()`: `SessionStats` mixes network numbers with `fps_presented`, `decode_ms` and `glass_ms` (`engine.rs:286-298`). `LiveIo` holds the sink side (`Pipeline::stats()`, the audio sink, link kind, VPN, probe RTT, path MTU), so it merges. A sample with `stream_end: true` only folds this stream's last counts into the session Meter (today's `counts_into_meter`, 1650). `LiveIo` never emits `Report { last: true }`; that one stays in `run()` (414).
- `mic()` yields packets, not frames. The packetizer is session state (its index runs across mutes and streams) and the per-frame `is_open` re-check (1435) belongs next to `MicIn`, so both live in the adapter.
- `event()`: `LiveIo` pushes into its `EventBatch`, and when the event is `Streaming` it stamps `cx.streaming_at` (today 1610 and 1636). Stream keeps its own once-per-stream flag, which is what `streaming_at.is_none()` does today since `session()` clears it before each attempt (447).

ADR-4 and the hot-path rule: `frame`, `audio`, `haptics` and `transmit` pass borrowed slices and are called through `&mut impl StreamIo`, so they are monomorphized and add no copy, allocation, lock or virtual call. The one existing copy of an access unit into a pooled decode buffer (`pipeline.rs:278-301`) stays inside `LiveIo::frame`. The adapter is one object per stream and the only thing that knows there is a Pipeline behind it.

What it hides: Pipeline, AudioSink, HapticsOut, EventBatch and its flush, MicIn, the packetizer, the socket and its send-error counter, the rp-input thread, sink stats, link kind, VPN, `streaming_at`.

Deletion test: without it Stream holds all of those directly and cannot run from a script or a file. It earns its place.

### 5.3 Link

```rust
pub(crate) struct LinkConfig {
    pub session_id: String,
    pub launch_spec: LaunchSpec,
    pub rpcrypt: RpCrypt,
    pub handshake_key: [u8; 16],
    pub ecdh: Ecdh,
    pub tag: u32,
    pub takion_version: u8,
    pub path_mtu: usize,
    pub verbose: bool,
}

pub(crate) enum LinkEvent<'a> {
    /// Before any AV that the new keys release.
    StreamInfo(&'a StreamInfo),
    Connected,
    /// MAC checked and decrypted. Borrowed from the datagram.
    Av { header: &'a AvHeader, data: &'a [u8] },
    Rumble(Rumble),
    Triggers(TriggerEffects),
}

pub(crate) struct Loss { pub lost: u64, pub received: u64 }

impl Link {
    pub(crate) fn new(cfg: LinkConfig) -> Result<Self, End>;
    pub(crate) fn connect<I: StreamIo>(&mut self, now_us: u64, io: &mut I);
    pub(crate) fn datagram<I: StreamIo>(
        &mut self, now_us: u64, buf: &mut [u8], io: &mut I,
        up: &mut impl FnMut(LinkEvent<'_>, &mut I),
    ) -> Result<(), End>;
    /// Resends, the heartbeat, and the congestion report built from `loss`.
    pub(crate) fn poll<I: StreamIo>(&mut self, now_us: u64, loss: &mut PacketStats, io: &mut I)
        -> Result<Option<Loss>, End>;
    pub(crate) fn next_wake(&self) -> Option<u64>;
    pub(crate) fn ask<I: StreamIo>(&mut self, now_us: u64, ask: Ask, io: &mut I) -> Result<(), End>;
    pub(crate) fn mic<I: StreamIo>(&mut self, p: MicPacket, io: &mut I);
    /// Sends DISCONNECT when one is owed, then closes Takion. Idempotent. True if it was sent.
    /// Owed: the handshake finished, the console did not end the stream, and `socket_ok`.
    pub(crate) fn close<I: StreamIo>(&mut self, now_us: u64, socket_ok: bool, io: &mut I) -> bool;
    pub(crate) fn is_connected(&self) -> bool;
    pub(crate) fn rtt_us(&self) -> Option<u64>;
    pub(crate) fn untracked(&self) -> u64;
}
```

`Link::new` fails only through `Takion::new`, as `End::Setup`. Building BIG (`hs.start()`) fails as `End::BigBuild`; sending it fails as `End::Send`.

Link uses only `io.transmit`. `up` receives `io` as an argument so the caller's closure can hand AV to MediaRx without a second mutable borrow; this replaces the `Rx` trick of being sink and owner at once.

`socket_ok` is how Link learns what only the driver knows. Link tracks `connected` and `ended_by_console` itself; `Stream::close` passes `socket_ok = false` for `End::RecvFailed` and true otherwise. That reproduces all three terms of line 1644.

`poll` takes no `up`. Checked: `Takion::handle_timeout` (`takion.rs:1020-1053`) only transmits (INIT or COOKIE retries, resends from `SendBuffer::poll`) or emits `Disconnected` when the Takion handshake gives up. It never delivers AV or DATA. `poll` returns that `Disconnected` as `Err(End::TakionClosed)`.

What it hides: `Takion<GkCrypt>` and its private `TakionSink` adaptor, `StreamHandshake`, the deferred-work queue (today's `Pending::{Connected, Disconnected, Data}`), BIG fragmentation by path MTU, the crypto install and the postponed AV it releases, the rule that profiles are delivered before that AV, the heartbeat timer and its RTT pairing (`Meter::hb_sent`), `CongestionControl`, the three control encoders, `ended_by_console`, and whether a DISCONNECT is owed.

Deletion test: one caller (Stream), so the test is about concentration, not reuse. Without Link about 200 lines of handshake and Takion plumbing (1405-1426, 1518-1631, 1644-1649) sit inside `Stream::pass` and the handshake cannot be scripted without also running media. It earns its place, less strongly than MediaRx.

### 5.4 MediaRx

For H.265, MediaRx's frame path passes each assembled frame through `RefGate` before `frame`.
After a loss, it holds back only the frames that predict from a lost picture, and asks for an IDR
through the pacer once that has gone on for 150 ms. See
[video-loss-concealment.md](video-loss-concealment.md).

```rust
pub struct MediaConfig { pub codec: Codec, pub fps: u32, pub deadline_us: u64, pub verbose: bool }

pub enum Ask { Corrupt { from: u16, to: u16 }, Idr }

impl MediaRx {
    pub fn new(cfg: MediaConfig) -> Self;
    /// STREAMINFO: profiles and the audio header. Configures the decoder for profile 0.
    pub fn configure(&mut self, info: &StreamInfo, io: &mut impl StreamIo);
    /// The stream connected: queues the connect-time IDR ask.
    pub fn connected(&mut self, now_us: u64);
    /// One decrypted AV packet: video unit, audio or haptics.
    pub fn av(&mut self, now_us: u64, h: &AvHeader, data: &[u8], io: &mut impl StreamIo);
    /// The assembly deadline, IDR pacing against `needs_idr`, the end of a rumble.
    pub fn poll(&mut self, now_us: u64, needs_idr: bool, io: &mut impl StreamIo);
    pub fn next_deadline(&self) -> Option<u64>;
    /// What MediaRx wants sent to the console, in the order it decided.
    pub fn asks(&mut self) -> std::vec::Drain<'_, Ask>;
    /// Loss tracking, read by Link's congestion report.
    pub fn loss(&mut self) -> &mut PacketStats;
    pub fn counted(&mut self, loss: &Loss);
    /// Counters since the last call, and the netcheck window if it closed.
    pub fn sample(&mut self, now_us: u64) -> MediaSample;
    pub fn first_video(&self) -> Option<(u32, u32)>;
}
```

`needs_idr` is an argument so MediaRx has one source for it in both worlds: Stream passes what it read from `io` this pass, replay passes the recorded value. MediaRx calls only `frame`, `audio`, `haptics`, `configure` and `event` on `io`.

The netcheck window moves in with its inputs. Checked: `netcheck::Window::poll` (`netcheck.rs:162-173`) takes cumulative lost and received counts and keeps its own baseline from the first poll after the window opens (`base.get_or_insert`), then reports the difference. Today it is fed the session totals (`meter.total_packets()`, `engine.rs:1442`). MediaRx feeds it stream-cumulative counts, which it keeps from `counted()`. The result is the same, because only the difference is used.

What it hides: `FrameAssembler` and FEC, the two `AudioReceiver`s and why there are two, `HapticsRumble`, the haptics-or-rumble choice, profile switching and the codec header on each switch, `header_ready`, `IdrPacer`, the per-interval `Counters`, `netcheck::Window`, and the ask queue (today's `Pending::{Corrupt, RequestIdr}`). The ask queue is a preallocated `Vec` that is drained, never taken; today's `std::mem::take(&mut rx.out.pending)` (1520) drops the capacity, so each datagram that produces work allocates again.

Deletion test: two callers (Stream and rp-bench). Without it `Out`, `AvAudio`, `Rx::on_av` and the pacer are written twice. It earns its place most clearly of all.

### 5.5 Recording

```rust
pub mod recording {
    pub const VERSION: u16 = 1;

    pub enum Record<'a> {
        Info { media: MediaConfig, info: StreamInfoRef<'a> },
        Av { header: AvHeader, data: &'a [u8] },
        NeedsIdr(bool),
        Ask(Ask),
        End { frames: u64, corrupt: u64, recorder_dropped: u64 },
    }

    /// The rx-thread half: a memcpy into a preallocated ring. Never blocks, allocates or logs.
    pub struct Writer { /* SPSC byte ring producer, dropped counter */ }
    impl Writer {
        pub fn create(path: &Path, ring_bytes: usize) -> io::Result<Writer>;   // spawns rp-record
        pub fn push(&mut self, t_us: u64, r: &Record<'_>);
    }

    pub struct Reader { /* BufReader, reused record buffer */ }
    impl Reader {
        pub fn open(path: &Path) -> io::Result<Reader>;      // rejects another VERSION
        pub fn next(&mut self) -> io::Result<Option<(u64, Record<'_>)>>;
    }

    /// Drives `media` from `rec` on virtual time. `pace` sleeps to the record's timestamp.
    pub fn replay(rec: &mut Reader, media: &mut MediaRx, io: &mut impl StreamIo, pace: bool)
        -> io::Result<ReplayStats>;
}
```

What it hides: the file layout, the ring and its writer thread, the drop accounting, version checks, and the replay rule for when to call `poll` and with which `needs_idr`.

Deletion test: two users (the tap in Stream, the reader in rp-bench). Without it rp-bench has nothing to read. It earns its place.

### 5.6 Seams and adapters

| Seam | Form | Production | Test or replay |
| --- | --- | --- | --- |
| Stream to the world | `trait StreamIo` | `LiveIo` (`engine/live_io.rs`) | `ScriptIo` (rp-core tests: records calls, scripts `needs_idr` and `mic`), `CountIo` (rp-bench) |
| World to Stream | `Stream::step(now_us, Input)` | `drive()`: socket, `Instant`, atomics | test scripts: arrays of `(now_us, Input)` |
| Link to MediaRx | `MediaRx::{configure, av, poll}` | Stream, fed by Link | `recording::replay`, fed by a file |

Every seam has two real users on the day it lands. Link, MediaRx and Recording are concrete types with no trait: each has one implementation and a trait would be a hypothetical seam. Existing seams (`TakionSink`, `VideoSink`, `AudioSink`, `EventSink`) are unchanged; `TakionSink` becomes private to Link.

The test adapter plugs in at `StreamIo`. A scripted peer (`FakeConsole`, built from the helpers that `rp-proto/src/media/stream.rs:392-440` already uses for BANG and STREAMINFO, plus `encode_init_ack` and `encode_cookie_ack`) produces the datagrams that tests feed to `step`.

### 5.7 Logging

`log!` stays gated on a verbose flag and never runs per packet. Where each of today's lines goes:

| Today | Line | After |
| --- | --- | --- |
| senkusha result, failed, cut short | 1229, 1233, 1236 | `stream()` setup, unchanged |
| wifi priority not set; VPN interface | 1284, 1291 | `stream()` setup, unchanged |
| `stream: WxH@fps codec kbps` | 1330 | `stream()` setup, unchanged |
| stop requested; picture change requested | 1397, 1401 | `drive()`, where the halt is seen |
| nothing from the console for N ms | 1504 | `drive()`, from `End::LinkSilent { quiet_us }` |
| udp receive: e | 1511 | `drive()`, at the failed `recv` |
| takion disconnected: e; console disconnected the stream | 1536, 1551 | Link (`LinkConfig::verbose`) |
| takion connected, sending BIG; BANG accepted | 1523, 1589 | Link |
| stream connected at N ms after takion start | 1594 | Link, minus its own start time |
| stream message type N | 1625 | Link |
| STREAMINFO profile i | 1571 | `MediaRx::configure` (`MediaConfig::verbose`) |
| video profile idx WxH | 962 | MediaRx |
| first frame assembled at N ms | 977 | MediaRx, minus the stream's start time |
| decode queue full, video header dropped | 964 | `LiveIo::configure`, which sees `Pipeline::configure`'s result |
| STREAMINFO audio; the `eprintln!` when audio configure fails | 1578, 1579 | `LiveIo::configure` |
| netcheck verdict | 1453 | `LiveIo::sample`, which builds the verdict |
| audio stats once a second | 1464 | `LiveIo::sample` |
| input thread spawn error | 1619 | `LiveIo::connected` |

All survive. `LiveIo` and `drive()` use `cx.v`. rp-bench passes `verbose: false`.

## 6. Threading and time

Threads do not change (ADR-3):

| Thread | Runs | After the change |
| --- | --- | --- |
| session thread (the rx thread while a stream is up) | setup, `drive()`, `Stream::step`, so Link, MediaRx and every `LiveIo` method | same thread, same priority |
| `rp-input` | `FeedbackSender`, sends through `FeedbackTx` on a cloned socket | spawned by `LiveIo::connected`, joined by `LiveIo::closing` or its guard's `Drop` |
| ctrl thread | TCP ctrl, sets `ctrl_done` | unchanged; the driver turns the flag into `Halt::CtrlEnded` |
| `rp-decode` | Pipeline, the sink | unchanged, behind `LiveIo::frame` |
| `rp-events` | `EventSink::on_event` | unchanged, behind `LiveIo::event` and `LiveIo::flush` |
| `rp-record` (new, only with `--record`) | drains the recording ring to disk | off by default |

The driver, in full:

```
stream.start(now, io)
idle = false
loop:
    if a halt is pending (ctrl_done, stop, picture):  step(now, Halt(..))        -> Ended
    step(now, Tick { idle })                          -> Wake(at) | Ended
    io.flush()                                        # the per-pass event flush
    set the read timeout if ReadTimeout says so (failure: step(now, Halt(Shell(msg))) -> Ended)
    recv:
      Ok(n):        idle = false; step(now, Datagram(&mut buf[..n]))  -> Wake | Ended
      timed out:    idle = true
      other error:  step(now, Halt(RecvFailed(e.to_string())))        -> Ended
on Ended: if disconnect_sent, sleep 50 ms; io.flush(); log and map End to Fail
```

This is today's pass order: halts and deadlines, timer work, flush, recv, datagram work. `Tick` is the top half of the loop, `Datagram` the bottom half. Two things move; both are listed in section 13.

Per-pass event flush: `LiveIo::flush()`, an inherent method that is not on the trait, called by the driver where 1488 calls it today and once after `Ended` (today 1652). `EventBatch`'s flush on drop (`events.rs:168`) remains as the backstop. Stream has no notion of a pass that sleeps, and the test and replay adapters have nothing to flush.

Time injection: tests pass `now_us` literals. Nothing under `stream/` may call `Instant::now()`; a grep in the test suite enforces it, as ADR-2 does for rp-proto.

One clock per session. Today `t0` is per stream (1301) while `Meter` is per session and holds `Instant`s (`half_start`, `sec_start`, 181-182), and the final report is stamped with `Instant::now()` outside any stream (414). µs on a per-stream clock would compare timestamps from different epochs. PR 1 adds `Ctx::base: Instant`, the same instant `run()` already makes at 390 and gives to `Pipeline::new`. It does not add `Pipeline::now_us()`: `Shared::us` is private (`pipeline.rs:172`) and stays so, the rp-input thread needs a `Copy` value it can own, and `pipeline.rs` is not touched. `stream()` and `spawn_input` read `base.elapsed()` in µs; `LiveIo` turns µs back into `base + Duration` for `Pipeline::frame` and `Pipeline::mark_connected`. Takion, the assembler, congestion control, the loss watch and the feedback sender only use differences and a start value they are given. The two "ms after takion start" lines (977, 1594) subtract the stream's start.

Read timeout and socket: `ReadTimeout` (`engine/read_timeout.rs`) and `recv` stay in `drive()`. Stream returns a wake time; the driver clamps it to `[FLOOR_US, 100 ms]` and asks `ReadTimeout` whether a `setsockopt` is needed. The `timeout_sets` counter goes from the driver to the session Meter directly. Socket adoption does not move: bind or `take_data`, then rp-net's policy calls, at the one point ADR-2 names (1271-1293). Stream never sees a socket; it sees datagrams as values.

## 7. Exits and teardown

```rust
impl Stream {
    pub(crate) fn step(&mut self, now_us: u64, input: Input<'_>, io: &mut impl StreamIo) -> Step {
        if let Some(e) = &self.ended { return Step::Ended(e.clone()); }
        match self.pass(now_us, input, io) {
            Ok(wake) => Step::Wake(wake),
            Err(end) => Step::Ended(self.close(now_us, end, io)),
        }
    }
    fn pass(&mut self, now_us: u64, input: Input<'_>, io: &mut impl StreamIo) -> Result<u64, End>;
    fn close(&mut self, now_us: u64, end: End, io: &mut impl StreamIo) -> Ended;
}
```

`close` does, in order: `io.closing()` (stops and joins the input thread, today 1641); `link.close(now_us, socket_ok, io)` with `socket_ok = !matches!(end, End::RecvFailed { .. })` (DISCONNECT if owed, then `takion.close()`); `io.sample()` with `stream_end: true`. The 50 ms sleep is IO, so the driver does it when `disconnect_sent` is true.

Why every exit reaches it:

1. `Step::Ended` is constructed in one place, after `close`.
2. `pass`, Link and MediaRx return `Result<_, End>`. `?` is correct by construction; `try_break!` and its labels are deleted. The class of bug in 620e1e4 (a `?` that leaves the function) cannot be written, because leaving `pass` is how you get to `close`.
3. The driver has no `?` and no `return` between `start` and `Ended`. Its two own failures (`recv`, `set_read_timeout`) are fed back in as `Halt`.
4. `Drop for Stream` has `debug_assert!(self.ended.is_some() || !self.started || std::thread::panicking())`. Any test that abandons a started stream fails.

`End` keeps the cause typed. It is `Clone` because a repeated `step` returns the stored value, so it cannot hold an `io::Error`; only `{e}` of that error is used today (1511, 1512), so it travels as a `String`. `TakionError`, `TakionState` and `StreamError` already derive `Clone`.

```rust
#[derive(Clone)]
pub(crate) enum End {
    Stopped { connected: bool },
    NewPicture,
    StepDown,
    NoVideo,
    HandshakeTimeout(TakionState),
    CtrlEnded { connected: bool },
    LinkSilent { quiet_us: u64 },
    TakionClosed { err: TakionError, connected: bool },
    ConsoleClosed { reason: String, connected: bool },
    Handshake(StreamError),
    /// `hs.start()` could not build BIG from the session's fixed inputs.
    BigBuild(StreamError),
    Send { what: &'static str, err: TakionError },
    RecvFailed { msg: String, connected: bool },
    Shell(String),
    /// `Stream::new` or `Link::new`: Takion would not construct.
    Setup(String),
}

impl End { pub(crate) fn into_result(self) -> Result<(), Fail>; }
```

`into_result` reproduces the table in 3.3 value for value and string for string. It is the only place under `stream/` that calls `other()` or `fatal()`:

| `End` | Connected | Before connected |
| --- | --- | --- |
| `Stopped` | `Ok(())` | `Fail::Stopped` |
| `NewPicture`, `StepDown`, `NoVideo` | the same-named `Fail` | the same-named `Fail` |
| `HandshakeTimeout(state)` | n/a | `Fail::Rejected("stream handshake timed out (takion ..)")` |
| `CtrlEnded` | `ConnectionLost` | `other("ctrl ended during the stream handshake")` |
| `LinkSilent` | `ConnectionLost` | n/a |
| `TakionClosed` | `ConnectionLost` | `Fail::Rejected("takion disconnected: ..")` |
| `ConsoleClosed` | `other("the console ended the stream: ..")` | `Fail::Rejected("console disconnected: ..")` |
| `Handshake(e)` | `Fail::Rejected(e)` | `Fail::Rejected(e)` |
| `BigBuild(e)` | n/a | `fatal(e)` |
| `Send { what, err }` | `other("{what}: {err}")` | `other("{what}: {err}")` |
| `RecvFailed` | `ConnectionLost` | `other("udp receive: ..")` |
| `Shell(msg)` | `other(msg)` | `other(msg)` |
| `Setup(msg)` | n/a | `fatal(msg)` |

Two arms are fatal, the two that fail on the session's fixed inputs: `BigBuild` and `Setup`. Everything else that was `other()` stays `other()`, so the reconnect budget may retry it. The setup sites left in `stream()` keep what e462720 gave them: `random()` is fatal, the socket calls are `other`.

Precedence when several exits are true in one pass, pinned by a table test:

1. ctrl ended
2. handshake deadline
3. no video, but only while the link is not silent
4. stop
5. picture change
6. silence
7. timer-driven exits (loss watch, send errors)

`Halt::Stop` and `Halt::NewPicture` check 2 and 3 first, as today's loop does. Two things differ from today.

Silence comes after the halts. Today it is judged at the failed `recv`, before the next pass's halts; with `Tick { idle }` the halts of the next pass come first. A stop that arrives during the last silent wait gives `Ok(())` where today it gives `ConnectionLost`. Ctrl ended and a picture change beat silence in the same way.

Silence beats no video. Both limits are 3 s, and on a console that goes quiet right at connect they expire within microseconds of each other. `NoVideo` makes policy restart at 1080p (`engine/policy.rs:178`); a dead link must end as `ConnectionLost`. So the Watchdog reports `NoVideo` only while the time since the last datagram is under the silence limit, and reports `LinkSilent` on the idle Tick otherwise.

## 8. Recording format and rp-bench

### 8.1 What is recorded

The tap sits where Link hands a message to MediaRx: after the MAC check, after decrypt, after the AV header parse. It records what MediaRx consumes and what MediaRx decided.

| Record | Dir | Body | Drives replay |
| --- | --- | --- | --- |
| `Info` | in | codec, fps, assembly deadline, each video profile (width, height, header), the audio header | yes, first record |
| `Av` | in | `AvHeader` fields in a fixed explicit layout (not the struct's memory; `key_pos` written as 0), payload | yes |
| `NeedsIdr` | in | the value Stream read from `io.needs_idr()`, when it changes | yes: passed to `MediaRx::poll` |
| `Ask` | out | `Corrupt { from, to }` or `Idr` | no; compared |
| `End` | n/a | the live run's frames, corrupt frames, and records the recorder dropped | no; compared |

Not recorded: raw datagrams, MACs, keys, the handshake, heartbeats, rumble and trigger DATA messages, mic, controller input. A recording never holds key material. It does hold decrypted game video and audio, so it is the user's content: made only with `rp play --record <path>`, a local file, never committed.

Direction is a byte on every record so outbound kinds can be added without a new version.

### 8.2 Layout and versioning

Little-endian. File header: magic `RPREC\0` (6 bytes), `version: u16`, `flags: u32`, `start_unix_ms: u64` (informational). Then records: `len: u32, kind: u8, dir: u8, reserved: u16, t_us: u64, body[len]`. `t_us` counts from the stream's start.

A reader skips a `kind` it does not know by `len`, so adding record kinds does not bump the version. Changing an existing body's layout or meaning does. The reader rejects any other version with a message that names both; there is no migration, because a capture is cheap to retake and the CI fixture is generated.

### 8.3 The writer and the hot path

With recording off the cost is one `Option` branch per AV packet. With it on, the rx thread copies the header and payload into a preallocated SPSC byte ring (8 MiB default) and returns; `rp-record` writes the file. A full ring drops the record and counts it. The count is written in `End`, and rp-bench refuses to gate on a recording with drops. This is one extra copy per packet that exists only while recording.

### 8.4 How rp-bench drives MediaRx

`recording::replay` keeps the last `NeedsIdr` value (false at the start). Before each `Av` record at `t` it calls `media.poll(d, needs_idr, io)` for every `media.next_deadline()` at or before `t`, then `media.poll(t, needs_idr, io)`, then `media.av(t, ..)`, then drains `media.asks()`. That is the live pass order with the socket removed. No wall clock is read and the decoder's wishes come from the file, so the same file gives the same counters on any machine.

Comparing the replay's asks with the recorded `Ask` records: corrupt-frame asks must match exactly, in order and in range, because they follow from the AV records and their timestamps alone. IDR asks are compared by count only. The pacer fires on a Tick, and the live run's Tick times are not recorded; replay polls at record times and assembly deadlines, so an IDR ask can land on a different poll than it did live.

Two modes:

- `rp-bench count <file>`: `CountIo`, virtual time, as fast as it reads. This is the CI gate.
- `rp-bench decode <file>`: a Pipeline with a real `VideoSink`, paced to `t_us`. Dedicated machine only. A follow-up to the first rp-bench PR.

### 8.5 What it measures

Deterministic, gated in CI by exact equality with a committed golden file:

- frames emitted, recovered by FEC, failed, skipped waiting for an IDR, units rejected (`FrameStats`);
- asks sent: corrupt reports and IDR requests. Against the recorded asks, corrupt reports must be equal one for one and IDR requests equal in count (8.4);
- audio frames, haptics frames, rumble events;
- assembly latency per frame in recorded µs (first unit to complete): p50, p99, max;
- allocations inside `av` and `poll` after warm-up, counted with the allocator from `rp-proto/tests/zero_alloc.rs`: must be 0;
- bytes handed to `io.frame` against bytes received, which is the copy count for this stage.

Wall-clock, dedicated machine, a regression over 10% blocks a release (ADR-6): ns per `av()` call p50 and p99 in count mode; decode and glass latency, queue depth and frames dropped (pool, gated) in decode mode.

The CI fixture is synthetic: a generator in rp-bench builds AV packets with `rp_proto::fec::encode` and a seeded loss, reorder and delay pattern, and writes a recording. Real captures stay on the machine that took them.

## 9. Tests the interfaces enable

All run in `cargo test --workspace` with no socket, thread or sleep. Each regression test is proven with `.harness/bin/prove-test.sh` against a revert of its fix.

| Bug | Test | Why it could not exist before |
| --- | --- | --- |
| DISCONNECT skipped on send errors (620e1e4) | `every_exit_after_connect_tears_down`: for each `End` reachable after the handshake, script a connected stream, inject the cause, assert that `closing()` came first, that the last datagram `FakeConsole` decodes is a DISCONNECT, and that `Ended.disconnect_sent` is true. `ConsoleClosed` and `RecvFailed` assert the opposite. A second table does the same before the handshake finishes (no DISCONNECT, Takion closed). | No test could call `stream()`. The seven `?` exits were found by reading. |
| Overflow treated as fatal (fixed by c0c3e6d) | `a_console_that_stops_acking_does_not_end_the_stream`: `FakeConsole` stops acking; Ticks carry the stream past the resend buffer's capacity in heartbeats and IDR asks. Assert `Step::Wake` throughout, `NetSample::untracked` rising, and that the stream ends only by `LinkSilent` with a DISCONNECT attempted. | A peer that stops acking is the simplest loss script there is, and it needed a live console to run. |
| Mic frame outliving a mute (582d083) | Two tests, one each side of `StreamIo::mic`. Stream side: `stream_sends_what_mic_yields_and_keeps_nothing`: `ScriptIo` yields a packet, then reports closed, then yields another; the transmits are exactly those two, only after connect, and the wake is at most 5 ms while open. Adapter side: `LiveIo::mic` over a real `MicIn` with a pusher thread and a muting thread; no frame pushed before a mute comes out after it. | See the note below. |

Note on the mic race: the race itself was inside `MicIn` (check, then lock) and `mic.rs:141` already reproduces it. A Stream test cannot create that interleaving. What was missing was the loop's half of the bargain. The race became observable when the loop stopped draining a closed mic's queue; that assumption ("closed means empty") lives in a comment at 1431. With `StreamIo::mic` it is a contract on one method with a test on each side.

Further tests that fall out:

- exit precedence and the `End` to `Fail` table (section 7), row by row, including silence against no video;
- Watchdog: its three trips as a table; no silence trip on `Tick { idle: false }` after a long gap;
- handshake: BIG fragments by MTU, profiles reach MediaRx before the AV that the new keys release, a bad BANG is `Rejected`;
- `Streaming` at connect up to 1080p and at the first frame above, once per stream;
- heartbeat at 1 Hz, RTT from its ack;
- IDR: one ask at connect, then at most one per 250 ms while `needs_idr` is true;
- MediaRx: `av` and `poll` allocate nothing after warm-up; the two existing engine tests (`audio_and_haptics_indexes_do_not_interfere`, `untracked_sends_add_up_across_streams`) move here;
- replay determinism: two runs of one recording give identical counters.

## 10. PR plan

Numbering against the first revision of this spec: old 1 is 1; old 2 and 3 are 2; old 4 is 3a and 3b; old 5 is 4; old 6 is 5; old 7 is 6.

Every PR: `.harness/bin/gates.sh` and `.harness/bin/smoke.sh` after the last edit, verdict lines quoted. Live checks need a slot in the device queue, `RP_MEDIA_MAX_DRAWABLES=3`, 15 s between connects, and a person for picture, sound and rumble.

All files are in the rp-proto/rp-cli/rp-core session's crates except the workspace `Cargo.toml` line for rp-bench.

| PR | Scope | Files | Must stay identical | Verify | Risk |
| --- | --- | --- | --- | --- | --- |
| 1. Session µs clock | `Ctx::base`. The stream clock becomes µs since it. `IdrPacer` and `Meter` take `now_us`. | `engine.rs` (Ctx, Meter, the clock in `stream()` and `spawn_input`, the final report in `run()`), `idr.rs` (IdrPacer only). Not `pipeline.rs`. | Every `SessionStats` and `Report` value, IDR cadence, frame arrival instants. | Converted IdrPacer and Meter tests; a new test that Meter intervals are right across two streams; one 30 s live run reading the report lines. | Low. Anything that assumed the stream clock starts near 0. |
| 2. Safe exits and Watchdog | The loop's locals become a struct, its body a method returning `Result<_, End>`, the teardown one function. `try_break!` goes. `End` and Watchdog are declared in a new `stream/mod.rs`; the loop stays in `engine.rs`. | `engine.rs`, new `stream/mod.rs`, `lib.rs` (the `mod` line, `log!`) | Each row of 3.3, the wake time, and exit precedence: the silence check stays in the recv-timeout arm, where it calls the Watchdog. The teardown keeps today's order: DISCONNECT, 50 ms sleep, `takion.close()`. No behaviour change. | `End::into_result` table test; Watchdog table tests including the suspended-thread case; live: stop, wait 15 s, reconnect at first try; a picture change. | Low to medium. A large mechanical diff in the one function that has no tests yet. |
| 3a. Meter split | `NetSample` as a plain struct. `Meter` splits into per-stream counters that produce a sample and a session Meter that merges it with `PipeStats` and audio stats into `Stats`, `Report` and `NetCheck`. All inside `engine.rs`; no trait yet. | `engine.rs` | Every `Stats`, `Report` and `NetCheck` value, emitted in the order NetCheck, Stats, Report as today. Except: the report always lands on the same pass as every second stats sample (section 13, change 5). | Report lines of a 30 s live run compared field by field with a run of the previous commit; the Meter tests. | Medium. This is where a number can shift. Doing it alone makes a shift attributable. |
| 3b. MediaRx and LiveIo | `MediaRx`, `LiveIo`, `ScriptIo`, and `StreamIo` with only what MediaRx calls: `frame`, `audio`, `haptics`, `configure`, `event`. The loop passes `pipe.needs_idr()` to `MediaRx::poll` itself. `streaming_at` is stamped in `LiveIo::event`. | new `stream/media_rx.rs`, `stream/io.rs`, `engine/live_io.rs`; `engine.rs` loses `Out`, `AvAudio`, `Rx::on_av`, the pacer | Frames (bytes, index, IDR flag, arrival), audio pushes, rumble, configure calls on a profile switch, ask order. | MediaRx tests with `ScriptIo`; a zero-allocation unit test; live 30 s: 0 drops; a person checks picture, sound, rumble. | Highest for the hot path. Static dispatch must hold. |
| 4. Link | `Link` takes Takion, the handshake, heartbeat, congestion send and DISCONNECT. `StreamIo::transmit` lands here. `FakeConsole` test peer. | new `stream/link.rs`; `stream/io.rs`; `engine.rs` loses `Pending`, `send()`, the handshake arms | The message sequence of a handshake; exits 7 and 11a to 16; RTT. Except: a Takion handshake that gives up ends the stream in the top half of that pass (section 13, change 4). | Link tests against `FakeConsole`; live connect, stop, reconnect; a PS4 and a PSN run if a person can provide them. | Medium to high. Handshake ordering, and two paths (PS4, PSN) that CI cannot reach. |
| 5. Stream::step and the driver | `Input`, `Step`, `Stream::step`, `drive()`. The loop struct moves into `stream/mod.rs` and Watchdog becomes private. `StreamIo` gains `connected`, `closing`, `mic`, `sample` and `needs_idr`; the input thread and its guard move into `LiveIo`. `stream()` is setup plus `drive()`. | `stream/mod.rs`, `stream/io.rs`, `engine.rs`, `engine/live_io.rs` | Pass order, wake clamp, `timeout_sets` per second, teardown. Except three changes: silence is judged on the next Tick, after the halts (section 13, change 1), asks raised in a Tick are sent in that Tick (change 2), and `takion.close()` moves ahead of the 50 ms sleep, which the driver now does (change 3). | The three bug tests of section 9 and the precedence table; live: 30 s with 0 drops, stop and reconnect, picture change, mic, Wi-Fi off for 5 s (a person). | Medium. Timing of the pass. |
| 6. Recording and rp-bench | Format, writer tap, reader, `replay`, `rp play --record`, the rp-bench crate with count mode, the generator and golden file. The `pub`, `#[doc(hidden)]` export of `rp_core::stream::{MediaRx, StreamIo, recording}` lands here. | new `stream/recording.rs`, `crates/rp-bench/`; `stream/mod.rs` (tap), `lib.rs` (export), `rp-cli`, workspace `Cargo.toml`, `GLOSSARY.md`, ADR-6's status in `docs/architecture.md` | A stream without `--record`: one branch per AV packet and nothing else. | Round trip and determinism tests; the zero-allocation check through the public surface; live 30 s with `--record`: 0 recorder drops, unchanged frame drops; a replay of that file matches its `End` record. | Low for the engine. Scope: decode mode is a follow-up. |

Why the order differs from the five-step plan:

- PR 1 grew. `Meter` cannot go to µs on a per-stream clock (section 6), so the clock change comes with it.
- PR 2 is early and carries more. `try_break!` uses a loop label, and a label cannot cross a function boundary. Every fallible send that PRs 3b and 4 move into a method would need its error carried back to a call site inside the macro. With the body already a function that returns `End`, those moves use `?`, and the 620e1e4 class is closed before the risky moves start. Watchdog rides along because its three trips are three of the exits being rewritten.
- Old PR 4 is split. The Meter split is where stats can drift, and MediaRx is where the hot path can slow down. Apart, a regression points at one cause.
- PR 5 is new. The five-step plan had no step where `Stream` itself and the driver appear. It is separate from Link because it is the one that changes when things run.
- MediaRx stays before Link, as planned: it has two callers and it is what rp-bench needs.
- rp-bench stays last. It depends only on 3b, so it can be built in parallel with 4 and 5 if the payoff is wanted sooner; its tap then sits in `Rx::event`'s AV arm until PR 5 moves it.

## 11. Glossary changes

- **Stream**: add that `step` takes `Tick`, `Datagram` or `Halt` and returns the next wake time or `Ended`, and that every exit goes through one close.
- **Link**: add the DISCONNECT and "delivers decrypted AV and STREAMINFO upward". Note that it is unrelated to the public `Link` enum (wired or Wi-Fi).
- **MediaRx**: add IDR pacing and that corrupt and IDR requests leave as asks which Stream passes to Link. Replace "per-second stats" with "network counters"; the merge with sink stats is the live adapter's.
- **StreamIo**: list the eleven methods, and say that three are inbound (`needs_idr`, `mic`, and the input handle given in `connected`).
- **Recording**: "taken where Link hands messages to MediaRx", and add STREAMINFO, the asks and the `needs_idr` edges.

## 12. Open questions

None. The five from the first revision are decisions 4 to 8 in section 2.

## 13. Behaviour changes, what would change this design, residual risks

Behaviour changes. Each is deliberate and small, and each belongs to one PR:

| # | PR | Change |
| --- | --- | --- |
| 1 | 5 | Stop, ctrl ended and a picture change beat silence (section 7). The silence check moves from the failed `recv` to the next Tick, after that pass's halts. It first can move here, because `Tick { idle }` first exists here; until then it stays in the recv-timeout arm. Silence also beats no video from this PR on. |
| 2 | 5 | Paced IDR asks go out in the same step. Today `pacer.poll` queues `Pending::RequestIdr` in the top half (1428) and it is sent in the bottom half, after the `recv` returns, so up to one wait later (5 ms with the mic open, otherwise up to the next timer or datagram). Now Stream drains `media.asks()` at the end of the Tick. The same holds for a corrupt report raised by the assembler's deadline (1408). |
| 3 | 5 | `takion.close()` runs before the 50 ms linger, not after it (today: sleep at 1647, close at 1649). Nothing is sent or received in between today, so only the order of two local steps changes. It moves here because the sleep becomes the driver's. |
| 4 | 4 | A Takion handshake that gives up in `handle_timeout` ends the stream at once. Today the `Disconnected` it queues (1406) waits for the bottom half of the pass. |
| 5 | 3a | The 1 Hz report and the 2 Hz stats come from one 0.5 s sample, so they always land on the same pass, in the order NetCheck, Stats, Report. Today they are two timers started microseconds apart (1338, 1340), emitted in that same order when they coincide. During the catch-up after a stall (a pass 0.5 s or more late), the report now rides the even sample, so it can come one pass later than the old report timer fired; the number of reports and the sum of their intervals stay the same (`after_a_stall_the_report_rides_the_even_sample`). |

PRs 1, 2, 3b and 6 change no behaviour.

What would change the design:

- A measurement showing `&mut impl StreamIo` is not inlined on the AV path (PR 3b's zero-allocation and ns-per-packet numbers). Then MediaRx takes the adapter as a type parameter of the struct.
- Dropping the fail-fast TODO at `engine.rs:340`. Then Watchdog shrinks to three `if`s in `Stream::pass`.
- A need to replay Link (handshake or resend bugs from a capture). That needs a raw-datagram recording with keys, which is ruled out; Link is covered by `FakeConsole` scripts only.

Residual risks:

- PS4 (Takion v9) and PSN streams go through the same Link code but have no automated coverage; PRs 4 and 5 need a person for both or they ship unverified on those paths.
- The half-open case in 3.3 (Takion up, handshake not finished, no DISCONNECT) is preserved, not fixed.
- `StreamHandshake::handle_data` returns a `Vec` and `Pending::Data` copies each protobuf message (1104). Both are control-path allocations at about 1 Hz from heartbeats. They move into Link unchanged. `MicPacket` owns a `Vec` per frame (about 100 Hz while the mic is open); also unchanged.
- PR 3a closes the six `Meter` field leaks in `.harness/deslop-allow.txt` (lines 20-25: `asm_skipped`, `half`, `idr_requests`, `rtt_us`, `sec`, `total`) only if the per-stream half hands over a `NetSample` and nothing else. The baseline file must be regenerated in that PR.
- There is no known live check that proves a DISCONNECT was sent: the console is busy for 10 to 14 s after any disconnect either way. "Reconnect at the first try after 15 s" is weak evidence; the scripted teardown test is the strong one.

## 14. Notes from PR 3b

Where the code differs from section 5.4, and why. None of these changes behaviour.

- `MediaRx::poll` does not end a rumble. Today a rumble ends only on the next AV packet (`HapticsRumble::tick` in the AV path), and ticking it from `poll` would end it on a timer instead, which is a behaviour change. `av` ticks it on every packet, video too, as before. If that change is wanted, it belongs with PR 5's other timing changes.
- The per-stream `NetMeter` from PR 3a moved into `MediaRx` whole, so `the_split_meter_composes_what_the_old_one_did` still runs it unchanged. It includes the heartbeat RTT pairing and the count of IDR requests sent, which the loop feeds through `MediaRx::net()` until PR 4 gives the heartbeat to Link. IDR requests are still counted when they are sent, not when MediaRx asks, so a stream that ends partway through a batch reports the same count as before.
- `loss()` and `counted(&Loss)` became one method, `congestion(now_us, &mut CongestionControl) -> Option<CongestionPacket>`: it polls congestion control on MediaRx's loss tracking and counts what it reported. Handing out `&mut PacketStats` was a field leak (deslop), and the count always followed the poll.
- `sample(now_us, stream_end, untracked) -> NetSample` instead of `sample(now_us) -> MediaSample`: until Link exists, the untracked count comes from Takion in the loop.
- `MediaConfig` carries `start_us` for the "first frame assembled at N ms after takion start" line.
- Asks keep their old place. After every `av` and `poll`, the loop moves `asks()` into its `Pending` queue, so a corrupt report or IDR ask is sent in the same order among the datagram's other work as before. The connect-time IDR goes out at once inside the connect handling, as it did.
- `LiveIo` has three inherent methods besides the trait: `flush`, `sample` (composes through the session Meter, as `on_sample` did) and `read_timeout_set` (the Meter is now LiveIo's). The loop keeps its own once-per-stream `Streaming` flag; `LiveIo::event` stamps `streaming_at`.
- `log!` moved to the crate root here, not in PR 2.
- The loop reads `pipe.needs_idr()` on every tick, before connect too, to pass it to `poll`. It is two relaxed atomic loads, and the result is ignored until connected.
- The loop's own `Pending` queue is still taken with `mem::take` per datagram, so it reallocates as before. Only MediaRx's ask queue is preallocated; removing the loop's reallocation is deferred to PR 5, when the loop moves into `stream/`.
- `audio_and_haptics_indexes_do_not_interfere` moved to the MediaRx tests with `AvAudio`. `untracked_sends_add_up_across_streams` stays in the engine tests: since PR 3a it tests the session Meter, not MediaRx.
- deslop reports `shallow-module` on `rp_core::stream` (22 of 35 functions called from outside). Before this PR the module already showed its Watchdog (8) and `End::owes_disconnect`. MediaRx adds 10, and three NetMeter facts reach it through `net()`. The finding is the interim state between PR 3b and PR 5: PR 4 takes the heartbeat facts into Link, and PR 5 moves the loop into `stream/` and makes Watchdog private.

## 15. Notes from PR 4

Where the code differs from section 5.3, and why. One behaviour change, section 13's change 4: `Link::poll` returns `End::TakionClosed` when Takion's handshake gives up in `handle_timeout`, so the stream ends in the top half of that pass. Before, the `Disconnected` waited in the loop's `Pending` queue until after the `recv` (up to 100 ms later, and a recv error in that wait could end it as `RecvFailed` instead). The `End` and its `Fail` are unchanged. `a_takion_handshake_that_gives_up_ends_the_stream_in_poll` pins it and fails against the old queueing. Nothing else changes behaviour, but for one reorder at connect: `Streaming` is now announced inside `up(Connected)`, one `sendto` before the connect-time IDR request goes out (before, the asks went first). Events are batched and flushed later, and that send can only fail when Takion is not connected, so nothing outside can see it.

- The heartbeat RTT pairing and the IDR count stay in `NetMeter`. Moving them into Link would change `the_split_meter_composes_what_the_old_one_did` (it drives `NetMeter::heartbeat_sent`, `acked` and `idr_requested`) and `the_sample_counts_bytes_frames_and_assembly_latency` (it uses `MediaRx::net()`), and this PR keeps every existing test unchanged. Link owns the heartbeat timer and its send, and reports the three facts: `heartbeat()` returns the seq it sent, `LinkEvent::Acked { seq }` carries each data ack, and `LinkEvent::Sending(Ask)` comes just before an ask goes out, so IDR requests are still counted when sent. The loop feeds them into `MediaRx::net()`. So `net()` stays, and so does the `shallow-module rp_core::stream` line in `.harness/deslop-allow.txt`. Moving the pairing into Link, with `Link::rtt_us()` as section 5.3 has it, needs those two tests changed. That fits PR 5, which rewrites the sample path anyway.
- `poll` is split into `poll` (Takion's timers), `congestion(io, report)` and `heartbeat(now, io)`. The loop calls MediaRx's `poll` between Takion's timers and the congestion report, and the loss watch can end the stream between the report and the heartbeat. One `poll` would reorder those. `congestion` takes a closure that builds the report (`MediaRx::congestion` from PR 3b) and returns `Loss`.
- The deferred queue still holds asks. MediaRx's asks from the top half go in with `Link::queue`, and asks raised by AV during `handle_datagram` are pushed through the `&mut Vec<Ask>` that `up` receives. Both are sent in `Link::work` in today's order among the datagram's other work. Asks raised on `LinkEvent::Connected` go out at once, as the connect-time IDR did. `up` is `FnMut(LinkEvent, &mut I, &mut Vec<Ask>)` and gets that third argument for this reason. PR 5 drains asks at the end of the Tick (change 2).
- `datagram` only feeds Takion. The queued work runs in `work`, which the loop calls after every `recv`, including one that timed out, as the old bottom half did. `work` takes one `now_us` for the whole queue. The old loop read the clock again for each round of the queue, and postponed AV released by the keys was stamped with the receive time, not the work time. These differ by microseconds.
- `close` is split into `disconnect(now, &End, io) -> bool` and `close()`. The 50 ms linger still sits between them, because moving `takion.close()` ahead of it is change 3 (PR 5). `disconnect` decides with `End::owes_disconnect(connected)`, the rule `every_end_maps_to_the_fail_and_disconnect_it_had_before` pins, not with a `socket_ok` flag. It returns true when a DISCONNECT was owed and attempted, so the loop sleeps as before even if the send failed.
- The input thread starts after `Link::work` returns, from `Link::feedback_tx()`, not inside the connect handling. It still starts after the connect-time IDR is sent. It used to start before the rest of that datagram's queued work. Its first send already raced the rx thread's, so this adds no new ordering. If later work in the same queue ends the stream, the thread is never started instead of being started and joined.
- `LinkConfig` takes the raw random tag. `Link::new` sets the low bit. It also takes `takion_version: u8` and `path_mtu: usize`.
- `Link::state()` stays for the handshake timeout's message. `Watchdog::is_connected` is gone: the loop reads `Link::is_connected`.
- `StreamIo::transmit` is required, as section 5.2 has it. The two MediaRx test adapters (`ScriptIo`, `CountIo`) gained an empty `transmit`; no test body changed. `LiveIo` holds `&UdpSocket` and the session's `SendErrors`, and the loop keeps the same socket for `recv` and the read timeout.
- `FakeConsole` (in `stream/link/tests.rs`) answers INIT and COOKIE, sends BANG and STREAMINFO with the console's half of the keys, MACs its DATA and acks, and reads Link's datagrams back by message type, reassembling BIG. rp-core gains `prost` as a dev-dependency (the version rp-proto uses) to build and read those messages. It sends no AV, so "profiles reach MediaRx before the AV the new keys release" is covered only by the order of `up` events (STREAMINFO before `Connected`), not with postponed AV.

## 16. Notes from PR 5

`Stream::step` and the driver. The loop left `engine.rs`: `Stream` (in `stream/mod.rs`) owns Link, MediaRx, the Watchdog (now private), the loss watch and the sample timer; `engine::drive` owns the socket, the clock, the halts, the read timeout, the per-pass flush and the 50 ms linger. `stream()` is setup, `Stream::new`, `LiveIo::new`, `drive`, the end's log line, the linger and the flush.

The three behaviour changes of section 13, each pinned by a test that fails when the code is put back the old way (checked by mutation, since the old loop could not be called from a test):

| # | Change | Test |
| --- | --- | --- |
| 1 | Silence is judged on the next `Tick { idle: true }`, after that pass's halts, so a stop, a picture change or ctrl ended during the last silent wait wins. Silence also beats no video: `Stream` ignores the Watchdog's no-video trip while the link is silent. | `a_stop_after_a_silent_wait_ends_as_stopped_not_lost`, `silence_beats_no_video` (and rows of `exit_precedence`) |
| 2 | Asks raised in a Tick (the IDR pacer, the assembler's deadline) are sent at the end of that Tick (`Link::queue` then `Link::work`), not after the next `recv`. | `a_paced_idr_ask_goes_out_in_the_same_tick` |
| 3 | `takion.close()` runs in `Stream::close`, before the driver's 50 ms linger. The `stream_end` sample moves before the linger with it; it composes nothing, so nothing outside sees that. | `takion_is_closed_before_the_linger` |

Where the code differs from sections 5 to 7, and why. None of these changes behaviour.

- Precedence lives in `Stream`, not the Watchdog. `Watchdog::check` still reports no video regardless of silence (its PR 2 test `precedence_handshake_before_no_video_and_silence_is_separate` is unchanged); `Stream::deadlines` drops that trip while `Watchdog::silent` holds. `Halt::Stop` and `Halt::NewPicture` run the deadlines first; `CtrlEnded`, `RecvFailed` and `Shell` do not, as before.
- The driver logs "stop requested", "picture change requested" and "nothing from the console" from the `End` the step returned, after the teardown instead of before it. It logs only when that end is the one that won, as before.
- `io.connected(t, InputTx)` is called after the datagram's work, with the connect time `t`, as PR 4 left the input thread. `LiveIo::connected` also does `Pipeline::mark_connected(t)`, which used to run inside the connect handling. The instant is the same; the only difference is a stream that the same datagram's later work ends: it is no longer marked connected. That stream ends before any frame, so only the final report's `first_*_ms` of a session whose last stream died that way could differ.
- The heartbeat RTT pairing and the IDR count moved from `NetMeter` into `link::LinkMeter`, read through `Link::facts() -> LinkFacts { rtt_us, idr_requests, untracked }`, which `MediaRx::sample` takes. `MediaRx::net()` is gone. `LinkEvent::Acked` and `LinkEvent::Sending` still go up because three PR 4 Link tests observe them; `Stream` ignores both, so outside tests they are marked `expect(dead_code)`. Dropping them is a test-only change for a later PR (PR 6's tap may want `Sending`).
- Test edits allowed for this PR: `the_split_meter_composes_what_the_old_one_did` drives a `LinkMeter` beside the `NetMeter` (same lines asserted); `the_sample_counts_bytes_frames_and_assembly_latency` feeds `packets` through `m.out.net` and passes the link's facts in. `a_gap_asks_for_a_corrupt_report_then_an_idr_and_skips_until_one_comes` changed only its `sample` argument (`LinkFacts::default()` for `0`).
- `LossWatch` moved from `engine/resilience.rs` to `stream/loss_watch.rs` with its five tests, unchanged, so `stream` does not depend on `engine` (a module cycle).
- `FakeConsole` moved from `stream/link/tests.rs` to `stream/fake_console.rs` (test-only) so the Stream tests share it; it gained `audio()` and `streaminfo_of()`. The Link tests' bodies are unchanged.
- The per-datagram reallocation of the work queue is gone: `Link::work` swaps the queue with a kept batch `Vec`, so both keep their capacity. `Work::Data` still copies each protobuf message (section 13's residual risk).
- `LiveIo::new` takes two structs (this stream's parts, the session's borrows) and the input socket. `sample` moved onto the trait; `flush`, `read_timeout_set` and `verbose` stay inherent.
- Postponed AV is now tested: `postponed_av_is_released_by_the_keys_in_the_bang_step` sends audio that overtakes BANG and sees it reach `io.audio` in BANG's step. Finding: postponed video is dropped only when BANG arrives before STREAMINFO: `header_ready` is still false when BANG's keys release it, so MediaRx drops it (as on main; the connect IDR and the 250 ms pacer re-ask, so a lost first IDR heals). When STREAMINFO overtakes BANG, rp-proto stashes it and returns it in BANG's own batch (`handshake_with_early_streaminfo`), and the profiles-first loop in `Link::on_data` is what lets the released video be assembled. That loop is load-bearing; keep it. Unchanged here.
- Not reached by a `step` script, so `every_reachable_end_tears_down_in_order` lacks them: `StepDown` (needs seconds of lossy AV), `BigBuild`, `Send`, and `TakionClosed` (Takion gives up at 15 s, after the 10 s handshake deadline; Link's own test covers it). Their `Fail` mapping is in `every_end_maps_to_the_fail_and_disconnect_it_had_before`, unchanged.
- The glossary edits of section 11 are left for PR 6, which touches `GLOSSARY.md` anyway.

## 17. Notes from PR 6

Recording and rp-bench. No behaviour change for a stream without `--record`: the tap is `Option<Tap>` in `Stream`'s upper half, `None` unless `Tuning::record` is set, so it costs one branch per AV packet, per ask drain and per Tick's `needs_idr` read. Existing tests are unchanged.

Where the code differs from sections 5.5 and 8, and why:

- The replay drives `MediaRx`, as 8.4 says, not `Stream::step`. Replaying through `step` would need the datagrams, and those need the keys (decision 3, and section 13: Link is covered by `FakeConsole` only).
- Two record kinds besides 8.1's. `Start` comes first and carries the media settings (codec, fps, assembly deadline, and since the concealment work `drop_frame_every` and `idr_wait_on_loss`), because AV can arrive before STREAMINFO and the replay needs its `MediaRx` before `Info`. `Info` carries STREAMINFO only. `Connected` marks the connect time: without it the replay's IDR pacer never starts and no IDR count could match. Kinds: Start 1, Info 2, Connected 3, Av 4, NeedsIdr 5, Ask 6, End 7.
- Concealment (RefGate) needs no record of its own: it sits in MediaRx's frame path, so the same AV and the same two settings give the same skips on replay. Its 150 ms IDR fallback runs on `poll` time, so like the pacer it counts toward IDR asks, which are compared by count only.
- `replay(rec, io)` builds its `MediaRx` from `Start` instead of taking one, and has no `pace` argument (decode mode is the follow-up). It polls every assembly deadline at or before each record's time, not only before `Av`, so a deadline report recorded at the live Tick pairs with the replayed one. A `NeedsIdr` edge is followed by `poll(t)` with the new value: live, the Tick writes the edge and polls next, so the pacer sees the value when it changed, not at the next AV packet.
- `Reader::next` is `next_record` (clippy: confusable with `Iterator::next`; the record borrows the reader, so it cannot be an iterator).
- `Writer::create(path, ring_bytes, start_unix_ms)`: the caller passes the informational wall clock, so nothing under `stream/` reads one (`the_recorder_reads_no_clock`). It opens with `create_new` and, on Unix, mode 0600: an existing file is never overwritten (`an_existing_file_is_never_overwritten`), and `rp` takes only a `.rprec` path for `--record` (`record_takes_only_an_rprec_path`), so a mistyped path can never truncate a pairing file or anything else.
- `--record` is CLI-only (`Tuning::record`; the FFI never sets it). rp-core says a recording failure or drops with `eprintln!`, whatever the verbose flag, because someone asked for the file. `Tap::finish` joins `rp-record` on the stream thread inside `Stream::close`, after `link.close()`, so a stalled disk stalls that stream's teardown (only with `--record`).
- The ring is a pool of 64 KiB chunks over two bounded std channels (8 MiB in all), not a hand-written byte ring. `push` copies into the current chunk; a full chunk goes to `rp-record` and an empty one comes back. No allocation (`push_allocates_nothing`); handing a chunk over can take std's waker mutex for a moment when `rp-record` sleeps. No free chunk, or a record larger than a chunk: dropped and counted into `End`. The teardown writes `End` and joins `rp-record`, which only happens with `--record`.
- Each stream of a session gets its own file: the first at the given path, the n-th at `<stem>-<n>.<ext>`. A file that cannot be created is said on stderr and the stream goes on.
- `rp_core::stream` is `pub` and `#[doc(hidden)]`; `io`, `media_rx` and `recording` are `pub` inside it, and `link`, `ref_gate` and `Stream` stay crate-private. `StreamIo` being public makes `Configure`, `InputTx`, `NetSample` and `LinkFacts` public too; `InputTx`'s fields stay crate-private, since only rp-core builds one.
- rp-bench reports the assembly latency as a sum and a mean, not p50/p99/max: `CountIo` does not see the replay's time. CI replays an H.265 case too (`h265_loss_replays_with_and_without_concealment`): the access units of rp-proto's `testdata/phase0_cut.h265` (already in the repo, cut after each slice header) with seeded unit and whole-frame loss, with RefGate on and with `idr_wait_on_loss`, each with and without `drop_frame_every: Some(7)`. All four match their live side, corrupt asks one for one and IDR asks by count; the skips are RefGate's (`concealed`) only when it is on. Observation for the concealment's owners, not changed here: on this cut capture with `drop_frame_every: Some(7)`, RefGate on delivers 11 frames and `idr_wait_on_loss` 61; without the knob both deliver 70.
- The synthetic recording's live side is a `MediaRx` run on a live stream's schedule (a Tick at every wake: the deadline, or 5 ms), so replay and recording poll at different times and the comparison is real. Its `needs_idr` windows are shorter than the 250 ms pacer interval, so both fire once per window.
- Tests: `a_recording_holds_no_key_material_and_no_raw_datagrams` (no 8-byte window of the handshake key, either ECDH private key, the shared secret, the rpcrypt inputs, or either direction's GkCrypt key base, IV and first GMAC key, and no console datagram, raw or encrypted, is in a recording of a scripted session that carries audio and a non-zero video unit, which the file holds decrypted), `a_recorded_session_replays_to_what_it_did_live`, the format tests in `stream/recording/tests.rs`, and in rp-bench the golden counters, determinism and `av_and_poll_allocate_nothing_after_warm_up` through the public surface.
- Not done here: the live 30 s run with `--record` (needs the device queue and a person), and `rp-bench decode`.

## 18. Notes from the PR 6 follow-up

Post-merge review of the recording and replay. Recording format version 2.

- Replay fidelity: live, the assembly deadline and the IDR pacer fire at the next Tick, not at the deadline itself, so a unit that arrives between the deadline and that Tick still completes its frame. The old replay polled at every deadline and before every `Av`, and reported a corrupt frame the live run never had. Now a Tick whose `MediaRx::poll` fired something (it returns true then) writes a `Poll` record (kind 8, no body), and the replay polls only at `Poll` records, with the last `NeedsIdr` value. A poll that fired nothing changed nothing, so leaving it out of the file is exact. This replaces 8.4's rule and the replay rule in section 17. The pacer now polls at the live Tick times too, so IDR asks match through a `needs_idr` window longer than 250 ms with no AV. Tests: `a_unit_after_the_deadline_but_before_the_tick_completes_its_frame_on_replay_too` and `idr_asks_match_through_a_long_needs_idr_window_with_no_av` (both failed on the old rule with the reported messages).
- Version 2 also writes `Info`'s profile count as a `u16`, not a `u8`. A record larger than a 64 KiB chunk is dropped and counted, so at most 5461 profiles ever reach `encode`, and a compile-time assert keeps that under `u16::MAX`. Version 1 files are refused with a message that says why and asks for a new capture. Keeping the old replay rule for them would keep the bug.
- `.rprec` only, everywhere: `recording::check_path` is called by `Writer::create` (`InvalidInput`) and by `Session::start_*` for `Tuning::record`, which ends the session with an error before it reaches the network. The CLI keeps its own check.
- `MediaConfig`'s fields, `LinkFacts`'s fields, and every `NetSample` field except `net` (rp-bench's synthetic live side totals it) are `pub(crate)`.
- Follow-ups, not done here: rp-bench's `synth.rs` still copies `Stream::tick`'s order by hand, and the zero-allocation test covers only the H.264 case, not H.265.
