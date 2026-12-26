//! Generated frames: one made-up frame is shown between each pair of decoded ones, so a game at
//! 30 is presented at 60. On when the layer's owner sets the boolean `rpFrameGen` on the
//! layer (read per frame), or when `RP_MEDIA_FRAMEGEN=1` asks for it.
//!
//! Asked for, frames are only generated while the game renders 30 pictures a second, or the
//! stream itself is 30 frames a second (see [`crate::pace`]). A game at a real 60 gains little from a picture in between and pays for it
//! with delay on everything pressed, so its frames go straight to the presenter from the
//! decode callback, exactly as with generated frames off; this module only watches them, to
//! know when the game drops to 30. `RP_MEDIA_FRAMEGEN=always` generates whatever the rate,
//! for measuring.
//!
//! VideoToolbox's low-latency frame interpolation builds the in-between picture from the
//! previous and the newest frame. It is shown in the next free slot and the newest frame one
//! slot, half a frame interval, after that, so every real frame reaches the screen later than
//! it would have: by the time the processor takes plus that half interval. Probed on an M5 at about 10.6 ms a
//! frame for 1080p (tools/vt-probe, 2026-11-27), 8-bit video-range NV12 only, so HDR streams
//! and anything larger than 1920x1080 pass through untouched.
//!
//! Two threads do the work. The decode callback leaves the newest frame in a one-frame slot
//! and returns. The first thread ([`FrameGen::run`]) interpolates and gives both frames a slot
//! on an even grid; the second ([`FrameGen::show`]) hands each to the presenter shortly before
//! its slot, and is the only one that presents. A frame that arrives while the first thread is
//! busy replaces the one waiting, so a slow processor costs frames instead of building a
//! queue; once the processor is found too slow it rests for a while.
//!
//! A game that renders 30 pictures a second arrives as 60 frames, each picture followed by a
//! repeat of it (see [`crate::dedup`]). A picture interpolated between a frame and its repeat
//! is that picture again, so the repeat is left out and its place goes to the picture made
//! between two new ones: the game is then shown at 60, each real picture half of the 33 ms
//! between two pictures later than it would have been, plus the processor's time. A repeat is
//! left out only once the stream has kept that rhythm for a few pictures, and only the
//! first one after a picture. From the second on the picture stands still, and the repeats are
//! shown as they come, since the encoder sharpens a still picture over several frames.
//!
//! What stands still between the two frames (a HUD, subtitles) is put back into the generated
//! picture as it is in the real ones (see [`super::hud`]), unless `RP_MEDIA_FRAMEGEN_HUD=0`.

use std::ptr::{self, NonNull};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use objc2::AnyThread;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::ProtocolObject;
use objc2_core_foundation::{CFBoolean, CFDictionary, CFRetained, CFString, CFType};
use objc2_core_media::{CMTime, CMTimeFlags};
use objc2_core_video::{
    CVImageBuffer, CVPixelBufferCreate, CVPixelBufferGetHeight, CVPixelBufferGetPixelFormatType,
    CVPixelBufferGetWidth, kCVPixelBufferIOSurfacePropertiesKey,
    kCVPixelBufferMetalCompatibilityKey, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
};
use objc2_foundation::{NSArray, NSNumber};
use objc2_quartz_core::CACurrentMediaTime;
use objc2_video_toolbox::{
    VTFrameProcessor, VTFrameProcessorFrame, VTLowLatencyFrameInterpolationConfiguration,
    VTLowLatencyFrameInterpolationParameters,
};

use super::hud::Hud;
use super::still::Locked;
use super::{Counters, Frame, FrameTimes, Shared, interactive_qos, lock, present, realtime};
use crate::dedup::{Detector, Seen};
use crate::pace::{self, Arrival, DueFrame, DueVerdict, Gone, Pacer, Turn};

const ENV: &str = "RP_MEDIA_FRAMEGEN";

