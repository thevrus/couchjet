//! Android backend: NDK `AMediaCodec` decoding straight into an `ANativeWindow` (the app's
//! `Surface`), ADR-4 and ADR-8.
//!
//! - [`McSink`] is the [`VideoSink`](crate::VideoSink). `submit` copies the access unit into one
//!   of the codec's input buffers and queues it on the caller's thread.
//! - An output thread blocks in `dequeueOutputBuffer` and releases each frame to the surface with
//!   `render = true`, so a decoded frame goes from the decoder to the compositor without passing
//!   through our code: no CPU or GPU copy. When several frames are waiting, only the newest is
//!   rendered and the rest count as superseded.
//! - The codec is configured with `low-latency` (API 30+), `priority` 0 (real time) and the
//!   stream's colour description, so HDR10 reaches the compositor tagged as BT.2020 PQ.
//!
//! The access-unit rewrite, IDR gating and counters are the platform-neutral ones from
//! [`crate::decode`]: MediaCodec takes the same Annex-B form as the Media Foundation decoder.
//!
//! With generated frames asked for ([`McSink::set_frame_generation`], off by default) an 8-bit
//! SDR stream of 1080p or less takes another way to the same window, through OpenGL ES: see
//! [`framegen`]. So does such a stream with upscaling asked for ([`McSink::set_upscale`], off by
//! default) when the window is at least 1.25x its size: each picture is then enlarged to the
//! window's size by the SGSR pass in [`gl`] (`docs/android-upscaling.md`). Everything above is
//! what happens without either.
//!
//! For measuring, `debug.rp.*` system properties stand in for environment variables an app
//! cannot be given (`adb shell setprop debug.rp.framelog 1`; framelog is read once per process,
//! the others each time the decoder opens):
//! `debug.rp.framelog=1` writes a logcat line (tag `rp-media`) when each frame is decoded and
//! when it is queued for the screen, which `tools/android-glass` joins with SurfaceFlinger's
//! present times; `debug.rp.upscale=sgsr` forces the pass on and `off` forces it off; `debug.rp.framegen` takes
//! `1`, `always` or `off` ([`framegen::mode`]).

mod framegen;
mod gl;

use std::ffi::{CStr, c_char, c_void};
use std::ptr::NonNull;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use ndk::media::media_codec::{
    DequeuedInputBufferResult, DequeuedOutputBufferInfoResult, MediaCodec, MediaCodecDirection,
    OutputBuffer,
};
use ndk::media::media_format::MediaFormat;
use ndk::media_error::MediaError;
use ndk::native_window::{FrameRateCompatibility, NativeWindow};

use crate::annexb::ParamSets;
use crate::counters::SinkCounters;
use crate::decode::{Step, annexb_input_au, fourcc, step};
use crate::{Codec, ColorSpace, Error, Result, SinkStats, VideoFormat, VideoSink};

/// How long `submit` waits for a free input buffer before dropping the frame: one frame interval
/// at 60 fps. Waiting costs the decode thread at most the gap to the next frame; dropping costs a
/// round trip for an IDR.
const INPUT_WAIT: Duration = Duration::from_micros(16_667);
/// How long the output thread blocks per `dequeueOutputBuffer`; bounds how long a stop waits.
const OUTPUT_WAIT: Duration = Duration::from_millis(10);
/// Input buffer size asked of the codec: a 4K IDR at the console's top bitrate fits.
const MAX_INPUT: i32 = 4 << 20;
/// `BUFFER_FLAG_KEY_FRAME`.
const FLAG_KEY_FRAME: u32 = 1;
/// `BUFFER_FLAG_END_OF_STREAM`.
const FLAG_END_OF_STREAM: u32 = 4;
/// How long [`McSink::flush`] waits for the decoder to give back every frame.
const FLUSH_WAIT: Duration = Duration::from_secs(2);

// `android.media.MediaFormat` / `MediaCodecInfo.CodecProfileLevel` constants.
const COLOR_STANDARD_BT709: i32 = 1;
const COLOR_STANDARD_BT2020: i32 = 6;
const COLOR_TRANSFER_SDR_VIDEO: i32 = 3;
const COLOR_TRANSFER_ST2084: i32 = 6;
const COLOR_RANGE_LIMITED: i32 = 2;
const HEVC_PROFILE_MAIN10_HDR10: i32 = 0x1000;

/// `ANativeWindow_fromSurface`: the native window behind a Java `android.view.Surface`, with a
/// reference the caller owns (hand it to [`McSink::with_window`], or release it with
/// [`release_window`]). Null when `surface` is not a valid surface.
///
/// # Safety
///
/// `env` is the calling thread's `JNIEnv` and `surface` a live local or global reference to an
/// `android.view.Surface`.
pub unsafe fn window_from_surface(env: *mut c_void, surface: *mut c_void) -> *mut c_void {
    // SAFETY: forwarded from the caller.
    match unsafe { NativeWindow::from_surface(env.cast(), surface.cast()) } {
        Some(w) => {
            let p = w.ptr().as_ptr().cast();
            std::mem::forget(w); // the reference now belongs to the caller
            p
        }
        None => std::ptr::null_mut(),
    }
}

