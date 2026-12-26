//! Apple backend: VideoToolbox hardware decode → `CVPixelBuffer` (IOSurface) → Metal → `CAMetalLayer`.
//!
//! ```text
//! submit(au)                    the caller's thread
//!   Annex-B → length-prefixed, into a pooled input buffer        1 memcpy of compressed data
//!   CMBlockBuffer (wraps the pooled buffer) → CMSampleBuffer
//!   VTDecompressionSessionDecodeFrame (asynchronous: returns at once)
//!
//! output callback               a VideoToolbox thread
//!   a drawable is free → draw and present right here; else wait a few ms for one, then drop
//!   (`direct`); or leave the frame for the display link, newest wins (`link`)
//!
//! presented handler             a Metal thread, when a drawable reaches the screen
//!   glass-time accounting; gives the drawable's claim back
//!
//! draw
//!   CVPixelBuffer → CVMetalTextureCache: Y and CbCr planes as MTLTextures   no copy (IOSurface)
//!   one triangle, YUV → RGB, presentDrawable + commit             "presented"
//! ```
//!
//! # Threads
//!
//! * One thread owns the sink and calls `configure` / `submit` / `flush`. It can be any thread
//!   (the sink is `Send`); nothing here needs the main thread. `submit` does not wait for the
//!   decoder: it costs one copy of the compressed frame plus the hand-off.
//! * The decoder calls back on its own thread, one frame at a time in decode order, and presents
//!   right there when a drawable is free. It waits at most a few milliseconds for one and then
//!   drops the frame; under the display link it only leaves the frame for the next refresh.
//!   [`VtMetalSink::set_synchronous_decode`] moves the callback (and the present) inside `submit`
//!   on the caller's thread instead, for callers that dedicate a real-time thread to decoding.
//! * `request_idr` and `stats` only read atomics and are safe from any thread (`Sync`).
//! * Metal's own callbacks (drawable shown, command buffer completed) arrive on Metal's threads;
//!   they touch atomics, a short mutex and release CoreVideo objects, nothing else.
//!
//! The layer's geometry (`drawableSize`, `contentsScale`, frame) belongs to whoever owns the
//! layer, on the main thread as usual. The sink sets the pixel format, colour space, EDR state
//! and swap-queue behaviour, and letterboxes into whatever drawable size it finds.
//!
//! # Allocation
//!
//! Compressed data is copied once into a recycled buffer ([`SinkStats::input_buffers`] stops
//! growing after warm-up). What remains per frame are the small CoreFoundation / Metal objects
//! the APIs force on us (block buffer and sample buffer headers, command buffer, encoder, one
//! completion block). Decoded pixels are never copied on the CPU. The decode callback also
//! retains the newest frame (one buffer, replacing the previous one) for
//! [`VideoSink::last_frame`]; its pixels are read only when someone asks for a still.
//!
//! # Sources
//!
//! Behaviour is taken from the macOS SDK headers: `VTDecompressionSession.h`,
//! `VTDecompressionProperties.h`, `VTErrors.h`, `CMBlockBuffer.h`, `CMFormatDescription.h`,
//! `CVMetalTextureCache.h`, `CVPixelBuffer.h`, `CAMetalLayer.h`, `CAEDRMetadata.h`, `MTLDrawable.h`.

use std::cell::UnsafeCell;
use std::ffi::c_void;
use std::ptr::{self, NonNull};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use objc2_core_foundation::{CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType};
use objc2_core_media::{
    CMBlockBuffer, CMBlockBufferCustomBlockSource, CMFormatDescription, CMSampleBuffer,
    CMSampleTimingInfo, CMTime, CMTimeFlags, CMVideoFormatDescription,
    CMVideoFormatDescriptionCreateFromH264ParameterSets,
    CMVideoFormatDescriptionCreateFromHEVCParameterSets, CMVideoFormatDescriptionGetDimensions,
    kCMBlockBufferCustomBlockSourceVersion, kCMFormatDescriptionExtension_FullRangeVideo,
    kCMTimeInvalid, kCMVideoCodecType_H264, kCMVideoCodecType_HEVC,
};
use objc2_core_video::{
    CVImageBuffer, CVPixelBufferGetHeight, CVPixelBufferGetPixelFormatType, CVPixelBufferGetWidth,
    kCVPixelBufferIOSurfacePropertiesKey, kCVPixelBufferMetalCompatibilityKey,
    kCVPixelBufferPixelFormatTypeKey, kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
    kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
    kCVPixelFormatType_420YpCbCr10BiPlanarFullRange,
    kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange,
};
use objc2_video_toolbox::{
    VTDecodeFrameFlags, VTDecodeInfoFlags, VTDecompressionOutputCallbackRecord,
    VTDecompressionSession, VTIsHardwareDecodeSupported, VTSessionSetProperty,
    kVTDecompressionPropertyKey_RealTime, kVTInvalidSessionErr,
};

use crate::annexb::{self, ParamSets};
use crate::{Codec, Error, LastFrame, PixelFormat, Result, SinkStats, VideoFormat, VideoSink};

mod framegen;
pub mod pip;
mod hud;
mod ledger;
mod policy;
mod present;
mod realtime;
mod still;
#[cfg(target_os = "macos")]
pub mod window;

use Ordering::{Relaxed, SeqCst};
use policy::Event;
use present::{Presenter, Presenting};
use still::Newest;

/// FourCC of the decoder output for 8-bit streams (`'420v'`, NV12, video range).
pub const FOURCC_NV12: u32 = kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange;
/// FourCC of the decoder output for 10-bit streams (`'x420'`, P010 layout, video range).
pub const FOURCC_P010: u32 = kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange;

/// Input buffers the pool may hold, i.e. how many frames may sit in the decoder at once before
/// `submit` starts dropping. A healthy hardware decoder holds one or two.
const MAX_INPUT_BUFFERS: usize = 8;

/// Layout of the per-frame refcon: submit time in µs above bit 24 (40 bits, 12 days), the IDR
/// generation in bits 1..=23, the IRAP flag in bit 0. Times are compared modulo 2^40.
const REFCON_TIME_SHIFT: u32 = 24;
const REFCON_TIME_MASK: u64 = (1 << 40) - 1;
const IDR_GENERATION_MASK: u64 = (1 << 23) - 1;

/// Diagnostic: when set, `configure` leaves decoder creation to the first `submit` (the old
/// behaviour), for measuring what eager creation buys.
const LAZY_SESSION_ENV: &str = "RP_MEDIA_LAZY_SESSION";

/// Whether this machine has a hardware decoder for the codec at all (not for a specific profile;
/// `configure` plus the first IDR give the final answer).
pub fn hardware_decode_supported(codec: Codec) -> bool {
    let codec_type = if codec.is_hevc() {
        kCMVideoCodecType_HEVC
    } else {
        kCMVideoCodecType_H264
    };
    // SAFETY: plain query; any codec type value is allowed.
    unsafe { VTIsHardwareDecodeSupported(codec_type) }
}