/// Set to 1 for a line on stderr for every generated frame that was not made because of a cut
/// or a still picture, with what the detector measured, so its calls can be checked against
/// what was on screen.
const TRACE_ENV: &str = "RP_MEDIA_FRAMEGEN_TRACE";

/// The display's refresh rate when the layer's owner has not said (`Flight::refresh_hz`).
/// The app says on every display it asks for generated frames on, 60 Hz and up.
const REFRESH_HZ: f64 = 120.0;

/// Destination buffers the processor writes into, in turn. One is free again as soon as the GPU
/// has sampled it, a few milliseconds after it is presented.
const OUTPUTS: usize = 6;

/// How often the idle thread checks whether the sink is gone.
const POLL: Duration = Duration::from_millis(100);

/// What the second thread asks of the scheduler: woken for a slot, at the closest every refresh
/// of a 120 Hz display, it usually encodes one draw (a new picture size also rebuilds the
/// scaler), and should be through before a generated frame counts as late
/// ([`pace::GENERATED_LATE`]). The system takes no less work than half the limit.
const SHOW_PERIOD: Duration = Duration::from_micros(8_333);
const SHOW_WORK: Duration = Duration::from_millis(2);
const SHOW_WITHIN: Duration = Duration::from_millis(4);

/// Real frames between two lines of the progress report on stderr.
const REPORT_EVERY: u32 = 300;

/// Frames between two looks at the display's refresh rate, which changes only when the window
/// moves to another display: about a second.
const REFRESH_POLL: u32 = 60;

/// A frame waiting for its slot; `frame.times.present_at` is when.
struct Due {
    /// A decoded frame, as opposed to a generated one.
    real: bool,
    /// [`FrameGen::epoch`] when the frame was taken from the decoder.
    epoch: u64,
    frame: Frame,
}

/// A decoded frame on its way to the first thread.
struct Taken {
    frame: Frame,
    /// The decode callback has presented it already: it is here to be looked at only.
    shown: bool,
}

/// The one-frame slot between the decode callback and the first thread, and the queue between
/// the first thread and the second.
pub(super) struct FrameGen {
    newest: Mutex<Option<Taken>>,
    wake: Condvar,
    /// Frames due on screen, soonest first.
    due: Mutex<VecDeque<Due>>,
    due_wake: Condvar,
    /// Real and generated frames lost since the last report: no drawable, the queue full, or
    /// a generated frame too far past its slot.
    lost: [AtomicU32; 2],
    /// Real frames lost since the last report on the way in: replaced in the one-frame slot
    /// before the first thread took them, and forgotten when frames went straight to the
    /// presenter again. Both are also counted as superseded in the sink's counters.
    replaced: AtomicU32,
    handed_back: AtomicU32,
    /// Frames are coming through [`FrameGen::push`] to be presented from here; cleared when
    /// they go straight to the presenter again.
    active: AtomicBool,
    /// The first thread's verdict that the game renders 30 pictures a second ([`Pacer::generating`]).
    generating: AtomicBool,
    /// [`ENV`] is `always`: generate whatever the game's rate.
    always: bool,
    /// Counts the times generated frames were switched off. A frame taken before a switch-off
    /// is older than what the decode thread has shown since, and is not queued.
    epoch: AtomicU64,
    /// A thread could not be started: frames must not be handed over.
    dead: AtomicBool,
    /// The two threads, for [`FrameGen::stop`] to wait for.
    threads: Mutex<Vec<JoinHandle<()>>>,
    /// [`ENV`] forces generated frames on, whatever the layer says.
    forced: bool,
}

