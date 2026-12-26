//! `ForwardSink`: an `rp_media::VideoSink` that never decodes. It hands each access unit to the
//! rtc task through a bounded queue and keeps the IDR state of plan 3.4 shared with that task.

use crate::{clock, wire};
use rp_media::annexb::{self, NalKind, ParamSets};
use rp_media::{Codec, SinkStats, VideoFormat, VideoSink};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;
use tokio::sync::mpsc;

/// Frames waiting for the rtc task. A full queue drops the frame and asks for an IDR.
pub const QUEUE_FRAMES: usize = 4;

/// One access unit on its way to the browser.
#[derive(Debug)]
pub struct Frame {
    pub au: Vec<u8>,
    pub key: bool,
    pub config_id: u8,
    pub frame_seq: u32,
    pub arrival_us: u64,
    pub frame_index: u16,
}

/// What the rtc task must tell the browser about, outside the frame queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Notice {
    /// `configure` ran: send `CONFIG`.
    Config,
    /// The stream state changed: send `STATE`.
    State,
}

/// The two IDR flags of 3.4 as a pure state machine. `peer` is "a control channel is open".
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct IdrGate {
    peer: bool,
    need_idr: bool,
    gate_open: bool,
    raised_at: u32,
}

impl IdrGate {
    /// What `request_idr()` returns.
    pub fn need_idr(&self) -> bool {
        self.need_idr
    }

    /// Control channel opened, `configure()`, `IDR_REQUEST`, queue full or write refused.
    pub fn raise(&mut self, next_seq: u32) {
        self.need_idr = self.peer;
        self.gate_open = false;
        self.raised_at = next_seq;
    }

    pub fn peer_open(&mut self, next_seq: u32) {
        self.peer = true;
        self.raise(next_seq);
    }

    pub fn peer_gone(&mut self) {
        *self = IdrGate::default();
    }

    /// A control channel is open.
    pub fn has_peer(&self) -> bool {
        self.peer
    }

    /// Whether to forward a submitted AU.
    pub fn on_submit(&mut self, key: bool) -> bool {
        if !self.peer {
            return false;
        }
        if key {
            self.gate_open = true;
        }
        self.gate_open
    }

    /// `DECODED_OK` for the current config.
    pub fn decoded_ok(&mut self, frame_seq: u32) {
        if frame_seq == self.raised_at || wire::seq_after(frame_seq, self.raised_at) {
            self.need_idr = false;
        }
    }
}

/// The current `configure` header and what `CONFIG` says about it.
#[derive(Debug, Clone)]
pub struct Config {
    pub id: u8,
    pub codec: Codec,
    pub width: u16,
    pub height: u16,
    pub codec_string: String,
    pub header: Vec<u8>,
}

#[derive(Debug, Default)]
pub struct Counters {
    pub frames_submitted: u64,
    pub frames_sent: u64,
    pub frames_dropped: u64,
    pub dropped_waiting_idr: u64,
    /// Submitted while no browser was connected. Not counted in `frames_dropped`.
    pub dropped_no_peer: u64,
    pub idr_requests: u64,
}

/// State shared between the sink (rp-core's decode thread or the demo pacer) and the rtc task.
#[derive(Debug, Default)]
pub struct State {
    pub gate: IdrGate,
    pub config: Option<Config>,
    pub next_seq: u32,
    pub counters: Counters,
    /// `STATE` value and text.
    pub stream_state: (u8, String),
    /// From the CLI in `play`, 60 in demo.
    pub fps: u8,
}

#[derive(Debug, Default)]
pub struct Shared(Mutex<State>);

impl Shared {
    pub fn new(fps: u8, stream_state: u8) -> Arc<Shared> {
        Arc::new(Shared(Mutex::new(State { fps, stream_state: (stream_state, String::new()), ..State::default() })))
    }