/// [`VideoSink`] on VideoToolbox and Metal.
///
/// # Threading contract
///
/// * Create it anywhere, move it anywhere: it is `Send`, and no method needs the main thread.
///   Typical use: build it on the main thread next to the window
///   ([`VtMetalSink::with_layer`]), then move it into the network / assembly thread.
/// * `configure`, `submit` and `flush` take `&mut self`: one owning thread at a time.
/// * `submit` returns without waiting for the decoder (unless
///   [`set_synchronous_decode`](Self::set_synchronous_decode) is on). Decode-complete and present
///   run on a VideoToolbox thread.
/// * `request_idr`, `stats` and `format` take `&self` and may be called from any thread while
///   another one submits (`Sync`).
/// * Only the layer's geometry stays with the UI on the main thread; see the
///   [module docs](self).
pub struct VtMetalSink {
    shared: Arc<Shared>,
    stream: Option<Stream>,
    /// Parameter sets as last seen, from the header or in-band.
    params: ParamSets,
    session: Option<Session>,
    pool: InputPool,
    /// Submit-side view of "drop until the next IDR".
    waiting_idr: bool,
    synchronous: bool,
    /// The present thread (`rp-media-present`): the display link's, or the one that draws
    /// held frames (the kept one on `Visible` among them) and runs the recovery probe in
    /// `direct` mode.
    present_thread: Option<JoinHandle<()>>,
    /// Picture in Picture's copy of the stream ([`pip`]).
    mirror: pip::Mirror,
}

/// Everything derived from the current parameter sets.
struct Stream {
    codec: Codec,
    format: VideoFormat,
    desc: CFRetained<CMVideoFormatDescription>,
    full_range: bool,
}

// SAFETY: the sink owns its CoreFoundation / VideoToolbox objects exclusively and every use of
// them goes through `&mut self`, so moving the sink to another thread moves all access with it.
// These object types have no thread affinity (unlike AppKit views). The state shared with
// callback threads lives in `Shared`, which is `Sync` on its own terms.
unsafe impl Send for VtMetalSink {}
// SAFETY: the only `&self` methods are `request_idr`, `stats`, `format` and the test hook
// `inject_decode_failure`. `format` reads a field that can only change through `&mut self`; the
// others only touch atomics.
unsafe impl Sync for VtMetalSink {}

impl VtMetalSink {
    /// A sink that decodes and counts but shows nothing: for tests and benchmarks.
    pub fn headless() -> Self {
        Self::new(None)
    }

    /// A sink that presents into `layer`, a `CAMetalLayer *`.
    ///
    /// The sink retains the layer and sets its pixel format, colour space, EDR state, device
    /// (when unset), swap-queue depth and (macOS) `displaySyncEnabled = false`. The
    /// owner keeps `drawableSize` / `contentsScale` up to date. May be called on any thread.
    ///
    /// # Safety
    ///
    /// `layer` must be null (which is reported as an error) or point to a live Objective-C
    /// object. It does not need to outlive the call: the sink takes its own reference.
    pub unsafe fn with_layer(layer: *mut c_void) -> Result<Self> {
        // SAFETY: forwarded caller contract.
        let presenter = unsafe { Presenter::new(layer)? };
        let mut sink = Self::new(Some(presenter));
        let spawn = std::thread::Builder::new().name("rp-media-present".into());
        let spawned = if sink.shared.display_link {
            let shared = Arc::clone(&sink.shared);
            spawn.spawn(move || present::run_display_link(&shared))
        } else {
            let shared = Arc::downgrade(&sink.shared);
            let flight = sink.shared.flight.clone().expect("a presenter has a flight");
            spawn.spawn(move || present::run_present(&shared, &flight))
        };
        let thread =
            spawned.map_err(|_| Error::Unsupported("could not start the present thread"))?;
        sink.present_thread = Some(thread);
        Ok(sink)
    }

    fn new(presenter: Option<Presenter>) -> Self {
        let now = Instant::now();
        let display_link = presenter.as_ref().is_some_and(Presenter::uses_display_link);
        let flight = presenter.as_ref().map(Presenter::flight);
        // A headless sink has no drawables, but hides all the same.
        let presenting = presenter.as_ref().map_or_else(
            || Presenting::new(ledger::DrawableLedger::depth(None, false)),
            Presenter::presenting,
        );
        let framegen = (presenter.is_some() && !display_link)
            .then(framegen::FrameGen::new)
            .flatten();
        let shared = Arc::new(Shared {
            // Start the clock a little in the past so an `arrival` taken just before the sink
            // existed still maps to a non-negative offset.
            epoch: now.checked_sub(Duration::from_secs(60)).unwrap_or(now),
            counters: Arc::new(Counters::default()),
            need_idr: AtomicBool::new(false),
            idr_generation: AtomicU64::new(0),
            decode_failed: AtomicBool::new(false),
            presenter: presenter.map(Mutex::new),
            flight,
            display_link,
            mailbox: Mutex::new(None),
            present_stop: AtomicBool::new(false),
            presenting,
            newest: Arc::new(Newest::new()),
            framegen,
        });
        if let Some(framegen) = &shared.framegen {
            framegen.spawn(Arc::downgrade(&shared));
        }
        Self {
            shared,
            stream: None,
            params: ParamSets::default(),
            session: None,
            pool: InputPool::default(),
            waiting_idr: true,
            synchronous: false,
            present_thread: None,
            mirror: pip::Mirror::default(),
        }
    }