impl FrameGen {
    /// `Some` when this system has the processor.
    pub(super) fn new() -> Option<Arc<Self>> {
        // SAFETY: a class property that takes no arguments.
        let supported = unsafe { VTLowLatencyFrameInterpolationConfiguration::isSupported() };
        supported.then(|| {
            Arc::new(Self {
                newest: Mutex::new(None),
                wake: Condvar::new(),
                due: Mutex::new(VecDeque::new()),
                due_wake: Condvar::new(),
                lost: Default::default(),
                replaced: AtomicU32::new(0),
                handed_back: AtomicU32::new(0),
                active: AtomicBool::new(false),
                generating: AtomicBool::new(false),
                always: std::env::var(ENV).as_deref() == Ok("always"),
                epoch: AtomicU64::new(0),
                dead: AtomicBool::new(false),
                threads: Mutex::new(Vec::new()),
                forced: matches!(std::env::var(ENV).as_deref(), Ok("1" | "always")),
            })
        })
    }

    /// Takes a decoded frame: through the generator while generated frames are asked for and
    /// the game renders 30 pictures a second, straight to the presenter otherwise. Returns
    /// how many decoded frames not shown yet were replaced by a newer one on the way in;
    /// frames forgotten on handing presenting back go to `dropped_handover` instead.
    pub(super) fn route(&self, shared: &Shared, flight: &present::Flight, frame: Frame) -> u64 {
        let asked = !self.dead.load(Relaxed) && (self.forced || flight.framegen_asked());
        if asked && (self.always || self.generating.load(Relaxed)) {
            self.active.store(true, Relaxed);
            let replaced = self.push(frame, false);
            self.replaced.fetch_add(u32::from(replaced), Relaxed);
            return u64::from(replaced);
        }
        // Going back to presenting from here costs the decoded frames still on their way
        // through the generator, a frame or two: they are older than the one in hand. One
        // already waiting for a drawable on the second thread can still follow it, once.
        if self.active.swap(false, Relaxed) {
            let left_over = self.cancel();
            self.handed_back.fetch_add(left_over as u32, Relaxed);
            shared.counters.dropped_handover.fetch_add(left_over, Relaxed);
        }
        if !asked {
            self.generating.store(false, Relaxed);
            shared.counters.framegen_behind.store(false, Relaxed);
            present::on_frame(shared, frame);
            return 0;
        }
        // Shown first, without a moment's delay; the first thread only looks at its copy.
        let watched = Frame {
            image: frame.image.clone(),
            times: frame.times,
            queued: frame.queued,
        };
        present::on_frame(shared, frame);
        self.push(watched, true);
        0
    }

    /// Frames go straight to the presenter again: forget the frames not shown yet, so none
    /// can be shown after a newer one. Returns how many decoded frames that were.
    fn cancel(&self) -> u64 {
        let waiting = {
            let mut newest = lock(&self.newest);
            self.epoch.fetch_add(1, Relaxed);
            newest.take().is_some_and(|taken| !taken.shown)
        };
        let mut due = lock(&self.due);
        let scheduled = due.iter().filter(|due| due.real).count();
        due.clear();
        u64::from(waiting) + scheduled as u64
    }

    /// Hands over a decoded frame. True when it replaced one the thread had not taken yet
    /// and that was not shown either.
    fn push(&self, frame: Frame, shown: bool) -> bool {
        let replaced = lock(&self.newest).replace(Taken { frame, shown });
        self.wake.notify_one();
        replaced.is_some_and(|taken| !taken.shown)
    }

    /// Starts the two threads. They end once the sink raises `present_stop`.
    pub(super) fn spawn(self: &Arc<Self>, shared: Weak<Shared>) {
        let (this, sink) = (Arc::clone(self), shared.clone());
        let made = std::thread::Builder::new()
            .name("rp-media-framegen".into())
            .spawn(move || this.run(&sink));
        let this = Arc::clone(self);
        let shown = std::thread::Builder::new()
            .name("rp-media-framegen-show".into())
            .spawn(move || this.show(&shared));
        if made.is_err() || shown.is_err() {
            self.dead.store(true, Relaxed);
            eprintln!("rp-media: frame generation off, could not start its threads");
        }
        lock(&self.threads).extend(made.into_iter().chain(shown));
    }

