//! Generated frames ("Smoother motion"): one made-up frame is shown between each pair of
//! decoded ones, so a game at 30 is presented at 60. Off unless the sink's owner asks
//! ([`super::McSink::set_frame_generation`]) or `RP_MEDIA_FRAMEGEN=1` does; with it off, none of
//! this runs and the decoder renders into the window itself, as in [`super`].
//!
//! Android has no frame interpolation of its own, and the decoder gives out no motion vectors,
//! so the picture in between is made here, on the GPU ([`crate::motion`] says how). For that
//! the decoder renders into an `AImageReader` instead of the window; each of its images is a
//! GPU buffer, sampled as an external texture (the driver turns YUV into RGB), and everything
//! shown is drawn with OpenGL ES into the window. No frame is copied through memory; the
//! detector reads back a sixteenth of the luma.
//!
//! When frames are generated, and when each is shown, is decided by the same [`Pacer`] and
//! [`Detector`] as on Apple (`apple::framegen` describes the reasoning): only while the game
//! renders 30 pictures a second, with the repeat of each picture left out and its place given
//! to the picture made between two new ones; not across a cut, not in front of a picture that
//! stands still; rested when making one takes longer than the time between two pictures.
//! `RP_MEDIA_FRAMEGEN=always` generates whatever the rate, for measuring.
//!
//! Differences from Apple:
//!
//! - While nothing is generated (a game at 60) frames still go through OpenGL: one draw of the
//!   frame as it is, shown at once. The decoder cannot be pointed back at the window while the
//!   stream runs, because a window takes one producer and this context is it.
//! - One thread does everything, where Apple has one to make frames and one to show them: an
//!   OpenGL context belongs to a thread. A generated frame is drawn straight into the window's
//!   back buffer and handed over shortly before its slot; the real frame behind it is drawn
//!   and handed over shortly before its own. Both also carry their slot as the presentation
//!   time, which a compositor may or may not go by.
//! - What stands still is kept by the full-size pass itself (see [`crate::motion::keep`]),
//!   from quarter-size luma. Small still things over a moving background (thin HUD text) are
//!   not told apart, where Apple's `hud` pass does that at full size.
//!
//! HDR, 10-bit and anything larger than 1920x1080 are left to the decoder and the window, as
//! with generated frames off.
//!
//! - The pacer runs with [`Pacer::fill_only`]: a repeat is left out only when a generated frame
//!   is expected in its slot, and a repeat, cut or still picture is shown at once instead of
//!   behind a frame still waiting for its slot.
//!
//! First run on a device: an NVIDIA SHIELD TV, 2026-12-03. Nothing was made, every picture
//! held as a cut or a still, and repeats were left out with nothing in their place. Every 300
//! frames logcat (tag `rp-media`) gets the progress line and a "framegen not made" line that
//! counts why, with what the detector measured for cuts and stills.

use std::ffi::{CString, c_char, c_int};
use std::rc::Rc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use ndk::hardware_buffer::HardwareBufferUsage;
use ndk::media::image_reader::{AcquireResult, Image, ImageFormat, ImageReader};
use ndk::media::media_codec::{DequeuedOutputBufferInfoResult, MediaCodec};
use ndk::native_window::NativeWindow;

use super::gl::{Gl, Held};
use super::{FLAG_END_OF_STREAM, OUTPUT_WAIT, Shared, monotonic_ns};
use crate::dedup::Detector;
use crate::pace::{Arrival, GENERATED_LATE, NotMade, Pacer, Turn};
use crate::counters::SinkCounters;
use crate::{ColorSpace, VideoFormat};

const ENV: &str = "RP_MEDIA_FRAMEGEN";

/// Images the reader lends out at once. This thread holds four at most (the earlier picture,
/// the one waiting for its slot, and two while the newest of those that arrived is picked);
/// the rest is room for the decoder to render into while they are held.
const MAX_IMAGES: i32 = 6;

/// How long before its slot a generated frame is handed to the compositor, in seconds: it is
/// drawn already.
const GENERATED_EARLY: f64 = 0.001;
/// And a real frame, which has to be drawn first.
const REAL_EARLY: f64 = 0.003;