    /// Test hook: behaves as if the decoder had just reported a failed frame.
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)]
    pub fn inject_decode_failure(&self) {
        self.shared.decode_error();
    }

    /// Chooses where decode-complete and present run. Off (the default): on a VideoToolbox
    /// thread, and `submit` returns as soon as the frame is handed over. On: inside `submit`, on
    /// the calling thread, which then blocks for the whole decode and present of each frame but
    /// keeps both at its own (ideally real-time) priority.
    pub fn set_synchronous_decode(&mut self, on: bool) {
        self.synchronous = on;
    }

    /// The format of the current stream, once configured. In-band parameter set changes update it.
    pub fn format(&self) -> Option<VideoFormat> {
        self.stream.as_ref().map(|s| s.format)
    }

    /// Blocks until every submitted frame has left the decoder (and, with a layer, been
    /// presented or dropped). Call before reading final stats or tearing down.
    pub fn flush(&mut self) {
        if let Some(session) = &self.session {
            session.wait();
        }
    }

    /// Rebuilds the format description from `self.params` and drops the decoder session if it
    /// cannot take the new format. Leaves `self.stream` untouched on error.
    fn apply_params(&mut self, codec: Codec) -> Result<VideoFormat> {
        let mut format = VideoFormat::from_param_sets(codec, &self.params)?;
        let desc = format_description(codec, &self.params)?;
        // SAFETY: `desc` is a valid video format description.
        let dims = unsafe { CMVideoFormatDescriptionGetDimensions(&desc) };
        // CoreMedia built the description the decoder will use, so its picture size wins over
        // our own SPS reading should the two ever differ.
        if dims.width > 0 && dims.height > 0 {
            format.width = dims.width as u32;
            format.height = dims.height as u32;
        }
        let full_range = full_range_flag(&desc);

        if let Some(session) = &self.session {
            let same_output = self.stream.as_ref().is_some_and(|old| {
                old.format.pixel_format() == format.pixel_format() && old.full_range == full_range
            });
            if !same_output || !session.accepts(&desc) {
                self.session = None; // waits for in-flight frames, then invalidates
            }
        }
        if let Some(presenter) = &self.shared.presenter {
            lock(presenter).configure(&format, full_range)?;
        }
        self.shared.newest.set_color(format.color);
        self.stream = Some(Stream {
            codec,
            format,
            desc,
            full_range,
        });
        Ok(format)
    }

    /// Creates the decoder session for the current stream unless there is one.
    fn ensure_session(&mut self) -> Result<()> {
        if self.session.is_some() {
            return Ok(());
        }
        let Some(stream) = &self.stream else {
            return Err(Error::NotConfigured);
        };
        let session = Session::new(stream, &self.shared)?;
        self.shared.counters.sessions.fetch_add(1, Relaxed);
        self.session = Some(session);
        Ok(())
    }

    fn need_idr(&mut self) {
        self.waiting_idr = true;
        self.shared.raise_idr();
    }

    /// The body of `submit`. `Ok(false)`: `au` held no picture and was not counted as a frame.
    fn feed(&mut self, au: &[u8], arrival: Instant, entered: Instant) -> Result<bool> {
        let Some(codec) = self.stream.as_ref().map(|s| s.codec) else {
            return Err(Error::NotConfigured);
        };
        let shared = Arc::clone(&self.shared);
        let counters = &shared.counters;
        if shared.decode_failed.swap(false, Relaxed) {
            self.waiting_idr = true;
        }
        let mirrored = self.mirror.refresh();
        // Off screen with Picture in Picture: the system draws the picture from our copy, and
        // our own decoder may not run in the background. Its reference chain breaks here, so it
        // waits for an IDR once the picture is back, asked for only then.
        let mirror_only = mirrored && shared.hidden();
        if mirror_only && self.session.take().is_some() {
            self.waiting_idr = true;
        }
        if self.waiting_idr && !mirror_only {
            // Whatever cleared the public flag meanwhile, frames are being dropped: keep asking.
            shared.need_idr.store(true, SeqCst);
        }

        let Some(slot) = self.pool.acquire(counters) else {
            // Every buffer is still inside the decoder: it is not keeping up. Skip this frame
            // (which breaks the reference chain, hence the IDR) rather than queue behind it.
            counters.submitted.fetch_add(1, Relaxed);
            counters.dropped_by_decoder.fetch_add(1, Relaxed);
            self.need_idr();
            return Ok(true);
        };
        // SAFETY: `acquire` handed us the slot, so we are its only user until it is released
        // (see `Slot`).
        let buf = unsafe { &mut *slot.buf.get() };
        let info = annexb::convert_au(codec.is_hevc(), au, &mut self.params, buf);

        if info.params_changed {
            // New parameter sets only take effect at an IDR; anything else cannot be decoded
            // against them. `apply_params` drops the session when the output format changes.
            if let Err(e) = self.apply_params(codec) {
                slot.release();
                counters.submitted.fetch_add(1, Relaxed);
                counters.decode_errors.fetch_add(1, Relaxed);
                self.need_idr();
                return Err(e);
            }
            if !info.irap {
                self.need_idr();
            }
        }
        if info.slices == 0 {
            slot.release();
            return Ok(false); // parameter sets / SEI only: nothing to decode
        }
        counters.submitted.fetch_add(1, Relaxed);
        if mirrored && let Some(stream) = &self.stream {
            let fed = self.mirror.feed(buf, &stream.desc, info.irap);
            if fed == pip::Fed::AskIdr {
                // Without bumping the generation: frames already in our decoder stay good.
                shared.need_idr.store(true, SeqCst);
            } else if fed == pip::Fed::Idr && mirror_only {
                // Only our decoder clears the flag, and it isn't running: the request would
                // repeat for the whole stay in the small window. Coming back raises it again
                // (`waiting_idr`).
                shared.need_idr.store(false, SeqCst);
            }
        }
        if mirror_only {
            slot.release();
            counters.skipped_hidden.fetch_add(1, Relaxed);
            return Ok(true);
        }
        if self.waiting_idr && !info.irap {
            slot.release();
            counters.dropped_waiting_idr.fetch_add(1, Relaxed);
            return Ok(true);
        }

        let Some(stream) = &self.stream else {
            slot.release();
            return Err(Error::NotConfigured);
        };
        if self.session.is_none() {
            match Session::new(stream, &shared) {
                Ok(session) => {
                    counters.sessions.fetch_add(1, Relaxed);
                    self.session = Some(session);
                }
                Err(e) => {
                    slot.release();
                    counters.decode_errors.fetch_add(1, Relaxed);
                    self.need_idr();
                    return Err(e);
                }
            }
        }
        let sample = match sample_buffer(slot, &stream.desc, shared.us(arrival)) {
            Ok(sample) => sample,
            Err(e) => {
                counters.decode_errors.fetch_add(1, Relaxed);
                self.need_idr();
                return Err(e);
            }
        };
        let Some(session) = &self.session else {
            return Err(Error::NotConfigured); // unreachable: created just above
        };
        self.waiting_idr = false;

        let flags = if self.synchronous {
            // VTDecompressionSession.h: with no flags the output callback has run before
            // DecodeFrame returns.
            VTDecodeFrameFlags::empty()
        } else {
            VTDecodeFrameFlags::Frame_EnableAsynchronousDecompression
        };
        let errors_before = counters.callback_errors.load(Relaxed);
        let refcon = ((shared.us(entered) & REFCON_TIME_MASK) << REFCON_TIME_SHIFT)
            | (shared.idr_generation() << 1)
            | u64::from(info.irap);
        // SAFETY: `sample` is a valid sample buffer for this session's format. The refcon is an
        // integer in disguise and is never dereferenced.
        let status = unsafe {
            session.vt.decode_frame(
                &sample,
                flags,
                refcon as usize as *mut c_void,
                ptr::null_mut(),
            )
        };
        if status != 0 {
            // The failure may have reached the output callback as well, in either mode:
            // VTDecompressionSession.h (lines 170-172) only says an asynchronous DecodeFrame
            // "may return before the output callback function is called". Count it once.
            if counters.callback_errors.load(Relaxed) == errors_before {
                counters.decode_errors.fetch_add(1, Relaxed);
            }
            if status == kVTInvalidSessionErr {
                // The system tore the decoder down (app backgrounded, GPU reset, ...). Build a
                // fresh one at the next IDR.
                self.session = None;
            }
            self.need_idr();
            return Err(Error::Os {
                call: "VTDecompressionSessionDecodeFrame",
                status,
            });
        }
        Ok(true)
    }
}

