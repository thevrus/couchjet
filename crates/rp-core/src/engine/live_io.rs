//! [`LiveIo`]: the [`StreamIo`] a live stream runs on. The one object per stream that knows
//! there is a socket, a Pipeline, an audio sink, the pad's actuators and an event queue behind
//! the seam.

use super::{to_media, Meter, PathFacts, SendErrors};
use crate::events::EventBatch;
use crate::netcheck::Link;
use crate::pipeline::Pipeline;
use crate::stream::io::{Configure, NetSample, StreamIo};
use crate::{Inner, SessionEvent};
use rp_audio::{AudioSink, HapticsOut};
use rp_proto::frame::Frame;
use std::net::UdpSocket;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub(super) struct LiveIo<'a> {
    /// The stream socket, connected to the console.
    sock: &'a UdpSocket,
    /// Failed sends on `sock`, counted for the session's report.
    send_errors: Arc<SendErrors>,
    pipe: &'a Pipeline,
    /// The session clock's base, for frame arrival instants.
    base: Instant,
    audio: &'a mut dyn AudioSink,
    /// The pad's own actuators (DualSense on USB); they take haptics frames before rumble does.
    actuators: HapticsOut,
    /// Every event this stream pushes goes here, flushed to the event thread once per loop
    /// pass. It drops (and so flushes) before `run` pushes anything after the stream, so the
    /// sink sees the stream's events in order with the session thread's others.
    events: EventBatch,
    /// The session's meter: composes this stream's samples with the sink side.
    meter: &'a mut Meter,
    path: PathFacts,
    inner: Arc<Inner>,
    /// When this attempt's stream came up: stamped when `Streaming` goes out.
    streaming_at: &'a mut Option<Instant>,
    v: bool,
}

impl<'a> LiveIo<'a> {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        sock: &'a UdpSocket,
        pipe: &'a Pipeline,
        base: Instant,
        audio: &'a mut dyn AudioSink,
        actuators: HapticsOut,
        meter: &'a mut Meter,
        path: PathFacts,
        inner: Arc<Inner>,
        streaming_at: &'a mut Option<Instant>,
        v: bool,
    ) -> Self {
        let events = inner.events.batch();
        let send_errors = meter.send_errors();
        Self { sock, send_errors, pipe, base, audio, actuators, events, meter, path, inner, streaming_at, v }
    }

    /// Everything pushed since the last call goes to the event thread.
    pub(super) fn flush(&mut self) {
        self.events.flush();
    }

    /// One of the stream's samples, composed with the sink side and queued in the order
    /// NetCheck, Stats, Report. A `stream_end` sample only folds the last counts in.
    pub(super) fn sample(&mut self, s: &NetSample) {
        self.path.link = Link::from_u8(self.inner.link.load(Ordering::Relaxed));
        let (pipe, audio) = (self.pipe, &*self.audio);
        let c = self.meter.compose(s, &self.path, || pipe.stats(), || audio.stats());
        if let Some(c) = c.netcheck {
            log!(self.v, "netcheck: {:?} {:?} rtt {:?} ms loss {:.2}% jitter {:.2} ms: {}", c.grade, c.fix, c.rtt_ms, c.loss_pct, c.jitter_ms, c.advice);
            self.events.push(SessionEvent::NetCheck(c));
        }
        if let Some(st) = c.stats {
            self.events.push(SessionEvent::Stats(st));
        }
        if let Some(r) = c.report {
            log!(self.v, "{}", r.audio);
            self.events.push_report(r);
        }
    }

    /// The stream socket's read timeout was set (see `ReadTimeout`).
    pub(super) fn read_timeout_set(&mut self) {
        self.meter.read_timeout_set();
    }
}

impl StreamIo for LiveIo<'_> {
    fn transmit(&mut self, datagram: &[u8]) {
        self.send_errors.send(self.sock, datagram);
    }

    fn frame(&mut self, f: &Frame<'_>) {
        self.pipe.frame(f.data, f.frame_index, f.is_idr, self.base + Duration::from_micros(f.first_unit_us));
    }

    fn audio(&mut self, frame_index: u16, opus: &[u8]) {
        self.audio.push(frame_index, opus);
    }

    fn haptics(&mut self, pcm: &[u8]) -> bool {
        self.actuators.push(pcm)
    }

    fn configure(&mut self, c: Configure<'_>) {
        match c {
            Configure::Video { codec, header } => {
                if !self.pipe.configure(to_media(codec), header) {
                    log!(self.v, "decode queue full; video header dropped");
                }
            }
            Configure::Audio { header } => match self.audio.configure(header) {
                Ok(f) => log!(self.v, "STREAMINFO audio: {f:?}"),
                Err(e) => eprintln!("rp-core: audio configure failed, continuing without sound: {e}"),
            },
        }
    }

    fn event(&mut self, ev: SessionEvent) {
        if matches!(ev, SessionEvent::Streaming { .. }) {
            *self.streaming_at = Some(Instant::now());
        }
        self.events.push(ev);
    }
}