/// The longest the thread sleeps without looking at the stop flag.
const POLL: Duration = Duration::from_millis(50);

/// Real frames between two lines of the progress report.
const REPORT_EVERY: u32 = 300;

#[link(name = "log")]
unsafe extern "C" {
    /// `<android/log.h>`.
    fn __android_log_write(priority: c_int, tag: *const c_char, text: *const c_char) -> c_int;
}

/// A line in logcat under the tag `rp-media`.
pub(super) fn log(line: &str) {
    const INFO: c_int = 4;
    if let Ok(text) = CString::new(line) {
        // SAFETY: two NUL-terminated strings, read during the call only.
        unsafe { __android_log_write(INFO, c"rp-media".as_ptr(), text.as_ptr()) };
    }
}

/// Whether generated frames are asked for, and at any rate (`Some(true)`) or only for a game
/// at 30. `asked` is the sink owner's wish. `RP_MEDIA_FRAMEGEN`, or in an app the
/// `debug.rp.framegen` property, overrides it for measuring: `1` (on), `always`, or `off`.
pub(super) fn mode(asked: bool) -> Option<bool> {
    match super::setting(ENV, c"debug.rp.framegen").as_deref() {
        Some("off") => None,
        Some("always") => Some(true),
        Some("1") => Some(false),
        _ => asked.then_some(false),
    }
}

/// A picture can be made between frames of this stream: 8-bit SDR, 1920x1080 at most. The
/// passes work in 8-bit RGB, and are sized for no more than that.
pub(super) fn fits(format: &VideoFormat) -> bool {
    format.bit_depth == 8 && format.color == ColorSpace::Sdr709 && format.width <= 1920 && format.height <= 1080
}

/// Wakes the thread when the decoder has rendered a frame.
#[derive(Default)]
struct Signal {
    arrived: Mutex<bool>,
    wake: Condvar,
}

impl Signal {
    fn raise(&self) {
        *self.arrived.lock().unwrap_or_else(|p| p.into_inner()) = true;
        self.wake.notify_one();
    }

    /// Returns when a frame has arrived since the last call, or after `longest`.
    fn wait(&self, longest: Duration) {
        let mut arrived = self.arrived.lock().unwrap_or_else(|p| p.into_inner());
        if !*arrived {
            arrived = self.wake.wait_timeout(arrived, longest).unwrap_or_else(|p| p.into_inner()).0;
        }
        *arrived = false;
    }
}

/// The reader the decoder renders into.
struct Reader(ImageReader);
// SAFETY: `AImageReader` takes calls from any thread (AOSP `NdkImageReader.cpp` guards its
// state with a mutex); the listener it holds is `Send`. Images are acquired on one thread only.
unsafe impl Send for Reader {}
// SAFETY: as above.
unsafe impl Sync for Reader {}

/// The reader and the thread that draws its images into the window. Owned by a
/// [`super::Session`], which stops it once the decoder's output thread has ended and deletes
/// it after the decoder.
pub(super) struct FrameGen {
    /// The reader's window, which the decoder renders into.
    target: NativeWindow,
    /// Pictures are enlarged by the upscale pass.
    upscaling: bool,
    signal: Arc<Signal>,
    /// The session's stop flag.
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    /// Last: deleted once the thread has given back its images.
    _reader: Arc<Reader>,
}