impl VideoSink for VtMetalSink {
    fn configure(&mut self, codec: Codec, header: &[u8]) -> Result<VideoFormat> {
        let mut params = ParamSets::default();
        params.update_from_stream(codec.is_hevc(), header);
        if !params.is_complete(codec.is_hevc()) {
            return Err(Error::MissingParameterSets);
        }
        let previous = std::mem::replace(&mut self.params, params);
        let codec_changed = self.stream.as_ref().is_some_and(|s| s.codec != codec);
        match self.apply_params(codec) {
            Ok(format) => {
                if codec_changed {
                    self.session = None;
                }
                self.need_idr();
                if let Some(flight) = &self.shared.flight {
                    // New stream: the layer gets a fresh try.
                    flight.step(self.shared.us(Instant::now()), policy::Event::Configure);
                }
                // Build the decoder now, while the caller still waits for the first IDR, so
                // the first `submit` does not pay for it. A failure is not reported here:
                // the first `submit` tries again and returns the error.
                if std::env::var_os(LAZY_SESSION_ENV).is_none() {
                    let _ = self.ensure_session();
                }
                Ok(format)
            }
            Err(e) => {
                self.params = previous;
                Err(e)
            }
        }
    }

    fn submit(
        &mut self,
        au: &[u8],
        _frame_index: u16,
        _is_idr: Option<bool>,
        arrival: Instant,
    ) -> Result<()> {
        let entered = Instant::now();
        let result = self.feed(au, arrival, entered);
        if !matches!(result, Ok(false) | Err(Error::NotConfigured)) {
            let counters = &self.shared.counters;
            let took = entered.elapsed().as_micros() as u64;
            Counters::record(&counters.last_submit_us, &counters.submit_us_sum, took);
            counters.max_submit_us.fetch_max(took, Relaxed);
        }
        result.map(|_| ())
    }

    fn request_idr(&self) -> bool {
        self.shared.need_idr.load(Relaxed)
    }

    fn stats(&self) -> SinkStats {
        let mut stats = self.shared.counters.snapshot(self.shared.us(Instant::now()));
        if let Some(flight) = &self.shared.flight {
            let policy = flight.snapshot();
            stats.layer_probes = policy.probes;
            stats.layer_recoveries = policy.recoveries;
        }
        stats
    }

    fn set_presenting(&mut self, on: bool) {
        let shared = &self.shared;
        // Never draws on this thread. Showing settles the gate (one drawable in flight until a
        // frame reaches the glass); the frame kept while hidden becomes the held frame, in the
        // same step under the policy's lock, and the present thread draws it, so no newer frame
        // decoded meanwhile can be covered by it. Under the display link the kept frame goes
        // to the mailbox. Hiding makes a held frame the kept one.
        let hold_kept = match &shared.flight {
            Some(flight) if on && !shared.display_link => Some(flight.next_id()),
            _ => None,
        };
        let event = if on {
            Event::Visible { hold_kept }
        } else {
            Event::Hidden
        };
        let now = shared.us(Instant::now());
        let applied = match &shared.flight {
            Some(flight) => flight.apply(now, event, None),
            None => lock(&shared.presenting).apply(now, event, None),
        };
        if applied.passed_over.is_some() {
            shared.counters.skipped_hidden.fetch_add(1, Relaxed);
        }
        if let Some(why) = applied.evicted_reason() {
            // A held generated frame given up on hiding, or a held frame older than the kept
            // one on showing (`Settling`).
            shared.counters.skips.add(why);
        }
        if let Some(mut frame) = applied.show {
            // Shown late on purpose: presented, but kept out of the latency sums.
            frame.times.timed = false;
            frame.queued = Instant::now();
            shared.show(frame);
        }
    }

    fn last_frame(&self) -> Option<Arc<dyn LastFrame>> {
        Some(self.shared.newest.clone())
    }
}

impl Drop for VtMetalSink {
    fn drop(&mut self) {
        // Tear the session down (which waits for callbacks) before `shared` can go away.
        self.session = None;
        self.shared.present_stop.store(true, Relaxed);
        if let Some(flight) = &self.shared.flight {
            flight.wake_all();
        }
        if let Some(thread) = self.present_thread.take() {
            let _ = thread.join();
        }
        if let Some(framegen) = &self.shared.framegen {
            framegen.stop();
        }
        lock(&self.shared.mailbox).take();
        let frames = lock(&self.shared.presenting).take_frames();
        drop(frames);
    }
}

/// State reachable from the decoder's output callback.
struct Shared {
    epoch: Instant,
    counters: Arc<Counters>,
    /// The public "please send an IDR" signal.
    need_idr: AtomicBool,
    /// Bumped by every event that needs an IDR. A decoded IDR clears `need_idr` only if it was
    /// submitted under the current value, so an IDR from before the latest event cannot.
    idr_generation: AtomicU64,
    /// Callback → submit thread: a frame failed, drop until the next IDR.
    decode_failed: AtomicBool,
    /// `None` when headless. Held while a frame is drawn and while `configure` runs; the
    /// callbacks that draw give up rather than wait on it for long.
    presenter: Option<Mutex<Presenter>>,
    /// The presenter's drawable bookkeeping, reachable without the presenter lock.
    flight: Option<Arc<present::Flight>>,
    /// True when a display link draws from `mailbox` (the iOS default unless the stream starts
    /// with frame generation asked for); false when the decode callback and the presented
    /// handler draw.
    display_link: bool,
    /// The newest decoded frame not yet drawn. The decode callback fills it, the display link
    /// empties it; neither holds the lock for longer than the swap.
    mailbox: Mutex<Option<Frame>>,
    /// Tells the display-link thread to wind up.
    present_stop: AtomicBool,
    /// The present policy, which also says whether the sink is hidden (`set_presenting`), and
    /// the newest frame kept while it is. The presenter's flight shares it; a headless sink has
    /// its own.
    presenting: Arc<Mutex<Presenting>>,
    /// The newest decoded frame, hidden or not, for [`VideoSink::last_frame`].
    newest: Arc<Newest>,
    /// Generated frames: while they are asked for, decoded frames go through this thread on
    /// their way to the presenter. `None` under `display_link` and where the system lacks the
    /// processor.
    framegen: Option<Arc<framegen::FrameGen>>,
}

// SAFETY: everything in `Shared` is atomics or immutable except `Presenter`, whose Metal /
// CoreAnimation objects are only touched while holding the mutex. Metal devices, queues and
// pipeline states are documented thread-safe, and `-[CAMetalLayer nextDrawable]` is meant to be
// called from a render thread; the layer properties the presenter sets are not touched by the
// sink anywhere else.
unsafe impl Send for Shared {}
// SAFETY: as above; shared access is to atomics and to the mutex.
unsafe impl Sync for Shared {}

