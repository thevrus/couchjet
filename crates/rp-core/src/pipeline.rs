//! rx -> decode hand-off. `POOL` preallocated buffers circulate through two bounded channels
//! (free and full), so after warm-up no frame allocates. The rx side only `try_*`s and never
//! blocks: if no buffer is free it drops the new frame, which closes the [`IdrGate`].
//!
//! The decoder never drops a frame for being late. Decode takes about 1 ms, so a burst of
//! queued frames clears in a few ms, while a drop freezes the picture until the next IDR
//! (250 ms or more, and an IDR dropped that way kept the gate shut for up to 32 s: see
//! docs/video-stall-late-gate.md). The pool bounds the queue, and so the latency, at `POOL`
//! frames (about 133 ms at 60 fps, 267 ms at 30 fps); a decoder that falls further behind than
//! that hits the pool drop above.

use crate::idr::IdrGate;
use crate::lock;
use crate::state::Visibility;
use rp_media::{SinkStats, VideoSink};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const POOL: usize = 8;
/// Initial capacity of each buffer; an IDR at high bitrates can exceed it once (warm-up).
const BUF_CAPACITY: usize = 1 << 20;
/// How often the decode thread publishes a `SinkStats` snapshot.
const STATS_PUBLISH: Duration = Duration::from_millis(100);
/// Poll period until the first frame is presented (first_frame_ms resolution).
const FIRST_FRAME_POLL: Duration = Duration::from_millis(1);
const NONE: u64 = u64::MAX;

struct Buf {
    data: Vec<u8>,
    frame_index: u16,
    is_idr: Option<bool>,
    arrival: Instant,
    /// [`IdrGate::generation`] when queued.
    generation: u64,
}

enum Msg {
    Configure(rp_media::Codec, Vec<u8>),
    Frame(Buf),
}

/// State shared by the rx and decode threads: atomics, plus one lock taken every
/// `STATS_PUBLISH` by the decode thread and twice a second by the rx thread.
pub(crate) struct Shared {
    base: Instant,
    queued: AtomicUsize,
    /// `sink.request_idr()`, as of the decode thread's last iteration.
    sink_needs_idr: AtomicBool,
    gate: IdrGate,
    dropped_pool: AtomicU64,
    dropped_gated: AtomicU64,
    /// Micros since `base`: stream connected, first frame presented / decoded.
    connected_us: AtomicU64,
    first_presented_us: AtomicU64,
    first_decoded_us: AtomicU64,
    stats: Mutex<SinkStats>,
}

/// What the pipeline has done so far, for stats and reports.
#[derive(Clone, Copy)]
pub(crate) struct PipeStats {
    pub sink: SinkStats,
    /// No free buffer when a frame came in.
    pub dropped_pool: u64,
    /// Not decoded: a frame before it was lost, and no IDR has come since.
    pub dropped_gated: u64,
    pub first_presented_ms: Option<f64>,
    pub first_decoded_ms: Option<f64>,
}

impl PipeStats {
    /// Frames lost before decode, for either reason.
    pub(crate) fn drops(&self) -> u64 {
        self.dropped_pool + self.dropped_gated
    }
}

impl Shared {
    fn new(base: Instant) -> Self {
        Self {
            base,
            queued: AtomicUsize::new(0),
            sink_needs_idr: AtomicBool::new(false),
            gate: IdrGate::default(),
            dropped_pool: AtomicU64::new(0),
            dropped_gated: AtomicU64::new(0),
            connected_us: AtomicU64::new(0),
            first_presented_us: AtomicU64::new(NONE),
            first_decoded_us: AtomicU64::new(NONE),
            stats: Mutex::new(SinkStats::default()),
        }
    }

    /// A frame is lost before decode: later non-IDR frames would reference it. Logged for live
    /// runs only when it closes the gate, so at most once per admitted IDR (the IDR pacer's
    /// rate); the receive thread must not stall on stderr.
    fn dropped_pool(&self, frame_index: u16, is_idr: Option<bool>) {
        self.dropped_pool.fetch_add(1, Relaxed);
        if self.gate.dropped() {
            eprintln!(
                "rp-core: frame {frame_index} dropped before decode (no free buffer, {} queued), is_idr {is_idr:?}; gated until the next IDR",
                self.queued.load(Relaxed),
            );
        }
    }

    /// rx side: a frame is going into the queue. Counts it and returns the gate generation to
    /// stamp it with.
    fn enqueue(&self) -> u64 {
        let generation = self.gate.generation();
        self.queued.fetch_add(1, Relaxed);
        generation
    }