impl FrameGen {
    /// Starts drawing into `window`. `None` when this device cannot do it (no OpenGL ES 3, a
    /// shader it refuses, no reader): the window is then left as it was, for the decoder.
    /// Returns once the context is up and its shaders are compiled, however long that takes:
    /// the caller is the decode thread, opening the decoder for an IDR.
    /// `stop` ends the thread. `generate`: [`mode`], `None` for no generated frames.
    /// `upscale`: [`super::Upscale`], enlarging each picture to the window's size. With
    /// neither, or with only an upscale this device cannot run, there is nothing to do here.
    pub(super) fn start(
        window: &NativeWindow,
        format: &VideoFormat,
        shared: &Arc<Shared>,
        stop: &Arc<AtomicBool>,
        generate: Option<bool>,
        upscale: super::Upscale,
    ) -> Option<Self> {
        let size = (format.width, format.height);
        // GPU-only buffers in the decoder's own format; no CPU access is asked for.
        let mut reader = match ImageReader::new_with_usage(
            size.0 as i32,
            size.1 as i32,
            ImageFormat::PRIVATE,
            HardwareBufferUsage::GPU_SAMPLED_IMAGE,
            MAX_IMAGES,
        ) {
            Ok(reader) => reader,
            Err(e) => {
                log(&format!("frame generation off: no image reader ({e})"));
                return None;
            }
        };
        let signal = Arc::new(Signal::default());
        let raised = Arc::clone(&signal);
        if reader.set_image_listener(Box::new(move |_| raised.raise())).is_err() {
            log("frame generation off: no image listener");
            return None;
        }
        let Ok(target) = reader.window() else {
            log("frame generation off: the image reader has no window");
            return None;
        };
        let reader = Arc::new(Reader(reader));
        let (ready, started) = mpsc::sync_channel(1);
        let thread = {
            let (window, reader, signal) = (window.clone(), Arc::clone(&reader), Arc::clone(&signal));
            let (shared, stop) = (Arc::clone(shared), Arc::clone(stop));
            std::thread::Builder::new().name("rp-media-framegen".into()).spawn(move || {
                // Everything OpenGL lives and dies on this thread.
                let gl = match Gl::new(window, size, upscale.on, upscale.forced) {
                    Ok(gl) => {
                        if upscale.on && !gl.upscaling() {
                            // This device cannot run the pass: not again this sink.
                            let _ = shared.upscale_unfit();
                            if generate.is_none() {
                                let _ = ready.send(Err("no upscaling on this device".into()));
                                return;
                            }
                        }
                        let _ = ready.send(Ok(gl.upscaling()));
                        gl
                    }
                    Err(why) => {
                        let _ = ready.send(Err(why));
                        return;
                    }
                };
                run(gl, &reader.0, &signal, &shared, &stop, generate);
            })
        };
        let Ok(thread) = thread else {
            log("frame generation off: could not start its thread");
            return None;
        };
        match started.recv() {
            Ok(Ok(upscaling)) => {
                log(&format!("OpenGL path ready, {}x{}", size.0, size.1));
                Some(Self { target, upscaling, signal, stop: Arc::clone(stop), thread: Some(thread), _reader: reader })
            }
            failed => {
                // The thread is ending (it said why, or it panicked) and lets go of the window
                // before it does.
                let _ = thread.join();
                let why = match failed {
                    Ok(Err(why)) => why,
                    Err(_) => "the OpenGL context did not come up".into(),
                    Ok(Ok(_)) => unreachable!("matched above"),
                };
                log(&format!("OpenGL path off: {why}"));
                None
            }
        }
    }

    /// The window the decoder is to render into.
    pub(super) fn window(&self) -> &NativeWindow {
        &self.target
    }

    /// Pictures are enlarged by the upscale pass.
    pub(super) fn upscaling(&self) -> bool {
        self.upscaling
    }

