//! [`LiveIo`]: the [`StreamIo`] a live stream runs on. The one object per stream that knows
//! there is a socket, a Pipeline, an audio sink, the pad's actuators, the mic, the controller
//! thread and an event queue behind the seam.

use super::{to_media, us_since, Meter, PathFacts, SendErrors};
use crate::events::EventBatch;
use crate::netcheck::Link;
use crate::pipeline::Pipeline;
use crate::stream::io::{Configure, InputTx, NetSample, StreamIo};
use crate::{Inner, SessionEvent};
use rp_audio::{AudioSink, HapticsOut};
use rp_proto::controller::{FeedbackSender, OutgoingFeedback, StateVersion};
use rp_proto::frame::Frame;
use rp_proto::gkcrypt::GkCrypt;
use rp_proto::mic::{MicPacket, MicPacketizer};
use rp_proto::takion::{FeedbackTx, TakionEvent, TakionSink};
use std::io;
use std::net::UdpSocket;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// What `LiveIo` takes from this stream.
pub(super) struct Stream<'a> {
    /// The stream socket, connected to the console.
    pub(super) sock: &'a UdpSocket,
    pub(super) pipe: &'a Pipeline,
    /// The session clock's base.
    pub(super) base: Instant,
    pub(super) path: PathFacts,
    pub(super) inner: Arc<Inner>,
    pub(super) v: bool,
}

/// What `LiveIo` borrows from the session for the length of the stream.
pub(super) struct Session<'a> {
    pub(super) audio: &'a mut dyn AudioSink,
    /// The pad's own actuators (DualSense on USB); they take haptics frames before rumble does.
    pub(super) actuators: HapticsOut,
    /// Composes this stream's samples with the sink side.
    pub(super) meter: &'a mut Meter,
    /// The mic packet index runs across mutes and streams.
    pub(super) packetizer: &'a mut MicPacketizer,
    /// When this attempt's stream came up: stamped when `Streaming` goes out.
    pub(super) streaming_at: &'a mut Option<Instant>,
}

pub(super) struct LiveIo<'a> {
    s: Stream<'a>,
    cx: Session<'a>,
    /// Failed sends on the stream socket, counted for the session's report.
    send_errors: Arc<SendErrors>,
    /// Every event this stream pushes goes here, flushed to the event thread once per loop
    /// pass. It drops (and so flushes) before `run` pushes anything after the stream, so the
    /// sink sees the stream's events in order with the session thread's others.
    events: EventBatch,
    /// Mic frames of one poll, reused.
    mic_frames: Vec<[u8; 40]>,
    input: InputGuard,
    /// The input thread's socket, until the stream connects and the thread starts.
    input_sock: Option<UdpSocket>,
}

impl<'a> LiveIo<'a> {
    /// `input_sock`: a clone of the stream socket, for the input thread.
    pub(super) fn new(s: Stream<'a>, cx: Session<'a>, input_sock: UdpSocket) -> Self {
        let events = s.inner.events.batch();
        let send_errors = cx.meter.send_errors();
        let input = InputGuard { stop: Arc::new(AtomicBool::new(false)), inner: s.inner.clone(), h: None };
        let mic_frames = Vec::with_capacity(crate::mic::MIC_QUEUE);
        Self { s, cx, send_errors, events, mic_frames, input, input_sock: Some(input_sock) }
    }

    /// Everything pushed since the last call goes to the event thread.
    pub(super) fn flush(&mut self) {
        self.events.flush();
    }

    /// The stream socket's read timeout was set (see `ReadTimeout`).
    pub(super) fn read_timeout_set(&mut self) {
        self.cx.meter.read_timeout_set();
    }

    pub(super) fn verbose(&self) -> bool {
        self.s.v
    }
}