    /// The sink is going away (`present_stop` is up): forgets the frames not shown yet and
    /// waits for both threads, so nothing is presented and nothing of the sink is held after
    /// its drop returns.
    pub(super) fn stop(&self) {
        self.cancel();
        // Under each lock, so the wake-up cannot fall between a thread's check and its wait.
        drop(lock(&self.newest));
        self.wake.notify_all();
        drop(lock(&self.due));
        self.due_wake.notify_all();
        for thread in lock(&self.threads).drain(..) {
            let _ = thread.join();
        }
    }

    /// Waits for the next frame. `None` when the sink is gone.
    fn take(&self, shared: &Weak<Shared>) -> Option<(Taken, Arc<Shared>, u64)> {
        let mut slot = lock(&self.newest);
        loop {
            let shared = shared.upgrade()?;
            if shared.present_stop.load(Relaxed) {
                return None;
            }
            if let Some(frame) = slot.take() {
                return Some((frame, shared, self.epoch.load(Relaxed)));
            }
            drop(shared);
            slot = self
                .wake
                .wait_timeout(slot, POLL)
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .0;
        }
    }

    /// Queues `frame`, taken at `epoch`, to be presented at `at` (seconds on the
    /// `CACurrentMediaTime` clock). When the second thread is stuck the oldest frames give way:
    /// a generated frame's buffer is written again [`OUTPUTS`] frames later.
    fn schedule(&self, counters: &Counters, epoch: u64, at: f64, real: bool, mut frame: Frame) {
        frame.times.present_at = at;
        let mut due = lock(&self.due);
        // Taken before frames went straight to the presenter again: too old to show.
        if let Some(gone) = pace::admit(real, self.epoch.load(Relaxed) == epoch) {
            self.count(counters, gone, real);
            return;
        }
        due.push_back(Due { real, epoch, frame });
        for _ in 0..pace::evictions(due.len()) {
            if let Some(old) = due.pop_front() {
                self.count(counters, Gone::Superseded, old.real);
            }
        }
        drop(due);
        self.due_wake.notify_one();
    }

    /// Counts a frame that was not shown, each kind of [`Gone`] in its own counter.
    fn count(&self, counters: &Counters, gone: Gone, real: bool) {
        match gone {
            Gone::Handover => {
                counters.dropped_handover.fetch_add(1, Relaxed);
            }
            Gone::Hidden => {
                counters.skipped_hidden.fetch_add(1, Relaxed);
            }
            Gone::LateGenerated => {
                self.lost[1].fetch_add(1, Relaxed);
            }
            Gone::Superseded => {
                self.lost[usize::from(!real)].fetch_add(1, Relaxed);
                if real {
                    counters.dropped_superseded.fetch_add(1, Relaxed);
                }
            }
            Gone::Uncounted => {
                counters.framegen_uncounted.fetch_add(1, Relaxed);
            }
        }
    }

    /// Body of the second thread: hands each queued frame to the presenter shortly before its
    /// time, so the frame-generation thread never waits on the clock.
    fn show(&self, shared: &Weak<Shared>) {
        interactive_qos();
        // The class alone wakes it milliseconds after the time asked for. Refused, it still works.
        realtime::set_current(SHOW_PERIOD, SHOW_WORK, SHOW_WITHIN);
        let mut due = lock(&self.due);
        loop {
            let Some(strong) = shared.upgrade() else {
                return;
            };
            if strong.present_stop.load(Relaxed) {
                return;
            }
            let now = CACurrentMediaTime();
            let wait = match due.front() {
                Some(next) => pace::due_in(next.frame.times.present_at, now),
                None => POLL.as_secs_f64(),
            };
            if wait <= 0.0 {
                if let Some(Due { real, epoch, mut frame }) = due.pop_front() {
                    drop(due);
                    let at = frame.times.present_at;
                    frame.queued = Instant::now();
                    let verdict = DueFrame {
                        real,
                        at,
                        now,
                        epoch_ok: self.epoch.load(Relaxed) == epoch,
                        paused: strong.hidden(),
                        stopping: strong.present_stop.load(Relaxed),
                    }
                    .verdict();
                    match verdict {
                        DueVerdict::Drop(gone) => self.count(&strong.counters, gone, real),
                        DueVerdict::Present { wait, extra } => {
                            // A frame held for a drawable ends later: drawn (counted in
                            // `generated` by the presenter) or given up (in the sink's skips,
                            // not in `lost`).
                            if !present::on_frame_within(&strong, frame, real, wait, extra) {
                                self.lost[usize::from(!real)].fetch_add(1, Relaxed);
                            }
                        }
                    }
                    drop(strong);
                    due = lock(&self.due);
                }
                continue;
            }
            drop(strong);
            let wait = Duration::from_secs_f64(wait).min(POLL);
            due = self
                .due_wake
                .wait_timeout(due, wait)
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .0;
        }
    }