    /// Ends the thread, and with it every image it held and its hold on the app's window.
    /// Raises the session's stop flag: call it once the decoder's output thread has ended.
    pub(super) fn stop(&mut self) {
        self.stop.store(true, Relaxed);
        self.signal.raise();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for FrameGen {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The decoder's output thread while frames go through the reader: every frame is rendered
/// into it, in order, and none is held back for a newer one. Which of them reach the screen is
/// the drawing thread's business; it takes the newest when several are waiting, as Apple's
/// one-frame slot does, so the detector misses a frame only when that thread was busy.
pub(super) fn drain(codec: &MediaCodec, stop: &AtomicBool, shared: &Shared, software: bool) {
    let c = &shared.counters;
    let mut dead = false;
    while !stop.load(Relaxed) {
        match codec.dequeue_output_buffer(OUTPUT_WAIT) {
            Ok(DequeuedOutputBufferInfoResult::Buffer(b)) if b.info().flags() & FLAG_END_OF_STREAM != 0 => {
                let _ = codec.release_output_buffer(b, false);
                shared.eos.store(true, Relaxed);
            }
            Ok(DequeuedOutputBufferInfoResult::Buffer(b)) => {
                let now = shared.us(Instant::now());
                let pts = b.info().presentation_time_us().max(0) as u64;
                super::log_decoded(pts);
                SinkCounters::add(&c.decoded);
                if software {
                    SinkCounters::add(&c.software_decode_samples);
                }
                SinkCounters::record(&c.last_decode_us, &c.decode_us_sum, now.saturating_sub(pts));
                dead = false;
                // Rendered without a time of its own, the image carries the frame's
                // presentation time, by which the drawing thread knows it. A hidden picture is
                // not rendered at all.
                let visible = shared.presenting.load(Relaxed);
                if !visible {
                    SinkCounters::add(&c.skipped_hidden);
                }
                if codec.release_output_buffer(b, visible).is_err() {
                    SinkCounters::add(&c.decode_errors);
                }
            }
            Ok(DequeuedOutputBufferInfoResult::TryAgainLater) => {}
            Ok(DequeuedOutputBufferInfoResult::OutputFormatChanged) => {
                let f = codec.output_format();
                if let (Some(w), Some(h)) = (f.i32("width"), f.i32("height")) {
                    c.width.store(w.max(0) as u64, Relaxed);
                    c.height.store(h.max(0) as u64, Relaxed);
                }
            }
            Ok(DequeuedOutputBufferInfoResult::OutputBuffersChanged) => {}
            Err(_) => {
                // As in `super::drain`: counted once, then wait instead of spinning.
                if !dead {
                    SinkCounters::add(&c.decode_errors);
                    shared.need_idr.store(true, Relaxed);
                    dead = true;
                }
                std::thread::sleep(OUTPUT_WAIT);
            }
        }
    }
}

/// Seconds on `CLOCK_MONOTONIC`, the clock presentation times are on.
fn seconds() -> f64 {
    monotonic_ns() as f64 / 1e9
}

/// What is waiting for its slot: the generated frame in the window's back buffer, and the
/// real frame that follows it.
#[derive(Default)]
struct Due {
    generated: Option<f64>,
    real: Option<(Rc<Held>, f64)>,
}

impl Due {
    /// When the thread has to be awake next, in seconds on [`seconds`]' clock.
    fn next(&self) -> Option<f64> {
        let real = self.real.as_ref().map(|(_, at)| at - REAL_EARLY);
        self.generated.map(|at| at - GENERATED_EARLY).or(real)
    }

    /// Hands over what is due at `now`, the generated frame first.
    fn present(&mut self, gl: &mut Gl, shared: &Shared, report: &mut Report, now: f64) {
        if let Some(at) = self.generated {
            if now < at - GENERATED_EARLY {
                return;
            }
            self.generated = None;
            let c = &shared.counters;
            // A generated frame this late would only delay the real one behind it.
            if now - at > GENERATED_LATE {
                report.late += 1;
            } else if shared.presenting.load(Relaxed) && gl.swap(at) {
                SinkCounters::add(&c.presented);
                SinkCounters::add(&c.generated);
            }
        }
        if let Some((frame, at)) = self.real.take_if(|(_, at)| now >= *at - REAL_EARLY) {
            show(gl, shared, &frame, at);
        }
    }

    /// Waits for everything to have its turn: the back buffer is needed for the next picture.
    fn settle(&mut self, gl: &mut Gl, shared: &Shared, report: &mut Report, stop: &AtomicBool) {
        while let Some(next) = self.next() {
            let now = seconds();
            if next <= now {
                self.present(gl, shared, report, now);
            } else if stop.load(Relaxed) {
                return;
            } else {
                std::thread::sleep(Duration::from_secs_f64(next - now).min(POLL));
            }
        }
    }

    /// Frames go straight to the screen again, or a newer frame takes the place of what is
    /// waiting. A real frame is counted like a decoded frame replaced by a newer one. Returns
    /// how many real and generated frames went.
    fn cancel(&mut self, counters: &SinkCounters) -> (u32, u32) {
        let generated = u32::from(self.generated.take().is_some());
        let real = u32::from(self.real.take().is_some());
        if real > 0 {
            SinkCounters::add(&counters.dropped_superseded);
        }
        (real, generated)
    }
}

/// Draws a decoded frame and hands it to the compositor, for the time `at`.
fn show(gl: &mut Gl, shared: &Shared, frame: &Held, at: f64) {
    let c = &shared.counters;
    if !shared.presenting.load(Relaxed) {
        SinkCounters::add(&c.skipped_hidden);
        return;
    }
    gl.blit(frame);
    super::log_queued(frame.pts_us, (at * 1e9) as i64);
    if !gl.swap(at) {
        // The window is gone, or would not take the frame.
        SinkCounters::add(&c.dropped_no_drawable);
        return;
    }
    let now = shared.us(Instant::now());
    let since = now.saturating_sub(frame.pts_us);
    SinkCounters::add(&c.presented);
    SinkCounters::record(&c.last_present_us, &c.present_us_sum, since);
    SinkCounters::record(&c.last_total_us, &c.total_us_sum, since + shared.lag(frame.pts_us).unwrap_or(0));
}

/// The newest image the reader has, and how many older ones it replaced. `None`: nothing new.
fn newest(reader: &ImageReader) -> Option<(Image, u64)> {
    let mut found: Option<(Image, u64)> = None;
    // Each image taken here is given back before the next is asked for, so the reader's limit
    // is never met; the loop ends when the queue is empty.
    while let Ok(AcquireResult::Image(image)) = reader.acquire_next_image() {
        let replaced = found.take().map_or(0, |(_, replaced)| replaced + 1);
        found = Some((image, replaced));
    }
    found
}

/// The window is this thread's alone, so when it stops drawing the picture stops. Says so to
/// the sink, which opens the decoder again on the window itself at the IDR this asks for.
fn give_up(shared: &Shared, why: &str) {
    if !shared.framegen_failed.swap(true, Relaxed) {
        log(&format!("frame generation off: {why}"));
        shared.need_idr.store(true, Relaxed);
    }
}

/// Gives up when the drawing thread ends for any reason but the session's: a panic, mostly.
struct Watch<'a> {
    shared: &'a Shared,
    stop: &'a AtomicBool,
}

impl Drop for Watch<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() || !self.stop.load(Relaxed) {
            give_up(self.shared, "its thread ended");
        }
    }
}