impl Shared {
    /// Something broke the reference chain: ask for an IDR, and make older IDRs not count.
    fn raise_idr(&self) {
        self.idr_generation.fetch_add(1, SeqCst);
        self.need_idr.store(true, SeqCst);
    }

    /// The generation a frame submitted now travels with (as much of it as fits the refcon).
    fn idr_generation(&self) -> u64 {
        self.idr_generation.load(SeqCst) & IDR_GENERATION_MASK
    }

    /// An IDR submitted under `generation` decoded cleanly.
    fn irap_decoded(&self, generation: u64) {
        if self.idr_generation() == generation {
            self.need_idr.store(false, SeqCst);
            if self.idr_generation() != generation {
                self.need_idr.store(true, SeqCst); // a new request raced with the clear
            }
        }
    }

    /// A frame failed to decode: count it, gate the submit side, ask for an IDR.
    fn decode_error(&self) {
        self.counters.decode_errors.fetch_add(1, Relaxed);
        self.decode_failed.store(true, Relaxed);
        self.raise_idr();
    }

    /// Not presenting: between `set_presenting(false)` and `set_presenting(true)`.
    fn hidden(&self) -> bool {
        lock(&self.presenting).snapshot().hidden
    }

    /// Hands a decoded frame to whichever present path this sink uses.
    fn show(&self, frame: Frame) {
        if self.display_link {
            // Newest frame wins: the display link draws what is here at its next callback.
            let unshown = lock(&self.mailbox).replace(frame);
            if unshown.is_some() {
                self.counters.dropped_superseded.fetch_add(1, Relaxed);
            }
        } else {
            let superseded = match self.framegen.as_ref().zip(self.flight.as_ref()) {
                Some((framegen, flight)) => framegen.route(self, flight, frame),
                None => {
                    present::on_frame(self, frame);
                    0
                }
            };
            if superseded > 0 {
                self.counters.dropped_superseded.fetch_add(superseded, Relaxed);
            }
        }
    }

    /// Microseconds since the sink's epoch.
    fn us(&self, t: Instant) -> u64 {
        t.saturating_duration_since(self.epoch).as_micros() as u64
    }
}

/// `QOS_CLASS_USER_INTERACTIVE` from `<sys/qos.h>`.
const QOS_CLASS_USER_INTERACTIVE: u32 = 0x21;

unsafe extern "C" {
    /// `<pthread/qos.h>`: sets the calling thread's quality-of-service class.
    fn pthread_set_qos_class_self_np(qos_class: u32, relative_priority: i32) -> i32;
}

/// Sets the calling thread to the class the system gives to drawing: the processor's work is
/// scheduled at its caller's priority, and a frame is due on screen within milliseconds.
fn interactive_qos() {
    // SAFETY: changes only the calling thread; the class constant is from <sys/qos.h>.
    unsafe { pthread_set_qos_class_self_np(QOS_CLASS_USER_INTERACTIVE, 0) };
}

/// Locks without ever panicking: a poisoned lock still guards valid data here.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[derive(Default)]
struct Counters {
    submitted: AtomicU64,
    decoded: AtomicU64,
    presented: AtomicU64,
    dropped_waiting_idr: AtomicU64,
    dropped_by_decoder: AtomicU64,
    /// Frames not drawn, by reason; `dropped_no_drawable` is their real-frame sum.
    skips: crate::skip::SkipCounters,
    /// [`SinkStats::max_claim_to_shown_us`].
    max_claim_to_shown_us: AtomicU64,
    /// The same time per one-second window: [`SinkStats::claim_shown_p50_us`], `p90` and `p10`.
    claim_to_shown: crate::latency::LatencyHistogram,
    dropped_superseded: AtomicU64,
    /// Decoded frames frame generation forgets when it hands presenting back (a frame or two
    /// each time). Reported as superseded, but kept apart from `dropped_superseded` because
    /// the picture-filter governor reads that one: these are the cost of switching, not a
    /// sign that the GPU is behind.
    dropped_handover: AtomicU64,
    /// [`SinkStats::framegen_uncounted`].
    framegen_uncounted: AtomicU64,
    /// [`SinkStats::framegen_left_out`].
    framegen_left_out: AtomicU64,
    /// [`SinkStats::replaced_held`].
    replaced_held: AtomicU64,
    skipped_hidden: AtomicU64,
    display_ticks: AtomicU64,
    /// [`SinkStats::frames_generated`].
    generated: AtomicU64,
    /// [`SinkStats::framegen_behind`].
    framegen_behind: AtomicBool,
    decode_errors: AtomicU64,
    /// Subset of `decode_errors` that was counted by the output callback.
    callback_errors: AtomicU64,
    sessions: AtomicU64,
    input_buffers: AtomicU64,
    last_submit_us: AtomicU64,
    submit_us_sum: AtomicU64,
    max_submit_us: AtomicU64,
    last_decode_us: AtomicU64,
    decode_us_sum: AtomicU64,
    last_present_us: AtomicU64,
    present_us_sum: AtomicU64,
    last_total_us: AtomicU64,
    total_us_sum: AtomicU64,
    on_glass: AtomicU64,
    glass_unreported: AtomicU64,
    last_glass_us: AtomicU64,
    glass_us_sum: AtomicU64,
    max_drawable_wait_us: AtomicU64,
    width: AtomicU32,
    height: AtomicU32,
    pixel_format: AtomicU32,
}