    fn run(&self, shared: &Weak<Shared>) {
        interactive_qos();
        let mut interpolator = Slot::Unbuilt;
        // Built with the first interpolator and kept for the session: making it compiles a
        // shader. The inner `None` is "off or refused".
        let mut hud: Option<Option<Hud>> = None;
        // The frame before the one in hand. A repeat that is left out replaces it: the encoder
        // has refined the picture since.
        let mut before: Option<CFRetained<CVImageBuffer>> = None;
        let mut detector = Detector::default();
        let mut pacer = Pacer::new(self.always);
        let trace = std::env::var(TRACE_ENV).as_deref() == Ok("1");
        // When the first frame arrived, for the trace's times.
        let mut started_us = None;
        let mut report = Report::default();
        // The display's refresh rate, and frames since it was last asked for.
        let (mut refresh, mut refresh_age) = (REFRESH_HZ, 0u32);

        while let Some((Taken { frame, shown }, shared, epoch)) = self.take(shared) {
            let image = frame.image.clone();
            let looked = Instant::now();
            let seen = look(&mut detector, &image);
            let looked_us = looked.elapsed().as_micros() as u64;
            // Gets the processor ready on the first frame, which is only watched unless frames
            // are generated at any rate: the model's load then costs nothing on screen.
            let able = autoreleasepool(|_| interpolator.warm(&mut hud, &image));
            let step = pacer.frame(Arrival { at_us: frame.times.arrival_us, seen, shown, able });
            self.generating.store(pacer.generating(), Relaxed);
            // A run that finds the processor too slow shows here with the next frame.
            shared.counters.framegen_behind.store(pacer.behind(), Relaxed);
            report.repeats += u32::from(step.repeat);
            report.held += u32::from(step.held);
            let at_us = frame.times.arrival_us;
            let started_us = *started_us.get_or_insert(at_us);
            if step.held && trace {
                let since = at_us.saturating_sub(started_us) as f64 / 1e6;
                let (mean, changed) = detector.measured().unwrap_or_default();
                eprintln!(
                    "rp-media: framegen held at {since:.2} s: {}, mean difference {mean:.2}, \
                     {:.2}% changed",
                    if seen.cut { "cut" } else { "still" },
                    changed * 100.0
                );
            }
            let between = match step.turn {
                Turn::LeftOut => {
                    before = Some(image);
                    // A frame that was shown already is only left out of the bookkeeping. One
                    // that was not is decoded and never presented, and nothing else counts it.
                    if !shown {
                        report.left_out += 1;
                        shared.counters.framegen_left_out.fetch_add(1, Relaxed);
                    }
                    report.frame(self, pacer.behind());
                    continue;
                }
                // Watched only: the decode callback has presented it.
                Turn::Watched => {
                    before = Some(image);
                    report.frame(self, pacer.behind());
                    continue;
                }
                Turn::Show { between } => between,
            };

            let made = before.as_ref().filter(|_| between).and_then(|earlier| {
                let started = Instant::now();
                let made = autoreleasepool(|_| interpolator.make(&mut hud, &shared, earlier, &image));
                // The look for a repeat counts: it is time this frame's turn took.
                let took_us = started.elapsed().as_micros() as u64 + looked_us;
                if made.is_some() {
                    report.made(took_us);
                }
                report.paused += u32::from(pacer.ran(took_us));
                made
            });

            let now = CACurrentMediaTime();
            let anchor = shared.flight.as_ref().map_or(0.0, |f| f.last_shown());
            if refresh_age == 0 {
                let asked = shared.flight.as_ref().and_then(|f| f.refresh_hz());
                refresh = asked.unwrap_or(REFRESH_HZ);
            }
            refresh_age = (refresh_age + 1) % REFRESH_POLL;
            let slots = pacer.place(made.is_some(), now, anchor, refresh);
            report.skipped += u32::from(slots.skipped);
            if let Some(((made, ready), at)) = made.zip(slots.generated) {
                let between = Frame {
                    image: made,
                    // Presented, but left out of the latency sums: it has no arrival of its
                    // own.
                    times: FrameTimes {
                        timed: false,
                        ready,
                        ..frame.times
                    },
                    queued: Instant::now(),
                };
                self.schedule(&shared.counters, epoch, at, false, between);
            }
            // Through the second thread even when nothing is waiting for its slot: it is the
            // only one that presents, so frames stay in order.
            self.schedule(&shared.counters, epoch, slots.real, true, frame);
            before = Some(image);
            report.frame(self, pacer.behind());
        }
    }
}