/// Body of the drawing thread.
fn run(mut gl: Gl, reader: &ImageReader, signal: &Signal, shared: &Shared, stop: &AtomicBool, generate: Option<bool>) {
    // First, so it is dropped after everything else made here.
    let _watch = Watch { shared, stop };
    let always = generate.unwrap_or(false);
    let c = &shared.counters;
    let mut detector = Detector::default();
    // A repeat is left out only for a generated frame, and a repeat, cut or still is shown at
    // once (see `Pacer::fill_only`).
    let mut pacer = Pacer::new(always).fill_only();
    // A repeat was left out and its slot is still to be filled.
    let mut awaiting = false;
    // The frame before the one in hand. A repeat that is left out replaces it: the encoder has
    // refined the picture since.
    let mut before: Option<Rc<Held>> = None;
    let mut due = Due::default();
    // Frames wait here for a slot (and maybe a generated frame in front), as opposed to being
    // shown the moment they arrive.
    let mut through = always;
    let mut report = Report::default();

    while !stop.load(Relaxed) {
        if gl.over_budget() && shared.upscale_unfit() {
            // The sink opens the decoder again at the IDR this asks for: on the window itself,
            // or here without the pass while frames are generated.
            log(&format!("upscaling off: {} us of GPU time at the 95th percentile", gl.upscale_state().p95_us.unwrap_or(0)));
            shared.need_idr.store(true, Relaxed);
        }
        if gl.refused() {
            // Nothing reaches the screen this way; the frames go on being taken until the
            // sink closes the session, so the decoder is never left waiting for a buffer.
            give_up(shared, "this device does not take decoded frames as textures, or the window does not take them");
        }
        let now = seconds();
        due.present(&mut gl, shared, &mut report, now);
        let Some((image, replaced)) = newest(reader) else {
            let until = due.next().map_or(POLL, |next| Duration::from_secs_f64((next - now).max(0.0)));
            signal.wait(until.min(POLL));
            continue;
        };
        // Replaced before their turn: this thread was busy when they arrived.
        c.dropped_superseded.fetch_add(replaced, Relaxed);
        report.replaced += replaced as u32;
        let Some(frame) = gl.hold(image).map(Rc::new) else {
            SinkCounters::add(&c.decode_errors);
            continue;
        };
        if !through {
            // Shown first, without a moment's delay; then only looked at.
            due.cancel(c);
            show(&mut gl, shared, &frame, seconds());
        }
        shared.publish(gl.upscale_state());
        if generate.is_none() {
            // Here only to upscale: nothing to look at or make.
            continue;
        }
        let looked = Instant::now();
        let seen = gl.look(&mut detector, &frame);
        let looked_us = looked.elapsed().as_micros() as u64;
        let at_us = frame.pts_us.saturating_sub(shared.lag(frame.pts_us).unwrap_or(0));
        let step = pacer.frame(Arrival { at_us, seen, shown: !through, able: gl.able(&frame) });
        c.framegen_behind.store(pacer.behind(), Relaxed);
        report.repeats += u32::from(step.repeat);
        report.held += u32::from(step.held);
        // Frames only watched count too: `Off` is the game not at 30.
        if let Some(why) = step.why {
            report.not_made(why, detector.measured());
        }
        match step.turn {
            Turn::LeftOut => {
                if through {
                    // Decoded and never shown: a generated frame is to have its slot.
                    report.left_out += 1;
                    SinkCounters::add(&c.framegen_left_out);
                    awaiting = true;
                }
            }
            Turn::Watched => {}
            Turn::Show { between } => {
                let slots = if !between && pacer.takes_over() {
                    // A repeat, a cut or a still picture: shown at once, in place of what is
                    // waiting for its slot, which shows the same or is older than a cut.
                    let (real, generated) = due.cancel(c);
                    report.overtaken += real;
                    report.unshown += generated;
                    pacer.place(false, seconds(), 0.0, gl.refresh_hz())
                } else {
                    // One frame at a time waits for its slot; the one before goes out first,
                    // at its own time.
                    due.settle(&mut gl, shared, &mut report, stop);
                    let made = before.as_ref().filter(|_| between).is_some_and(|earlier| {
                        let started = Instant::now();
                        let made = gl.interpolate(earlier, &frame);
                        // The look for a repeat counts: it is time this frame's turn took.
                        let took_us = started.elapsed().as_micros() as u64 + looked_us;
                        if made {
                            report.made(took_us);
                        } else {
                            report.failed += 1;
                        }
                        report.rests += u32::from(pacer.ran(took_us));
                        if made {
                            // Enlarged after the timing above: its cost has a budget of its own.
                            gl.upscale();
                        }
                        made
                    });
                    let now = seconds();
                    let (anchor, refresh) = (gl.last_shown(now), gl.refresh_hz());
                    let slots = pacer.place(made, now, anchor, refresh);
                    report.skipped += u32::from(slots.skipped);
                    // A picture made and then given up stays in the back buffer until the
                    // real frame is drawn over it.
                    due.generated = slots.generated.filter(|_| made);
                    slots
                };
                if awaiting && due.generated.is_none() {
                    report.unfilled += 1;
                }
                awaiting = false;
                due.real = Some((Rc::clone(&frame), slots.real));
            }
        }
        before = Some(frame);
        through = always || pacer.generating();
        report.frame(pacer.behind());
    }
    // Before the context: the frames' textures are deleted in it.
    drop((before, due));
    c.framegen_behind.store(false, Relaxed);
}