impl Counters {
    /// The counters at `now_us` (µs since the sink's epoch), for the windowed percentiles.
    fn snapshot(&self, now_us: u64) -> SinkStats {
        let dropped_waiting_idr = self.dropped_waiting_idr.load(Relaxed);
        let dropped_by_decoder = self.dropped_by_decoder.load(Relaxed);
        let skips = self.skips.snapshot();
        let dropped_no_drawable = skips.real_drops();
        let dropped_superseded =
            self.dropped_superseded.load(Relaxed) + self.dropped_handover.load(Relaxed);
        SinkStats {
            frames_submitted: self.submitted.load(Relaxed),
            frames_decoded: self.decoded.load(Relaxed),
            frames_presented: self.presented.load(Relaxed),
            frames_dropped: dropped_waiting_idr
                + dropped_by_decoder
                + dropped_no_drawable
                + dropped_superseded,
            dropped_waiting_idr,
            dropped_by_decoder,
            dropped_no_drawable,
            skips,
            max_claim_to_shown_us: self.max_claim_to_shown_us.load(Relaxed),
            claim_shown_p10_us: self.claim_to_shown.percentile_us(now_us, 10),
            claim_shown_p50_us: self.claim_to_shown.percentile_us(now_us, 50),
            claim_shown_p90_us: self.claim_to_shown.percentile_us(now_us, 90),
            dropped_superseded,
            dropped_handover: self.dropped_handover.load(Relaxed),
            framegen_uncounted: self.framegen_uncounted.load(Relaxed),
            framegen_left_out: self.framegen_left_out.load(Relaxed),
            replaced_held: self.replaced_held.load(Relaxed),
            skipped_hidden: self.skipped_hidden.load(Relaxed),
            display_ticks: self.display_ticks.load(Relaxed),
            frames_generated: self.generated.load(Relaxed),
            framegen_behind: self.framegen_behind.load(Relaxed),
            decode_errors: self.decode_errors.load(Relaxed),
            frame_copies: 0,
            software_decode_samples: 0,
            gpu_copies: 0,
            layer_probes: 0,
            layer_recoveries: 0,
            sessions_created: self.sessions.load(Relaxed),
            input_buffers: self.input_buffers.load(Relaxed),
            last_submit_us: self.last_submit_us.load(Relaxed),
            submit_us_sum: self.submit_us_sum.load(Relaxed),
            max_submit_us: self.max_submit_us.load(Relaxed),
            last_decode_us: self.last_decode_us.load(Relaxed),
            decode_us_sum: self.decode_us_sum.load(Relaxed),
            last_present_us: self.last_present_us.load(Relaxed),
            present_us_sum: self.present_us_sum.load(Relaxed),
            last_total_us: self.last_total_us.load(Relaxed),
            total_us_sum: self.total_us_sum.load(Relaxed),
            frames_on_glass: self.on_glass.load(Relaxed),
            frames_glass_unreported: self.glass_unreported.load(Relaxed),
            last_glass_us: self.last_glass_us.load(Relaxed),
            glass_us_sum: self.glass_us_sum.load(Relaxed),
            max_drawable_wait_us: self.max_drawable_wait_us.load(Relaxed),
            width: self.width.load(Relaxed),
            height: self.height.load(Relaxed),
            pixel_format: self.pixel_format.load(Relaxed),
        }
    }

    fn record(last: &AtomicU64, sum: &AtomicU64, value: u64) {
        last.store(value, Relaxed);
        sum.fetch_add(value, Relaxed);
    }
}

/// Timestamps of one frame, in microseconds since the sink's epoch.
#[derive(Debug, Clone, Copy)]
struct FrameTimes {
    arrival_us: u64,
    decoded_us: u64,
    /// False for a frame presented but left out of the latency sums: one shown late on
    /// purpose (kept while hidden), or a generated one, which has no arrival of its own.
    timed: bool,
    /// When to put it on screen, in seconds on the `CACurrentMediaTime` clock; 0 for as soon
    /// as it is drawn. Only the frame-generation path schedules frames.
    present_at: f64,
    /// The value the presenter's shared event must reach before the picture is sampled: the
    /// GPU is still writing it until then (see `hud`). 0 for a picture that is complete.
    ready: u64,
}

/// A decoded frame waiting for the display.
struct Frame {
    image: CFRetained<CVImageBuffer>,
    times: FrameTimes,
    /// When the decode callback handed it over: the start of its wait for a drawable.
    queued: Instant,
}

// SAFETY: a decoded `CVPixelBuffer` is a reference-counted CoreFoundation object without thread
// affinity; nothing writes to it after the decoder hands it over, and retain / release are
// thread-safe. The other field is plain data.
unsafe impl Send for Frame {}

/// VideoToolbox output callback: a decoder thread, or the submitting thread in synchronous mode.
/// Must not panic (it is called from C).
unsafe extern "C-unwind" fn on_decoded(
    output_refcon: *mut c_void,
    frame_refcon: *mut c_void,
    status: i32,
    info: VTDecodeInfoFlags,
    image: *mut CVImageBuffer,
    pts: CMTime,
    duration: CMTime,
) {
    // Nothing in `decoded` is expected to panic, but if it ever does the panic must not unwind
    // into VideoToolbox: lose the frame instead.
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: the arguments are passed on unchanged, under the same contract.
        unsafe {
            decoded(
                output_refcon,
                frame_refcon,
                status,
                info,
                image,
                pts,
                duration,
            )
        }
    }));
}

/// The body of [`on_decoded`].
///
/// # Safety
///
/// As for a `VTDecompressionOutputCallback`: `output_refcon` is the session's `Shared` and
/// `image`, when non-null, is a valid pixel buffer for the duration of the call.
unsafe fn decoded(
    output_refcon: *mut c_void,
    frame_refcon: *mut c_void,
    status: i32,
    info: VTDecodeInfoFlags,
    image: *mut CVImageBuffer,
    pts: CMTime,
    _duration: CMTime,
) {
    // SAFETY: `output_refcon` is the `Arc<Shared>` pointer the session was created with; the
    // session holds a strong reference for as long as it can call back (see `Session`).
    let shared = unsafe { &*output_refcon.cast::<Shared>() };
    let counters = &shared.counters;
    let decoded_us = shared.us(Instant::now());
    let refcon = frame_refcon as usize as u64;
    let (submit_us, irap) = (refcon >> REFCON_TIME_SHIFT, refcon & 1 == 1);
    let idr_generation = (refcon >> 1) & IDR_GENERATION_MASK;

    if status != 0 {
        counters.callback_errors.fetch_add(1, Relaxed);
        shared.decode_error();
        return;
    }
    // SAFETY: when non-null, `image` is a valid pixel buffer for the duration of the callback.
    let Some(image) = (unsafe { image.as_ref() }) else {
        // No error and no image: the decoder skipped the frame (kVTDecodeInfo_FrameDropped).
        counters.dropped_by_decoder.fetch_add(1, Relaxed);
        // A dropped leading frame after a sync frame, or one decoded but not handed over, leaves
        // the reference chain intact (VTErrors.h, VTDecodeInfoFlags): no IDR needed.
        let harmless =
            VTDecodeInfoFlags::SkippedLeadingFrameDropped | VTDecodeInfoFlags::FrameInterrupted;
        if !info.intersects(harmless) {
            // Later frames may reference the missing one: gate until the next IDR.
            shared.decode_failed.store(true, Relaxed);
            shared.raise_idr();
        }
        return;
    };

    counters.decoded.fetch_add(1, Relaxed);
    Counters::record(
        &counters.last_decode_us,
        &counters.decode_us_sum,
        (decoded_us & REFCON_TIME_MASK).wrapping_sub(submit_us) & REFCON_TIME_MASK,
    );
    counters
        .width
        .store(CVPixelBufferGetWidth(image) as u32, Relaxed);
    counters
        .height
        .store(CVPixelBufferGetHeight(image) as u32, Relaxed);
    counters
        .pixel_format
        .store(CVPixelBufferGetPixelFormatType(image), Relaxed);
    if irap {
        shared.irap_decoded(idr_generation);
    }
    shared.newest.keep(image);

    // The presentation timestamp carried the arrival time through the decoder.
    let arrival_us = if pts.flags.contains(CMTimeFlags::Valid) {
        pts.value.max(0) as u64
    } else {
        submit_us & REFCON_TIME_MASK
    };
    let times = FrameTimes {
        arrival_us,
        decoded_us,
        timed: true,
        present_at: 0.0,
        ready: 0,
    };
    let frame = shared.presenter.as_ref().map(|_| Frame {
        image: objc2_core_foundation::Type::retain(image),
        times,
        queued: Instant::now(),
    });
    // Asked under the lock `set_presenting` sends `Visible` under, so no frame can be left
    // kept once presenting has resumed. While hidden the frame is decoded, so later frames
    // still have their references, but not drawn: no drawable is taken. The newest one is
    // kept for the moment presenting resumes.
    // Bound first: the guard is released before a replaced kept frame is dropped below.
    let decoded = lock(&shared.presenting).decoded(decoded_us, frame);
    let frame = match decoded {
        present::Decoded::Show(frame) => frame,
        present::Decoded::Hidden {
            passed_over,
            evicted,
        } => {
            drop(evicted); // released outside the lock
            if passed_over {
                counters.skipped_hidden.fetch_add(1, Relaxed);
            }
            return;
        }
    };
    match frame {
        None => Counters::record(
            &counters.last_total_us,
            &counters.total_us_sum,
            decoded_us.saturating_sub(arrival_us),
        ),
        Some(frame) => shared.show(frame),
    }
}