/// Releases a reference from [`window_from_surface`] that was never handed to a sink.
///
/// # Safety
///
/// `window` came from [`window_from_surface`] and is released once.
pub unsafe fn release_window(window: *mut c_void) {
    if let Some(p) = NonNull::new(window.cast()) {
        // SAFETY: the caller owns this reference; dropping the wrapper releases it.
        drop(unsafe { NativeWindow::from_ptr(p) });
    }
}

/// Lets the output thread hold the same codec as the submitting thread.
///
/// The MediaCodec reference says nothing about thread safety either way. The guarantee comes from
/// the implementation (AOSP `NdkMediaCodec.cpp` and `MediaCodec.cpp`): every `AMediaCodec_*` call
/// forwards to the framework `MediaCodec`, which posts each request to its own looper thread and
/// waits for the reply (`PostAndAwaitResponse`), so concurrent calls are serialised; buffer
/// lookups (`getInputBuffer`, `getOutputBuffer`) skip the looper and take the codec's own lock.
/// The decode tests show the two-thread pattern working on a device; they do not prove it safe.
struct SharedCodec(MediaCodec);
// SAFETY: see the type's comment; the codec is deleted only after the output thread is joined.
unsafe impl Send for SharedCodec {}
// SAFETY: as above.
unsafe impl Sync for SharedCodec {}

/// Arrival lag of the frames in flight, keyed by presentation time (which is unique per frame:
/// the `submit` entry time in µs). The output thread finds a frame's lag by scanning.
const IN_FLIGHT: usize = 32;

struct Shared {
    epoch: Instant,
    counters: SinkCounters,
    need_idr: AtomicBool,
    presenting: AtomicBool,
    /// Set by the output thread when the end-of-stream buffer from [`McSink::flush`] came out.
    eos: AtomicBool,
    /// Showing frames through OpenGL did not work on this device ([`framegen`]): from the next
    /// session on the decoder renders into the window itself, whatever was asked for.
    framegen_failed: AtomicBool,
    /// The upscale pass could not start or stopped: no more of it for this sink.
    upscale_failed: AtomicBool,
    /// Of those, this device cannot run it or ran it over budget, which the app remembers.
    /// A decoder that would not open for it does not count.
    upscale_unfit: AtomicBool,
    pts: [AtomicU64; IN_FLIGHT],
    lag_us: [AtomicU64; IN_FLIGHT],
}

impl Shared {
    fn us(&self, t: Instant) -> u64 {
        t.saturating_duration_since(self.epoch).as_micros() as u64
    }

    /// This device cannot run the upscale pass, or not within budget. False when already known.
    fn upscale_unfit(&self) -> bool {
        self.upscale_failed.store(true, Relaxed);
        !self.upscale_unfit.swap(true, Relaxed)
    }

    /// Makes how the upscale pass is doing known to [`upscale_status`].
    fn publish(&self, state: gl::UpscaleState) {
        let failed = self.upscale_failed.load(Relaxed);
        let unfit = self.upscale_unfit.load(Relaxed);
        let p95 = state.p95_us.map_or(0, |us| u64::from(us) + 1);
        UPSCALE.store(u64::from(state.on) << 63 | u64::from(failed) << 62 | u64::from(unfit) << 61 | p95, Relaxed);
    }

    /// `submit` entered → arrival lag for the frame with presentation time `pts`, if still known.
    fn lag(&self, pts: u64) -> Option<u64> {
        (0..IN_FLIGHT)
            .find(|&i| self.pts[i].load(Relaxed) == pts)
            .map(|i| self.lag_us[i].load(Relaxed))
    }
}

/// Whether pictures are to be enlarged by the upscale pass, and whether its cost may go
/// unmeasured (forced for measuring).
#[derive(Clone, Copy, Default)]
struct Upscale {
    on: bool,
    forced: bool,
}

/// The last upscale state any sink published: one stream plays at a time.
static UPSCALE: AtomicU64 = AtomicU64::new(0);

/// How the upscale pass of the stream playing is doing, for the app's stats and its memory of
/// a device the pass is too slow on. Bit 63: on. Bit 62: stopped, or could not start, for the
/// rest of the stream. Bit 61: of those, because this device cannot run it or ran it over its
/// GPU-time budget. Low 32 bits: its GPU time at the 95th percentile over the last whole
/// window in µs, plus 1 (0 while unknown).
pub fn upscale_status() -> u64 {
    UPSCALE.load(Relaxed)
}