impl StreamIo for LiveIo<'_> {
    fn transmit(&mut self, datagram: &[u8]) {
        self.send_errors.send(self.s.sock, datagram);
    }

    fn frame(&mut self, f: &Frame<'_>) {
        self.s.pipe.frame(f.data, f.frame_index, f.is_idr, self.s.base + Duration::from_micros(f.first_unit_us));
    }

    fn audio(&mut self, frame_index: u16, opus: &[u8]) {
        self.cx.audio.push(frame_index, opus);
    }

    fn haptics(&mut self, pcm: &[u8]) -> bool {
        self.cx.actuators.push(pcm)
    }

    fn configure(&mut self, c: Configure<'_>) {
        match c {
            Configure::Video { codec, header } => {
                if !self.s.pipe.configure(to_media(codec), header) {
                    log!(self.s.v, "decode queue full; video header dropped");
                }
            }
            Configure::Audio { header } => match self.cx.audio.configure(header) {
                Ok(f) => log!(self.s.v, "STREAMINFO audio: {f:?}"),
                Err(e) => eprintln!("rp-core: audio configure failed, continuing without sound: {e}"),
            },
        }
    }

    fn event(&mut self, ev: SessionEvent) {
        if matches!(ev, SessionEvent::Streaming { .. }) {
            *self.cx.streaming_at = Some(Instant::now());
        }
        self.events.push(ev);
    }

    /// Composed with the sink side and queued in the order NetCheck, Stats, Report. A
    /// `stream_end` sample only folds the last counts in.
    fn sample(&mut self, s: &NetSample) {
        self.s.path.link = Link::from_u8(self.s.inner.link.load(Ordering::Relaxed));
        let (pipe, audio) = (self.s.pipe, &*self.cx.audio);
        let c = self.cx.meter.compose(s, &self.s.path, || pipe.stats(), || audio.stats());
        if let Some(c) = c.netcheck {
            log!(self.s.v, "netcheck: {:?} {:?} rtt {:?} ms loss {:.2}% jitter {:.2} ms: {}", c.grade, c.fix, c.rtt_ms, c.loss_pct, c.jitter_ms, c.advice);
            self.events.push(SessionEvent::NetCheck(c));
        }
        if let Some(st) = c.stats {
            self.events.push(SessionEvent::Stats(st));
        }
        if let Some(r) = c.report {
            log!(self.s.v, "{}", r.audio);
            self.events.push_report(r);
        }
    }

    /// Marks the Pipeline connected and starts controller feedback; without it the stream
    /// still plays.
    fn connected(&mut self, now_us: u64, input: InputTx) {
        self.s.pipe.mark_connected(self.s.base + Duration::from_micros(now_us));
        let Some(sock) = self.input_sock.take() else { return };
        let sink = SockSink { sock, errors: self.send_errors.clone() };
        match spawn_input(input.feedback, sink, self.s.inner.clone(), input.version, self.s.base, self.input.stop.clone()) {
            Ok(h) => self.input.h = Some(h),
            Err(e) => log!(self.s.v, "input thread: {e}"),
        }
    }

    fn closing(&mut self) {
        self.input.stop_and_join();
    }

    fn needs_idr(&self) -> bool {
        self.s.pipe.needs_idr()
    }

    /// Drains what the app pushed. Closed, the queue is empty (muting clears it, pushes are
    /// refused); a frame that meets a closed mic is dropped here.
    fn mic(&mut self, out: &mut Vec<MicPacket>) -> bool {
        let mic = &self.s.inner.mic;
        mic.drain_into(&mut self.mic_frames);
        for f in self.mic_frames.drain(..) {
            if mic.is_open()
                && let Some(p) = self.cx.packetizer.push(&f)
            {
                out.push(p);
            }
        }
        mic.is_open()
    }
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

/// Stops and joins the input thread at the teardown, and on every other way out (a panic, an
/// adapter dropped without `closing`).
struct InputGuard {
    stop: Arc<AtomicBool>,
    inner: Arc<Inner>,
    h: Option<JoinHandle<()>>,
}

impl InputGuard {
    fn stop_and_join(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.inner.pad.wake();
        if let Some(h) = self.h.take() {
            let _ = h.join();
        }
    }
}

impl Drop for InputGuard {
    fn drop(&mut self) {
        self.stop_and_join();
    }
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
