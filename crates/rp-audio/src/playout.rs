//! Packet-level jitter buffer and decoder. Lives inside the audio callback; never allocates
//! after construction.
//!
//! Packets arrive through the SPSC ring and are slotted by frame index into a reorder window,
//! so a FEC copy that arrives one packet late still plays in order. Playback starts once the
//! buffered span reaches the target. When the playout cursor reaches a missing index:
//! - a newer frame is already buffered: the frame is lost for good (its FEC copy would have
//!   come with that newer packet), so Opus conceals it (PLC);
//! - nothing newer: the buffer ran dry. The rest of the device buffer is silent, the target
//!   grows by one frame, and prefill starts again. Both edges of the silence are short ramps
//!   ([`Edges`]), so running dry is a gap but not a click.
//!
//! Lowering the target doesn't shorten the queue by itself, so a stall would leave its burst
//! queued for good. The callback tracks the least audio left after any callback over a window;
//! if even that low point holds a whole frame more than a fresh prefill leaves, one frame is
//! removed by crossfading it into the next (no click, no gap). Below a frame, the same low point
//! drives the drift controller ([`crate::drift`]): playback runs up to ±500 ppm fast or slow to
//! hold it at the level a fresh prefill leaves, so a console clock that runs fast or slow
//! neither builds up delay nor drains the queue into an underrun.

use crate::drift::{Controller, Resampler};
use crate::{AudioError, AudioFormat, MAX_PACKET, Shared};
use rtrb::Consumer;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;

#[derive(Clone, Copy)]
pub(crate) struct Packet {
    pub index: u16,
    pub len: u16,
    pub data: [u8; MAX_PACKET],
}

/// Ring capacity between `push` and the callback: 640 ms of 10 ms frames.
pub(crate) const RING_SLOTS: usize = 64;
/// Reorder window, in frames.
const WINDOW: usize = 32;
pub(crate) const MIN_TARGET: usize = 2;
pub(crate) const MAX_TARGET: usize = 4;
/// The target may grow past [`MAX_TARGET`] only to cover arrival gaps seen on this link, and
/// never past this (100 ms of 10 ms frames).
const MAX_GAP_TARGET: usize = 10;
/// How long the longest arrival gap is remembered: one to two of these.
const GAP_WINDOW_MS: f32 = 10_000.0;
/// Frames allowed above the target before the oldest are dropped.
const OVERFLOW_SLACK: usize = 2;
/// Clean playback needed before the target shrinks by one frame.
const RELAX_AFTER_MS: f32 = 10_000.0;
/// How long the queue's low point is watched before a frame may be trimmed.
const TRIM_WINDOW_MS: f32 = 2_000.0;
/// How long the largest callback's need is remembered: one to two of these.
const BURST_WINDOW_MS: f32 = 1_000.0;

/// `a` comes before `b` in u16 wrapping order.
fn seq_lt(a: u16, b: u16) -> bool {
    (a.wrapping_sub(b) as i16) < 0
}

/// Length of the ramps into and out of silence, in frames: 2.7 ms at 48 kHz.
const RAMP: usize = 128;

/// Ramps where the stream breaks off into silence and where it comes back. Going out, the last
/// sample played is held and faded, since nothing after it is known; the ramps add no delay. If
/// the stream is back before the ramp out has ended, the two overlap.
struct Edges {
    channels: usize,
    /// The last frame put out, and the one the ramp out started from.
    last: [f32; 2],
    from: [f32; 2],
    /// Frames each ramp still has to go.
    fading_out: usize,
    fading_in: usize,
    /// The last thing put out was the stream, not silence.
    sounding: bool,
}

impl Edges {
    fn new(channels: usize) -> Self {
        Edges { channels, last: [0.0; 2], from: [0.0; 2], fading_out: 0, fading_in: RAMP, sounding: false }
    }

    /// `out` holds the stream's next samples.
    fn stream(&mut self, out: &mut [f32]) {
        self.sounding = true;
        for frame in out.chunks_mut(self.channels) {
            if self.fading_in == 0 && self.fading_out == 0 {
                break;
            }
            let gain = 1.0 - self.fading_in as f32 / RAMP as f32;
            self.fading_in = self.fading_in.saturating_sub(1);
            let held = self.held();
            for (x, from) in frame.iter_mut().zip(self.from) {
                *x = *x * gain + from * held;
            }
        }
        if let Some(frame) = out.rchunks(self.channels).next() {
            self.last[..frame.len()].copy_from_slice(frame);
        }
    }

    /// There is nothing to play into `out`.
    fn silence(&mut self, out: &mut [f32]) {
        if std::mem::take(&mut self.sounding) {
            self.from = self.last;
            (self.fading_out, self.fading_in) = (RAMP, RAMP);
        }
        for frame in out.chunks_mut(self.channels) {
            let held = self.held();
            for (x, from) in frame.iter_mut().zip(self.from) {
                *x = from * held;
            }
        }
    }

    /// The ramp out's gain for the next frame; 0 once it has ended.
    fn held(&mut self) -> f32 {
        self.fading_out = self.fading_out.saturating_sub(1);
        self.fading_out as f32 / RAMP as f32
    }
}

pub(crate) struct Playout {
    rx: Consumer<Packet>,
    dec: opus::Decoder,
    pub channels: usize,
    frame_size: usize,
    frame_ms: f32,
    slots: Box<[Packet]>,
    present: [bool; WINDOW],
    /// Next index to play (before the first frame plays: the oldest buffered index).
    head: Option<u16>,
    newest: u16,
    /// One decoded frame and how much of it has been played.
    pcm: Box<[f32]>,
    pcm_pos: usize,
    pcm_len: usize,
    prefilling: bool,
    edges: Edges,
    /// A frame has played, so the cursor only moves forward.
    started: bool,
    /// Late packets in a row; a window's worth means the index jumped.
    late_run: usize,
    /// Frames the current device callback needs (set by `begin`).
    need: usize,
    /// The most frames one callback needed in this burst window and the one before. Some
    /// devices pull very uneven amounts (an Android phone on AAudio's power-saving path asked
    /// for 1 to 3075 frames per callback), so prefill and the overflow trim must cover the
    /// largest recent callback, not just the current one. On every device this raises the
    /// overflow threshold to the larger of two alternating needs (a 512-frame callback needs
    /// 1 or 2 frames); the trim takes any surplus off.
    burst: usize,
    burst_prev: usize,
    /// Samples taken in this burst window, and the window's length.
    burst_window: usize,
    burst_window_len: usize,
    /// Samples played by callbacks that found no new packet, since the last one that did.
    quiet: usize,
    /// The longest such run in this gap window and the one before, in samples. A phone on
    /// Wi-Fi saw packets stop for 55-67 ms several times a second, longer than [`MAX_TARGET`]
    /// can bridge; links whose arrival gaps stay under 40 ms (stalls under about 30 ms) keep
    /// the 40 ms cap and the usual overflow slack.
    gap: usize,
    gap_prev: usize,
    gap_window: usize,
    gap_window_len: usize,
    target: usize,
    clean_frames: usize,
    relax_after: usize,
    gain: f32,
    /// Second decode buffer: the frame being trimmed, crossfaded into `pcm`.
    fade: Box<[f32]>,
    /// Least audio left after a callback in this window, in samples.
    low: usize,
    /// Samples played in this window, and the window's length.
    window: usize,
    window_len: usize,
    /// The next frame is merged with the one after it.
    trim: bool,
    /// Plays the decoded stream at the controller's step. `None` only while it's lent out in
    /// `render_chunk`.
    resampler: Option<Resampler>,
    drift: Controller,
    /// Stream samples (all channels) per second.
    samples_per_s: f64,
    shared: Arc<Shared>,
}