/// What `image` is next to the last new picture `detector` saw. Only for the pictures the
/// processor takes (8-bit NV12); with any other the detector starts over.
fn look(detector: &mut Detector, image: &CVImageBuffer) -> Seen {
    let nv12 = CVPixelBufferGetPixelFormatType(image) == kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange;
    let locked = nv12.then(|| Locked::new(image)).flatten();
    let Some(luma) = locked.as_ref().and_then(|locked| locked.plane(0)) else {
        detector.reset();
        return Seen::default();
    };
    detector.look(&luma)
}

/// The interpolator for the frame size last seen, or the fact that this size cannot have one.
enum Slot {
    Unbuilt,
    Built(Interpolator),
    Refused((usize, usize)),
}

/// A frame's size and pixel format.
fn layout(image: &CVImageBuffer) -> ((usize, usize), u32) {
    (
        (CVPixelBufferGetWidth(image), CVPixelBufferGetHeight(image)),
        CVPixelBufferGetPixelFormatType(image),
    )
}

impl Slot {
    /// Gets the interpolator for frames like `image` ready, and says whether there is one.
    /// Starting it loads a model, which may take longer than a frame: called for frames that
    /// are only watched too, so the wait falls where the decode callback is still presenting
    /// and not on the first frames handed over for generating.
    fn warm(&mut self, hud: &mut Option<Option<Hud>>, image: &CVImageBuffer) -> bool {
        let (size, format) = layout(image);
        if format != kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange {
            return false;
        }
        match self {
            Slot::Built(interpolator) if interpolator.size == size => {}
            Slot::Refused(refused) if *refused == size => {}
            _ => {
                // The frames of the size before are gone, and their textures with them.
                if let Some(Some(hud)) = hud {
                    hud.forget();
                }
                *self = match Interpolator::new(size) {
                    Some(interpolator) => {
                        eprintln!("rp-media: frame generation ready, {}x{}", size.0, size.1);
                        Slot::Built(interpolator)
                    }
                    None => {
                        eprintln!("rp-media: frame generation refused {}x{}", size.0, size.1);
                        Slot::Refused(size)
                    }
                };
            }
        }
        matches!(self, Slot::Built(_))
    }

