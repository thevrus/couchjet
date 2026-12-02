//! The stream's one seam to the outside world ([`StreamIo`]) and the network facts it hands
//! over ([`NetSample`]).
//!
//! This is the part [`super::media_rx::MediaRx`] and [`super::link::Link`] call: datagrams to
//! the console, frames, audio, haptics, decoder configuration and session events. The rest of
//! the seam (connected, closing, mic, sample, needs_idr) lands with `Stream::step`.

use crate::{Counters, SessionEvent};
use rp_proto::frame::Frame;
use rp_proto::stream::{AUDIO_HEADER_SIZE, Codec};

/// Where the stream's media goes. Called through `&mut impl StreamIo`, so every call is
/// monomorphized: no virtual call, copy or allocation is added on the AV path.
pub(crate) trait StreamIo {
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
}

/// What [`StreamIo::configure`] sets up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Configure<'a> {
    Video { codec: Codec, header: &'a [u8] },
    Audio { header: &'a [u8; AUDIO_HEADER_SIZE] },
}

/// One stream's network facts, handed to the session meter every 0.5 s and once at the
/// teardown. Network facts only: the live adapter merges in the sink side.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct NetSample {
    pub(crate) now_us: u64,
    /// The stream's last sample, taken by the teardown: it only folds the last counts in.
    pub(crate) stream_end: bool,
    /// Since the previous sample.
    pub(crate) net: Counters,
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