impl Playout {
    pub fn new(rx: Consumer<Packet>, f: &AudioFormat, shared: Arc<Shared>) -> Result<Self, AudioError> {
        let ch = if f.channels == 1 { opus::Channels::Mono } else { opus::Channels::Stereo };
        let dec = opus::Decoder::new(f.rate, ch).map_err(|e| AudioError::Opus(e.to_string()))?;
        let empty = Packet { index: 0, len: 0, data: [0; MAX_PACKET] };
        let frame_ms = f.frame_ms();
        let frame_samples = f.frame_size as usize * f.channels as usize;
        let p = Playout {
            rx,
            dec,
            channels: f.channels as usize,
            frame_size: f.frame_size as usize,
            frame_ms,
            slots: vec![empty; WINDOW].into_boxed_slice(),
            present: [false; WINDOW],
            head: None,
            newest: 0,
            pcm: vec![0.0; frame_samples].into_boxed_slice(),
            pcm_pos: 0,
            pcm_len: 0,
            prefilling: true,
            edges: Edges::new(f.channels as usize),
            started: false,
            late_run: 0,
            need: 0,
            burst: 0,
            burst_prev: 0,
            burst_window: 0,
            burst_window_len: (BURST_WINDOW_MS / 1000.0 * f.rate as f32) as usize * f.channels as usize,
            quiet: 0,
            gap: 0,
            gap_prev: 0,
            gap_window: 0,
            gap_window_len: (GAP_WINDOW_MS / 1000.0 * f.rate as f32) as usize * f.channels as usize,
            target: MIN_TARGET,
            clean_frames: 0,
            relax_after: (RELAX_AFTER_MS / frame_ms).ceil() as usize,
            gain: shared.gain(),
            fade: vec![0.0; frame_samples].into_boxed_slice(),
            low: usize::MAX,
            window: 0,
            window_len: (TRIM_WINDOW_MS / frame_ms) as usize * frame_samples,
            trim: false,
            resampler: Some(Resampler::new(f.channels as usize)),
            drift: Controller::new(f.rate as f64),
            samples_per_s: f.rate as f64 * f.channels as f64,
            shared,
        };
        p.publish();
        Ok(p)
    }

    /// Frames from the playout cursor to the newest buffered frame, gaps included.
    fn span(&self) -> usize {
        match self.head {
            Some(h) if !seq_lt(self.newest, h) => self.newest.wrapping_sub(h) as usize + 1,
            _ => 0,
        }
    }

    /// Inserts every packet waiting in the ring. True if there was any.
    fn drain(&mut self) -> bool {
        let mut any = false;
        while let Ok(p) = self.rx.pop() {
            self.insert(p);
            any = true;
        }
        any
    }

    fn insert(&mut self, p: Packet) {
        let i = p.index;
        match self.head {
            None => {
                self.head = Some(i);
                self.newest = i;
            }
            Some(h) if seq_lt(i, h) => {
                if !self.started && self.newest.wrapping_sub(i) < WINDOW as u16 {
                    // Nothing played yet: an earlier frame extends the buffer backwards.
                    self.head = Some(i);
                } else if self.late_run < WINDOW {
                    self.late_run += 1;
                    self.shared.late_dropped.fetch_add(1, Relaxed);
                    return;
                } else {
                    // A window's worth of "late" packets in a row means the index jumped
                    // (sender reset, or one stray far-ahead index): resync on this one.
                    self.present = [false; WINDOW];
                    self.head = Some(i);
                    self.newest = i;
                    self.started = false;
                    self.prefilling = true;
                    self.pcm_pos = self.pcm_len;
                    // The old queue's level says nothing about the new one.
                    self.drift.hold();
                }
            }
            Some(h) => {
                if i.wrapping_sub(h) as usize >= WINDOW {
                    // Far ahead: drop what's in the way so `i` fits in the window.
                    self.skip_to(i.wrapping_sub(WINDOW as u16 - 1));
                }
                if seq_lt(self.newest, i) {
                    self.newest = i;
                }
            }
        }
        self.late_run = 0;
        let s = i as usize % WINDOW;
        self.slots[s] = p;
        self.present[s] = true;
    }

    /// Advances the cursor to `to`. Buffered frames passed over count as overflow drops.
    fn skip_to(&mut self, to: u16) {
        let Some(h) = self.head else { return };
        if !seq_lt(h, to) {
            return;
        }
        let mut dropped = 0;
        if to.wrapping_sub(h) as usize >= WINDOW {
            // Everything buffered is behind `to`: no need to walk every index.
            dropped = self.present.iter().filter(|&&p| p).count() as u64;
            self.present = [false; WINDOW];
        } else {
            let mut k = h;
            while seq_lt(k, to) {
                let s = k as usize % WINDOW;
                if self.present[s] && self.slots[s].index == k {
                    self.present[s] = false;
                    dropped += 1;
                }
                k = k.wrapping_add(1);
            }
        }
        self.head = Some(to);
        if seq_lt(self.newest, to) {
            self.newest = to.wrapping_sub(1);
        }
        self.shared.overflow_dropped.fetch_add(dropped, Relaxed);
    }

    /// Fills `out` (interleaved, `channels` per frame, at the stream rate) as one device callback.
    #[cfg(test)]
    pub fn render(&mut self, out: &mut [f32]) {
        self.begin(out.len());
        self.render_chunk(out);
    }

