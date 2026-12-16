//! Senkusha: the pre-stream network test that measures RTT and the inbound/outbound path MTU.
//!
//! Sans-IO (ADR-2): the caller sends every datagram passed to the [`SenkushaSink`] to the
//! console's UDP port [`PORT`] (9297), feeds every received datagram to
//! [`Senkusha::handle_datagram`], and calls [`Senkusha::poll`] at [`Senkusha::poll_timeout`].
//! The first `poll` starts the test. No sockets, threads, clocks or OS randomness: time comes in
//! as `now_us`, randomness as [`SenkushaConfig::tag_local`] and [`SenkushaConfig::rng_seed`].
//!
//! It runs its own [`Takion`] connection: protocol_version 7, no crypto. The
//! socket should have the don't-fragment bit set; when the
//! caller cannot set it, `measure_mtu = false` skips both MTU searches.
//!
//! Sequence (each step waits for the previous one's answer):
//! 1. Takion INIT/COOKIE handshake, 30 s.
//! 2. TAKIONPROTOCOLREQUEST with version 9 -> TAKIONPROTOCOLREQUESTACK, 5 s.
//! 3. BIG (client_version 9, empty strings) -> BANG, 5 s.
//! 4. Echo command on, wait for its DATA_ACK, 5 s; 10 raw pings (one at a time, 1 s each),
//!    each answered by a pong echoing a random tag; echo command off, wait for DATA_ACK.
//!    RTT = mean of the successful pongs; no pong at all is an error.
//! 5. MTU in: binary search 576..1454 from 1454, 3 tries per step; the console answers an
//!    MTU_COMMAND with a video AV packet of that size.
//! 6. MTU out: CLIENT_MTU_COMMAND handshake, binary search with padded pings from `mtu_in`,
//!    final CLIENT_MTU_COMMAND with DATA_ACK.
//! 7. DISCONNECT message (only after step 3 succeeded), then the Takion is closed.
//!
//! The MTU steps time out after `clamp(rtt_ms * 5, 5, 500)` ms.
//! On any error the session continues with [`SenkushaResult::fallback`].
//! The stream then uses `mtu_in` and `rtt_us / 1000` in the launch spec and
//! `min(mtu_in, mtu_out)` for BIG fragmentation.
//!
//! A Takion disconnect after the handshake fails the test at once instead of running into the
//! step timeouts.

use prost::Message as _;

use crate::av::{self, AvHeader};
use crate::packet::{NoCrypto, V7_HEADER_SIZE_BASE};
use crate::proto::{
    BigPayload, PayloadType, SenkushaClientMtuCommand, SenkushaCommand, SenkushaEchoCommand,
    SenkushaMtuCommand, SenkushaPayload, TakionMessage, TakionProtocolRequestPayload,
};
use crate::takion::{
    DataType, SEND_BUFFER_SIZE, Takion, TakionConfig, TakionError, TakionEvent,
    TakionSink,
};

// ---------------------------------------------------------------------------------------------
// Constants

/// Console UDP port for Senkusha.
pub const PORT: u16 = 9297;
/// Takion protocol version of the Senkusha connection.
pub const TAKION_VERSION: u8 = 7;
/// Version sent in the protocol request and in BIG.
pub const CLIENT_VERSION: u32 = 9;
pub const CONNECT_TIMEOUT_US: u64 = 30_000_000;
pub const EXPECT_TIMEOUT_US: u64 = 5_000_000;
pub const PING_COUNT: u8 = 10;
pub const PONG_TIMEOUT_US: u64 = 1_000_000;
/// Ping datagram size.
pub const PING_SIZE: usize = 0x224;
/// IPv4 + UDP header bytes subtracted from an MTU to get the datagram size.
pub const MTU_UDP_PACKET_ADD: u32 = 0x1c;
/// v7 audio AV header size.
pub const MTU_AV_PACKET_ADD: usize = V7_HEADER_SIZE_BASE;
pub const MTU_MIN: u32 = 576;
pub const MTU_MAX: u32 = 1454;
pub const MTU_RETRIES: u8 = 3;
/// Values used when Senkusha fails or is skipped.
pub const FALLBACK_MTU: u32 = 1454;
pub const FALLBACK_RTT_US: u64 = 1000;

/// Channel and chunk flags of the protocol request, BIG and DISCONNECT
/// and of the Senkusha commands.
const CHANNEL_CONTROL: u16 = 1;
const CHANNEL_SENKUSHA: u16 = 8;
const CHUNK_FLAGS: u8 = 1;
/// Pings use frame index `ping_test_index` = 0.
const PING_TEST_INDEX: u16 = 0;
const PADDING: &[u8; 6] = &[0x43, 0x48, 0x49, 0x41, 0x4b, 0x49];

// ---------------------------------------------------------------------------------------------
// Public types

/// Senkusha parameters. All randomness comes from the caller (OS RNG on the caller side).
#[derive(Debug, Clone, Copy)]
pub struct SenkushaConfig {
    /// Random 32-bit Takion tag, as for [`TakionConfig::tag_local`].
    pub tag_local: u32,
    /// Seed for the 32-bit ping tags.
    /// The tags only pair pongs with pings; they are not secret.
    pub rng_seed: u64,
    /// Run the MTU searches. Set false when the socket cannot set the don't-fragment bit:
    /// without it oversized datagrams get fragmented and the search reports nonsense. When false,
    /// `mtu_in = mtu_out =` [`FALLBACK_MTU`].
    pub measure_mtu: bool,
}

impl SenkushaConfig {
    pub fn new(tag_local: u32, rng_seed: u64) -> Self {
        Self { tag_local, rng_seed, measure_mtu: true }
    }
}

/// Measured values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SenkushaResult {
    /// Mean round trip of the successful pings, in microseconds.
    pub rtt_us: u64,
    pub mtu_in: u32,
    pub mtu_out: u32,
    pub pings_ok: u8,
    pub pings_sent: u8,
}

impl SenkushaResult {
    /// Result used when Senkusha fails. It also clears `dontfrag`
    /// for the stream socket.
    pub fn fallback() -> Self {
        Self { rtt_us: FALLBACK_RTT_US, mtu_in: FALLBACK_MTU, mtu_out: FALLBACK_MTU, pings_ok: 0, pings_sent: 0 }
    }
}