/// A line in logcat every [`REPORT_EVERY`] frames, so a run can be judged.
#[derive(Default)]
struct Report {
    frames: u32,
    made: u32,
    made_us: u64,
    /// Frames that repeated the picture before them, and how many of those were not shown.
    repeats: u32,
    left_out: u32,
    /// Times making a frame was found too slow and rested.
    rests: u32,
    /// Generated frames thrown away to catch up with the display, and those past their slot.
    skipped: u32,
    late: u32,
    /// Generated frames not made: a cut, or a picture that stood still.
    held: u32,
    /// Decoded frames replaced by a newer one before this thread took them.
    replaced: u32,
    /// New pictures that came to this thread with nothing made in front of them, by why
    /// ([`NotMade`], in its order).
    why: [u32; 7],
    /// What the detector measured for the cuts and the still pictures: the mean difference
    /// in 8-bit levels and the share of samples changed, summed and at most.
    cut: Measured,
    still: Measured,
    /// Tries that failed on the GPU.
    failed: u32,
    /// Repeats left out whose slot no generated frame filled.
    unfilled: u32,
    /// Real and generated frames waiting for their slot that a repeat, cut or still took
    /// the place of.
    overtaken: u32,
    unshown: u32,
}

/// Sums and maxima of what the detector measured, for the report.
#[derive(Default)]
struct Measured {
    mean: f64,
    changed: f64,
    mean_max: f64,
    changed_max: f64,
}