/// An owned decompression session. Dropping it waits for in-flight frames and invalidates it.
struct Session {
    vt: CFRetained<VTDecompressionSession>,
    /// The strong reference behind the callback's refcon pointer.
    _shared: Arc<Shared>,
}

impl Session {
    fn new(stream: &Stream, shared: &Arc<Shared>) -> Result<Self> {
        let fourcc = match (stream.format.pixel_format(), stream.full_range) {
            (PixelFormat::Nv12, false) => kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
            (PixelFormat::Nv12, true) => kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
            (PixelFormat::P010, false) => kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange,
            (PixelFormat::P010, true) => kCVPixelFormatType_420YpCbCr10BiPlanarFullRange,
        };
        // Ask for the decoder's native layout (so VideoToolbox inserts no conversion), backed by
        // an IOSurface and usable as a Metal texture.
        let format_number = CFNumber::new_i32(fourcc as i32);
        let io_surface_props = CFDictionary::<CFString, CFType>::empty();
        // SAFETY: CoreVideo's own key constants, read-only statics.
        let keys = unsafe {
            [
                kCVPixelBufferPixelFormatTypeKey,
                kCVPixelBufferIOSurfacePropertiesKey,
                kCVPixelBufferMetalCompatibilityKey,
            ]
        };
        let values: [&CFType; 3] = [
            format_number.as_ref(),
            io_surface_props.as_ref(),
            CFBoolean::new(true).as_ref(),
        ];
        let attrs = CFDictionary::from_slices(&keys, &values);

        let callback = VTDecompressionOutputCallbackRecord {
            decompressionOutputCallback: Some(on_decoded),
            decompressionOutputRefCon: Arc::as_ptr(shared).cast_mut().cast(),
        };
        let mut out: *mut VTDecompressionSession = ptr::null_mut();
        // SAFETY: all arguments are valid for the call; the dictionaries hold the value types
        // their keys document; `callback` is copied by the session; `out` receives a +1 object.
        // The refcon stays valid because `Session` keeps an `Arc<Shared>` until after
        // invalidation.
        let status = unsafe {
            VTDecompressionSession::create(
                None,
                &stream.desc,
                decoder_specification()
                    .as_deref()
                    .map(CFDictionary::as_opaque),
                Some(attrs.as_opaque()),
                &callback,
                NonNull::from(&mut out),
            )
        };
        let Some(vt) = NonNull::new(out).filter(|_| status == 0) else {
            return Err(Error::Os {
                call: "VTDecompressionSessionCreate",
                status,
            });
        };
        // SAFETY: `vt` came from a Create function, so we own one reference.
        let vt = unsafe { CFRetained::from_raw(vt) };
        // RealTime defaults to true (VTDecompressionProperties.h); set it anyway so the intent
        // survives a change of default. A failure here is not worth failing the stream for.
        // SAFETY: valid session, VideoToolbox's own key, a CFBoolean value as the key requires.
        unsafe {
            VTSessionSetProperty(
                &vt,
                kVTDecompressionPropertyKey_RealTime,
                Some(CFBoolean::new(true)),
            );
        }
        Ok(Self {
            vt,
            _shared: Arc::clone(shared),
        })
    }

    fn accepts(&self, desc: &CMVideoFormatDescription) -> bool {
        // SAFETY: both objects are valid.
        unsafe { self.vt.can_accept_format_description(desc) }
    }

    fn wait(&self) {
        // SAFETY: valid session; blocks until pending output callbacks have returned.
        unsafe { self.vt.wait_for_asynchronous_frames() };
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.wait();
        // SAFETY: valid session. After invalidation it makes no further callbacks, so releasing
        // `_shared` (which happens after this body) cannot leave the refcon dangling.
        unsafe { self.vt.invalidate() };
    }
}