    pub fn lock(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The rtc task could not deliver a frame: count it and ask for an IDR.
    pub fn drop_and_raise(&self) {
        let mut s = self.lock();
        s.counters.frames_dropped += 1;
        let next = s.next_seq;
        s.gate.raise(next);
    }
}

pub struct ForwardSink {
    shared: Arc<Shared>,
    frames: mpsc::Sender<Frame>,
    notices: mpsc::UnboundedSender<Notice>,
    params: ParamSets,
    next_config_id: u8,
}

impl ForwardSink {
    pub fn new(shared: Arc<Shared>, frames: mpsc::Sender<Frame>, notices: mpsc::UnboundedSender<Notice>) -> Self {
        Self { shared, frames, notices, params: ParamSets::default(), next_config_id: 1 }
    }
}

/// The agent's own key-frame verdict: any IDR / IRAP slice in the AU.
pub fn is_key(hevc: bool, au: &[u8]) -> bool {
    annexb::nals(au).any(|n| matches!(annexb::classify(hevc, n.data), NalKind::Slice { irap: true, .. }))
}

impl VideoSink for ForwardSink {
    fn configure(&mut self, codec: Codec, header: &[u8]) -> rp_media::Result<VideoFormat> {
        self.params.clear();
        self.params.update_from_stream(codec.is_hevc(), header);
        let format = VideoFormat::from_param_sets(codec, &self.params)?;
        let id = self.next_config_id;
        self.next_config_id = if id == 255 { 1 } else { id + 1 };
        let config = Config {
            id,
            codec,
            width: u16::try_from(format.width).unwrap_or(0),
            height: u16::try_from(format.height).unwrap_or(0),
            codec_string: wire::codec_string(codec, &self.params.sps),
            header: header.to_vec(),
        };
        {
            let mut s = self.shared.lock();
            s.config = Some(config);
            let next = s.next_seq;
            s.gate.raise(next);
        }
        let _ = self.notices.send(Notice::Config);
        Ok(format)
    }

    fn submit(&mut self, au: &[u8], frame_index: u16, _is_idr: Option<bool>, arrival: Instant) -> rp_media::Result<()> {
        let mut s = self.shared.lock();
        let Some(config) = &s.config else {
            return Ok(());
        };
        let (config_id, hevc) = (config.id, config.codec.is_hevc());
        let frame_seq = s.next_seq;
        s.next_seq = frame_seq.wrapping_add(1);
        s.counters.frames_submitted += 1;
        if !s.gate.has_peer() {
            s.counters.dropped_no_peer += 1;
            return Ok(());
        }
        let key = is_key(hevc, au);
        if !s.gate.on_submit(key) {
            s.counters.frames_dropped += 1;
            s.counters.dropped_waiting_idr += 1;
            return Ok(());
        }
        if au.is_empty() || au.len() > wire::MAX_AU {
            s.counters.frames_dropped += 1;
            let next = s.next_seq;
            s.gate.raise(next);
            return Ok(());
        }
        drop(s);
        let frame = Frame { au: au.to_vec(), key, config_id, frame_seq, arrival_us: clock::us(arrival), frame_index };
        if self.frames.try_send(frame).is_err() {
            self.shared.drop_and_raise();
        }
        Ok(())
    }

    fn request_idr(&self) -> bool {
        self.shared.lock().gate.need_idr()
    }