    /// rx side: an [`Shared::enqueue`]d frame did not make it into the queue after all.
    fn enqueue_failed(&self, frame_index: u16, is_idr: Option<bool>) {
        self.queued.fetch_sub(1, Relaxed);
        self.dropped_pool(frame_index, is_idr);
    }

    /// Decode side: a frame came out of the queue. False if the gate holds it back (counted).
    fn admit(&self, is_idr: Option<bool>, generation: u64) -> bool {
        self.queued.fetch_sub(1, Relaxed);
        let admitted = self.gate.admit(is_idr, generation);
        if !admitted {
            self.dropped_gated.fetch_add(1, Relaxed);
        }
        admitted
    }

    /// Decode side, after every iteration: what the rx side reads from the sink. Its
    /// `request_idr()` each time, its stats every `STATS_PUBLISH` (and first-frame times until
    /// one is presented).
    fn observe(&self, sink: &dyn VideoSink, last_publish: &mut Instant) {
        self.sink_needs_idr.store(sink.request_idr(), Relaxed);
        if self.before_first_frame() {
            self.note_first(&sink.stats());
        }
        if last_publish.elapsed() >= STATS_PUBLISH {
            self.publish(sink.stats());
            *last_publish = Instant::now();
        }
    }

    /// Decode side: nothing presented yet.
    fn before_first_frame(&self) -> bool {
        self.first_presented_us.load(Relaxed) == NONE
    }

    /// Decode side: the sink's latest stats, for [`Shared::stats`].
    fn publish(&self, s: SinkStats) {
        *lock(&self.stats) = s;
    }

    /// rx side: the sink asked for an IDR, or the gate is waiting for one.
    fn needs_idr(&self) -> bool {
        self.sink_needs_idr.load(Relaxed) || self.gate.waiting()
    }

    fn stats(&self) -> PipeStats {
        PipeStats {
            sink: *lock(&self.stats),
            dropped_pool: self.dropped_pool.load(Relaxed),
            dropped_gated: self.dropped_gated.load(Relaxed),
            first_presented_ms: self.first_presented_ms(),
            first_decoded_ms: self.first_decoded_ms(),
        }
    }

    fn us(&self, t: Instant) -> u64 {
        t.duration_since(self.base).as_micros() as u64
    }

    /// The stream (re)connected; first-frame times count from here.
    fn mark_connected(&self, t: Instant) {
        self.connected_us.store(self.us(t), Relaxed);
    }

    fn first_ms(&self, a: &AtomicU64) -> Option<f64> {
        let v = a.load(Relaxed);
        (v != NONE).then(|| v.saturating_sub(self.connected_us.load(Relaxed)) as f64 / 1000.0)
    }

    fn first_presented_ms(&self) -> Option<f64> {
        self.first_ms(&self.first_presented_us)
    }

    fn first_decoded_ms(&self) -> Option<f64> {
        self.first_ms(&self.first_decoded_us)
    }

    fn note_first(&self, s: &SinkStats) {
        let now = self.us(Instant::now());
        if s.frames_decoded > 0 && self.first_decoded_us.load(Relaxed) == NONE {
            self.first_decoded_us.store(now, Relaxed);
        }
        if s.frames_presented > 0 && self.first_presented_us.load(Relaxed) == NONE {
            self.first_presented_us.store(now, Relaxed);
        }
    }
}

pub(crate) struct Pipeline {
    full: Option<SyncSender<Msg>>,
    free: Receiver<Buf>,
    shared: Arc<Shared>,
    decoder: Option<JoinHandle<()>>,
}

impl Pipeline {
    /// `visible` drives `sink.set_presenting` from the decode thread.
    pub(crate) fn new(sink: Box<dyn VideoSink + Send>, base: Instant, visible: Visibility) -> Result<Self, String> {
        let (free_tx, free_rx) = sync_channel(POOL);
        for _ in 0..POOL {
            let b = Buf { data: Vec::with_capacity(BUF_CAPACITY), frame_index: 0, is_idr: None, arrival: base, generation: 0 };
            free_tx.try_send(b).expect("free channel holds the whole pool");
        }
        // Room for every buffer plus a few configure messages: `try_send` never sees Full.
        let (full_tx, full_rx) = sync_channel(POOL + 4);
        let shared = Arc::new(Shared::new(base));
        let sh = shared.clone();
        let decoder = thread::Builder::new()
            .name("rp-decode".into())
            .spawn(move || {
                // It only submits to VideoToolbox, but every frame on screen passes through it.
                rp_sys::qos::set_current(rp_sys::qos::Qos::UserInteractive);
                decode_loop(sink, full_rx, free_tx, &sh, &visible)
            })
            .map_err(|e| format!("spawn decode thread: {e}"))?;
        Ok(Self { full: Some(full_tx), free: free_rx, shared, decoder: Some(decoder) })
    }