    /// Starts a device callback that will take `total` stream samples, possibly over several
    /// [`Self::render_chunk`] calls. Packets can't arrive mid-callback, so the prefill threshold
    /// and the overflow trim must see the whole callback's need, not one chunk's.
    pub fn begin(&mut self, total: usize) {
        let waiting = self.head.is_none();
        let arrived = self.drain();
        // The wait for the first packet is startup, not a gap in the link.
        if !waiting {
            self.watch_gap(arrived, total);
        }
        // What this callback takes from the queue, at the drift-corrected rate.
        let total = Resampler::source_len(total, self.channels, self.drift.step());
        let left = self.pcm_len - self.pcm_pos;
        self.need = total.saturating_sub(left).div_ceil(self.frame_size * self.channels);
        self.burst_window += total;
        if self.burst_window >= self.burst_window_len {
            self.burst_prev = self.burst;
            self.burst = 0;
            self.burst_window = 0;
        }
        self.burst = self.burst.max(self.need);
        let keep = self.target + self.largest_need();
        // Also while prefilling: a burst at startup shouldn't become standing latency. On a link
        // with long gaps, each gap ends in a burst that size: that's what the target is for, so
        // it stays (the trim takes any surplus off later, without a skip).
        let long_gap = self.long_gap();
        if self.span() > keep + OVERFLOW_SLACK.max(long_gap) {
            // Down to what bridges the next gap, so the skip doesn't set up an underrun.
            self.skip_to(self.newest.wrapping_sub((keep + long_gap) as u16 - 1));
        }
        self.watch_low(total, left);
    }

    /// Records how long packets stopped coming, as the samples played by callbacks that found
    /// nothing new. Measured in device time, so it also covers a device that pulls in bursts.
    fn watch_gap(&mut self, arrived: bool, total: usize) {
        if arrived {
            // An outage longer than the largest target could bridge (a roam, a pause) says
            // nothing about the gaps to plan for, and would hold the slack wide for 10-20 s.
            if self.quiet <= 2 * MAX_GAP_TARGET * self.frame_size * self.channels {
                self.gap = self.gap.max(self.quiet);
            }
            self.quiet = 0;
        } else {
            self.quiet += total;
        }
        self.gap_window += total;
        if self.gap_window >= self.gap_window_len {
            self.gap_prev = self.gap;
            self.gap = 0;
            self.gap_window = 0;
        }
    }

    /// The longest recent arrival gap in whole frames, when it's [`MAX_TARGET`] frames or
    /// longer; 0 for links whose gaps the 40 ms cap already bridges. A gap is measured from one
    /// arrival to the next, so it's the stall plus about one packet period: stalls of about
    /// 30 ms or more count.
    fn long_gap(&self) -> usize {
        let frames = self.gap.max(self.gap_prev) / (self.frame_size * self.channels);
        if frames >= MAX_TARGET { frames.min(MAX_GAP_TARGET - 1) } else { 0 }
    }

    /// How far an underrun may raise the target: [`MAX_TARGET`], or one frame more than a
    /// long recent arrival gap.
    fn max_target(&self) -> usize {
        MAX_TARGET.max(self.long_gap() + 1)
    }

    /// The most frames one recent callback needed, the current one included.
    fn largest_need(&self) -> usize {
        self.burst.max(self.burst_prev)
    }

    /// Tracks the least audio left after a callback; at the end of each window, asks for one
    /// frame to be trimmed if that low point held a frame more than needed, and steers the
    /// drift controller with what remains above `target - 1` frames.
    ///
    /// After a prefill to `target` frames, with packets arriving at the pace they're played, the
    /// low point is about `target - 1` frames left after a callback, and always under `target`,
    /// whatever the callback size. So a low point of `target` frames or more is standing delay
    /// (a stall's burst, or a target that has since dropped), and trimming one frame still
    /// keeps the margin a fresh prefill would have.
    fn watch_low(&mut self, total: usize, left: usize) {
        if self.prefilling {
            // Also drops a trim asked for before an underrun or resync: a fresh prefill has
            // no surplus.
            self.trim = false;
            self.low = usize::MAX;
            self.window = 0;
            return;
        }
        let frame = self.frame_size * self.channels;
        let queued = self.span() * frame + left;
        self.low = self.low.min(queued.saturating_sub(total));
        self.window += total;
        if self.window >= self.window_len {
            self.trim = self.low >= self.target * frame;
            // Set point: the low point a fresh prefill leaves. A trim asked for now will take
            // its frame off the error, so the controller doesn't also chase it.
            let set = (self.target - 1 + self.trim as usize) * frame;
            let error = (self.low as f64 - set as f64) / self.channels as f64;
            // Until the target has held for `relax_after` (after an underrun raised it, or after
            // it relaxed), the surplus is what absorbs the next stall: only let the controller
            // fill, never drain. Draining right after a relax spent that margin under repeated
            // stalls (171 underruns against 43 without drift control, in the 30 ms row of
            // `rough_network_for_ten_minutes`).
            let error = if self.clean_frames < self.relax_after { error.min(0.0) } else { error };
            self.drift.update(error, self.window as f64 / self.samples_per_s);
            self.low = usize::MAX;
            self.window = 0;
        }
    }