    fn stats(&self) -> SinkStats {
        let s = self.shared.lock();
        let c = &s.counters;
        SinkStats {
            frames_submitted: c.frames_submitted,
            frames_decoded: c.frames_sent,
            frames_dropped: c.frames_dropped,
            dropped_waiting_idr: c.dropped_waiting_idr,
            ..SinkStats::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idr_table() {
        let mut g = IdrGate::default();
        // No peer: nothing forwarded, no IDR asked of the console.
        assert!(!g.on_submit(true));
        g.raise(3);
        assert!(!g.need_idr());

        // Control channel opens at next seq 10: IDR needed, deltas held back until a key frame.
        g.peer_open(10);
        assert!(g.need_idr());
        assert!(!g.on_submit(false));
        assert!(g.on_submit(true));
        assert!(g.on_submit(false));
        assert!(g.need_idr(), "stays raised until the browser decoded a key frame");

        // A DECODED_OK for a frame before the raise does not clear it, one at or after does.
        g.decoded_ok(9);
        assert!(g.need_idr());
        g.decoded_ok(10);
        assert!(!g.need_idr());

        // IDR_REQUEST (or a refused write) closes the gate again.
        g.raise(20);
        assert!(g.need_idr());
        assert!(!g.on_submit(false));
        g.decoded_ok(25);
        assert!(!g.need_idr());

        // Wrapping: raised at u32::MAX, a DECODED_OK for 2 is after it.
        g.raise(u32::MAX);
        g.decoded_ok(2);
        assert!(!g.need_idr());

        g.peer_gone();
        assert!(!g.need_idr());
        assert!(!g.on_submit(true));
    }

    const START: [u8; 4] = [0, 0, 0, 1];

    fn header() -> Vec<u8> {
        // The 1280x720 Main profile SPS and PPS of scripts/make-demo.sh's sample.
        let mut h = START.to_vec();
        h.extend_from_slice(&[
            0x67, 0x4d, 0x40, 0x20, 0xda, 0x01, 0x40, 0x16, 0xec, 0x04, 0x40, 0x00, 0x00, 0x03, 0x00, 0x40, 0x00, 0x00,
            0x1e, 0x23, 0xc6, 0x0c, 0xa8,
        ]);
        h.extend_from_slice(&START);
        h.extend_from_slice(&[0x68, 0xef, 0x3c, 0x80]);
        h
    }

    #[test]
    fn sink_forwards_after_key_and_counts() {
        let shared = Shared::new(60, wire::state::DEMO);
        let (tx, mut rx) = mpsc::channel(QUEUE_FRAMES);
        let (ntx, mut nrx) = mpsc::unbounded_channel();
        let mut sink = ForwardSink::new(shared.clone(), tx, ntx);
        let fmt = sink.configure(Codec::H264, &header()).unwrap();
        assert_eq!((fmt.width, fmt.height), (1280, 720));
        assert_eq!(nrx.try_recv().ok(), Some(Notice::Config));
        assert_eq!(shared.lock().config.as_ref().map(|c| c.codec_string.clone()), Some("avc1.4d4020".into()));

        let idr = [0, 0, 0, 1, 0x65, 0x88, 0x80];
        let p = [0, 0, 0, 1, 0x41, 0x9a, 0x00];
        let now = Instant::now();
        // No peer yet: dropped, no IDR asked.
        sink.submit(&idr, 0, None, now).unwrap();
        assert!(!sink.request_idr());
        assert!(rx.try_recv().is_err());

        {
            let mut s = shared.lock();
            let next = s.next_seq;
            s.gate.peer_open(next);
        }
        assert!(sink.request_idr());
        sink.submit(&p, 1, None, now).unwrap(); // gate closed
        sink.submit(&idr, 2, Some(false), now).unwrap(); // the agent's own scan says key
        sink.submit(&p, 3, None, now).unwrap();
        let a = rx.try_recv().unwrap();
        let b = rx.try_recv().unwrap();
        assert!(a.key && !b.key);
        assert_eq!((a.frame_seq, b.frame_seq, a.config_id), (2, 3, 1));
        for i in 0..QUEUE_FRAMES as u16 + 1 {
            sink.submit(&p, 10 + i, None, now).unwrap();
        }
        let st = sink.stats();
        assert_eq!(st.frames_submitted, 9);
        assert_eq!(st.dropped_waiting_idr, 1);
        assert_eq!(st.frames_dropped, 2, "one gated plus one queue overflow");
        assert_eq!(shared.lock().counters.dropped_no_peer, 1, "the submit before the peer");
        assert!(sink.request_idr());
    }
}