/// The step that timed out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SenkushaStage {
    Connect,
    ProtocolAck,
    Bang,
    /// DATA_ACK of an echo command (on or off).
    EchoAck,
    /// The console's CLIENT_MTU_COMMAND answer that starts the MTU-out search.
    ClientMtuCommand,
    /// DATA_ACK of the final CLIENT_MTU_COMMAND.
    ClientMtuAck,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SenkushaError {
    /// Takion handshake failed, the connection dropped, or a send failed.
    Takion(TakionError),
    Timeout(SenkushaStage),
    /// None of the pings got a pong.
    NoPong,
    /// `mtu_in` outside 576..=1454 at the start of the MTU-out test.
    InvalidMtu,
    /// The caller gave up via [`Senkusha::abort`].
    Aborted,
}

impl std::fmt::Display for SenkushaError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Takion(e) => write!(f, "senkusha takion: {e}"),
            Self::Timeout(s) => write!(f, "senkusha timeout waiting for {s:?}"),
            Self::NoPong => f.write_str("senkusha received no pong"),
            Self::InvalidMtu => f.write_str("senkusha inbound MTU out of range"),
            Self::Aborted => f.write_str("senkusha aborted"),
        }
    }
}

impl std::error::Error for SenkushaError {}

pub type SenkushaOutcome = Result<SenkushaResult, SenkushaError>;

/// Datagrams to send to the console's port 9297.
pub trait SenkushaSink {
    fn transmit(&mut self, datagram: &[u8]);
}

impl<F: FnMut(&[u8])> SenkushaSink for F {
    fn transmit(&mut self, datagram: &[u8]) {
        self(datagram)
    }
}

// ---------------------------------------------------------------------------------------------
// Internals

/// What a Takion event means to Senkusha,
/// recorded so it can be acted on after the Takion call returns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ev {
    Connected,
    Disconnected(TakionError),
    DataAck(u32),
    Bang,
    ProtocolAck,
    ClientMtu { id: u32 },
    Av { is_video: bool, frame_index: u16, unit_index: u16, tag: Option<u32> },
}

fn classify(data: &[u8]) -> Option<Ev> {
    let msg = TakionMessage::decode(data).ok()?;
    if msg.r#type == PayloadType::Bang as i32 && msg.bang_payload.is_some() {
        Some(Ev::Bang)
    } else if msg.r#type == PayloadType::TakionProtocolRequestAck as i32 && msg.takion_protocol_request_ack.is_some() {
        Some(Ev::ProtocolAck)
    } else if msg.r#type == PayloadType::Senkusha as i32 {
        let p = msg.senkusha_payload?;
        if p.command != SenkushaCommand::ClientMtuCommand as i32 {
            return None;
        }
        p.client_mtu_command.map(|c| Ev::ClientMtu { id: c.id })
    } else {
        None
    }
}

struct Adapter<'a, S: SenkushaSink + ?Sized> {
    out: &'a mut S,
    events: &'a mut Vec<Ev>,
}

impl<S: SenkushaSink + ?Sized> TakionSink for Adapter<'_, S> {
    fn transmit(&mut self, datagram: &[u8]) {
        self.out.transmit(datagram);
    }
    fn event(&mut self, event: TakionEvent<'_>) {
        let ev = match event {
            TakionEvent::Connected => Some(Ev::Connected),
            TakionEvent::Disconnected(e) => Some(Ev::Disconnected(e)),
            TakionEvent::DataAck { seq_num } => Some(Ev::DataAck(seq_num)),
            // Only protobuf DATA is looked at.
            TakionEvent::Data { data_type: DataType::Protobuf, data, .. } => classify(data),
            TakionEvent::Data { .. } => None,
            TakionEvent::Av { header, data } => Some(Ev::Av {
                is_video: header.is_video,
                frame_index: header.frame_index,
                unit_index: header.unit_index,
                // Tag at payload offset 4.
                tag: (data.len() >= 8).then(|| u32::from_be_bytes([data[4], data[5], data[6], data[7]])),
            }),
        };
        if let Some(ev) = ev {
            self.events.push(ev);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Idle,
    Connect { deadline: u64 },
    ProtocolAck { deadline: u64 },
    Bang { deadline: u64 },
    EchoOn { seq: u32, deadline: u64 },
    Ping { index: u8, tag: u32, sent_us: u64, deadline: u64 },
    EchoOff { seq: u32, deadline: u64 },
    /// Waiting for the video AV answer to MTU_COMMAND `request_id`.
    MtuIn { attempt: u8, deadline: u64 },
    ClientMtuStart { deadline: u64 },
    /// Waiting for the pong of a padded ping of `cur` bytes (IP size).
    MtuOut { attempt: u8, tag: u32, deadline: u64 },
    ClientMtuFinal { seq: u32, deadline: u64 },
    Done,
}

impl Phase {
    fn deadline(self) -> Option<u64> {
        match self {
            Phase::Idle | Phase::Done => None,
            Phase::Connect { deadline }
            | Phase::ProtocolAck { deadline }
            | Phase::Bang { deadline }
            | Phase::EchoOn { deadline, .. }
            | Phase::Ping { deadline, .. }
            | Phase::EchoOff { deadline, .. }
            | Phase::MtuIn { deadline, .. }
            | Phase::ClientMtuStart { deadline }
            | Phase::MtuOut { deadline, .. }
            | Phase::ClientMtuFinal { deadline, .. } => Some(deadline),
        }
    }
}

/// splitmix64: a random number from caller-provided entropy.
fn next_rand(state: &mut u64) -> u32 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    (z ^ (z >> 31)) as u32
}

/// Writes the v7 audio AV header of a ping: codec 0xff,
/// frame_index 0, `unit_index = ping_index`, `units_in_frame_total = 0x800`, and the tag at
/// payload offset 4. Bytes 0x12..0x16 stay zero.
fn write_ping(buf: &mut [u8], unit_index: u16, tag: u32) {
    let h = AvHeader {
        is_video: false,
        codec: 0xff,
        frame_index: PING_TEST_INDEX,
        unit_index,
        units_in_frame_total: 0x800,
        ..Default::default()
    };
    // The buffer is always larger than the 0x12-byte header.
    let n = av::format_header_v7(buf, &h).unwrap_or(MTU_AV_PACKET_ADD);
    buf[n..n + 4].fill(0);
    buf[n + 4..n + 8].copy_from_slice(&tag.to_be_bytes());
}

// ---------------------------------------------------------------------------------------------
// State machine