    /// Fills `out` as part of the callback opened by [`Self::begin`].
    pub fn render_chunk(&mut self, out: &mut [f32]) {
        // Lent out so `pull` can borrow `self`; moving it doesn't allocate. Put back even if
        // `pull` panics, so one bad callback can't leave every later one without it.
        let mut rs = self.resampler.take().expect("resampler is only lent out inside render_chunk");
        let step = self.drift.step();
        let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| rs.process(out, step, |src| self.pull(src))));
        self.resampler = Some(rs);
        if let Err(panic) = done {
            std::panic::resume_unwind(panic);
        }
        self.apply_gain(out);
        self.publish();
    }

    /// Fills `out` with the decoded stream at its own rate: the source the resampler reads.
    fn pull(&mut self, out: &mut [f32]) {
        // A single giant callback can't hold prefill beyond what the window can buffer.
        let need = self.largest_need().min(WINDOW);
        let mut w = 0;
        while w < out.len() {
            if self.pcm_pos < self.pcm_len {
                let n = (self.pcm_len - self.pcm_pos).min(out.len() - w);
                out[w..w + n].copy_from_slice(&self.pcm[self.pcm_pos..self.pcm_pos + n]);
                self.edges.stream(&mut out[w..w + n]);
                self.pcm_pos += n;
                w += n;
                continue;
            }
            if self.prefilling {
                if self.span() >= self.target.max(need) {
                    self.prefilling = false;
                } else {
                    self.edges.silence(&mut out[w..]);
                    break;
                }
            }
            if !self.next_frame() {
                self.shared.underruns.fetch_add(1, Relaxed);
                self.target = (self.target + 1).min(self.max_target());
                self.clean_frames = 0;
                self.prefilling = true;
                // Prefill and `watch_low` pause the controller; don't leave it pushing on the
                // queue it saw before running dry.
                self.drift.hold();
                self.edges.silence(&mut out[w..]);
                break;
            }
        }
    }

    /// Output frames from the end of the last callback until the next source frame `pull`
    /// hasn't read yet is played, and source frames queued from there on (tests only).
    #[cfg(test)]
    fn queue_frames(&self) -> (f64, f64) {
        let lead = self.resampler.as_ref().unwrap().lead() / self.drift.step();
        let queued = self.span() * self.frame_size + (self.pcm_len - self.pcm_pos) / self.channels;
        (lead, queued as f64)
    }

    /// Frame `i` is buffered.
    fn has(&self, i: u16) -> bool {
        let s = i as usize % WINDOW;
        self.present[s] && self.slots[s].index == i
    }

    /// Decodes frame `i` (or conceals it when it's missing) into `pcm` or `fade`. Returns the
    /// samples written.
    fn decode(&mut self, i: u16, into_fade: bool) -> usize {
        let s = i as usize % WINDOW;
        let n = self.frame_size * self.channels;
        let have = self.has(i);
        let input: &[u8] = if have {
            self.present[s] = false;
            &self.slots[s].data[..self.slots[s].len as usize]
        } else {
            &[]
        };
        let buf = if into_fade { &mut self.fade[..n] } else { &mut self.pcm[..n] };
        match self.dec.decode_float(input, buf, false) {
            Ok(k) => {
                let c = if have { &self.shared.frames_decoded } else { &self.shared.plc_frames };
                c.fetch_add(1, Relaxed);
                (k * self.channels).min(n)
            }
            Err(_) => {
                buf.fill(0.0);
                self.shared.decode_errors.fetch_add(1, Relaxed);
                n
            }
        }
    }

    /// Decodes or conceals the frame at the cursor. False when the buffer is empty.
    fn next_frame(&mut self) -> bool {
        let Some(mut h) = self.head else { return false };
        let have = self.has(h);
        if !have && !seq_lt(h, self.newest) {
            return false;
        }
        // Trim only between two real frames, so the merged frame is all decoded audio.
        if std::mem::take(&mut self.trim) && have && self.has(h.wrapping_add(1)) {
            let a = self.decode(h, true);
            h = h.wrapping_add(1);
            let b = self.decode(h, false);
            // Starts as frame h (continuing what just played), ends as h + 1 (leading into
            // h + 2): no step at either edge.
            let n = a.min(b);
            let frames = (n / self.channels).max(1) as f32;
            for (j, (x, y)) in self.pcm[..n].chunks_mut(self.channels).zip(self.fade.chunks(self.channels)).enumerate() {
                let w = (j as f32 + 0.5) / frames;
                x.iter_mut().zip(y).for_each(|(x, y)| *x = y + (*x - y) * w);
            }
            self.pcm_len = n;
            self.shared.trimmed.fetch_add(1, Relaxed);
        } else {
            self.pcm_len = self.decode(h, false);
        }
        self.pcm_pos = 0;
        self.started = true;
        self.head = Some(h.wrapping_add(1));
        self.shared.frames_played.fetch_add(1, Relaxed);
        self.clean_frames += 1;
        if self.clean_frames >= self.relax_after && self.target > MIN_TARGET {
            self.target -= 1;
            self.clean_frames = 0;
        }
        true
    }

    /// Ramps from the previous gain to the current one across this buffer (no clicks).
    fn apply_gain(&mut self, out: &mut [f32]) {
        let g = self.shared.gain();
        let (g0, ch) = (self.gain, self.channels);
        self.gain = g;
        if g0 == 1.0 && g == 1.0 {
            return;
        }
        let frames = (out.len() / ch).max(1) as f32;
        for (i, frame) in out.chunks_mut(ch).enumerate() {
            let k = g0 + (g - g0) * (i as f32 + 1.0) / frames;
            frame.iter_mut().for_each(|x| *x *= k);
        }
    }

    fn publish(&self) {
        let queued = self.span() as f32 * self.frame_ms
            + (self.pcm_len - self.pcm_pos) as f32 / (self.frame_size * self.channels) as f32 * self.frame_ms;
        self.shared.buffered_ms.store(queued.to_bits(), Relaxed);
        self.shared.target_ms.store((self.target as f32 * self.frame_ms).to_bits(), Relaxed);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::tests::PS5_HEADER;
    use rtrb::{Producer, RingBuffer};

    pub(crate) const FRAME: usize = 480;

    /// A 440 Hz stereo tone, Opus-encoded in 10 ms frames.
    pub(crate) fn tone(frames: usize) -> Vec<Vec<u8>> {
        let mut enc = opus::Encoder::new(48_000, opus::Channels::Stereo, opus::Application::LowDelay).unwrap();
        let mut out = vec![0u8; MAX_PACKET];
        (0..frames)
            .map(|f| {
                let pcm: Vec<f32> = (0..FRAME)
                    .flat_map(|i| {
                        // f64: an f32 phase is visibly rough after a minute.
                        let t = (f * FRAME + i) as f64 / 48_000.0;
                        let v = (0.5 * (t * 440.0 * std::f64::consts::TAU).sin()) as f32;
                        [v, v]
                    })
                    .collect();
                let n = enc.encode_float(&pcm, &mut out).unwrap();
                out[..n].to_vec()
            })
            .collect()
    }

    pub(crate) fn packet(index: u16, data: &[u8]) -> Packet {
        let mut p = Packet { index, len: data.len() as u16, data: [0; MAX_PACKET] };
        p.data[..data.len()].copy_from_slice(data);
        p
    }

    fn setup() -> (Producer<Packet>, Playout, Arc<Shared>) {
        let (tx, rx) = RingBuffer::new(RING_SLOTS);
        let shared = Arc::new(Shared::new());
        let f = AudioFormat::parse(&PS5_HEADER).unwrap();
        (tx, Playout::new(rx, &f, shared.clone()).unwrap(), shared)
    }

    fn render_frames(p: &mut Playout, frames: usize) -> Vec<f32> {
        let mut out = vec![0.0; frames * FRAME * 2];
        p.render(&mut out);
        out
    }

    fn energy(s: &[f32]) -> f32 {
        s.iter().map(|x| x * x).sum::<f32>() / s.len() as f32
    }

    #[test]
    fn waits_for_prefill_then_plays_in_order() {
        let (mut tx, mut p, sh) = setup();
        let pk = tone(10);
        tx.push(packet(100, &pk[0])).unwrap();
        assert_eq!(energy(&render_frames(&mut p, 1)), 0.0, "one frame is below the 2-frame target");
        tx.push(packet(101, &pk[1])).unwrap();
        tx.push(packet(102, &pk[2])).unwrap();
        let out = render_frames(&mut p, 2);
        assert!(energy(&out[FRAME..]) > 0.01, "tone plays once prefilled");
        let s = sh.snapshot();
        assert_eq!((s.frames_decoded, s.frames_played, s.plc_frames, s.underruns), (2, 2, 0, 0));
        assert_eq!(s.buffered_ms, 10.0);
        assert_eq!(s.target_ms, 20.0);
    }

    #[test]
    fn late_fec_copy_fills_its_slot_before_plc() {
        let (mut tx, mut p, sh) = setup();
        let pk = tone(6);
        // Frame 1 is lost; its FEC copy arrives after frame 2.
        for (i, j) in [(0u16, 0usize), (2, 2), (1, 1), (3, 3)] {
            tx.push(packet(i, &pk[j])).unwrap();
        }
        render_frames(&mut p, 4);
        let s = sh.snapshot();
        assert_eq!((s.frames_decoded, s.plc_frames, s.late_dropped), (4, 0, 0));
    }

    #[test]
    fn gap_with_newer_frame_is_concealed() {
        let (mut tx, mut p, sh) = setup();
        let pk = tone(6);
        for i in [0u16, 1, 3, 4] {
            tx.push(packet(i, &pk[i as usize])).unwrap();
        }
        let out = render_frames(&mut p, 5);
        let s = sh.snapshot();
        assert_eq!((s.frames_decoded, s.plc_frames, s.underruns), (4, 1, 0));
        assert!(energy(&out[2 * FRAME * 2..3 * FRAME * 2]) > 0.001, "PLC continues the tone");
        // The concealed frame's packet turning up afterwards is late.
        tx.push(packet(2, &pk[2])).unwrap();
        render_frames(&mut p, 0);
        assert_eq!(sh.snapshot().late_dropped, 1);
    }

    #[test]
    fn underrun_raises_target_and_reprefills() {
        let (mut tx, mut p, sh) = setup();
        let pk = tone(20);
        tx.push(packet(0, &pk[0])).unwrap();
        tx.push(packet(1, &pk[1])).unwrap();
        for _ in 0..3 { render_frames(&mut p, 1); }
        let s = sh.snapshot();
        assert_eq!((s.frames_played, s.underruns), (2, 1));
        assert_eq!(s.target_ms, 30.0);
        // Two more frames are not enough for the new 3-frame target.
        tx.push(packet(2, &pk[2])).unwrap();
        tx.push(packet(3, &pk[3])).unwrap();
        render_frames(&mut p, 1);
        assert_eq!(sh.snapshot().frames_played, 2);
        tx.push(packet(4, &pk[4])).unwrap();
        render_frames(&mut p, 1);
        assert_eq!(sh.snapshot().frames_played, 3);
    }

    #[test]
    fn target_caps_and_relaxes() {
        let (mut tx, mut p, sh) = setup();
        let pk = tone(4);
        let mut i = 0u16;
        for _ in 0..5 {
            // Exactly target frames, then render one more: an underrun every round.
            let t = (sh.snapshot().target_ms / 10.0) as usize;
            for _ in 0..t {
                tx.push(packet(i, &pk[i as usize % 4])).unwrap();
                i += 1;
            }
            for _ in 0..t + 1 { render_frames(&mut p, 1); }
            // These starved renders aren't a long arrival gap on the link: forget them, so the
            // cap stays at MAX_TARGET (long gaps are tested in `long_arrival_gaps_are_bridged`).
            (p.gap, p.gap_prev, p.quiet) = (0, 0, 0);
        }
        let s = sh.snapshot();
        assert_eq!(s.underruns, 5);
        assert_eq!(s.target_ms, MAX_TARGET as f32 * 10.0, "capped at 40 ms");
        // 10 s of clean playback lowers it by one frame.
        p.clean_frames = p.relax_after - 1;
        for _ in 0..MAX_TARGET {
            tx.push(packet(i, &pk[i as usize % 4])).unwrap();
            i += 1;
        }
        render_frames(&mut p, 1);
        assert_eq!(sh.snapshot().target_ms, (MAX_TARGET - 1) as f32 * 10.0);
    }

    #[test]
    fn overflow_drops_oldest_down_to_target() {
        let (mut tx, mut p, sh) = setup();
        let pk = tone(12);
        tx.push(packet(0, &pk[0])).unwrap();
        tx.push(packet(1, &pk[1])).unwrap();
        render_frames(&mut p, 1);
        for i in 2..12u16 {
            tx.push(packet(i, &pk[i as usize])).unwrap();
        }
        render_frames(&mut p, 1);
        let s = sh.snapshot();
        // Cursor at 1 with 1..=11 queued: span 11 > target 2 + need 1 + slack 2, so it keeps
        // target + need = 3 frames (9..=11), dropping 1..=8, and plays 9.
        assert_eq!(s.overflow_dropped, 8);
        assert_eq!(s.frames_played, 2);
        assert!(s.buffered_ms <= 20.0, "buffered {}", s.buffered_ms);
    }

    #[test]
    fn earlier_frame_before_start_extends_backwards() {
        let (mut tx, mut p, sh) = setup();
        let pk = tone(4);
        tx.push(packet(11, &pk[1])).unwrap();
        tx.push(packet(10, &pk[0])).unwrap();
        render_frames(&mut p, 2);
        let s = sh.snapshot();
        assert_eq!((s.frames_decoded, s.late_dropped, s.plc_frames), (2, 0, 0));
    }

    #[test]
    fn far_ahead_index_skips_in_one_step() {
        let (mut tx, mut p, sh) = setup();
        let pk = tone(4);
        tx.push(packet(0, &pk[0])).unwrap();
        tx.push(packet(1, &pk[1])).unwrap();
        render_frames(&mut p, 1);
        // 30 000 ahead: the cursor jumps instead of walking 30 000 indices.
        tx.push(packet(30_000, &pk[2])).unwrap();
        tx.push(packet(30_001, &pk[3])).unwrap();
        render_frames(&mut p, 0);
        assert_eq!(sh.snapshot().overflow_dropped, 1, "only frame 1 was buffered and lost");
        // Then the trim keeps target + the largest recent need (the first callback's frame)
        // from the newest.
        assert_eq!(p.head, Some(29_999));
    }

    #[test]
    fn resyncs_after_index_reset() {
        let (mut tx, mut p, sh) = setup();
        let pk = tone(4);
        for i in 5000..5006u16 {
            tx.push(packet(i, &pk[0])).unwrap();
            render_frames(&mut p, 1);
        }
        // The sender restarts its index at 0: a window of late drops, then playback resumes.
        let mut played_before = sh.snapshot().frames_played;
        for j in 0..(WINDOW as u16 + 4) {
            tx.push(packet(j, &pk[1])).unwrap();
            render_frames(&mut p, 1);
        }
        let s = sh.snapshot();
        assert_eq!(s.late_dropped, WINDOW as u64);
        assert!(s.frames_played > played_before, "playing again after resync: {s}");
        played_before = s.frames_played;
        tx.push(packet(WINDOW as u16 + 4, &pk[2])).unwrap();
        render_frames(&mut p, 1);
        assert_eq!(sh.snapshot().frames_played, played_before + 1);
    }

    #[test]
    fn index_wraps() {
        let (mut tx, mut p, sh) = setup();
        let pk = tone(6);
        for (k, i) in [65534u16, 65535, 0, 1, 2].into_iter().enumerate() {
            tx.push(packet(i, &pk[k])).unwrap();
        }
        render_frames(&mut p, 5);
        let s = sh.snapshot();
        assert_eq!((s.frames_decoded, s.plc_frames, s.late_dropped, s.underruns), (5, 0, 0, 0));
    }

    #[test]
    fn mute_ramps_to_silence() {
        let (mut tx, mut p, sh) = setup();
        let pk = tone(6);
        for i in 0..6u16 {
            tx.push(packet(i, &pk[i as usize])).unwrap();
        }
        render_frames(&mut p, 2);
        sh.muted.store(true, Relaxed);
        let ramp = render_frames(&mut p, 1);
        assert!(energy(&ramp[..FRAME]) > 0.0, "fades instead of cutting");
        assert_eq!(*ramp.last().unwrap(), 0.0);
        assert_eq!(energy(&render_frames(&mut p, 1)), 0.0);
    }

    /// One run of [`simulate`].
    struct Run {
        /// (device time, delay) per packet: when its first sample will be played (at the queue's
        /// state on arrival) minus its nominal arrival, ms.
        delay: Vec<(f64, f64)>,
        /// Rendered samples, 5 ms callbacks back to back.
        out: Vec<f32>,
        stats: crate::AudioStats,
        /// Allocations inside `render`, over the whole run.
        allocs: u64,
        /// The most [`Playout::long_gap`] reported after any callback.
        long_gap: usize,
        /// Least and greatest playback step seen.
        steps: (f64, f64),
    }

    impl Run {
        fn ppm_range(&self) -> String {
            format!("[{:+.0}, {:+.0}] ppm", (self.steps.0 - 1.0) * 1e6, (self.steps.1 - 1.0) * 1e6)
        }
    }

    impl Run {
        fn delays(&self, from_s: f64, to_s: f64) -> Vec<f64> {
            self.delay.iter().filter(|(t, _)| *t >= from_s * 1e3 && *t < to_s * 1e3).map(|x| x.1).collect()
        }

        fn mean_delay(&self, from_s: f64, to_s: f64) -> f64 {
            let d = self.delays(from_s, to_s);
            d.iter().sum::<f64>() / d.len() as f64
        }

        fn max_delay(&self, from_s: f64, to_s: f64) -> f64 {
            self.delays(from_s, to_s).into_iter().fold(f64::MIN, f64::max)
        }

        /// Largest step between consecutive samples of one channel in `[from_s, to_s)`: a click
        /// shows up as a jump far above the tone's own slope.
        fn max_step(&self, from_s: f64, to_s: f64) -> f32 {
            let at = |s: f64| (s * 48_000.0) as usize * 2;
            let o = &self.out[at(from_s)..at(to_s).min(self.out.len())];
            o.windows(3).map(|w| (w[2] - w[0]).abs()).fold(0.0, f32::max)
        }
    }

    /// When each packet reaches the receiver, in device-clock ms, and whether it's lost. One
    /// 10 ms packet per 10 ms of console time; the console's clock runs `ppm` fast (negative:
    /// slow) against the device's.
    struct Net {
        arrivals: Vec<(f64, bool)>,
        /// Console frame period in device ms.
        period: f64,
    }

    impl Net {
        fn period(ppm: f64) -> f64 {
            10.0 / (1.0 + ppm * 1e-6)
        }

        /// On time, except packets due during `[5 s, 5 s + hold_ms)`: held, and all arrive at
        /// `5 s + hold_ms` (one network stall).
        fn one_stall(secs: f64, ppm: f64, hold_ms: f64) -> Net {
            let period = Net::period(ppm);
            let arrivals = (0..(secs * 100.0 * 1.001) as usize + 10)
                .map(|k| {
                    let due = k as f64 * period;
                    (if (5000.0..5000.0 + hold_ms).contains(&due) { 5000.0 + hold_ms } else { due }, false)
                })
                .collect();
            Net { arrivals, period }
        }

        /// Seeded rough link: each packet is up to `jitter_ms` late (uniform); with probability
        /// `stall_p` a stall starts at a packet and holds everything due in the next `hold_ms`;
        /// each packet is lost with probability `loss`. Packets stay in order.
        fn rough(secs: f64, ppm: f64, jitter_ms: f64, stall_p: f64, hold_ms: f64, loss: f64, seed: u64) -> Net {
            let period = Net::period(ppm);
            let mut state = seed;
            let mut uniform = move || {
                state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                (state >> 11) as f64 / (1u64 << 53) as f64
            };
            let (mut held_until, mut last) = (0.0f64, 0.0f64);
            let arrivals = (0..(secs * 100.0 * 1.001) as usize + 10)
                .map(|k| {
                    let due = k as f64 * period;
                    if uniform() < stall_p {
                        held_until = due + hold_ms;
                    }
                    last = (due + uniform() * jitter_ms).max(held_until).max(last);
                    (last, uniform() < loss)
                })
                .collect();
            Net { arrivals, period }
        }
    }

    /// [`run`] on [`Net::one_stall`], drift control on.
    fn simulate(secs: f64, ppm: f64, hold_ms: f64) -> Run {
        run(secs, &Net::one_stall(secs, ppm, hold_ms), true)
    }

    /// Plays `net` through 5 ms callbacks for `secs` of device time.
    fn run(secs: f64, net: &Net, drift: bool) -> Run {
        let (mut tx, mut p, sh) = setup();
        if !drift {
            p.drift.disable();
        }
        // Runs over 100 s loop the tone; the loop point steps a little (Opus encoder state), so
        // click checks (and the recorded output) stay in shorter runs.
        let record = secs <= 100.0;
        let pk = tone(((secs * 100.0) as usize + 1).min(10_000));
        let period = net.period;
        let (mut k, mut t) = (0usize, 12.0);
        let mut run = Run { delay: Vec::new(), out: Vec::new(), stats: sh.snapshot(), allocs: 0, steps: (1.0, 1.0), long_gap: 0 };
        let mut buf = vec![0.0; 240 * 2];
        while t < secs * 1e3 {
            let first = k;
            while net.arrivals[k].0 <= t {
                if !net.arrivals[k].1 {
                    tx.push(packet(k as u16, &pk[k % pk.len()])).unwrap();
                }
                k += 1;
            }
            let step = p.drift.step();
            run.steps = (run.steps.0.min(step), run.steps.1.max(step));
            run.allocs += crate::alloc_count::counted(|| p.render(&mut buf));
            run.long_gap = run.long_gap.max(p.long_gap());
            if !p.prefilling {
                // Packet j sits (k - 1 - j) frames before the end of the queue. Its first sample
                // plays once the callback (5 ms from t), the resampler's lead and the queue in
                // front of it have played.
                let (lead, queued) = p.queue_frames();
                for j in (first..k).filter(|&j| !net.arrivals[j].1) {
                    let ahead = queued - ((k - j) * FRAME) as f64;
                    if ahead >= 0.0 {
                        let play = t + 5.0 + (lead + ahead / p.drift.step()) / 48.0;
                        run.delay.push((t, play - j as f64 * period));
                    }
                }
            }
            if record {
                run.out.extend_from_slice(&buf);
            }
            t += 5.0;
        }
        run.stats = sh.snapshot();
        run
    }

    #[test]
    fn stall_leaves_no_standing_delay() {
        for hold in [25.0, 35.0, 55.0] {
            // Stall at 5 s, target relaxes at 15 s, drift control may drain from 25 s on.
            let r = simulate(50.0, 0.0, hold);
            let (before, after) = (r.mean_delay(3.0, 5.0), r.mean_delay(45.0, 50.0));
            println!("hold {hold} ms: delay {before:.1} ms before, {after:.1} ms 40 s after; {}", r.stats);
            assert!(after < before + 1.0, "hold {hold}: {after:.1} ms standing vs {before:.1} ms before");
            assert_eq!(r.stats.underruns, 1, "hold {hold}: only the stall itself underruns");
        }
    }

    #[test]
    fn trim_has_no_click() {
        let r = simulate(35.0, 0.0, 35.0);
        assert!(r.stats.trimmed > 0, "{}", r.stats);
        // Clean playback before the stall sets the bar; after the restart from silence at ~5 s,
        // every trim lands in [6 s, 35 s).
        let (clean, trimmed) = (r.max_step(1.0, 5.0), r.max_step(6.0, 35.0));
        println!("max step: clean {clean:.4}, with trims {trimmed:.4}");
        assert!(trimmed < clean * 1.5, "click: step {trimmed:.4} vs {clean:.4} in clean playback");
        assert_eq!(r.allocs, 0, "the trim path allocates");
    }

    #[test]
    fn underrun_has_no_click() {
        for hold in [25.0, 35.0, 55.0] {
            let r = simulate(6.0, 0.0, hold);
            assert_eq!(r.stats.underruns, 1, "hold {hold}: {}", r.stats);
            let (clean, gap) = (r.max_step(1.0, 5.0), r.max_step(5.0, 5.2));
            println!("hold {hold} ms: max step clean {clean:.4}, around the gap {gap:.4}");
            assert!(gap < clean * 1.5, "hold {hold}: click, step {gap:.4} vs {clean:.4} in clean playback");
            assert_eq!(r.allocs, 0, "the ramps allocate");
        }
    }

    /// The worst places to break off and come back: a constant level, in uneven pieces, with
    /// the stream returning before the ramp out has ended.
    #[test]
    fn ramps_have_no_step_wherever_the_stream_breaks() {
        for gap in [1, 40, RAMP - 1, RAMP, 3 * RAMP] {
            let mut e = Edges::new(2);
            let mut out = vec![0.0f32; 2 * (1000 + gap)];
            out[..2 * 500].fill(0.8);
            out[2 * (500 + gap)..].fill(0.8);
            e.stream(&mut out[..2 * 500]);
            for piece in out[2 * 500..2 * (500 + gap)].chunks_mut(2 * 7) {
                e.silence(piece);
            }
            e.stream(&mut out[2 * (500 + gap)..]);
            let step = out.windows(3).map(|w| (w[2] - w[0]).abs()).fold(0.0, f32::max);
            assert!(step < 0.8 * 2.5 / RAMP as f32, "gap {gap}: step {step}");
            assert_eq!(out[2 * 499], 0.8);
            assert_eq!(*out.last().unwrap(), 0.8);
        }
    }

    /// Delay the fix for standing delay reached with a 50 ppm fast console and no drift
    /// compensation (1 h simulation): the bar drift compensation must not be worse than.
    const TRIMMED_MEAN_MS: f64 = 15.3;
    const TRIMMED_MAX_MS: f64 = 20.1;

    fn assert_tracks_drift(r: &Run, ppm: f64, from_s: f64, to_s: f64) {
        let (mean, max) = (r.mean_delay(from_s, to_s), r.max_delay(from_s, to_s));
        println!("{ppm:+} ppm, {from_s}-{to_s} s: delay mean {mean:.2} max {max:.2} ms; {}", r.stats);
        assert_eq!((r.stats.underruns, r.stats.overflow_dropped), (0, 0), "{ppm:+} ppm: {}", r.stats);
        assert!(mean <= TRIMMED_MEAN_MS && max <= TRIMMED_MAX_MS, "{ppm:+} ppm: mean {mean:.2} max {max:.2} ms");
    }

    #[test]
    fn follows_clock_drift() {
        let clean = simulate(5.0, 0.0, 0.0).max_step(1.0, 5.0);
        // Six times the drift a console clock is likely to have, so a short run shows it: with
        // no compensation, a 10 ms margin lasts 33 s at 300 ppm.
        for ppm in [300.0, -300.0] {
            let r = simulate(90.0, ppm, 0.0);
            assert_tracks_drift(&r, ppm, 30.0, 90.0);
            let step = r.max_step(1.0, 90.0);
            assert!(step < clean * 1.5, "{ppm:+} ppm: step {step:.4} vs {clean:.4} clean");
            assert_eq!(r.allocs, 0);
        }
    }

    /// `cargo test --release -p rp-audio -- --ignored`: an hour at 50 ppm either way.
    #[test]
    #[ignore = "slow: one simulated hour per direction"]
    fn follows_clock_drift_for_an_hour() {
        for ppm in [50.0, -50.0] {
            let r = simulate(3600.0, ppm, 0.0);
            for m in (0..60).step_by(5) {
                assert_tracks_drift(&r, ppm, (m * 60).max(1) as f64, ((m + 5) * 60) as f64);
            }
        }
    }

    /// Underruns on `net` with drift control on and off.
    fn underruns_on_off(secs: f64, net: &Net) -> (Run, Run) {
        let (on, off) = (run(secs, net, true), run(secs, net, false));
        println!(
            "  on: under {} trim {} delay {:.2} ms step {} | off: under {} trim {} delay {:.2} ms",
            on.stats.underruns,
            on.stats.trimmed,
            on.mean_delay(20.0, secs),
            on.ppm_range(),
            off.stats.underruns,
            off.stats.trimmed,
            off.mean_delay(20.0, secs),
        );
        (on, off)
    }

    /// A stall about every 2 s on a jittery link. After each underrun the queue refills to the
    /// raised target; that surplus is what absorbs the next stall, so drift control must not
    /// drain it.
    #[test]
    fn drift_control_keeps_margin_for_repeated_stalls() {
        let net = Net::rough(60.0, 0.0, 2.0, 0.005, 30.0, 0.0, 42);
        println!("0 ppm, 2 ms jitter, 30 ms stalls, 60 s:");
        let (on, off) = underruns_on_off(60.0, &net);
        assert!(on.stats.underruns <= off.stats.underruns, "{} underruns with drift control, {} without", on.stats.underruns, off.stats.underruns);
    }

    /// A phone on Wi-Fi: packets stopped for 55-67 ms several times a second. Once the link has
    /// shown a gap that long, the burst that ends each one is kept rather than dropped, so the
    /// queue bridges the next gap: one underrun to learn it, no skips, and a delay just over the
    /// gap.
    #[test]
    fn long_arrival_gaps_are_bridged() {
        let net = Net::rough(60.0, 0.0, 2.0, 0.04, 65.0, 0.0, 7);
        let r = run(60.0, &net, true);
        let delay = r.mean_delay(20.0, 60.0);
        println!("65 ms stalls, 4/s: {}; delay {delay:.1} ms", r.stats);
        assert!(r.stats.underruns <= 2, "{}", r.stats);
        assert_eq!(r.stats.overflow_dropped, 0, "{}", r.stats);
        assert!(delay < 90.0, "delay {delay:.1} ms");
    }

    /// Stalls under about 30 ms never count as a long gap, so the cap, the overflow slack and
    /// the delay stay what they were before gaps were measured.
    #[test]
    fn stalls_under_30_ms_leave_the_cap_alone() {
        for hold in [22.0, 28.0] {
            let net = Net::rough(60.0, 0.0, 2.0, 0.02, hold, 0.0, 42);
            let r = run(60.0, &net, true);
            println!("{hold} ms stalls, 2/s: {}; delay {:.1} ms", r.stats, r.mean_delay(20.0, 60.0));
            assert_eq!(r.long_gap, 0, "hold {hold}: {}", r.stats);
        }
    }

    /// `cargo test --release -p rp-audio -- --ignored`: ten minutes per row.
    #[test]
    #[ignore = "slow: ten simulated minutes per row"]
    fn rough_network_for_ten_minutes() {
        for hold in [22.0, 30.0, 38.0] {
            println!("0 ppm, 2 ms jitter, {hold} ms stalls (p 0.005), 600 s:");
            let (on, off) = underruns_on_off(600.0, &Net::rough(600.0, 0.0, 2.0, 0.005, hold, 0.0, 42));
            assert!(on.stats.underruns <= off.stats.underruns);
        }
        // Loss and jitter only: reported, not asserted (the lib.rs latency note quotes these).
        for (ppm, loss) in [(50.0, 0.01), (-50.0, 0.01), (50.0, 0.05), (-50.0, 0.05), (0.0, 0.05)] {
            println!("{ppm:+} ppm, 2 ms jitter, loss {loss}, 600 s:");
            underruns_on_off(600.0, &Net::rough(600.0, ppm, 2.0, 0.0, 0.0, loss, 42));
        }
    }

    /// After an underrun or a resync the queue the controller last measured is gone: the
    /// playback step must fall back to the drift estimate, not keep the proportional push.
    #[test]
    fn underrun_and_resync_drop_the_proportional_push() {
        let pushed = |p: &mut Playout| {
            p.drift.update(2_000.0, 2.0);
            assert!(p.drift.step() > 1.0 + 400e-6, "pushed to {}", p.drift.step());
        };
        // Underrun: two frames, then render past them.
        let (mut tx, mut p, sh) = setup();
        let pk = tone(4);
        tx.push(packet(0, &pk[0])).unwrap();
        tx.push(packet(1, &pk[1])).unwrap();
        render_frames(&mut p, 1);
        pushed(&mut p);
        render_frames(&mut p, 2);
        assert_eq!(sh.snapshot().underruns, 1);
        assert!(p.drift.step() - 1.0 < 50e-6, "after underrun: {:+.0} ppm", (p.drift.step() - 1.0) * 1e6);
        // Resync: the sender's index jumps back by more than the window.
        let (mut tx, mut p, _) = setup();
        for i in 5000..5004u16 {
            tx.push(packet(i, &pk[0])).unwrap();
            render_frames(&mut p, 1);
        }
        pushed(&mut p);
        for j in 0..=WINDOW as u16 {
            tx.push(packet(j, &pk[1])).unwrap();
        }
        render_frames(&mut p, 0);
        assert!(p.prefilling, "resynced");
        assert!(p.drift.step() - 1.0 < 50e-6, "after resync: {:+.0} ppm", (p.drift.step() - 1.0) * 1e6);
    }

    #[test]
    fn render_does_not_allocate() {
        let (mut tx, mut p, _) = setup();
        let pk = tone(40);
        let mut out = vec![0.0; FRAME * 2];
        for i in 0..4u16 {
            tx.push(packet(i, &pk[i as usize])).unwrap();
        }
        p.render(&mut out); // warm-up
        let mut allocs = 0;
        for i in 4..40u16 {
            if i % 7 != 0 {
                // Every 7th frame is lost, so the PLC path runs too.
                tx.push(packet(i, &pk[i as usize])).unwrap();
            }
            allocs += crate::alloc_count::counted(|| p.render(&mut out));
        }
        assert_eq!(allocs, 0);
        assert!(p.shared.snapshot().plc_frames > 0);
    }
}