    /// The picture halfway between `earlier` and `now`, with the value the presenter's event
    /// reaches once the GPU has finished it (0: finished already). `None` when these frames
    /// cannot be interpolated.
    fn make(
        &mut self,
        hud: &mut Option<Option<Hud>>,
        shared: &Shared,
        earlier: &CVImageBuffer,
        now: &CVImageBuffer,
    ) -> Option<(CFRetained<CVImageBuffer>, u64)> {
        if layout(earlier) != layout(now) || !self.warm(hud, now) {
            return None;
        }
        let size = layout(now).0;
        let Slot::Built(interpolator) = self else {
            return None;
        };
        let hud = hud
            .get_or_insert_with(|| {
                let presenter = shared.presenter.as_ref().map(lock);
                Hud::new(presenter.and_then(|presenter| presenter.ready_event()))
            })
            .as_mut();
        let made = interpolator.make(hud, earlier, now);
        if made.is_none() {
            eprintln!("rp-media: frame generation failed, off for {}x{}", size.0, size.1);
            *self = Slot::Refused(size);
        }
        made
    }
}

/// A running VideoToolbox frame-interpolation session for one frame size.
struct Interpolator {
    size: (usize, usize),
    processor: Retained<VTFrameProcessor>,
    outputs: Vec<CFRetained<CVImageBuffer>>,
    /// Frames made so far: picks the output buffer and numbers the timestamps.
    count: usize,
}

impl Interpolator {
    fn new(size: (usize, usize)) -> Option<Self> {
        // SAFETY: an initialiser that answers nil for sizes it does not take.
        let configuration = unsafe {
            VTLowLatencyFrameInterpolationConfiguration::initWithFrameWidth_frameHeight_numberOfInterpolatedFrames(
                VTLowLatencyFrameInterpolationConfiguration::alloc(),
                size.0 as isize,
                size.1 as isize,
                1,
            )
        }?;
        // SAFETY: plain `new`.
        let processor = unsafe { VTFrameProcessor::new() };
        // SAFETY: a configuration of the type this processor documents. Loads the model, which
        // may take longer than a frame; frames arriving meanwhile replace one another.
        unsafe {
            processor.startSessionWithConfiguration_error(ProtocolObject::from_ref(&*configuration))
        }
        .ok()?;
        let this = Self {
            size,
            processor,
            outputs: (0..OUTPUTS).map_while(|_| output_buffer(size)).collect(),
            count: 0,
        };
        (this.outputs.len() == OUTPUTS).then_some(this)
    }

    /// `hud` puts back what stands still (see [`super::hud`]); the number is what its pass
    /// signals when the GPU has done that (0: nothing to wait for).
    fn make(
        &mut self,
        hud: Option<&mut Hud>,
        earlier: &CVImageBuffer,
        now: &CVImageBuffer,
    ) -> Option<(CFRetained<CVImageBuffer>, u64)> {
        let output = self.outputs[self.count % OUTPUTS].clone();
        // Half-frame ticks: this call's "now" is the next call's "earlier".
        let tick = |n: usize| CMTime {
            value: (self.count * 2 + n) as i64,
            timescale: 120,
            flags: CMTimeFlags::Valid,
            epoch: 0,
        };
        let frame = |image: &CVImageBuffer, at: CMTime| {
            // SAFETY: a live IOSurface-backed pixel buffer, which the frame object retains.
            unsafe {
                VTFrameProcessorFrame::initWithBuffer_presentationTimeStamp(
                    VTFrameProcessorFrame::alloc(),
                    image,
                    at,
                )
            }
        };
        let (previous, source, destination) = (frame(earlier, tick(0))?, frame(now, tick(2))?, frame(&output, tick(1))?);
        let phases = NSArray::from_retained_slice(&[NSNumber::new_f32(0.5)]);
        let destinations = NSArray::from_retained_slice(&[destination]);
        // SAFETY: one phase and one destination frame, as the header asks for a configuration
        // without spatial scaling.
        let parameters = unsafe {
            VTLowLatencyFrameInterpolationParameters::initWithSourceFrame_previousFrame_interpolationPhase_destinationFrames(
                VTLowLatencyFrameInterpolationParameters::alloc(),
                &source,
                &previous,
                &phases,
                &destinations,
            )
        }?;
        // SAFETY: parameters of the type the session was started for. Blocks until the frame is
        // written; nothing else touches the three buffers meanwhile.
        unsafe {
            self.processor
                .processWithParameters_error(ProtocolObject::from_ref(&*parameters))
        }
        .ok()?;
        self.count += 1;
        // Left as the processor made it when this fails.
        let ready = hud.and_then(|hud| hud.protect(earlier, now, &output));
        Some((output, ready.unwrap_or(0)))
    }
}