/// A `debug.rp.*` system property, or where there is none, the environment variable that
/// stands for it (tests and command-line tools have an environment, an app does not).
fn setting(env: &str, prop: &CStr) -> Option<String> {
    let mut value = [0 as c_char; libc::PROP_VALUE_MAX as usize];
    // SAFETY: a NUL-terminated name and room for the longest value, which comes back
    // NUL-terminated.
    let len = unsafe { libc::__system_property_get(prop.as_ptr(), value.as_mut_ptr()) };
    if len > 0 {
        // SAFETY: as above.
        return Some(unsafe { CStr::from_ptr(value.as_ptr()) }.to_string_lossy().into_owned());
    }
    std::env::var(env).ok()
}

/// Each frame's decode and queue times go to logcat (`debug.rp.framelog=1`), read once.
fn frame_log() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| setting("RP_MEDIA_FRAMELOG", c"debug.rp.framelog").as_deref() == Some("1"))
}

/// The frame with presentation time `pts` left the decoder. `tools/android-glass` parses this.
fn log_decoded(pts: u64) {
    if frame_log() {
        framegen::log(&format!("framelog decoded pts={pts} ns={}", monotonic_ns()));
    }
}

/// The frame was queued to be shown at `desired` (CLOCK_MONOTONIC ns). Parsed as above.
fn log_queued(pts: u64, desired: i64) {
    if frame_log() {
        framegen::log(&format!("framelog queued pts={pts} desired={desired}"));
    }
}

/// One configured codec and the thread draining its output.
struct Session {
    codec: Arc<SharedCodec>,
    stop: Arc<AtomicBool>,
    output: Option<JoinHandle<()>>,
    name: String,
    /// Draws the decoder's frames into the window while generated frames or the upscale pass
    /// are on. After `codec`, so the decoder is deleted before the reader it renders into.
    framegen: Option<framegen::FrameGen>,
}

impl Session {
    /// `generate`: [`framegen::mode`], `None` for no generated frames. With neither those nor
    /// an upscale the window enlarges enough for, the decoder renders into the window itself.
    fn new(
        format: &VideoFormat,
        params: &ParamSets,
        window: Option<&NativeWindow>,
        shared: &Arc<Shared>,
        generate: Option<bool>,
        upscale: Upscale,
    ) -> Result<Self> {
        let hevc = format.codec.is_hevc();
        let mime = if hevc { "video/hevc" } else { "video/avc" };
        let codec = MediaCodec::from_decoder_type(mime)
            .ok_or(Error::Unsupported("no MediaCodec decoder for this codec"))?;
        let name = codec.name().unwrap_or_default();
        // Google's software codecs; a stream on one of them is counted, as on Windows.
        let software = name.starts_with("c2.android.") || name.starts_with("OMX.google.");
        let stop = Arc::new(AtomicBool::new(false));
        // The window's own size, before any context sets its buffers' (the session before let
        // go of them).
        let size = (format.width, format.height);
        let upscale = Upscale {
            on: upscale.on
                && window.is_some_and(|w| crate::upscale::enlarges(size, (w.width().max(0) as u32, w.height().max(0) as u32))),
            ..upscale
        };
        // Generated frames or upscaling: the decoder renders into a reader, whose images are
        // drawn into the window. Where that cannot be set up the decoder gets the window, as
        // without them.
        // HDR, 10-bit and anything over 1080p stay with the decoder and the window.
        let fits = crate::pace::fits(format);
        let framegen = window
            .filter(|_| (generate.is_some() || upscale.on) && fits)
            .and_then(|window| framegen::FrameGen::start(window, format, shared, &stop, generate, upscale));
        if upscale.on && fits && framegen.is_none() {
            // Tried and could not: not again this sink (the thread says whether it is the
            // device's fault).
            shared.upscale_failed.store(true, Relaxed);
        }
        // The drawing thread has the app's window for as long as it runs.
        let through_reader = framegen.is_some();
        let target = framegen.as_ref().map(|f| f.window()).or(window);
        codec
            .configure(&media_format(mime, format, params), target, MediaCodecDirection::Decoder)
            .map_err(|e| os("AMediaCodec_configure", e))?;
        codec.start().map_err(|e| os("AMediaCodec_start", e))?;
        let codec = Arc::new(SharedCodec(codec));
        let output = {
            let (codec, stop, shared) = (Arc::clone(&codec), Arc::clone(&stop), Arc::clone(shared));
            let render = window.is_some();
            std::thread::Builder::new()
                .name("rp-media-output".into())
                .spawn(move || {
                    if through_reader {
                        drain(&codec.0, &stop, &shared, software, &mut framegen::ToReader)
                    } else {
                        let mut out = Newest { render, pending: None };
                        drain(&codec.0, &stop, &shared, software, &mut out)
                    }
                })
                .map_err(|_| Error::Os { call: "thread spawn", status: -1 })?
        };
        Ok(Self { codec, stop, output: Some(output), name, framegen })
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
        if let Some(t) = self.output.take() {
            let _ = t.join(); // returns within OUTPUT_WAIT
        }
        // Gives back the decoder's images and lets go of the app's window.
        if let Some(framegen) = self.framegen.as_mut() {
            framegen.stop();
        }
        let _ = self.codec.0.stop();
    }
}

