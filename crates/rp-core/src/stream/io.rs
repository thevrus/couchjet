//! The stream's one seam to the outside world ([`StreamIo`]) and the network facts it hands
//! over ([`NetSample`]).

use crate::{Counters, SessionEvent};
use rp_proto::controller::StateVersion;
use rp_proto::frame::Frame;
use rp_proto::gkcrypt::GkCrypt;
use rp_proto::mic::MicPacket;
use rp_proto::stream::{AUDIO_HEADER_SIZE, Codec};
use rp_proto::takion::FeedbackTx;

/// Everything a stream does to the world, and the three things it reads from it (`needs_idr`,
/// `mic`, and the input handle it gives out in `connected`). Called through
/// `&mut impl StreamIo`, so every call is monomorphized: no virtual call, copy or allocation is
/// added on the AV path.
pub trait StreamIo {
    // Out, per packet or per frame. No implementation may allocate, lock or log here.

    /// One datagram to the console. A failed send is the adapter's to count, not an error.
    fn transmit(&mut self, datagram: &[u8]);
    /// A complete access unit, borrowed from the assembler. `first_unit_us` is on the step clock.
    fn frame(&mut self, f: &Frame<'_>);
    fn audio(&mut self, frame_index: u16, opus: &[u8]);
    /// The pad's own actuators took the haptics frame. False: MediaRx turns it into rumble.
    fn haptics(&mut self, _pcm: &[u8]) -> bool {
        false
    }

    // Out, rare.

    /// A decoder header: the video profile's on every profile switch, the audio one from STREAMINFO.
    fn configure(&mut self, c: Configure<'_>);
    /// Rumble, Triggers, Streaming.
    fn event(&mut self, ev: SessionEvent);
    /// Network facts every 0.5 s and once at the teardown (`stream_end`).
    fn sample(&mut self, s: &NetSample);
    /// The stream handshake finished at `now_us`. `input` is the controller thread's send handle.
    fn connected(&mut self, now_us: u64, input: InputTx);
    /// The teardown starts: stop sending input. Called before the DISCONNECT.
    fn closing(&mut self);

    // In.

    /// The decoder side wants an IDR (a sink request or a closed gate).
    fn needs_idr(&self) -> bool {
        false
    }
    /// Mic packets since the last call, ready to seal, appended to `out`. True while the mic is
    /// open, so the stream polls again within 5 ms. Yields nothing while closed.
    fn mic(&mut self, out: &mut Vec<MicPacket>) -> bool;
}

/// What [`StreamIo::configure`] sets up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Configure<'a> {
    Video { codec: Codec, header: &'a [u8] },
    Audio { header: &'a [u8; AUDIO_HEADER_SIZE] },
}

/// The controller thread's way onto the stream: it shares only the local crypto.
pub struct InputTx {
    pub(crate) feedback: FeedbackTx<GkCrypt>,
    pub(crate) version: StateVersion,
}

/// One stream's network facts, handed to the session meter every 0.5 s and once at the
/// teardown. Network facts only: the live adapter merges in the sink side.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NetSample {
    pub(crate) now_us: u64,
    /// The stream's last sample, taken by the teardown: it only folds the last counts in.
    pub(crate) stream_end: bool,
    /// Since the previous sample. Public: rp-bench's synthetic live side totals it.
    pub net: Counters,
    /// The latest heartbeat round trip this stream measured.
    pub(crate) rtt_us: Option<u64>,
    /// This stream so far.
    pub(crate) idr_requests: u64,
    pub(crate) asm_skipped: u64,
    /// Data messages Takion sent but could not file for resend (see `Takion::untracked`).
    pub(crate) untracked: u64,
    /// Loss % and jitter ms when the netcheck window closed in this sample.
    pub(crate) netcheck: Option<(f32, f32)>,
}

/// The part of a [`NetSample`] the link measures.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LinkFacts {
    pub(crate) rtt_us: Option<u64>,
    pub(crate) idr_requests: u64,
    pub(crate) untracked: u64,
}