impl Drop for Interpolator {
    fn drop(&mut self) {
        // SAFETY: ends the session this object started; no call is in flight on this thread.
        unsafe { self.processor.endSession() };
    }
}

/// A pixel buffer the processor can write and the presenter can draw: NV12, IOSurface-backed,
/// usable as a Metal texture.
pub(super) fn output_buffer(size: (usize, usize)) -> Option<CFRetained<CVImageBuffer>> {
    let io_surface_props = CFDictionary::<CFString, CFType>::empty();
    // SAFETY: CoreVideo's own key constants, read-only statics.
    let keys = unsafe {
        [
            kCVPixelBufferIOSurfacePropertiesKey,
            kCVPixelBufferMetalCompatibilityKey,
        ]
    };
    let values: [&CFType; 2] = [io_surface_props.as_ref(), CFBoolean::new(true).as_ref()];
    let attrs = CFDictionary::from_slices(&keys, &values);
    let mut out: *mut CVImageBuffer = ptr::null_mut();
    // SAFETY: valid arguments; `out` receives a +1 object on success.
    let status = unsafe {
        CVPixelBufferCreate(
            None,
            size.0,
            size.1,
            kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
            Some(attrs.as_opaque()),
            NonNull::from(&mut out),
        )
    };
    let out = NonNull::new(out).filter(|_| status == 0)?;
    // SAFETY: a Create function returned it, so we own one reference.
    Some(unsafe { CFRetained::from_raw(out) })
}

/// A line on stderr every [`REPORT_EVERY`] real frames, so a test run can be judged.
#[derive(Default)]
struct Report {
    frames: u32,
    made: u32,
    made_us: u64,
    /// Frames that repeated the picture before them, and how many of those were not shown.
    repeats: u32,
    left_out: u32,
    /// Times the processor was found too slow and rested.
    paused: u32,
    /// Generated frames thrown away to catch up with the display.
    skipped: u32,
    /// Generated frames not made: a cut, or a picture that stood still.
    held: u32,
}

impl Report {
    fn made(&mut self, took_us: u64) {
        self.made += 1;
        self.made_us += took_us;
    }

    fn frame(&mut self, frames: &FrameGen, behind: bool) {
        self.frames += 1;
        if self.frames < REPORT_EVERY {
            return;
        }
        let lost = &frames.lost;
        let (lost_real, lost_made) = (lost[0].swap(0, Relaxed), lost[1].swap(0, Relaxed));
        let replaced = frames.replaced.swap(0, Relaxed);
        let handed_back = frames.handed_back.swap(0, Relaxed);
        let avg_ms = self.made_us as f64 / 1000.0 / f64::from(self.made.max(1));
        eprintln!(
            "rp-media: framegen made {} of {} frames, {} repeats ({} left out), {avg_ms:.1} ms \
             each, paused {} times{}, skipped {} to catch up, held {} at cuts and stills, lost \
             {lost_real} real and {lost_made} generated, {replaced} real replaced before their \
             turn, {handed_back} given up on switching off",
            self.made,
            self.frames,
            self.repeats,
            self.left_out,
            self.paused,
            if behind { " (too slow)" } else { "" },
            self.skipped,
            self.held
        );
        *self = Self::default();
    }
}