fn os(call: &'static str, e: MediaError) -> Error {
    Error::Os { call, status: e.into() }
}

fn media_format(mime: &str, format: &VideoFormat, params: &ParamSets) -> MediaFormat {
    const START: [u8; 4] = [0, 0, 0, 1];
    let with_start = |nals: &[&Vec<u8>]| {
        let mut v = Vec::new();
        for n in nals.iter().filter(|n| !n.is_empty()) {
            v.extend_from_slice(&START);
            v.extend_from_slice(n);
        }
        v
    };
    let mut f = MediaFormat::new();
    f.set_str("mime", mime);
    f.set_i32("width", format.width as i32);
    f.set_i32("height", format.height as i32);
    f.set_i32("max-input-size", MAX_INPUT);
    f.set_i32("low-latency", 1);
    f.set_i32("priority", 0);
    if format.codec.is_hevc() {
        // HEVC: VPS, SPS and PPS together in csd-0.
        f.set_buffer("csd-0", &with_start(&[&params.vps, &params.sps, &params.pps]));
    } else {
        f.set_buffer("csd-0", &with_start(&[&params.sps]));
        f.set_buffer("csd-1", &with_start(&[&params.pps]));
    }
    let (standard, transfer) = match format.color {
        ColorSpace::Sdr709 => (COLOR_STANDARD_BT709, COLOR_TRANSFER_SDR_VIDEO),
        ColorSpace::HdrPq2020 => {
            f.set_i32("profile", HEVC_PROFILE_MAIN10_HDR10);
            (COLOR_STANDARD_BT2020, COLOR_TRANSFER_ST2084)
        }
    };
    f.set_i32("color-standard", standard);
    f.set_i32("color-transfer", transfer);
    f.set_i32("color-range", COLOR_RANGE_LIMITED);
    f
}

/// What the output thread does with a decoded frame; [`drain`] does the rest (the counters,
/// the format, the end of the stream, a failed codec).
trait Output<'a> {
    /// A frame is out of the decoder, already counted as decoded.
    fn decoded(&mut self, codec: &'a MediaCodec, shared: &Shared, buf: OutputBuffer<'a>, pts: u64);
    /// How long the next dequeue may wait.
    fn wait(&self) -> Duration {
        OUTPUT_WAIT
    }
    /// Nothing newer is out (or the stream ended): show what is kept back.
    fn settle(&mut self, _codec: &'a MediaCodec, _shared: &Shared) {}
    /// The codec failed, or the thread stops: give back what is kept, unshown.
    fn discard(&mut self, _codec: &'a MediaCodec) {}
}

/// The decoder's output thread, until `stop`.
fn drain<'a>(
    codec: &'a MediaCodec,
    stop: &AtomicBool,
    shared: &Shared,
    software: bool,
    out: &mut impl Output<'a>,
) {
    let c = &shared.counters;
    // Set by the first failed dequeue, cleared by the next good one.
    let mut dead = false;
    while !stop.load(Relaxed) {
        match codec.dequeue_output_buffer(out.wait()) {
            Ok(DequeuedOutputBufferInfoResult::Buffer(b)) if b.info().flags() & FLAG_END_OF_STREAM != 0 => {
                // Everything before it is out: show the newest frame, then tell `flush`.
                out.settle(codec, shared);
                let _ = codec.release_output_buffer(b, false);
                shared.eos.store(true, Relaxed);
            }
            Ok(DequeuedOutputBufferInfoResult::Buffer(b)) => {
                let now = shared.us(Instant::now());
                let pts = b.info().presentation_time_us().max(0) as u64;
                log_decoded(pts);
                SinkCounters::add(&c.decoded);
                if software {
                    SinkCounters::add(&c.software_decode_samples);
                }
                SinkCounters::record(&c.last_decode_us, &c.decode_us_sum, now.saturating_sub(pts));
                dead = false;
                out.decoded(codec, shared, b, pts);
            }
            Ok(DequeuedOutputBufferInfoResult::TryAgainLater) => out.settle(codec, shared),
            Ok(DequeuedOutputBufferInfoResult::OutputFormatChanged) => {
                let f = codec.output_format();
                if let (Some(w), Some(h)) = (f.i32("width"), f.i32("height")) {
                    c.width.store(w.max(0) as u64, Relaxed);
                    c.height.store(h.max(0) as u64, Relaxed);
                }
            }
            Ok(DequeuedOutputBufferInfoResult::OutputBuffersChanged) => {}
            Err(_) => {
                // The codec failed; `submit` sees the next queue fail too and the session starts
                // over at an IDR. Counted once, then back off instead of spinning on a dead codec.
                if !dead {
                    SinkCounters::add(&c.decode_errors);
                    shared.need_idr.store(true, Relaxed);
                    dead = true;
                }
                out.discard(codec);
                std::thread::sleep(OUTPUT_WAIT);
            }
        }
    }
    out.discard(codec);
}