pub struct Senkusha {
    cfg: SenkushaConfig,
    takion: Takion<NoCrypto>,
    phase: Phase,
    rng: u64,
    events: Vec<Ev>,
    pb_buf: Vec<u8>,
    outcome: Option<SenkushaOutcome>,
    // RTT test
    rtt_acc_us: u64,
    pings_ok: u8,
    pings_sent: u8,
    rtt_us: u64,
    // MTU tests (shared binary search state)
    step_timeout_us: u64,
    min: u32,
    max: u32,
    cur: u32,
    request_id: u32,
    mtu_in: u32,
}

impl Senkusha {
    pub fn new(cfg: SenkushaConfig) -> Self {
        let tcfg = TakionConfig {
            tag_local: cfg.tag_local,
            version: TAKION_VERSION,
            enable_crypt: false,
            send_buffer_capacity: SEND_BUFFER_SIZE,
        };
        Self {
            cfg,
            // Version 7 is always accepted by `Takion::new`.
            takion: Takion::new(tcfg).expect("takion v7"),
            phase: Phase::Idle,
            rng: cfg.rng_seed,
            events: Vec::with_capacity(8),
            pb_buf: Vec::with_capacity(64),
            outcome: None,
            rtt_acc_us: 0,
            pings_ok: 0,
            pings_sent: 0,
            rtt_us: 0,
            step_timeout_us: 0,
            min: MTU_MIN,
            max: MTU_MAX,
            cur: MTU_MAX,
            request_id: 0,
            mtu_in: FALLBACK_MTU,
        }
    }

    /// Echo pings answered so far: once this is non-zero the console is reachable and the
    /// remaining time goes to the MTU search.
    pub fn pings_ok(&self) -> u8 {
        self.pings_ok
    }

    /// The result once the test has finished.
    pub fn outcome(&self) -> Option<SenkushaOutcome> {
        self.outcome
    }