/// `{ RequireHardwareAcceleratedVideoDecoder: true }` on macOS. iOS has no software fallback for
/// these codecs to exclude, and the key only exists there from iOS 17.
fn decoder_specification() -> Option<CFRetained<CFDictionary<CFString, CFType>>> {
    #[cfg(target_os = "macos")]
    {
        use objc2_video_toolbox::kVTVideoDecoderSpecification_RequireHardwareAcceleratedVideoDecoder as REQUIRE_HW;
        // SAFETY: VideoToolbox's own key constant, a read-only static.
        let key = unsafe { REQUIRE_HW };
        let value: &CFType = CFBoolean::new(true).as_ref();
        Some(CFDictionary::from_slices(&[key], &[value]))
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

fn format_description(
    codec: Codec,
    params: &ParamSets,
) -> Result<CFRetained<CMVideoFormatDescription>> {
    let sets: [&[u8]; 3] = [&params.vps, &params.sps, &params.pps];
    let sets = if codec.is_hevc() {
        &sets[..]
    } else {
        &sets[1..]
    };
    let mut pointers = [NonNull::<u8>::dangling(); 3];
    let mut sizes = [0usize; 3];
    for (i, set) in sets.iter().enumerate() {
        pointers[i] = NonNull::from(*set).cast();
        sizes[i] = set.len();
    }
    let mut out: *const CMFormatDescription = ptr::null();
    // SAFETY: `pointers` / `sizes` hold `sets.len()` valid entries that outlive the call (the
    // function copies the parameter sets); 4 is the NAL length prefix size `convert_au` writes;
    // `out` receives a +1 object.
    let (call, status) = unsafe {
        if codec.is_hevc() {
            (
                "CMVideoFormatDescriptionCreateFromHEVCParameterSets",
                CMVideoFormatDescriptionCreateFromHEVCParameterSets(
                    None,
                    sets.len(),
                    NonNull::from(&mut pointers).cast(),
                    NonNull::from(&mut sizes).cast(),
                    4,
                    None,
                    NonNull::from(&mut out),
                ),
            )
        } else {
            (
                "CMVideoFormatDescriptionCreateFromH264ParameterSets",
                CMVideoFormatDescriptionCreateFromH264ParameterSets(
                    None,
                    sets.len(),
                    NonNull::from(&mut pointers).cast(),
                    NonNull::from(&mut sizes).cast(),
                    4,
                    NonNull::from(&mut out),
                ),
            )
        }
    };
    match NonNull::new(out.cast_mut()) {
        // SAFETY: a Create function returned it, so we own one reference.
        Some(desc) if status == 0 => Ok(unsafe { CFRetained::from_raw(desc) }),
        _ => Err(Error::Os { call, status }),
    }
}

/// The stream's `video_full_range_flag`, as CoreMedia parsed it out of the SPS VUI.
fn full_range_flag(desc: &CMVideoFormatDescription) -> bool {
    // SAFETY: valid description and CoreMedia's own key constant.
    let value = unsafe { desc.extension(kCMFormatDescriptionExtension_FullRangeVideo) };
    value
        .and_then(|v| v.downcast::<CFBoolean>().ok())
        .is_some_and(|b| b.as_bool())
}

/// Wraps a filled pool slot in a sample buffer. Consumes the slot: it goes back to the pool when
/// CoreMedia frees the block buffer, on success and on failure alike.
fn sample_buffer(
    slot: Arc<Slot>,
    desc: &CMVideoFormatDescription,
    arrival_us: u64,
) -> Result<CFRetained<CMSampleBuffer>> {
    // SAFETY: the slot is ours (see `Slot`); the Vec is not touched again until it is released.
    let (data, len) = unsafe {
        let buf = &mut *slot.buf.get();
        (buf.as_mut_ptr(), buf.len())
    };
    let refcon = Arc::into_raw(slot);
    // Assigned field by field, as CMBlockBuffer.h asks (the struct is packed).
    let mut source = CMBlockBufferCustomBlockSource {
        version: kCMBlockBufferCustomBlockSourceVersion,
        AllocateBlock: None,
        FreeBlock: None,
        refCon: ptr::null_mut(),
    };
    source.FreeBlock = Some(free_block);
    source.refCon = refcon.cast_mut().cast();

    let mut block: *mut CMBlockBuffer = ptr::null_mut();
    // SAFETY: `data` points to `len` initialised bytes that stay put until `free_block` runs,
    // because the slot stays busy until then. `source` is copied by the call.
    let status = unsafe {
        CMBlockBuffer::create_with_memory_block(
            None,
            data.cast(),
            len,
            None,
            &source,
            0,
            len,
            0,
            NonNull::from(&mut block),
        )
    };
    let Some(block) = NonNull::new(block).filter(|_| status == 0) else {
        // SAFETY: creation failed, so CoreMedia will never call `free_block`; take the
        // reference back ourselves.
        unsafe { Arc::from_raw(refcon) }.release();
        return Err(Error::Os {
            call: "CMBlockBufferCreateWithMemoryBlock",
            status,
        });
    };
    // SAFETY: a Create function returned it, so we own one reference. From here on, dropping
    // `block` is what releases the slot.
    let block = unsafe { CFRetained::from_raw(block) };

    // The presentation timestamp carries the arrival time through the decoder; nothing in
    // VideoToolbox interprets it (frames come out in decode order).
    let timing = CMSampleTimingInfo {
        // SAFETY: reading CoreMedia's constant.
        duration: unsafe { kCMTimeInvalid },
        presentationTimeStamp: CMTime {
            value: arrival_us as i64,
            timescale: 1_000_000,
            flags: CMTimeFlags::Valid,
            epoch: 0,
        },
        // SAFETY: as above.
        decodeTimeStamp: unsafe { kCMTimeInvalid },
    };
    let mut sample: *mut CMSampleBuffer = ptr::null_mut();
    // SAFETY: one sample, one timing entry, one size entry, all valid for the call.
    let status = unsafe {
        CMSampleBuffer::create_ready(
            None,
            Some(&block),
            Some(desc),
            1,
            1,
            &timing,
            1,
            &len,
            NonNull::from(&mut sample),
        )
    };
    match NonNull::new(sample) {
        // SAFETY: a Create function returned it, so we own one reference.
        Some(sample) if status == 0 => Ok(unsafe { CFRetained::from_raw(sample) }),
        _ => Err(Error::Os {
            call: "CMSampleBufferCreateReady",
            status,
        }),
    }
}

/// `CMBlockBufferCustomBlockSource.FreeBlock`: the block buffer is gone, recycle its slot.
unsafe extern "C-unwind" fn free_block(refcon: *mut c_void, _block: NonNull<c_void>, _size: usize) {
    // SAFETY: `refcon` is the `Arc::into_raw` pointer stored by `sample_buffer`, and CoreMedia
    // calls this exactly once per block buffer.
    unsafe { Arc::from_raw(refcon.cast_const().cast::<Slot>()) }.release();
}

/// One reusable input buffer.
///
/// Invariant: `buf` is only accessed by whoever flipped `busy` from false to true (the submit
/// thread, in `InputPool::acquire`), until `release`. In between, CoreMedia / VideoToolbox read
/// the bytes through a raw pointer and nobody writes.
struct Slot {
    busy: AtomicBool,
    buf: UnsafeCell<Vec<u8>>,
}

// SAFETY: `busy` hands out exclusive access to `buf` (see the invariant above).
unsafe impl Sync for Slot {}
// SAFETY: a `Vec<u8>` and an atomic; nothing thread-bound.
unsafe impl Send for Slot {}

impl Slot {
    fn release(&self) {
        self.busy.store(false, Ordering::Release);
    }
}

/// Recycles input buffers so steady-state submits do not allocate.
#[derive(Default)]
struct InputPool {
    slots: Vec<Arc<Slot>>,
}

impl InputPool {
    fn acquire(&mut self, counters: &Counters) -> Option<Arc<Slot>> {
        for slot in &self.slots {
            if slot
                .busy
                .compare_exchange(false, true, Ordering::Acquire, Relaxed)
                .is_ok()
            {
                return Some(Arc::clone(slot));
            }
        }
        if self.slots.len() >= MAX_INPUT_BUFFERS {
            return None;
        }
        let slot = Arc::new(Slot {
            busy: AtomicBool::new(true),
            buf: UnsafeCell::new(Vec::new()),
        });
        self.slots.push(Arc::clone(&slot));
        counters.input_buffers.fetch_add(1, Relaxed);
        Some(slot)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_idr_from_before_the_latest_request_does_not_clear_it() {
        let mut sink = VtMetalSink::headless();
        sink.need_idr();
        let older = sink.shared.idr_generation();
        sink.shared.decode_error(); // a failure after that IDR was submitted
        sink.shared.irap_decoded(older);
        assert!(
            sink.request_idr(),
            "the older IDR must not clear the newer request"
        );
        sink.shared.irap_decoded(sink.shared.idr_generation());
        assert!(!sink.request_idr());
    }
}