/// Hands each decoded frame to the surface as soon as it is out, newest only (headless: every
/// frame, as decoded).
struct Newest<'a> {
    render: bool,
    /// A frame dequeued but not yet released: kept back while a newer one may be waiting.
    pending: Option<(OutputBuffer<'a>, u64)>,
}

impl<'a> Output<'a> for Newest<'a> {
    fn decoded(&mut self, codec: &'a MediaCodec, shared: &Shared, buf: OutputBuffer<'a>, pts: u64) {
        if !self.render {
            // Headless: nothing is superseded, every frame counts as decoded.
            show(codec, shared, buf, pts, false);
        } else if let Some((older, _)) = self.pending.replace((buf, pts)) {
            let _ = codec.release_output_buffer(older, false);
            SinkCounters::add(&shared.counters.dropped_superseded);
        }
    }

    fn wait(&self) -> Duration {
        // A frame kept back: is anything newer already out?
        if self.pending.is_some() { Duration::ZERO } else { OUTPUT_WAIT }
    }

    fn settle(&mut self, codec: &'a MediaCodec, shared: &Shared) {
        if let Some((buf, pts)) = self.pending.take() {
            show(codec, shared, buf, pts, self.render);
        }
    }

    fn discard(&mut self, codec: &'a MediaCodec) {
        if let Some((buf, _)) = self.pending.take() {
            let _ = codec.release_output_buffer(buf, false);
        }
    }
}

fn show(codec: &MediaCodec, shared: &Shared, buf: OutputBuffer<'_>, pts: u64, render: bool) {
    let c = &shared.counters;
    let visible = render && shared.presenting.load(Relaxed);
    if render && !visible {
        SinkCounters::add(&c.skipped_hidden);
    }
    let released = if visible {
        // Show at the next vsync: an explicit `now` on the monotonic clock, instead of the
        // default render time (the buffer's pts, which counts from the sink's epoch).
        let desired = monotonic_ns();
        log_queued(pts, desired);
        codec.release_output_buffer_at_time(buf, desired)
    } else {
        codec.release_output_buffer(buf, false)
    };
    if released.is_err() {
        SinkCounters::add(&c.decode_errors);
        return;
    }
    let now = shared.us(Instant::now());
    let lag = shared.lag(pts).unwrap_or(0);
    if visible {
        SinkCounters::add(&c.presented);
        SinkCounters::record(&c.last_present_us, &c.present_us_sum, now.saturating_sub(pts));
    }
    if visible || !render {
        // Presented, or decoded for a headless sink: `arrival` → now.
        SinkCounters::record(&c.last_total_us, &c.total_us_sum, now.saturating_sub(pts) + lag);
    }
}

/// `CLOCK_MONOTONIC` in ns, the clock `releaseOutputBuffer` render times are on.
fn monotonic_ns() -> i64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: `ts` is a valid out-pointer; CLOCK_MONOTONIC always exists on Android.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    // `time_t` and `c_long` are 32-bit on armeabi-v7a and x86: widen before multiplying.
    #[allow(clippy::unnecessary_cast)]
    let (sec, nsec) = (ts.tv_sec as i64, ts.tv_nsec as i64);
    sec * 1_000_000_000 + nsec
}

/// MediaCodec decoder presenting into an `ANativeWindow`, or decoding without showing.
pub struct McSink {
    window: Option<NativeWindow>,
    shared: Arc<Shared>,
    session: Option<Session>,
    stream: Option<VideoFormat>,
    params: ParamSets,
    waiting_idr: bool,
    scratch: Vec<u8>,
    input: Vec<u8>,
    slot: usize,
    /// Generated frames are asked for ([`McSink::set_frame_generation`]).
    framegen: bool,
    /// Upscaling is asked for ([`McSink::set_upscale`]).
    upscale: bool,
    /// Frames a second the stream was asked for ([`McSink::set_stream_fps`]), 0 until known.
    stream_fps: u32,
}

impl McSink {
    /// Decodes without presenting (frames are released unrendered), for tests and benchmarks.
    pub fn headless() -> Self {
        Self::build(None)
    }