    /// Next time [`Senkusha::poll`] must be called; `None` once finished. Before the first
    /// `poll` this is `Some(0)` (poll now to start).
    pub fn poll_timeout(&self) -> Option<u64> {
        if self.outcome.is_some() {
            return None;
        }
        if self.phase == Phase::Idle {
            return Some(0);
        }
        match (self.phase.deadline(), self.takion.poll_timeout()) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// Starts the test on the first call; afterwards drives Takion retransmits and step
    /// timeouts. Returns the outcome once finished.
    pub fn poll(&mut self, now_us: u64, sink: &mut impl SenkushaSink) -> Option<SenkushaOutcome> {
        if self.outcome.is_some() {
            return self.outcome;
        }
        if self.phase == Phase::Idle {
            self.phase = Phase::Connect { deadline: now_us + CONNECT_TIMEOUT_US };
            self.takion.connect(now_us, &mut Adapter { out: sink, events: &mut self.events });
        } else {
            self.takion.handle_timeout(now_us, &mut Adapter { out: sink, events: &mut self.events });
        }
        self.process_events(now_us, sink);
        if self.outcome.is_none()
            && let Some(deadline) = self.phase.deadline()
            && now_us >= deadline
        {
            self.on_timeout(now_us, sink);
        }
        self.outcome
    }

    /// Gives up early (stop, cap): sends the DISCONNECT when the connection is past BANG, as
    /// the normal finish does, then finishes with [`SenkushaError::Aborted`]. Before BANG nothing
    /// is sent. A no-op once finished.
    pub fn abort(&mut self, now_us: u64, sink: &mut impl SenkushaSink) {
        let past_bang = !matches!(self.phase, Phase::Idle | Phase::Connect { .. } | Phase::ProtocolAck { .. } | Phase::Bang { .. } | Phase::Done);
        self.finish(now_us, Err(SenkushaError::Aborted), past_bang, sink);
    }

    /// Feeds one datagram received from the console's port 9297. `buf` may be modified
    /// (as in [`Takion::handle_datagram`]). Returns the outcome once finished.
    pub fn handle_datagram(&mut self, now_us: u64, buf: &mut [u8], sink: &mut impl SenkushaSink) -> Option<SenkushaOutcome> {
        if self.outcome.is_some() || self.phase == Phase::Idle {
            return self.outcome;
        }
        self.takion.handle_datagram(now_us, buf, &mut Adapter { out: sink, events: &mut self.events });
        self.process_events(now_us, sink);
        self.outcome
    }

    fn process_events(&mut self, now_us: u64, sink: &mut impl SenkushaSink) {
        let mut i = 0;
        while i < self.events.len() {
            let ev = self.events[i];
            i += 1;
            if self.outcome.is_none() {
                self.on_event(now_us, ev, sink);
            }
        }
        self.events.clear();
    }

    fn on_event(&mut self, now_us: u64, ev: Ev, sink: &mut impl SenkushaSink) {
        if let Ev::Disconnected(e) = ev {
            // The Takion is gone, so no DISCONNECT message can be sent.
            return self.finish(now_us, Err(SenkushaError::Takion(e)), false, sink);
        }
        match (self.phase, ev) {
            (Phase::Connect { .. }, Ev::Connected) => {
                // senkusha_set_version.
                let msg = TakionMessage {
                    r#type: PayloadType::TakionProtocolRequest as i32,
                    takion_protocol_request: Some(TakionProtocolRequestPayload {
                        supported_takion_versions: vec![CLIENT_VERSION],
                    }),
                    ..Default::default()
                };
                if self.send_msg(now_us, CHANNEL_CONTROL, &msg, sink).is_some() {
                    self.phase = Phase::ProtocolAck { deadline: now_us + EXPECT_TIMEOUT_US };
                }
            }
            (Phase::ProtocolAck { .. }, Ev::ProtocolAck) => {
                // senkusha_send_big.
                let msg = TakionMessage {
                    r#type: PayloadType::Big as i32,
                    big_payload: Some(BigPayload { client_version: CLIENT_VERSION, ..Default::default() }),
                    ..Default::default()
                };
                if self.send_msg(now_us, CHANNEL_CONTROL, &msg, sink).is_some() {
                    self.phase = Phase::Bang { deadline: now_us + EXPECT_TIMEOUT_US };
                }
            }
            (Phase::Bang { .. }, Ev::Bang) => {
                if let Some(seq) = self.send_echo(now_us, true, sink) {
                    self.phase = Phase::EchoOn { seq, deadline: now_us + EXPECT_TIMEOUT_US };
                }
            }
            (Phase::EchoOn { seq, .. }, Ev::DataAck(s)) if s == seq => self.send_ping(now_us, 0, sink),
            // senkusha_takion_av, EXPECT_PONG.
            (Phase::Ping { index, tag, sent_us, .. }, Ev::Av { is_video: false, frame_index, unit_index, tag: Some(t) })
                if frame_index == PING_TEST_INDEX && unit_index == index as u16 && t == tag =>
            {
                self.rtt_acc_us += now_us.saturating_sub(sent_us);
                self.pings_ok += 1;
                self.next_ping(now_us, index, sink);
            }
            (Phase::EchoOff { seq, .. }, Ev::DataAck(s)) if s == seq => self.rtt_done(now_us, sink),
            // senkusha_takion_av, EXPECT_MTU.
            (Phase::MtuIn { .. }, Ev::Av { is_video: true, frame_index, .. }) if frame_index as u32 == self.request_id => {
                self.min = self.cur;
                self.mtu_in_step(now_us, sink);
            }
            // senkusha_takion_data, EXPECT_CLIENT_MTU_COMMAND; stray
            // MTU_COMMANDs from the console are ignored.
            (Phase::ClientMtuStart { .. }, Ev::ClientMtu { id: 1 }) => {
                self.cur = self.mtu_in;
                self.mtu_out_step(now_us, sink);
            }
            (Phase::MtuOut { attempt, tag, .. }, Ev::Av { is_video: false, frame_index, unit_index, tag: Some(t) })
                if frame_index == PING_TEST_INDEX && unit_index == attempt as u16 && t == tag =>
            {
                self.min = self.cur;
                self.mtu_out_step(now_us, sink);
            }
            (Phase::ClientMtuFinal { seq, .. }, Ev::DataAck(s)) if s == seq => {
                let r = self.result(self.mtu_in, self.min);
                self.finish(now_us, Ok(r), true, sink);
            }
            _ => {}
        }
    }

    fn on_timeout(&mut self, now_us: u64, sink: &mut impl SenkushaSink) {
        use SenkushaStage as St;
        match self.phase {
            // Before BANG the Takion is closed without DISCONNECT.
            Phase::Connect { .. } => self.finish(now_us, Err(SenkushaError::Timeout(St::Connect)), false, sink),
            Phase::ProtocolAck { .. } => {
                self.finish(now_us, Err(SenkushaError::Timeout(St::ProtocolAck)), false, sink)
            }
            Phase::Bang { .. } => self.finish(now_us, Err(SenkushaError::Timeout(St::Bang)), false, sink),
            Phase::EchoOn { .. } | Phase::EchoOff { .. } => {
                self.finish(now_us, Err(SenkushaError::Timeout(St::EchoAck)), true, sink)
            }
            // A lost pong only skips that ping.
            Phase::Ping { index, .. } => self.next_ping(now_us, index, sink),
            Phase::MtuIn { attempt, .. } => {
                if attempt + 1 < MTU_RETRIES {
                    self.send_mtu_command(now_us, attempt + 1, sink);
                } else {
                    self.max = self.cur;
                    self.mtu_in_step(now_us, sink);
                }
            }
            Phase::ClientMtuStart { .. } => {
                self.finish(now_us, Err(SenkushaError::Timeout(St::ClientMtuCommand)), true, sink)
            }
            Phase::MtuOut { attempt, .. } => {
                if attempt + 1 < MTU_RETRIES {
                    self.send_mtu_ping(now_us, attempt + 1, sink);
                } else {
                    self.max = self.cur;
                    self.mtu_out_step(now_us, sink);
                }
            }
            Phase::ClientMtuFinal { .. } => {
                self.finish(now_us, Err(SenkushaError::Timeout(St::ClientMtuAck)), true, sink)
            }
            Phase::Idle | Phase::Done => {}
        }
    }

    // --- RTT test

    fn send_ping(&mut self, now_us: u64, index: u8, sink: &mut impl SenkushaSink) {
        let tag = next_rand(&mut self.rng);
        let mut buf = [0u8; PING_SIZE];
        write_ping(&mut buf, index as u16, tag);
        // Sent raw, bypassing Takion framing.
        sink.transmit(&buf);
        self.pings_sent += 1;
        self.phase = Phase::Ping { index, tag, sent_us: now_us, deadline: now_us + PONG_TIMEOUT_US };
    }

    fn next_ping(&mut self, now_us: u64, index: u8, sink: &mut impl SenkushaSink) {
        if index + 1 < PING_COUNT {
            self.send_ping(now_us, index + 1, sink);
        } else if let Some(seq) = self.send_echo(now_us, false, sink) {
            self.phase = Phase::EchoOff { seq, deadline: now_us + EXPECT_TIMEOUT_US };
        }
    }

    fn rtt_done(&mut self, now_us: u64, sink: &mut impl SenkushaSink) {
        if self.pings_ok == 0 {
            return self.finish(now_us, Err(SenkushaError::NoPong), true, sink);
        }
        self.rtt_us = self.rtt_acc_us / self.pings_ok as u64;
        if !self.cfg.measure_mtu {
            let r = self.result(FALLBACK_MTU, FALLBACK_MTU);
            return self.finish(now_us, Ok(r), true, sink);
        }
        self.step_timeout_us = (self.rtt_us * 5 / 1000).clamp(5, 500) * 1000;
        self.min = MTU_MIN;
        self.max = MTU_MAX;
        self.cur = MTU_MAX;
        self.request_id = 0;
        self.mtu_in_attempt_or_done(now_us, sink);
    }

    // --- MTU in

    /// After a step: bisect, then probe again or finish.
    fn mtu_in_step(&mut self, now_us: u64, sink: &mut impl SenkushaSink) {
        self.cur = self.min + (self.max - self.min) / 2;
        self.mtu_in_attempt_or_done(now_us, sink);
    }

    fn mtu_in_attempt_or_done(&mut self, now_us: u64, sink: &mut impl SenkushaSink) {
        if self.max - self.min > 1 {
            return self.send_mtu_command(now_us, 0, sink);
        }
        self.mtu_in = self.min;
        self.start_mtu_out(now_us, sink);
    }

    /// MTU_COMMAND with a fresh id per attempt. `num` is not set, so it is not on the wire.
    fn send_mtu_command(&mut self, now_us: u64, attempt: u8, sink: &mut impl SenkushaSink) {
        self.request_id += 1;
        let msg = senkusha_msg(SenkushaCommand::MtuCommand, |p| {
            p.mtu_command = Some(SenkushaMtuCommand { id: self.request_id, mtu_req: self.cur, ..Default::default() })
        });
        if self.send_msg(now_us, CHANNEL_SENKUSHA, &msg, sink).is_some() {
            self.phase = Phase::MtuIn { attempt, deadline: now_us + self.step_timeout_us };
        }
    }

    // --- MTU out

    fn start_mtu_out(&mut self, now_us: u64, sink: &mut impl SenkushaSink) {
        if !(MTU_MIN..=MTU_MAX).contains(&self.mtu_in) {
            return self.finish(now_us, Err(SenkushaError::InvalidMtu), true, sink);
        }
        self.min = MTU_MIN;
        self.max = MTU_MAX;
        let cmd = SenkushaClientMtuCommand { id: 1, mtu_req: self.mtu_in, state: true, mtu_down: Some(self.mtu_in) };
        let msg = senkusha_msg(SenkushaCommand::ClientMtuCommand, |p| p.client_mtu_command = Some(cmd));
        // Not waiting for the DATA_ACK; the console answers with its own CLIENT_MTU_COMMAND.
        if self.send_msg(now_us, CHANNEL_SENKUSHA, &msg, sink).is_some() {
            self.phase = Phase::ClientMtuStart { deadline: now_us + EXPECT_TIMEOUT_US };
        }
    }

    /// Probes `cur` or, when the range is closed, sends the final CLIENT_MTU_COMMAND.
    /// The search starts at `cur = mtu_in`; later `cur` is bisected.
    fn mtu_out_step(&mut self, now_us: u64, sink: &mut impl SenkushaSink) {
        if !matches!(self.phase, Phase::ClientMtuStart { .. }) {
            self.cur = self.min + (self.max - self.min) / 2;
        }
        if self.max - self.min > 1 {
            return self.send_mtu_ping(now_us, 0, sink);
        }
        // Final command: id 2, state false, mtu_req = max (not min), wait for ack
        let cmd = SenkushaClientMtuCommand { id: 2, mtu_req: self.max, state: false, mtu_down: Some(self.mtu_in) };
        let msg = senkusha_msg(SenkushaCommand::ClientMtuCommand, |p| p.client_mtu_command = Some(cmd));
        if let Some(seq) = self.send_msg(now_us, CHANNEL_SENKUSHA, &msg, sink) {
            self.phase = Phase::ClientMtuFinal { seq, deadline: now_us + EXPECT_TIMEOUT_US };
        }
    }

    /// Padded ping of `cur - 28` bytes: v7 audio header, 4 zero bytes, tag, then the padding
    /// repeated.
    fn send_mtu_ping(&mut self, now_us: u64, attempt: u8, sink: &mut impl SenkushaSink) {
        const BUF: usize = (MTU_MAX - MTU_UDP_PACKET_ADD) as usize;
        const PAD_START: usize = MTU_AV_PACKET_ADD + 8;
        let tag = next_rand(&mut self.rng);
        let mut buf = [0u8; BUF];
        for (i, b) in buf[PAD_START..].iter_mut().enumerate() {
            *b = PADDING[i % PADDING.len()];
        }
        write_ping(&mut buf, attempt as u16, tag);
        let len = (self.cur - MTU_UDP_PACKET_ADD) as usize;
        sink.transmit(&buf[..len.min(BUF)]);
        self.phase = Phase::MtuOut { attempt, tag, deadline: now_us + self.step_timeout_us };
    }

    // --- Helpers

    fn result(&self, mtu_in: u32, mtu_out: u32) -> SenkushaResult {
        SenkushaResult { rtt_us: self.rtt_us, mtu_in, mtu_out, pings_ok: self.pings_ok, pings_sent: self.pings_sent }
    }

    fn send_echo(&mut self, now_us: u64, enable: bool, sink: &mut impl SenkushaSink) -> Option<u32> {
        // senkusha_send_echo_command, acked via DATA_ACK.
        let msg = senkusha_msg(SenkushaCommand::EchoCommand, |p| {
            p.echo_command = Some(SenkushaEchoCommand { state: enable })
        });
        self.send_msg(now_us, CHANNEL_SENKUSHA, &msg, sink)
    }

    /// Sends a protobuf DATA message with chunk flags 1. On a send error, finishes with it and
    /// returns `None`. If Takion's resend buffer was full the message went out untracked, so no
    /// DataAck comes and the waiting phase ends by its deadline (the stream then uses defaults).
    /// Senkusha sends a handful of messages against a 1024-slot buffer, so this is theoretical.
    fn send_msg(&mut self, now_us: u64, channel: u16, msg: &TakionMessage, sink: &mut impl SenkushaSink) -> Option<u32> {
        self.pb_buf.clear();
        // Encoding into a Vec cannot run out of space.
        let _ = msg.encode(&mut self.pb_buf);
        let r = self.takion.send_data(
            now_us,
            CHUNK_FLAGS,
            channel,
            &self.pb_buf,
            &mut Adapter { out: sink, events: &mut self.events },
        );
        match r {
            Ok(seq) => Some(seq),
            Err(e) => {
                self.finish(now_us, Err(SenkushaError::Takion(e)), false, sink);
                None
            }
        }
    }

    /// Ends the test. `disconnect` sends the DISCONNECT message first (only after BANG);
    /// the Takion is closed either way.
    fn finish(&mut self, now_us: u64, outcome: SenkushaOutcome, disconnect: bool, sink: &mut impl SenkushaSink) {
        if self.outcome.is_some() {
            return;
        }
        self.outcome = Some(outcome);
        self.phase = Phase::Done;
        if disconnect {
            let m = crate::stream::disconnect();
            let _ = self.takion.send_data(
                now_us,
                m.chunk_flags,
                m.channel,
                &m.payload,
                &mut Adapter { out: sink, events: &mut self.events },
            );
        }
        self.takion.close();
    }
}

fn senkusha_msg(command: SenkushaCommand, f: impl FnOnce(&mut SenkushaPayload)) -> TakionMessage {
    let mut p = SenkushaPayload { command: command as i32, ..Default::default() };
    f(&mut p);
    TakionMessage { r#type: PayloadType::Senkusha as i32, senkusha_payload: Some(p), ..Default::default() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packet::{PACKET_TYPE_AUDIO, PACKET_TYPE_CONTROL};
    use crate::proto::{BangPayload, TakionProtocolRequestAckPayload};
    use crate::takion::{
        A_RWND, CHUNK_TYPE_COOKIE, CHUNK_TYPE_DATA, CHUNK_TYPE_INIT, COOKIE_SIZE, DataChunk, INBOUND_STREAMS,
        InitPayload, OUTBOUND_STREAMS, encode_cookie_ack, encode_data,
        encode_data_ack, encode_init_ack, parse_message,
    };
    use std::collections::VecDeque;

    const CLIENT_TAG: u32 = 0x1122_3344;
    const CONSOLE_TAG: u32 = 0x5566_7788;

    /// A fake console that answers the way a real one does.
    struct Console {
        path_mtu_in: u32,
        path_mtu_out: u32,
        /// RTT ping indices whose pong is lost.
        drop_pongs: Vec<u16>,
        silent: bool,
        seq: u32,
        echo: bool,
        client_mtu: bool,
        // What the client sent.
        mtu_requests: Vec<u32>,
        out_probe_sizes: Vec<usize>,
        client_mtu_cmds: Vec<SenkushaClientMtuCommand>,
        rtt_pings: u8,
        disconnected: bool,
        payloads: Vec<(u16, Vec<u8>)>,
        raw_pings: Vec<Vec<u8>>,
    }

    impl Console {
        fn new(path_mtu_in: u32, path_mtu_out: u32) -> Self {
            Self {
                path_mtu_in,
                path_mtu_out,
                drop_pongs: vec![],
                silent: false,
                seq: CONSOLE_TAG,
                echo: false,
                client_mtu: false,
                mtu_requests: vec![],
                out_probe_sizes: vec![],
                client_mtu_cmds: vec![],
                rtt_pings: 0,
                disconnected: false,
                payloads: vec![],
                raw_pings: vec![],
            }
        }

        fn data(&mut self, msg: TakionMessage) -> Vec<u8> {
            let pb = msg.encode_to_vec();
            let mut b = vec![0u8; 64 + pb.len()];
            let n = encode_data(&mut b, CLIENT_TAG, 0, 1, self.seq, 1, Some(0), &pb).unwrap();
            b.truncate(n);
            self.seq = self.seq.wrapping_add(1);
            b
        }

        fn on_datagram(&mut self, d: &[u8]) -> Vec<Vec<u8>> {
            if self.silent {
                return vec![];
            }
            let mut out = vec![];
            if d[0] == PACKET_TYPE_CONTROL {
                let m = parse_message(d).unwrap();
                match m.chunk_type {
                    CHUNK_TYPE_INIT => {
                        let init = InitPayload {
                            tag: CONSOLE_TAG,
                            a_rwnd: A_RWND,
                            outbound_streams: OUTBOUND_STREAMS,
                            inbound_streams: INBOUND_STREAMS,
                            initial_seq_num: CONSOLE_TAG,
                        };
                        out.push(encode_init_ack(CLIENT_TAG, &init, &[7; COOKIE_SIZE]).to_vec());
                    }
                    CHUNK_TYPE_COOKIE => out.push(encode_cookie_ack(CLIENT_TAG).to_vec()),
                    CHUNK_TYPE_DATA => {
                        assert_eq!(m.tag, CONSOLE_TAG);
                        let c = DataChunk::parse(m.payload).unwrap();
                        out.push(encode_data_ack(CLIENT_TAG, 0, c.seq_num, A_RWND).to_vec());
                        self.payloads.push((c.channel, c.data.to_vec()));
                        let msg = TakionMessage::decode(c.data).unwrap();
                        self.on_message(msg, &mut out);
                    }
                    _ => {}
                }
            } else if d[0] == PACKET_TYPE_AUDIO {
                let h = av::parse(av::AvVersion::V7, d, &mut Default::default()).unwrap();
                if self.client_mtu {
                    self.out_probe_sizes.push(d.len());
                    if d.len() as u32 + MTU_UDP_PACKET_ADD <= self.path_mtu_out {
                        out.push(d.to_vec());
                    }
                } else if self.echo {
                    self.rtt_pings += 1;
                    self.raw_pings.push(d.to_vec());
                    if !self.drop_pongs.contains(&h.unit_index) {
                        out.push(d.to_vec());
                    }
                }
            }
            out
        }

        fn on_message(&mut self, msg: TakionMessage, out: &mut Vec<Vec<u8>>) {
            match PayloadType::try_from(msg.r#type).unwrap() {
                PayloadType::TakionProtocolRequest => {
                    let m = self.data(TakionMessage {
                        r#type: PayloadType::TakionProtocolRequestAck as i32,
                        takion_protocol_request_ack: Some(TakionProtocolRequestAckPayload {
                            takion_protocol_version: Some(9),
                        }),
                        ..Default::default()
                    });
                    out.push(m);
                }
                PayloadType::Big => {
                    let m = self.data(TakionMessage {
                        r#type: PayloadType::Bang as i32,
                        bang_payload: Some(BangPayload { server_version: 9, version_accepted: true, ..Default::default() }),
                        ..Default::default()
                    });
                    out.push(m);
                }
                PayloadType::Senkusha => {
                    let p = msg.senkusha_payload.unwrap();
                    if let Some(e) = p.echo_command {
                        self.echo = e.state;
                    }
                    if let Some(c) = p.mtu_command {
                        self.mtu_requests.push(c.mtu_req);
                        if c.mtu_req <= self.path_mtu_in {
                            let size = (c.mtu_req - MTU_UDP_PACKET_ADD) as usize;
                            let mut b = vec![0u8; size];
                            let h = AvHeader { is_video: true, frame_index: c.id as u16, units_in_frame_total: 1, ..Default::default() };
                            av::format_header_v7(&mut b, &h).unwrap();
                            out.push(b);
                        }
                    }
                    if let Some(c) = p.client_mtu_command {
                        self.client_mtu = c.state;
                        self.client_mtu_cmds.push(c.clone());
                        if c.id == 1 {
                            // Also a stray MTU_COMMAND, which the client must ignore.
                            let stray = senkusha_msg(SenkushaCommand::MtuCommand, |p| {
                                p.mtu_command = Some(SenkushaMtuCommand { id: 9, mtu_req: 1000, ..Default::default() })
                            });
                            let stray = self.data(stray);
                            out.push(stray);
                            let echo = senkusha_msg(SenkushaCommand::ClientMtuCommand, |p| p.client_mtu_command = Some(c));
                            let m = self.data(echo);
                            out.push(m);
                        }
                    }
                }
                PayloadType::Disconnect => self.disconnected = true,
                _ => {}
            }
        }
    }

    /// Runs Senkusha against `console` with `one_way_us` latency each way on a virtual clock.
    fn run(cfg: SenkushaConfig, console: &mut Console, one_way_us: u64) -> (SenkushaOutcome, u64) {
        let mut s = Senkusha::new(cfg);
        let mut now = 0u64;
        let mut to_console: VecDeque<(u64, Vec<u8>)> = VecDeque::new();
        let mut to_client: VecDeque<(u64, Vec<u8>)> = VecDeque::new();
        loop {
            let mut sent: Vec<Vec<u8>> = vec![];
            let mut sink = |d: &[u8]| sent.push(d.to_vec());
            let mut outcome = None;
            if s.poll_timeout().is_some_and(|t| t <= now) {
                outcome = s.poll(now, &mut sink);
            }
            while outcome.is_none() && to_client.front().is_some_and(|(t, _)| *t <= now) {
                let (_, mut d) = to_client.pop_front().unwrap();
                outcome = s.handle_datagram(now, &mut d, &mut sink);
            }
            for d in sent {
                to_console.push_back((now + one_way_us, d));
            }
            while to_console.front().is_some_and(|(t, _)| *t <= now) {
                let (_, d) = to_console.pop_front().unwrap();
                for r in console.on_datagram(&d) {
                    to_client.push_back((now + one_way_us, r));
                }
            }
            if let Some(o) = outcome.or(s.outcome()) {
                // Deliver the trailing DISCONNECT.
                while let Some((_, d)) = to_console.pop_front() {
                    console.on_datagram(&d);
                }
                return (o, now);
            }
            let next = [s.poll_timeout(), to_console.front().map(|x| x.0), to_client.front().map(|x| x.0)]
                .into_iter()
                .flatten()
                .min()
                .expect("stalled");
            assert!(now < 120_000_000, "runaway");
            now = next.max(now);
        }
    }

    fn cfg() -> SenkushaConfig {
        SenkushaConfig::new(CLIENT_TAG, 42)
    }

    #[test]
    fn happy_path_measures_rtt_and_full_mtu() {
        let mut c = Console::new(1454, 1454);
        let (o, _) = run(cfg(), &mut c, 2_000);
        assert_eq!(o, Ok(SenkushaResult { rtt_us: 4_000, mtu_in: 1454, mtu_out: 1454, pings_ok: 10, pings_sent: 10 }));
        assert_eq!(c.rtt_pings, 10);
        // 1454 passes at once: one MTU_COMMAND, one out probe of 1454 - 28 bytes.
        assert_eq!(c.mtu_requests, [1454]);
        assert_eq!(c.out_probe_sizes, [1426]);
        assert_eq!(c.client_mtu_cmds.len(), 2);
        assert_eq!(
            c.client_mtu_cmds[1],
            SenkushaClientMtuCommand { id: 2, mtu_req: 1454, state: false, mtu_down: Some(1454) }
        );
        assert!(c.disconnected);
        assert!(!c.echo, "echo switched off after the pings");
    }

    #[test]
    fn lost_pongs_are_skipped_after_timeout() {
        let mut c = Console::new(1454, 1454);
        c.drop_pongs = vec![3, 7];
        let (o, end) = run(cfg(), &mut c, 1_000);
        let r = o.unwrap();
        assert_eq!((r.pings_ok, r.pings_sent, r.rtt_us), (8, 10, 2_000));
        // Two 1 s pong timeouts.
        assert!(end >= 2 * PONG_TIMEOUT_US);
    }

    #[test]
    fn no_pong_at_all_is_an_error() {
        let mut c = Console::new(1454, 1454);
        c.drop_pongs = (0..10).collect();
        let (o, _) = run(cfg(), &mut c, 1_000);
        assert_eq!(o, Err(SenkushaError::NoPong));
        assert!(c.disconnected);
        assert!(c.mtu_requests.is_empty());
    }

    #[test]
    fn mtu_search_converges_to_path_mtu() {
        let mut c = Console::new(1400, 1300);
        let (o, _) = run(cfg(), &mut c, 500);
        let r = o.unwrap();
        assert_eq!((r.mtu_in, r.mtu_out), (1400, 1300));
        // Starts at 1454 with three tries, then bisects.
        assert_eq!(&c.mtu_requests[..4], [1454, 1454, 1454, 1015]);
        // MTU-out starts at mtu_in.
        assert_eq!(c.out_probe_sizes[0], 1400 - 28);
        assert_eq!(c.client_mtu_cmds[0], SenkushaClientMtuCommand { id: 1, mtu_req: 1400, state: true, mtu_down: Some(1400) });
        // Final command reports max (= 1301), not the result.
        assert_eq!(c.client_mtu_cmds[1], SenkushaClientMtuCommand { id: 2, mtu_req: 1301, state: false, mtu_down: Some(1400) });
    }

    #[test]
    fn mtu_step_timeout_is_clamped() {
        // rtt 1 ms -> 5 ms; a lost MTU probe costs exactly that.
        let mut s = Senkusha::new(cfg());
        s.rtt_us = 1_000;
        s.pings_ok = 1;
        s.rtt_acc_us = 1_000;
        s.phase = Phase::EchoOff { seq: 0, deadline: 0 };
        let mut sink = |_: &[u8]| {};
        s.rtt_done(0, &mut sink);
        assert_eq!(s.step_timeout_us, 5_000);
        let mut s = Senkusha::new(cfg());
        s.pings_ok = 1;
        s.rtt_acc_us = 200_000;
        s.rtt_done(0, &mut sink);
        assert_eq!(s.step_timeout_us, 500_000);
    }

    #[test]
    fn measure_mtu_false_skips_search() {
        let mut c = Console::new(1000, 1000);
        let (o, _) = run(SenkushaConfig { measure_mtu: false, ..cfg() }, &mut c, 1_500);
        assert_eq!(o, Ok(SenkushaResult { rtt_us: 3_000, mtu_in: 1454, mtu_out: 1454, pings_ok: 10, pings_sent: 10 }));
        assert!(c.mtu_requests.is_empty());
        assert!(c.client_mtu_cmds.is_empty());
        assert!(c.disconnected);
    }

    #[test]
    fn silent_console_fails_handshake() {
        let mut c = Console::new(1454, 1454);
        c.silent = true;
        let (o, _) = run(cfg(), &mut c, 1_000);
        assert_eq!(o, Err(SenkushaError::Takion(TakionError::HandshakeTimeout)));
        assert!(!c.disconnected);
    }

    #[test]
    fn wire_format_matches_nanopb() {
        let mut c = Console::new(1454, 1454);
        run(cfg(), &mut c, 1_000).0.unwrap();
        let p = &c.payloads;
        // Protocol request, version 9, unpacked.
        assert_eq!(p[0], (1, vec![0x08, 0x1f, 0xfa, 0x01, 0x02, 0x08, 0x09]));
        // BIG with client_version 9 and three empty strings: 12 bytes.
        assert_eq!(p[1], (1, vec![0x08, 0x00, 0x12, 0x08, 0x08, 0x09, 0x12, 0x00, 0x1a, 0x00, 0x22, 0x00]));
        // Echo on / off on channel 8.
        assert_eq!(p[2], (8, vec![0x08, 0x0c, 0x72, 0x06, 0x08, 0x00, 0x12, 0x02, 0x08, 0x01]));
        assert_eq!(p[3], (8, vec![0x08, 0x0c, 0x72, 0x06, 0x08, 0x00, 0x12, 0x02, 0x08, 0x00]));
        // MTU_COMMAND id 1, mtu_req 1454, no `num`.
        assert_eq!(p[4], (8, vec![0x08, 0x0c, 0x72, 0x09, 0x08, 0x01, 0x1a, 0x05, 0x08, 0x01, 0x10, 0xae, 0x0b]));
        // DISCONNECT "Client Disconnecting": 26 bytes on channel 1.
        let last = p.last().unwrap();
        assert_eq!((last.0, last.1.len()), (1, 26));

        // Ping: 0x224 bytes, v7 audio header, codec 0xff, units total 0x800, tag at 0x16.
        let ping = &c.raw_pings[4];
        assert_eq!(ping.len(), PING_SIZE);
        assert_eq!(ping[..9], [0x03, 0, 0, 0, 0, 0x00, 0x9f, 0xfc, 0x00][..]);
        assert_eq!(u32::from_be_bytes(ping[5..9].try_into().unwrap()), (0x7ff << 10) | (4 << 21));
        assert_eq!(ping[9], 0xff);
        assert!(ping[0xa..0x16].iter().all(|&b| b == 0));
        assert!(ping[0x1a..].iter().all(|&b| b == 0));
        let tags: Vec<u32> = c.raw_pings.iter().map(|p| u32::from_be_bytes(p[0x16..0x1a].try_into().unwrap())).collect();
        let mut uniq = tags.clone();
        uniq.dedup();
        assert_eq!(uniq.len(), 10);
    }

    /// Zero-latency loop: poll, deliver the client's datagrams to `c`, feed the answers back,
    /// until `until(s)`.
    fn pump(s: &mut Senkusha, c: &mut Console, until: impl Fn(&Senkusha) -> bool) {
        let mut inbox: Vec<Vec<u8>> = vec![];
        for _ in 0..1000 {
            if until(s) {
                return;
            }
            let mut out: Vec<Vec<u8>> = vec![];
            {
                let mut sink = |d: &[u8]| out.push(d.to_vec());
                s.poll(0, &mut sink);
                for mut d in inbox.drain(..) {
                    s.handle_datagram(0, &mut d, &mut sink);
                }
            }
            for d in out {
                inbox.extend(c.on_datagram(&d));
            }
        }
        panic!("condition not reached");
    }

    fn disconnects(c: &Console) -> usize {
        c.payloads.iter().filter(|(_, p)| TakionMessage::decode(&p[..]).unwrap().r#type == PayloadType::Disconnect as i32).count()
    }

    #[test]
    fn abort_after_bang_sends_one_disconnect() {
        let mut c = Console::new(1454, 1454);
        let mut s = Senkusha::new(cfg());
        pump(&mut s, &mut c, |s| matches!(s.phase, Phase::EchoOn { .. }));
        assert_eq!(disconnects(&c), 0);
        let mut sent: Vec<Vec<u8>> = vec![];
        s.abort(0, &mut |d: &[u8]| sent.push(d.to_vec()));
        assert_eq!(s.outcome(), Some(Err(SenkushaError::Aborted)));
        assert_eq!(s.poll_timeout(), None);
        for d in &sent {
            c.on_datagram(d);
        }
        assert_eq!(sent.len(), 1);
        assert_eq!(disconnects(&c), 1);
        // Nothing more after the abort, and a second abort does not repeat the DISCONNECT.
        let mut more: Vec<Vec<u8>> = vec![];
        let mut sink = |d: &[u8]| more.push(d.to_vec());
        assert_eq!(s.poll(1_000_000, &mut sink), Some(Err(SenkushaError::Aborted)));
        s.abort(1_000_000, &mut sink);
        assert_eq!(s.handle_datagram(1_000_000, &mut [0u8; 8], &mut sink), Some(Err(SenkushaError::Aborted)));
        assert!(more.is_empty());
    }

    #[test]
    fn abort_before_connect_sends_nothing() {
        let mut sent: Vec<Vec<u8>> = vec![];
        let mut s = Senkusha::new(cfg());
        s.abort(0, &mut |d: &[u8]| sent.push(d.to_vec()));
        assert!(sent.is_empty());
        assert_eq!(s.outcome(), Some(Err(SenkushaError::Aborted)));

        // Mid-handshake (INIT sent, no answer): still nothing further.
        let mut s = Senkusha::new(cfg());
        s.poll(0, &mut |d: &[u8]| sent.push(d.to_vec()));
        let after_init = sent.len();
        assert!(after_init > 0);
        s.abort(1, &mut |d: &[u8]| sent.push(d.to_vec()));
        assert_eq!(sent.len(), after_init);
        assert_eq!(s.outcome(), Some(Err(SenkushaError::Aborted)));
    }

    #[test]
    fn mtu_ping_padding() {
        let mut s = Senkusha::new(cfg());
        s.cur = 600;
        let mut sent = vec![];
        s.send_mtu_ping(0, 2, &mut |d: &[u8]| sent.push(d.to_vec()));
        let d = &sent[0];
        assert_eq!(d.len(), 600 - 28);
        assert_eq!(d[0], PACKET_TYPE_AUDIO);
        assert!(d[0x12..0x16].iter().all(|&b| b == 0));
        assert_eq!(&d[0x1a..0x20], PADDING);
        assert_eq!(&d[0x20..0x26], PADDING);
        let h = av::parse(av::AvVersion::V7, d, &mut Default::default()).unwrap();
        assert_eq!((h.frame_index, h.unit_index, h.codec), (0, 2, 0xff));
    }
}