    /// The stream's parameter sets (STREAMINFO header). Returns false if the queue refused it.
    pub(crate) fn configure(&self, codec: rp_media::Codec, header: &[u8]) -> bool {
        self.full.as_ref().is_some_and(|f| f.try_send(Msg::Configure(codec, header.to_vec())).is_ok())
    }

    /// Copies a complete frame into a pooled buffer and queues it. Never blocks.
    pub(crate) fn frame(&self, data: &[u8], frame_index: u16, is_idr: Option<bool>, arrival: Instant) {
        if let Some(full) = &self.full {
            queue_frame(&self.shared, &self.free, full, data, frame_index, is_idr, arrival);
        }
    }

    /// The sink asked for an IDR, or the gate is waiting for one.
    pub(crate) fn needs_idr(&self) -> bool {
        self.shared.needs_idr()
    }

    /// The stream (re)connected; first-frame times count from here.
    pub(crate) fn mark_connected(&self, t: Instant) {
        self.shared.mark_connected(t);
    }

    /// The decode thread publishes the sink's part every `STATS_PUBLISH`.
    pub(crate) fn stats(&self) -> PipeStats {
        self.shared.stats()
    }

    /// Stops the decode thread (which flushes and drops the sink) and waits for it.
    pub(crate) fn finish(&mut self) {
        self.full = None;
        if let Some(h) = self.decoder.take() {
            let _ = h.join();
        }
    }
}

impl Drop for Pipeline {
    fn drop(&mut self) {
        self.finish();
    }
}

/// The rx side of [`Pipeline::frame`].
fn queue_frame(
    sh: &Shared,
    free: &Receiver<Buf>,
    full: &SyncSender<Msg>,
    data: &[u8],
    frame_index: u16,
    is_idr: Option<bool>,
    arrival: Instant,
) {
    let Ok(mut b) = free.try_recv() else {
        sh.dropped_pool(frame_index, is_idr);
        return;
    };
    b.data.clear();
    b.data.extend_from_slice(data);
    b.frame_index = frame_index;
    b.is_idr = is_idr;
    b.arrival = arrival;
    b.generation = sh.enqueue();
    if let Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) = full.try_send(Msg::Frame(b)) {
        // Unreachable by construction (capacity > pool); the buffer is lost, not leaked.
        sh.enqueue_failed(frame_index, is_idr);
    }
}