impl Measured {
    fn add(&mut self, (mean, changed): (f64, f64)) {
        self.mean += mean;
        self.changed += changed;
        self.mean_max = self.mean_max.max(mean);
        self.changed_max = self.changed_max.max(changed);
    }

    /// "mean 0.12 (max 0.25), 0.01% changed (max 0.03%)" over `count` frames.
    fn line(&self, count: u32) -> String {
        let n = f64::from(count.max(1));
        format!(
            "mean {:.2} (max {:.2}), {:.3}% changed (max {:.3}%)",
            self.mean / n,
            self.mean_max,
            self.changed / n * 100.0,
            self.changed_max * 100.0
        )
    }
}

impl Report {
    fn made(&mut self, took_us: u64) {
        self.made += 1;
        self.made_us += took_us;
    }

    /// A new picture with nothing made in front of it, and what the detector measured.
    fn not_made(&mut self, why: NotMade, measured: Option<(f64, f64)>) {
        self.why[why as usize] += 1;
        match (why, measured) {
            (NotMade::Cut, Some(m)) => self.cut.add(m),
            (NotMade::Still, Some(m)) => self.still.add(m),
            _ => {}
        }
    }

    fn frame(&mut self, behind: bool) {
        self.frames += 1;
        if self.frames < REPORT_EVERY {
            return;
        }
        let avg_ms = self.made_us as f64 / 1000.0 / f64::from(self.made.max(1));
        log(&format!(
            "framegen made {} of {} frames, {} repeats ({} left out), {avg_ms:.1} ms each, rested {} \
             times{}, skipped {} to catch up, {} late, held {} at cuts and stills, {} replaced \
             before their turn",
            self.made,
            self.frames,
            self.repeats,
            self.left_out,
            self.rests,
            if behind { " (too slow)" } else { "" },
            self.skipped,
            self.late,
            self.held,
            self.replaced,
        ));
        let [unable, off, resting, gap, cut, still, after_repeat] = self.why;
        log(&format!(
            "framegen not made: cut {cut} ({}), still {still} ({}), off {off}, resting {resting}, \
             gap {gap}, after a shown repeat {after_repeat}, unable {unable}, failed {}, no room \
             {}, late {}; left out {}, unfilled {}, took the place of {} real and {} generated",
            self.cut.line(cut),
            self.still.line(still),
            self.failed,
            self.skipped,
            self.late,
            self.left_out,
            self.unfilled,
            self.overtaken,
            self.unshown,
        ));
        *self = Self::default();
    }
}