    /// Presents into `window`, taking over the caller's reference to it.
    ///
    /// # Safety
    ///
    /// `window` is a valid `ANativeWindow*` whose reference the caller owns (for example one from
    /// [`window_from_surface`]); the sink releases it when dropped.
    pub unsafe fn with_window(window: *mut c_void) -> Result<Self> {
        let p = NonNull::new(window.cast()).ok_or(Error::Unsupported("null native window"))?;
        // SAFETY: forwarded from the caller, who hands over its reference.
        Ok(Self::build(Some(unsafe { NativeWindow::from_ptr(p) })))
    }

    fn build(window: Option<NativeWindow>) -> Self {
        Self {
            window,
            shared: Arc::new(Shared {
                epoch: Instant::now(),
                counters: SinkCounters::default(),
                need_idr: AtomicBool::new(false),
                presenting: AtomicBool::new(true),
                eos: AtomicBool::new(false),
                framegen_failed: AtomicBool::new(false),
                upscale_failed: AtomicBool::new(false),
                upscale_unfit: AtomicBool::new(false),
                pts: std::array::from_fn(|_| AtomicU64::new(u64::MAX)),
                lag_us: std::array::from_fn(|_| AtomicU64::new(0)),
            }),
            session: None,
            stream: None,
            params: ParamSets::default(),
            waiting_idr: true,
            scratch: Vec::new(),
            input: Vec::new(),
            slot: 0,
            framegen: false,
            upscale: false,
            stream_fps: 0,
        }
    }

    /// Tells the display the rate frames will come at, so a 90 Hz panel can drop to 60 (or
    /// 120 to 60) instead of showing a 60 fps stream unevenly (`ANativeWindow_setFrameRate`,
    /// API 30). The system only switches when it can do so without a black screen, and may
    /// ignore the request. Without a window this only records the rate.
    pub fn set_stream_fps(&mut self, fps: u32) {
        self.stream_fps = fps;
        self.apply_frame_rate();
    }

    /// Frames a second this sink shows: the stream's, or 60 while generated frames are asked
    /// for (they show a game at 30 as 60 frames).
    fn shown_fps(&self) -> u32 {
        if self.framegen && self.stream_fps > 0 { self.stream_fps.max(60) } else { self.stream_fps }
    }

    fn apply_frame_rate(&self) {
        let fps = self.shown_fps();
        let Some(window) = self.window.as_ref().filter(|_| fps > 0) else {
            return;
        };
        // Default, as Android's frame-rate guide asks of a game capped at 60. FixedSource
        // (meant for video) is the stronger vote: try it if a 90 Hz device logs the request
        // granted but the panel stays at 90.
        let line = match window.set_frame_rate(fps as f32, FrameRateCompatibility::Default) {
            Ok(()) => format!("display frame rate asked: {fps}"),
            Err(e) => format!("display frame rate {fps} refused: {e}"),
        };
        framegen::log(&line);
    }

    /// "Smoother motion": shows a made-up frame between each pair of real ones while the game
    /// renders 30 pictures a second, so it is seen at 60 (see [`framegen`]). Off by default.
    /// Every real frame then reaches the screen later, by half the time between two pictures
    /// plus the time it takes to make one. It applies to 8-bit SDR streams of 1920x1080 or
    /// less on a device whose GPU can do it; anything else is shown as without it.
    ///
    /// Call it before `configure`. Changed while a stream runs, it takes effect at the next
    /// IDR, which the sink asks for: the decoder has to be opened again on another surface.
    pub fn set_frame_generation(&mut self, on: bool) {
        if self.framegen == on {
            return;
        }
        self.framegen = on;
        self.apply_frame_rate();
        if self.session.take().is_some() {
            self.need_idr();
        }
    }

    /// "Sharper picture": enlarges each picture to the window's size with the SGSR pass instead
    /// of leaving it to the compositor, where the window is at least 1.25x the stream on its
    /// longer axis (`docs/android-upscaling.md`). Off by default. It applies to 8-bit SDR
    /// streams of 1920x1080 or less on a device with OpenGL ES 3.1 and a GPU timer, and stops
    /// for the rest of the sink's life when the pass takes 1 ms of GPU time or more at the
    /// 95th percentile ([`upscale_status`] says so). Frames then take the OpenGL path, as with
    /// generated frames, which may cost delay of its own: measure before turning it on.
    ///
    /// Call it before `configure`. Changed while a stream runs, it takes effect at the next
    /// IDR, which the sink asks for.
    pub fn set_upscale(&mut self, on: bool) {
        if self.upscale == on {
            return;
        }
        self.upscale = on;
        if self.session.take().is_some() {
            self.need_idr();
        }
    }