fn decode_loop(
    mut sink: Box<dyn VideoSink + Send>,
    full: Receiver<Msg>,
    free: SyncSender<Buf>,
    sh: &Shared,
    visible: &Visibility,
) {
    let mut last_publish = Instant::now();
    let mut presenting = true;
    loop {
        // Before each frame and at least every STATS_PUBLISH; a sink starts presenting.
        let want = visible.get();
        if want != presenting {
            sink.set_presenting(want);
            presenting = want;
        }
        let wait = if sh.before_first_frame() { FIRST_FRAME_POLL } else { STATS_PUBLISH };
        match full.recv_timeout(wait) {
            Ok(Msg::Configure(codec, header)) => {
                if let Err(e) = sink.configure(codec, &header) {
                    eprintln!("rp-core: decoder configure failed: {e}");
                }
            }
            Ok(Msg::Frame(b)) => {
                // However many are queued behind it: see the module docs.
                if sh.admit(b.is_idr, b.generation) {
                    // Err: the sink counts it and raises request_idr().
                    let _ = sink.submit(&b.data, b.frame_index, b.is_idr, b.arrival);
                }
                // Capacity is the whole pool, so this never fails while the rx side lives.
                let _ = free.try_send(b);
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        sh.observe(&*sink, &mut last_publish);
    }
    let s = sink.stats();
    sh.note_first(&s);
    sh.publish(s);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Records the frame index of every submit.
    struct Recorder(Arc<Mutex<Vec<u16>>>);

    impl VideoSink for Recorder {
        fn configure(&mut self, _: rp_media::Codec, _: &[u8]) -> rp_media::Result<rp_media::VideoFormat> {
            Err(rp_media::Error::NotConfigured)
        }
        fn submit(&mut self, _: &[u8], frame_index: u16, _: Option<bool>, _: Instant) -> rp_media::Result<()> {
            self.0.lock().unwrap().push(frame_index);
            Ok(())
        }
        fn request_idr(&self) -> bool {
            false
        }
        fn stats(&self) -> SinkStats {
            SinkStats::default()
        }
    }

    /// `burst` reaches the decode queue all at once (the decoder was busy, or the network
    /// delivered it together), then the decode thread drains it and the stream pauses.
    fn deliver(sh: &Shared, submitted: &Arc<Mutex<Vec<u16>>>, burst: &[(u16, bool)]) {
        let (full_tx, full_rx) = sync_channel(burst.len());
        let (free_tx, _free_rx) = sync_channel(burst.len());
        for &(frame_index, idr) in burst {
            let b = Buf { data: vec![0; 16], frame_index, is_idr: Some(idr), arrival: sh.base, generation: sh.gate.generation() };
            sh.queued.fetch_add(1, Relaxed);
            full_tx.try_send(Msg::Frame(b)).unwrap();
        }
        drop(full_tx);
        decode_loop(Box::new(Recorder(submitted.clone())), full_rx, free_tx, sh, &crate::state::Visibility::default());
    }

    /// The live signature (docs/video-stall-late-gate.md): 0 loss, 0 decode errors, yet the
    /// gate stays shut across IDR after IDR. A burst of 4 used to drop its first frame as late
    /// (3 queued behind it), and when that first frame was the requested IDR the gate never
    /// reopened.
    #[test]
    fn bursts_are_decoded_through_and_never_keep_the_gate_shut() {
        let base = Instant::now();
        let sh = Shared::new(base);
        // Past warm-up: a frame has been shown.
        sh.first_presented_us.store(0, Relaxed);
        sh.first_decoded_us.store(0, Relaxed);
        let submitted = Arc::new(Mutex::new(vec![]));

        deliver(&sh, &submitted, &[(0, true)]);
        // P frames bunched behind a busy decoder.
        deliver(&sh, &submitted, &[(1, false), (2, false), (3, false), (4, false)]);
        // Each IDR arrives with the frames sent after it right behind.
        for idr in [5, 9, 13] {
            deliver(&sh, &submitted, &[(idr, true), (idr + 1, false), (idr + 2, false), (idr + 3, false)]);
        }

        assert_eq!(*submitted.lock().unwrap(), (0..=16).collect::<Vec<u16>>(), "every frame decoded, in order");
        assert_eq!(sh.dropped_gated.load(Relaxed), 0);
        assert!(!sh.gate.waiting());
        assert_eq!(sh.queued.load(Relaxed), 0);
    }

    fn buf(base: Instant) -> Buf {
        Buf { data: vec![], frame_index: 0, is_idr: None, arrival: base, generation: 0 }
    }

    /// The pool runs dry while an IDR is still queued: the frame dropped after it is newer than
    /// the IDR, so admitting the IDR must not reopen the gate for the frames after the drop.
    #[test]
    fn a_drop_behind_a_queued_idr_keeps_later_frames_gated() {
        let base = Instant::now();
        let sh = Shared::new(base);
        let (full_tx, full_rx) = sync_channel(8);
        let (free_tx, free_rx) = sync_channel(8);
        for _ in 0..4 {
            free_tx.try_send(buf(base)).unwrap();
        }
        // A pool of 4, filled by IDR 0 and P 1-3 before the decoder takes any.
        for (i, idr) in [(0, true), (1, false), (2, false), (3, false)] {
            queue_frame(&sh, &free_rx, &full_tx, &[0; 16], i, Some(idr), base);
        }
        // No buffer left: P 4 is lost.
        queue_frame(&sh, &free_rx, &full_tx, &[0; 16], 4, Some(false), base);
        assert_eq!(sh.dropped_pool.load(Relaxed), 1);
        assert!(sh.gate.waiting());
        // The decoder hands one buffer back (it took IDR 0 meanwhile), and P 5 arrives. It
        // references P 4.
        free_tx.try_send(buf(base)).unwrap();
        queue_frame(&sh, &free_rx, &full_tx, &[0; 16], 5, Some(false), base);
        drop(full_tx);

        let submitted = Arc::new(Mutex::new(vec![]));
        decode_loop(Box::new(Recorder(submitted.clone())), full_rx, free_tx, &sh, &crate::state::Visibility::default());

        assert_eq!(*submitted.lock().unwrap(), [0, 1, 2, 3], "frames before the drop still decode; P 5 does not");
        assert_eq!(sh.dropped_gated.load(Relaxed), 1);
        assert!(sh.gate.waiting(), "an IDR is still needed");

        // The IDR asked for, sent after the drop, reopens the gate.
        deliver(&sh, &submitted, &[(6, true), (7, false)]);
        assert_eq!(submitted.lock().unwrap()[4..], [6, 7]);
        assert!(!sh.gate.waiting());
    }
}