    /// Returns once every submitted frame has left the decoder (or after 2 s), for tests and for
    /// the end of a clip. Decoders may hold several frames for reordering; this drains them with
    /// an end-of-stream buffer and then closes the codec, so the next frame must be an IDR.
    pub fn flush(&mut self) {
        let Some(session) = self.session.as_ref() else {
            return;
        };
        let codec = &session.codec.0;
        self.shared.eos.store(false, Relaxed);
        if let Ok(DequeuedInputBufferResult::Buffer(b)) = codec.dequeue_input_buffer(FLUSH_WAIT) {
            let pts = self.shared.us(Instant::now());
            if codec.queue_input_buffer(b, 0, 0, pts, FLAG_END_OF_STREAM).is_ok() {
                let until = Instant::now() + FLUSH_WAIT;
                while !self.shared.eos.load(Relaxed) && Instant::now() < until {
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
        }
        // A drained codec takes no more input until it is reset; a fresh one opens at the next
        // IDR. (`AMediaCodec_flush` would cancel the output thread's dequeue mid-call.)
        self.session = None;
        self.need_idr();
    }

    /// The MediaCodec component decoding the stream, e.g. `c2.qti.hevc.decoder`.
    pub fn decoder_name(&self) -> Option<&str> {
        self.session.as_ref().map(|s| s.name.as_str())
    }

    /// The stream format from the last successful `configure`, updated by in-band changes.
    pub fn format(&self) -> Option<VideoFormat> {
        self.stream
    }

    fn need_idr(&mut self) {
        self.waiting_idr = true;
        self.shared.need_idr.store(true, Relaxed);
    }

    fn open(&self, format: &VideoFormat) -> Result<Session> {
        let shared = &self.shared;
        let generate = framegen::mode(self.framegen).filter(|_| !shared.framegen_failed.load(Relaxed));
        let (wanted, forced) = match setting("RP_MEDIA_UPSCALE", c"debug.rp.upscale").as_deref() {
            Some("sgsr") => (true, true),
            Some("off") => (false, false),
            _ => (self.upscale, false),
        };
        let upscale = Upscale {
            on: wanted && !shared.upscale_failed.load(Relaxed)
                // Without OpenGL there is no pass either.
                && !shared.framegen_failed.load(Relaxed),
            forced,
        };
        let window = self.window.as_ref();
        let s = match Session::new(format, &self.params, window, shared, generate, upscale) {
            // A decoder that will not render into the reader: the window itself, then.
            Err(_) if generate.is_some() || upscale.on => {
                let failed = if generate.is_some() { &shared.framegen_failed } else { &shared.upscale_failed };
                failed.store(true, Relaxed);
                Session::new(format, &self.params, window, shared, None, Upscale::default())?
            }
            opened => opened?,
        };
        shared.publish(gl::UpscaleState::default());
        let c = &self.shared.counters;
        SinkCounters::add(&c.sessions);
        c.width.store(format.width.into(), Relaxed);
        c.height.store(format.height.into(), Relaxed);
        c.pixel_format.store(fourcc(format.pixel_format()).into(), Relaxed);
        Ok(s)
    }

    /// Ok(true): a frame was counted (queued or dropped); Ok(false): nothing to decode.
    fn feed(&mut self, au: &[u8], arrival: Instant, entered: Instant) -> Result<bool> {
        let Some(format) = self.stream else {
            return Err(Error::NotConfigured);
        };
        let shared = Arc::clone(&self.shared);
        let c = &shared.counters;
        // The drawing thread gave up, or the upscale pass went over budget (and asked for an
        // IDR): the session that feeds it goes.
        if self.session.as_ref().is_some_and(|s| {
            (shared.framegen_failed.load(Relaxed) && s.framegen.is_some())
                || (shared.upscale_failed.load(Relaxed) && s.framegen.as_ref().is_some_and(|f| f.upscaling()))
        }) {
            self.session = None;
            self.need_idr();
        }
        let hevc = format.codec.is_hevc();
        let info = annexb_input_au(hevc, au, &mut self.params, &mut self.scratch, &mut self.input);
        if info.params_changed {
            match VideoFormat::from_param_sets(format.codec, &self.params) {
                Ok(new) => {
                    // The codec's csd and colour keys came from the old parameter sets.
                    if new != format {
                        self.session = None;
                    }
                    self.stream = Some(new);
                }
                Err(e) => {
                    SinkCounters::add(&c.submitted);
                    SinkCounters::add(&c.decode_errors);
                    self.need_idr();
                    return Err(e);
                }
            }
            if !info.irap {
                self.need_idr();
            }
        }
        match step(self.waiting_idr, &info) {
            Step::Skip => return Ok(false),
            Step::DropWaitingIdr => {
                SinkCounters::add(&c.submitted);
                SinkCounters::add(&c.dropped_waiting_idr);
                return Ok(true);
            }
            Step::Decode => SinkCounters::add(&c.submitted),
        }
        if self.session.is_none() {
            let format = self.stream.unwrap_or(format);
            match self.open(&format) {
                Ok(s) => self.session = Some(s),
                Err(e) => {
                    SinkCounters::add(&c.decode_errors);
                    self.need_idr();
                    return Err(e);
                }
            }
        }
        let pts = shared.us(entered);
        let slot = self.slot % IN_FLIGHT;
        self.slot = self.slot.wrapping_add(1);
        shared.lag_us[slot].store(entered.saturating_duration_since(arrival).as_micros() as u64, Relaxed);
        shared.pts[slot].store(pts, Relaxed);
        match self.queue(pts, info.irap) {
            Ok(true) => {
                self.waiting_idr = false;
                if info.irap {
                    shared.need_idr.store(false, Relaxed);
                }
                Ok(true)
            }
            Ok(false) => {
                // No input buffer free in time: this frame is lost and with it the reference
                // chain, so wait for the next IDR.
                SinkCounters::add(&c.dropped_by_decoder);
                self.need_idr();
                Ok(true)
            }
            Err(e) => {
                SinkCounters::add(&c.decode_errors);
                // The codec's state is unknown now: a fresh one at the next IDR.
                self.session = None;
                self.need_idr();
                Err(e)
            }
        }
    }

    /// Copies `self.input` into an input buffer and queues it. Ok(false): no buffer was free.
    fn queue(&mut self, pts: u64, irap: bool) -> Result<bool> {
        let Some(session) = self.session.as_ref() else {
            return Err(Error::NotConfigured);
        };
        let codec = &session.codec.0;
        let mut buf = match codec.dequeue_input_buffer(INPUT_WAIT) {
            Ok(DequeuedInputBufferResult::Buffer(b)) => b,
            Ok(DequeuedInputBufferResult::TryAgainLater) => return Ok(false),
            Err(e) => return Err(os("AMediaCodec_dequeueInputBuffer", e)),
        };
        let dst = buf.buffer_mut();
        if dst.len() < self.input.len() {
            // Hand the buffer back empty; the frame cannot be decoded.
            let _ = codec.queue_input_buffer(buf, 0, 0, pts, 0);
            return Err(Error::Unsupported("access unit larger than the decoder's input buffer"));
        }
        for (d, s) in dst.iter_mut().zip(&self.input) {
            d.write(*s);
        }
        let flags = if irap { FLAG_KEY_FRAME } else { 0 };
        codec
            .queue_input_buffer(buf, 0, self.input.len(), pts, flags)
            .map_err(|e| os("AMediaCodec_queueInputBuffer", e))?;
        Ok(true)
    }
}

impl VideoSink for McSink {
    fn configure(&mut self, codec: Codec, header: &[u8]) -> Result<VideoFormat> {
        let mut params = ParamSets::default();
        params.update_from_stream(codec.is_hevc(), header);
        let format = VideoFormat::from_param_sets(codec, &params)?;
        // A surface takes one producer, and a codec only lets go of it when deleted: the old
        // session goes first. A configure that fails leaves no codec; the next IDR of the old
        // stream opens one again (`feed`).
        self.session = None;
        self.need_idr();
        let old = std::mem::replace(&mut self.params, params);
        match self.open(&format) {
            Ok(s) => self.session = Some(s),
            Err(e) => {
                self.params = old;
                return Err(e);
            }
        }
        self.stream = Some(format);
        Ok(format)
    }

    fn submit(&mut self, au: &[u8], _frame_index: u16, _is_idr: Option<bool>, arrival: Instant) -> Result<()> {
        let entered = Instant::now();
        let result = self.feed(au, arrival, entered);
        if !matches!(result, Ok(false) | Err(Error::NotConfigured)) {
            let c = &self.shared.counters;
            let took = entered.elapsed().as_micros() as u64;
            SinkCounters::record(&c.last_submit_us, &c.submit_us_sum, took);
            c.max_submit_us.fetch_max(took, Relaxed);
        }
        result.map(|_| ())
    }

    fn request_idr(&self) -> bool {
        self.shared.need_idr.load(Relaxed)
    }

    fn stats(&self) -> SinkStats {
        self.shared.counters.snapshot()
    }

    /// Off: frames keep decoding and are released unrendered. On: the next decoded frame shows
    /// (a frame MediaCodec already released cannot be shown again).
    fn set_presenting(&mut self, on: bool) {
        self.shared.presenting.store(on, Relaxed);
    }
}

impl Drop for McSink {
    fn drop(&mut self) {
        // The codec renders into the window: stop it before the window reference goes.
        self.session = None;
        self.window = None;
    }
}
