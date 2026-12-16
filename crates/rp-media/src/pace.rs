//! When generated frames are made and when each frame is shown: the decisions of
//! `apple::framegen`, apart from the pictures themselves, so a test can play a whole stream
//! through them on a clock of its own (see the tests at the end).
//!
//! A [`Pacer`] is given every decoded frame in order ([`Pacer::frame`]) and says what becomes
//! of it. For a frame that gets a generated one in front, the caller makes that picture, says
//! how long it took ([`Pacer::ran`]) and asks for the two presentation times
//! ([`Pacer::place`]).
//!
//! The thread that shows the frames asks [`admit`] and [`evictions`] as it queues one, then
//! [`due_in`] and, once that time has come, [`DueFrame::verdict`] (the due verdict): present it
//! or drop it, and why ([`Gone`]). The clock is the caller's.
//!
//! No generated frame is made across a cut, where the two pictures have nothing in common, nor
//! in front of a picture that barely differs from the one before, where it would show no
//! motion (see [`crate::dedup::Seen`]).
//!
//! A processor that takes longer than the time between two pictures costs real frames, so it
//! is rested: [`REST_FRAMES`] frames pass untouched, then it is tried again. Each try that
//! fails doubles the rest, up to [`REST_MAX`], because a try is paid for in lost frames; the
//! rest is short again once the processor has kept up for [`REST_FRAMES`] runs. From the
//! first failed try until then [`Pacer::behind`] is up, for whoever tells the player.

#[cfg(any(target_vendor = "apple", test))]
use std::time::Duration;

use crate::dedup::Seen;

/// Two frames further apart than this had a stall between them; a picture interpolated across
/// it would be wrong, so none is made. Wide enough for a 30 fps stream.
const MAX_GAP_US: u64 = 45_000;

/// The processor is too slow to keep up when its runs average more than the frame interval:
/// from there on real frames are lost to make generated ones. Judged on a running average over
/// about [`SLOW_WINDOW`] runs, leaving out the first [`WARMUP_RUNS`] after a start or a pause,
/// which measured about a third slower than the rest (15.6 ms against 12.4 ms, 2026-11-27).
const SLOW_WINDOW: u64 = 16;
const WARMUP_RUNS: u64 = 30;

/// The processor is rested only once its average has been over the frame interval for this
/// many runs in a row. The interval is taken afresh from a single gap whenever repeats start
/// or stop being left out, and frames arrive in bursts: one gap of a few milliseconds then
/// made a processor at 13.7 ms look too slow for a 30 fps game (seen live, 2026-11-28). The
/// interval is the plain mean of the gaps since, so it is right again within a few pictures.
const SLOW_RUNS: u32 = 16;

/// One run counts for at most this multiple of the average so far: a single run held up by
/// something else on the machine says nothing about the processor.
const SLOW_SPIKE: u64 = 2;

/// A repeat is left out once this many new pictures in a row were each followed by exactly one
/// repeat. Until then a frame the detector takes for a repeat is shown like any other, so a
/// 60 fps game does not lose a picture to one wrong call.
const RHYTHM: u32 = 2;

/// Frames are generated once this many new pictures in a row were each followed by exactly
/// one repeat: a second of a steady 30. Slow to start, since starting adds delay.
const ON_AFTER: u32 = 30;

/// Generating stops when the score for "this is a 60 fps game" reaches this. A new picture
/// straight after another adds [`OFF_STEP`], one that followed a single repeat takes 1 off:
/// a steady 60 stops it within 8 pictures (0.13 s), a game wavering between the two rates
/// within a second or so, and a lone odd frame in a steady 30 not at all.
const OFF_AT: u32 = 16;
const OFF_STEP: u32 = 2;

/// A new picture that arrives this long after the frame before it, with no repeat between,
/// belongs to a stream of 30 frames a second, not 60. Frames of a 60 fps stream arrive in
/// bursts and some of their gaps are this long too, but never thirty in a row.
const SLOW_GAP_US: u64 = 25_000;

/// Two frames further apart than this have nothing to do with each other: the stream
/// stalled, or generated frames were switched off in between.
const STALE_US: u64 = 500_000;

/// Gaps between frames the running average of the frame interval is taken over.
const INTERVAL_WINDOW: u64 = 16;

/// Frames passed through untouched once the processor has been found too slow, and the most
/// that grows to when it is found too slow again and again.
const REST_FRAMES: u32 = 300;
const REST_MAX: u32 = 2_400;

/// The least time between handing a frame on and its slot, in seconds: the presenting thread
/// has to wake, take a drawable and encode the draw.
const LEAD: f64 = 0.002;

/// How many slots a frame may wait behind before generated frames are skipped to catch up.
const MAX_SLOTS_AHEAD: f64 = 2.0;

/// How far before the asked-for time a slot may lie and still be taken, as a share of a slot.
const SLOT_EARLY: f64 = 0.25;

/// A time a drawable reached the screen is trusted as the display's phase for this long, in
/// seconds.
const ANCHOR_FRESH: f64 = 0.25;

/// Decides from the run of new pictures and repeats whether frames are worth generating.
/// Leans towards off: on needs a second of steady evidence, off a fraction of one.
#[derive(Default)]
struct Cadence {
    on: bool,
    /// Repeats since the last new picture.
    repeats: u32,
    /// New pictures in a row that each had exactly one repeat before the next.
    steady: u32,
    /// Evidence of a 60 fps game, see [`OFF_AT`].
    fast: u32,
}

impl Cadence {
    /// Takes the next frame of the stream and says whether to generate from here on.
    /// `slow`: it arrived a 30 fps frame interval after the frame before it.
    fn frame(&mut self, repeat: bool, slow: bool) -> bool {
        if repeat {
            self.repeats += 1;
            return self.on;
        }
        match std::mem::take(&mut self.repeats) {
            // A stream of 30 frames a second: every frame a new picture, 33 ms apart.
            0 if slow => {
                self.steady += 1;
                self.fast = self.fast.saturating_sub(1);
            }
            0 => {
                self.steady = 0;
                self.fast = (self.fast + OFF_STEP).min(OFF_AT);
            }
            1 => {
                self.steady += 1;
                self.fast = self.fast.saturating_sub(1);
            }
            // The picture stood still: no sign of either rate.
            _ => self.steady = 0,
        }
        if self.fast >= OFF_AT {
            self.on = false;
        } else if self.steady >= ON_AFTER {
            self.on = true;
        }
        self.on
    }
}

/// A decoded frame, as the pacer needs to know it.
#[derive(Clone, Copy, Debug)]
pub struct Arrival {
    /// When it arrived from the network, in microseconds on any steady clock.
    pub at_us: u64,
    /// What the repeat detector made of it.
    pub seen: Seen,
    /// It has been presented already and is here to be looked at only.
    pub shown: bool,
    /// A picture can be made in front of a frame like this one. When not (no processor for
    /// its size or format, or the processor failed), nothing is generated and no repeat is
    /// left out: leaving them out would show a 30 fps game at 30 with nothing in between.
    pub able: bool,
}

/// What becomes of a frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Turn {
    /// A repeat that is not shown. Its picture replaces the one before it as the earlier of
    /// the next pair, since the encoder has refined it.
    LeftOut,
    /// Shown already; it becomes the earlier picture of the next pair.
    Watched,
    /// To be shown, after a picture made between the frame before and this one when
    /// `between`. Call [`Pacer::ran`] when one was tried, then [`Pacer::place`].
    Show { between: bool },
}

#[derive(Clone, Copy, Debug)]
pub struct Step {
    pub turn: Turn,
    /// The frame counted as a repeat.
    pub repeat: bool,
    /// A generated frame was due but not made: a cut, or a picture that stands still.
    pub held: bool,
    /// For a new picture with nothing to be made in front of it: why not. `None` for a repeat
    /// and for a picture that is to have one made (`Turn::Show { between: true }`).
    #[cfg(target_os = "android")]
    pub why: Option<NotMade>,
}

/// Why no picture is made in front of a new one. The first that applies, in this order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotMade {
    /// No processor for this frame, or it failed.
    Unable,
    /// The game is not at 30 (or not for long enough yet): nothing is generated.
    Off,
    /// The processor was found too slow and rests.
    Resting,
    /// Too long since the picture before (a stall), or there is none.
    Gap,
    /// Nothing in common with the picture before.
    Cut,
    /// Barely differs from the picture before.
    Still,
    /// The repeat before it was shown, so the slot in front of it is taken
    /// ([`Pacer::fill_only`]).
    AfterShownRepeat,
}

impl NotMade {
    /// Every reason, each at the index of its discriminant.
    pub const ALL: [NotMade; 7] = [
        NotMade::Unable,
        NotMade::Off,
        NotMade::Resting,
        NotMade::Gap,
        NotMade::Cut,
        NotMade::Still,
        NotMade::AfterShownRepeat,
    ];

    /// How the progress report names it.
    #[cfg(any(target_os = "android", test))]
    pub fn name(self) -> &'static str {
        match self {
            NotMade::Unable => "unable",
            NotMade::Off => "off",
            NotMade::Resting => "resting",
            NotMade::Gap => "gap",
            NotMade::Cut => "cut",
            NotMade::Still => "still",
            NotMade::AfterShownRepeat => "after a shown repeat",
        }
    }
}

const _: () = {
    let mut i = 0;
    while i < NotMade::ALL.len() {
        assert!(NotMade::ALL[i] as usize == i, "NotMade::ALL is in declaration order");
        i += 1;
    }
};

/// New pictures with nothing made in front of them, by [`NotMade`].
#[cfg(any(target_os = "android", test))]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct NotMadeCounts([u32; NotMade::ALL.len()]);

#[cfg(any(target_os = "android", test))]
impl NotMadeCounts {
    pub fn add(&mut self, why: NotMade) {
        self.0[why as usize] += 1;
    }
    pub fn get(&self, why: NotMade) -> u32 {
        self.0[why as usize]
    }
}

/// Generated frames can be made for this stream: 8-bit SDR, 1920x1080 at most. The passes work
/// in 8-bit RGB and are sized for no more than that (Android), and VideoToolbox's
/// interpolator takes 8-bit video-range NV12 up to that size (Apple).
#[cfg(any(target_os = "android", test))]
pub(crate) fn fits(format: &crate::VideoFormat) -> bool {
    format.bit_depth == 8
        && format.color == crate::ColorSpace::Sdr709
        && format.width <= 1920
        && format.height <= 1080
}

/// Real frames between two lines of the progress report.
pub(crate) const REPORT_EVERY: u32 = 300;

/// What frame generation did over the last [`REPORT_EVERY`] real frames, the part both
/// platforms count; each adds its own counts to the line.
#[derive(Default)]
pub(crate) struct Progress {
    frames: u32,
    made: u32,
    made_us: u64,
    /// Frames that repeated the picture before them, and how many of those were not shown.
    repeats: u32,
    left_out: u32,
    /// Times making a frame was found too slow and rested.
    rests: u32,
    /// Generated frames thrown away to catch up with the display.
    skipped: u32,
    /// Generated frames not made: a cut, or a picture that stood still.
    held: u32,
}

impl Progress {
    /// What [`Pacer::frame`] said of a frame.
    pub fn step(&mut self, step: &Step) {
        self.repeats += u32::from(step.repeat);
        self.held += u32::from(step.held);
    }

    /// A repeat was left out to give its slot to a generated frame.
    pub fn left_out(&mut self) {
        self.left_out += 1;
    }

    /// [`Pacer::ran`]'s answer: the processor now rests.
    pub fn rested(&mut self, rests: bool) {
        self.rests += u32::from(rests);
    }

    /// A generated frame was thrown away to catch up.
    pub fn skipped(&mut self, skipped: bool) {
        self.skipped += u32::from(skipped);
    }

    /// Generated frames thrown away, and repeats left out, so far.
    #[cfg(target_os = "android")]
    pub fn losses(&self) -> (u32, u32) {
        (self.skipped, self.left_out)
    }

    pub fn made(&mut self, took_us: u64) {
        self.made += 1;
        self.made_us += took_us;
    }

    /// Counts a real frame; true when a report is due (then print [`Progress::line`] and
    /// start over).
    pub fn frame(&mut self) -> bool {
        self.frames += 1;
        self.frames >= REPORT_EVERY
    }

    /// `framegen made .. of .. frames, ..`; `behind` is the pacer's verdict now.
    pub fn line(&self, behind: bool) -> String {
        let avg_ms = self.made_us as f64 / 1000.0 / f64::from(self.made.max(1));
        format!(
            "framegen made {} of {} frames, {} repeats ({} left out), {avg_ms:.1} ms each, rested \
             {} times{}, skipped {} to catch up, held {} at cuts and stills",
            self.made,
            self.frames,
            self.repeats,
            self.left_out,
            self.rests,
            if behind { " (too slow)" } else { "" },
            self.skipped,
            self.held,
        )
    }
}

/// Presentation times for a frame and the generated one in front of it, in seconds on the
/// clock [`Pacer::place`] was given.
#[derive(Clone, Copy, Debug)]
pub struct Slots {
    pub generated: Option<f64>,
    pub real: f64,
    /// A generated frame was made and given up, to catch up with the display.
    pub skipped: bool,
}

pub struct Pacer {
    /// Generate whatever the game's rate.
    always: bool,
    cadence: Cadence,
    /// Repeats since the last new picture, and new pictures in a row that had exactly one.
    repeats: u32,
    rhythm: u32,
    /// The frame interval in hand is the one between pictures whose repeats are left out.
    slow_paced: bool,
    /// Frames still to pass untouched, and how many the next rest will be.
    rest: u32,
    rest_len: u32,
    /// Judged runs since the processor was last found too slow.
    kept_up: u32,
    /// Runs in a row after which the average was over the frame interval.
    over: u32,
    behind: bool,
    /// [`Arrival::able`] of the last frame.
    able: bool,
    /// Running average of the processor's run time, and how many runs are in it.
    usual_us: u64,
    runs: u64,
    /// Running average of the time between new pictures. Single gaps are no measure of the
    /// frame rate: frames arrive in bursts, a few milliseconds apart and then a long way apart.
    interval_us: u64,
    /// Gaps in that average since it was last started afresh.
    gaps: u64,
    /// When the last frame handed on is due on screen.
    last_at: f64,
    /// When the frame before the one in hand arrived, repeat or not.
    arrived_us: u64,
    /// When the earlier picture of the next pair arrived. A repeat that is left out does not
    /// move it.
    before_us: Option<u64>,
    /// See [`Pacer::fill_only`].
    fill_only: bool,
    /// The slot of the next repeat is expected to be filled by a generated frame: the last
    /// new picture could have one made in front of the next.
    filling: bool,
    /// The last repeat was left out.
    left_out: bool,
    /// The frame in hand is to have a picture made in front of it.
    asked: bool,
    /// The frame in hand takes the place of a real frame still waiting for its slot.
    takes_over: bool,
}

impl Pacer {
    pub fn new(always: bool) -> Self {
        Self {
            always,
            cadence: Cadence::default(),
            repeats: 0,
            rhythm: 0,
            slow_paced: false,
            rest: 0,
            rest_len: REST_FRAMES,
            kept_up: 0,
            over: 0,
            behind: false,
            able: true,
            usual_us: 0,
            runs: 0,
            interval_us: 0,
            gaps: 0,
            last_at: 0.0,
            arrived_us: 0,
            before_us: None,
            fill_only: false,
            filling: false,
            left_out: false,
            asked: false,
            takes_over: false,
        }
    }

    /// The rules `android::framegen` goes by, where one thread makes the pictures in between
    /// and draws every frame:
    ///
    /// - A repeat is left out only when a generated frame is expected to fill its slot: the
    ///   picture before it could have one made in front of the next. Left out with nothing in
    ///   its place, it is a frame never shown (seen on an NVIDIA SHIELD, 2026-12-03: 116
    ///   repeats left out in 5 s and nothing made, every picture held as a cut or a still).
    /// - Nothing is made in front of a picture whose repeat was shown: the repeat had the slot.
    /// - A frame with nothing made in front of it that is a repeat, a cut or a still picture is
    ///   shown at once ([`Pacer::takes_over`]), in place of a real frame still waiting for its
    ///   slot: a cut is better seen sooner, and the others show what that frame shows. Placed
    ///   behind it, it waited up to a slot and a half.
    #[cfg(any(target_os = "android", test))]
    pub fn fill_only(mut self) -> Self {
        self.fill_only = true;
        self
    }

    /// The frame just given to [`Pacer::frame`] is to be shown at once, in place of whatever
    /// is waiting for its slot ([`Pacer::fill_only`] only). [`Pacer::place`] then gives it
    /// `now`.
    #[cfg(any(target_os = "android", test))]
    pub fn takes_over(&self) -> bool {
        self.takes_over
    }

    /// The game renders 30 pictures a second and a picture can be made between its frames,
    /// so they are to come here to be shown.
    pub fn generating(&self) -> bool {
        self.cadence.on && self.able
    }

    /// The processor has been found too slow and has not proved itself since.
    pub fn behind(&self) -> bool {
        self.behind
    }

    pub fn frame(&mut self, arrival: Arrival) -> Step {
        let Arrival { at_us, seen, shown, able } = arrival;
        (self.asked, self.takes_over) = (false, false);
        if self.able && !able {
            // The processor is gone: what was found out about its speed goes with it.
            (self.rest, self.runs, self.usual_us) = (0, 0, 0);
            (self.kept_up, self.over, self.behind) = (0, 0, false);
        }
        self.able = able;
        // A stall, or generated frames were off for a while: what the game did before says
        // nothing about what it does now.
        let was_on = self.cadence.on;
        if self.before_us.is_some_and(|before| at_us.saturating_sub(before) > STALE_US) {
            self.cadence = Cadence::default();
        }
        // A stream of 30 frames a second is a 30 fps game without the repeats.
        let slow = at_us.saturating_sub(self.arrived_us) > SLOW_GAP_US;
        self.arrived_us = at_us;
        // The game's rate is followed through a rest too: a rest in which nobody looked would
        // keep a game that has gone to 60 on the slow path until it ends.
        self.cadence.frame(seen.repeat, slow);
        if was_on && !self.cadence.on && !self.always {
            // The processor was judged against a rate nothing is generated at any more. The
            // next rest stays as long as it had grown: the processor is no faster for the
            // game's having changed its rate.
            (self.rest, self.runs, self.usual_us) = (0, 0, 0);
            (self.kept_up, self.over, self.behind) = (0, 0, false);
        }
        // While resting, frames pass through untouched, repeats included.
        let repeat = self.rest == 0 && seen.repeat;
        if self.rest > 0 {
            (self.repeats, self.rhythm) = (0, 0);
        }
        let generating = able && (self.always || self.cadence.on);
        // A frame shown already is left out of the bookkeeping whether or not anything can
        // be generated: the rhythm is followed all the same.
        if repeat {
            self.repeats += 1;
            let filled = !self.fill_only || self.filling;
            self.left_out = self.repeats == 1 && self.rhythm >= RHYTHM && (shown || (generating && filled));
            if self.left_out {
                return Step {
                    turn: Turn::LeftOut,
                    repeat,
                    held: false,
                    #[cfg(target_os = "android")]
                    why: None,
                };
            }
        }
        // A new picture whose predecessor's repeat was left out. (Without `fill_only` every
        // repeat that could be was.)
        let after_left_out =
            !repeat && self.repeats == 1 && self.rhythm >= RHYTHM && (!self.fill_only || self.left_out);
        // One whose predecessor's repeat was shown.
        let after_shown_repeat = !repeat && self.repeats > 0 && !after_left_out;
        if !repeat {
            self.rhythm = if self.repeats == 1 { self.rhythm + 1 } else { 0 };
            self.repeats = 0;
        }
        // Nothing is made between a picture and its repeat.
        let gap_us = self
            .before_us
            .filter(|_| !repeat)
            .map(|before| at_us.saturating_sub(before))
            .filter(|gap| (1..=MAX_GAP_US).contains(gap));
        if let Some(gap_us) = gap_us {
            // Taken over at once when repeats start or stop being left out: the average would
            // slide between the two intervals for a second, through slots that are neither
            // one refresh long nor two.
            let changed = after_left_out != self.slow_paced;
            self.slow_paced = after_left_out;
            // The plain mean of the gaps since then until there are enough of them: one gap
            // is no measure, and the weight of the first would otherwise last for dozens.
            self.gaps = if self.interval_us == 0 || changed { 1 } else { self.gaps + 1 };
            let window = self.gaps.min(INTERVAL_WINDOW);
            self.interval_us = (self.interval_us * (window - 1) + gap_us) / window;
        }
        self.before_us = Some(at_us);
        let blocked = self.fill_only && after_shown_repeat;
        let why = if repeat {
            None
        } else if !able {
            Some(NotMade::Unable)
        } else if !generating {
            Some(NotMade::Off)
        } else if self.rest > 0 {
            Some(NotMade::Resting)
        } else if gap_us.is_none() {
            Some(NotMade::Gap)
        } else if seen.cut {
            Some(NotMade::Cut)
        } else if seen.still {
            Some(NotMade::Still)
        } else if blocked {
            Some(NotMade::AfterShownRepeat)
        } else {
            None
        };
        if !repeat {
            // What the next repeat's slot can expect, as far as this picture tells: it could
            // have had a picture made in front of it, whether or not one is (generating may be
            // only starting, or its repeat was shown).
            self.filling = matches!(why, None | Some(NotMade::Off | NotMade::AfterShownRepeat));
        }
        if shown {
            // A rest runs out here as well, or it would never end while every frame is only
            // watched.
            self.rest = self.rest.saturating_sub(1);
            return Step {
                turn: Turn::Watched,
                repeat,
                held: false,
                #[cfg(target_os = "android")]
                why,
            };
        }
        let due = gap_us.is_some() && self.rest == 0 && generating;
        let held = due && (seen.cut || seen.still);
        let between = due && !held && !blocked;
        if !between {
            self.rest = self.rest.saturating_sub(1);
        }
        self.asked = between;
        self.takes_over = self.fill_only && !between && (held || repeat);
        Step {
            turn: Turn::Show { between },
            repeat,
            held,
            #[cfg(target_os = "android")]
            why: if between { None } else { why },
        }
    }

    /// The processor was run for the frame in hand and took `took_us`, the look for a repeat
    /// included. True when that found it too slow, and a rest starts.
    pub fn ran(&mut self, took_us: u64) -> bool {
        self.runs += 1;
        let judged = self.runs.saturating_sub(WARMUP_RUNS);
        if judged == 0 {
            return false;
        }
        let window = judged.min(SLOW_WINDOW);
        let counted = match self.usual_us {
            0 => took_us,
            usual => took_us.min(usual * SLOW_SPIKE),
        };
        self.usual_us = (self.usual_us * (window - 1) + counted) / window;
        if judged < SLOW_WINDOW {
            return false;
        }
        self.over = if self.usual_us > self.interval_us { self.over + 1 } else { 0 };
        if self.over >= SLOW_RUNS {
            (self.rest, self.runs, self.usual_us, self.over) = (self.rest_len, 0, 0, 0);
            self.rest_len = (self.rest_len * 2).min(REST_MAX);
            (self.kept_up, self.behind) = (0, true);
            return true;
        }
        // Only a run that left the average within the interval counts towards trust.
        self.kept_up += u32::from(self.over == 0);
        if self.kept_up >= REST_FRAMES {
            (self.rest_len, self.behind) = (REST_FRAMES, false);
        }
        false
    }

    /// Gives the frame in hand, and the generated one in front of it when `made`, the next
    /// free slots on an even grid, half a frame interval apart: the generated frame first, the
    /// real one in the slot after it. `now` and `anchor` are seconds on one clock; `anchor` is
    /// the last time a drawable reached the screen (0: none yet).
    pub fn place(&mut self, made: bool, now: f64, anchor: f64, refresh_hz: f64) -> Slots {
        if self.takes_over {
            self.last_at = now;
            return Slots { generated: None, real: now, skipped: false };
        }
        let half = self.interval_us as f64 / 2e6;
        let earliest = (now + LEAD).max(self.last_at + half);
        let first = next_slot(earliest, half, anchor, self.last_at, now, refresh_hz);
        // Slots fill up when frames arrive faster than they are shown, and every slot in hand
        // is delay. Past the limit this frame goes without its generated one, which gives one
        // slot back.
        let room = first - now <= LEAD + half * MAX_SLOTS_AHEAD;
        let (generated, real) = if made && room {
            (Some(first), first + half)
        } else if self.last_at <= now {
            // Nothing is waiting for its slot: show the frame at once.
            (None, now)
        } else {
            (None, first)
        };
        self.last_at = real;
        if self.asked && self.fill_only {
            // What was expected of the next repeat's slot, now known.
            self.filling = generated.is_some();
        }
        Slots { generated, real, skipped: made && !room }
    }
}

/// The first presentation time at or after `earliest` on a grid of `half`-second slots.
///
/// The grid is laid so that each slot falls in the middle of a display refresh: two frames
/// then never land in the same refresh, and a slot that is a millisecond late still makes its
/// own. A slot is one refresh long for a 60 fps stream and two for a 30 fps game. Where in a
/// refresh the middle is comes from `anchor`, the last time a drawable reached the screen.
/// Without a recent one (nothing shown yet, or a pause) there is no grid and `earliest` stands.
///
/// Which refresh the grid starts from comes from `last`, the slot of the frame before, when
/// that is recent: the grid passes through it. With two-refresh slots that matters, and the
/// anchor cannot say, since a frame may reach the screen one refresh after its slot or two.
/// Started from the anchor alone, the grid sat one refresh off the frames before whenever
/// that count was the wrong one, and in the stream tests below about a frame in four then
/// came a refresh late (2026-11-28; how many refreshes it takes on a real display has not
/// been measured).
///
/// A slot up to [`SLOT_EARLY`] of a slot before `earliest` is taken rather than the one after:
/// `earliest` is usually the slot after the last frame's, and the anchor moves by a hair from
/// frame to frame, so an exact comparison would skip a whole slot at random.
fn next_slot(earliest: f64, half: f64, anchor: f64, last: f64, now: f64, refresh_hz: f64) -> f64 {
    if half <= 0.0 || anchor <= 0.0 || now - anchor > ANCHOR_FRESH {
        return earliest;
    }
    // Half a refresh from the anchor, whatever the slots' length: half a slot would put the
    // two-refresh slots of a 30 fps game right on a refresh.
    let mut origin = anchor + 0.5 / refresh_hz;
    if (now - last).abs() <= ANCHOR_FRESH {
        // The middle of the refresh `last` is in.
        origin += ((last - origin) * refresh_hz).round() / refresh_hz;
    }
    origin + ((earliest - origin) / half - SLOT_EARLY).ceil() * half
}

/// The most frames queued for their slots. Half of them at most are generated, which leaves
/// buffers for the one being written and the ones on their way to the screen.
#[cfg(any(target_vendor = "apple", test))]
pub const MAX_DUE: usize = 6;

/// A generated frame this many seconds past its slot is not shown.
pub const GENERATED_LATE: f64 = 0.004;

/// How long before a frame's slot the second thread hands it to the presenter, in seconds.
/// Metal holds it from there to the exact time. Short, because the frame occupies one of the
/// layer's three drawables from this moment until it is on screen.
#[cfg(any(target_vendor = "apple", test))]
pub const WAKE_EARLY: f64 = 0.0005;

/// How long a frame may wait for a free drawable. A real frame waits most of a slot, since
/// losing it loses picture the console sent. A generated one waits less than the gap between
/// its slot and the refresh after it, so a late one still lands on its own refresh; at half a
/// millisecond most generated frames were given up while the frame before was still on its
/// way to the screen.
#[cfg(any(target_vendor = "apple", test))]
pub const REAL_WAIT: Duration = Duration::from_millis(6);
#[cfg(any(target_vendor = "apple", test))]
pub const GENERATED_WAIT: Duration = Duration::from_millis(3);

/// Drawables frames may claim beyond what the presenter counts as free. The presenter frees a
/// drawable when it is reported on screen, 18 to 26 ms after it was presented on a composited
/// window, which caps two in flight near 90 frames a second. The layer has the drawable back
/// sooner: with one more claimed, a live 1080p60 session lost 2 real and 58 generated frames
/// in 85 s (before: up to 30 and 60 every 5 s) and taking a drawable took 3 to 6 ms at worst,
/// apart from one 363 ms call.
#[cfg(any(target_vendor = "apple", test))]
pub const EXTRA: u32 = 1;

/// Why a frame on its way through the queue of `apple::framegen` was not shown. Each kind is
/// counted in one place only, named on the variant.
#[cfg(any(target_vendor = "apple", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gone {
    /// A real frame taken before generated frames went off, turned away from the queue:
    /// `dropped_handover`.
    Handover,
    /// A real frame not shown while the picture is hidden: `skipped_hidden`.
    Hidden,
    /// A generated frame too far past its slot, which would only delay the real one behind
    /// it: lost generated.
    LateGenerated,
    /// The oldest frame, pushed out of a full queue: lost real or generated, and
    /// `dropped_superseded` too for a real one. Only the Apple driver's queue pushes any out.
    #[cfg(target_vendor = "apple")]
    Superseded,
    /// Counted nowhere here: a generated frame turned away or not shown while hidden, a frame
    /// of an earlier epoch reaching its slot (the real ones were counted as handed back when
    /// the queue was cleared), or the sink stopping.
    Uncounted,
}

/// A frame for the queue, taken at an `epoch` that is or is no longer the current one: too old
/// to queue when generated frames went off since. `None` when it is to be queued.
#[cfg(any(target_vendor = "apple", test))]
pub fn admit(real: bool, epoch_ok: bool) -> Option<Gone> {
    if epoch_ok {
        None
    } else if real {
        Some(Gone::Handover)
    } else {
        Some(Gone::Uncounted)
    }
}

/// How many of the oldest frames give way, each as [`Gone::Superseded`], once the queue holds
/// `queued` frames. When the second thread is stuck: a generated frame's buffer is written again
/// some frames later.
#[cfg(any(target_vendor = "apple", test))]
pub fn evictions(queued: usize) -> usize {
    queued.saturating_sub(MAX_DUE)
}

/// Seconds until the frame due at `at` is to be handed to the presenter, on the clock `now`
/// was read from. Zero or less: now.
#[cfg(any(target_vendor = "apple", test))]
pub fn due_in(at: f64, now: f64) -> f64 {
    at - WAKE_EARLY - now
}

/// A frame taken from the front of the queue once its time has come (see [`due_in`]).
#[cfg(any(target_vendor = "apple", test))]
#[derive(Clone, Copy, Debug)]
pub struct DueFrame {
    pub real: bool,
    /// Its slot, in seconds on the clock `now` is read from.
    pub at: f64,
    pub now: f64,
    /// It was queued in the current epoch: generated frames have not gone off since.
    pub epoch_ok: bool,
    /// The picture is hidden.
    pub paused: bool,
    /// The sink is going away.
    pub stopping: bool,
}

/// The due verdict: what the show thread does with a frame whose time has come.
#[cfg(any(target_vendor = "apple", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DueVerdict {
    /// Hand it to the presenter, which may wait `wait` for a drawable and claim `extra` beyond
    /// the free ones.
    Present { wait: Duration, extra: u32 },
    Drop(Gone),
}

#[cfg(any(target_vendor = "apple", test))]
impl DueFrame {
    /// A generated frame may take the last drawable: holding one back for the real frame
    /// behind it lost four generated frames in five, and a real frame lost between two
    /// generated ones leaves the motion even.
    pub fn verdict(self) -> DueVerdict {
        let DueFrame { real, at, now, epoch_ok, paused, stopping } = self;
        // A generated frame this late would only delay the real one behind it. One taken
        // before generated frames went off is older than what the decode thread shows now;
        // one already waiting for a drawable at that moment can still follow a newer frame,
        // once. A hidden picture takes no drawables.
        let stale = !real && now - at > GENERATED_LATE;
        let old = !epoch_ok;
        if stale || old || paused || stopping {
            // Lost to lateness alone: the others were not going to be shown.
            let gone = if stale && !old && !paused {
                Gone::LateGenerated
            } else if real && paused {
                Gone::Hidden
            } else {
                Gone::Uncounted
            };
            return DueVerdict::Drop(gone);
        }
        let wait = if real { REAL_WAIT } else { GENERATED_WAIT };
        DueVerdict::Present { wait, extra: EXTRA }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Cadence, DueFrame, DueVerdict, EXTRA, GENERATED_LATE, GENERATED_WAIT, Gone, MAX_DUE, OFF_AT, OFF_STEP,
        ON_AFTER, REAL_WAIT, SLOT_EARLY, WAKE_EARLY, admit, due_in, evictions, next_slot,
    };

    const HALF: f64 = 1.0 / 120.0;

    #[test]
    fn not_made_counts_keep_each_reason_apart() {
        use super::{NotMade, NotMadeCounts};
        let mut counts = NotMadeCounts::default();
        for (i, why) in NotMade::ALL.into_iter().enumerate() {
            for _ in 0..=i {
                counts.add(why);
            }
        }
        for (i, why) in NotMade::ALL.into_iter().enumerate() {
            assert_eq!(counts.get(why), i as u32 + 1, "{}", why.name());
        }
    }

    #[test]
    fn fits_only_8_bit_sdr_up_to_1080p() {
        use crate::{Codec, ColorSpace, VideoFormat};
        let hd = VideoFormat { codec: Codec::H265, width: 1920, height: 1080, bit_depth: 8, color: ColorSpace::Sdr709 };
        assert!(super::fits(&hd));
        assert!(!super::fits(&VideoFormat { width: 3840, height: 2160, ..hd }));
        assert!(!super::fits(&VideoFormat { bit_depth: 10, color: ColorSpace::HdrPq2020, ..hd }));
    }

    #[test]
    fn slots_fall_mid_refresh_at_or_after_the_earliest_time() {
        let (anchor, now) = (100.0, 100.004);
        for step in 0..40 {
            let earliest = now + f64::from(step) * 0.0007;
            let slot = next_slot(earliest, HALF, anchor, 0.0, now, 120.0);
            let early = SLOT_EARLY * HALF + 1e-9;
            assert!(slot >= earliest - early && slot < earliest + HALF, "{earliest} -> {slot}");
            let refreshes = (slot - anchor) / HALF;
            assert!((refreshes.fract() - 0.5).abs() < 1e-6, "{slot} is not mid-refresh");
        }
    }

    #[test]
    fn the_two_refresh_slots_of_a_30_fps_game_fall_mid_refresh_too() {
        let (anchor, now, slot_len) = (100.0, 100.004, 2.0 * HALF);
        for step in 0..40 {
            let slot = next_slot(now + f64::from(step) * 0.0013, slot_len, anchor, 0.0, now, 120.0);
            let refreshes = (slot - anchor) / HALF;
            assert!((refreshes.fract() - 0.5).abs() < 1e-6, "{slot} is not mid-refresh");
        }
    }

    /// On a 60 Hz display (an iPad without ProMotion) a 30 fps game's slots are one refresh
    /// long, and the generated and the real frame each get a refresh of their own.
    #[test]
    fn the_slots_of_a_30_fps_game_fall_mid_refresh_on_a_60_hz_display() {
        let (anchor, now, refresh) = (100.0, 100.004, 1.0 / 60.0);
        let mut last = 0.0;
        for step in 0..40 {
            let earliest = now + f64::from(step) * 0.0013;
            let slot = next_slot(earliest, refresh, anchor, last, now, 60.0);
            let refreshes = (slot - anchor) / refresh;
            assert!((refreshes.fract() - 0.5).abs() < 1e-6, "{slot} is not mid-refresh");
            assert!(slot >= earliest - SLOT_EARLY * refresh - 1e-9 && slot < earliest + refresh);
            last = slot;
        }
    }

    /// What `next_slot` gave on a 120 Hz display while the refresh rate was a constant, for
    /// the slots of a 60 fps stream and of a 30 fps game, with no frame before to go by:
    /// unchanged to the last bit.
    #[test]
    fn slots_on_a_120_hz_display_are_what_they_were_with_the_rate_built_in() {
        let was = |earliest: f64, half: f64, anchor: f64| {
            let origin = anchor + 0.5 / 120.0;
            origin + ((earliest - origin) / half - SLOT_EARLY).ceil() * half
        };
        for (anchor, now) in [(100.0, 100.004), (50.0, 50.001), (86_400.25, 86_400.262_5)] {
            for half in [HALF, 2.0 * HALF, 0.016_683 / 2.0, 0.033_366 / 2.0] {
                for step in 0..200 {
                    let earliest = now + f64::from(step) * 0.000_37;
                    let slot = next_slot(earliest, half, anchor, 0.0, now, 120.0);
                    assert_eq!(slot.to_bits(), was(earliest, half, anchor).to_bits());
                }
            }
        }
    }

    /// The next frame comes one slot after the last, whether the last reached the screen one
    /// refresh after its slot or two.
    #[test]
    fn the_grid_stays_where_the_frame_before_is() {
        for half in [HALF, 2.0 * HALF] {
            for refreshes_to_screen in [0.5, 1.5] {
                let mut slot = next_slot(100.006, half, 100.0, 0.0, 100.004, 120.0);
                for _ in 0..50 {
                    let anchor = slot + refreshes_to_screen * HALF;
                    let next = next_slot(slot + half, half, anchor, slot, anchor + 0.001, 120.0);
                    assert!((next - slot - half).abs() < 1e-9, "{slot} then {next}, slots of {half}");
                    slot = next;
                }
            }
        }
    }

    #[test]
    fn slots_fall_mid_refresh_on_a_faster_display_too() {
        let (anchor, now, refresh) = (100.0, 100.003, 1.0 / 240.0);
        for step in 0..40 {
            let slot = next_slot(now + f64::from(step) * 0.0007, HALF, anchor, 0.0, now, 240.0);
            let refreshes = (slot - anchor) / refresh;
            assert!((refreshes.fract() - 0.5).abs() < 1e-6, "{slot} is not mid-refresh");
        }
    }

    /// Feeds `pictures` new pictures, each followed by `repeats` repeats; the last verdict.
    fn play(cadence: &mut Cadence, pictures: u32, repeats: u32) -> bool {
        for _ in 0..pictures {
            cadence.frame(false, false);
            for _ in 0..repeats {
                cadence.frame(true, false);
            }
        }
        cadence.on
    }

    #[test]
    fn frames_are_generated_for_a_30_fps_game_and_not_for_a_60_fps_one() {
        let mut thirty = Cadence::default();
        assert!(!play(&mut thirty, ON_AFTER, 1), "not before a second of it");
        assert!(play(&mut thirty, 2, 1), "a steady 30: generate");
        assert!(play(&mut thirty, 600, 1), "and keep generating");

        let mut sixty = Cadence::default();
        for _ in 0..3_600 {
            assert!(!sixty.frame(false, false), "a steady 60 never generates");
        }
    }

    #[test]
    fn frames_are_generated_for_a_stream_of_30_frames_a_second() {
        let mut cadence = Cadence::default();
        for picture in 0..=ON_AFTER {
            assert_eq!(cadence.frame(false, true), picture + 1 >= ON_AFTER, "picture {picture}");
        }
        // A 60 fps stream arrives in bursts: a long gap, then a short one. Never on.
        let mut bursty = Cadence::default();
        for frame in 0..3_600 {
            assert!(!bursty.frame(false, frame % 2 == 0));
        }
    }

    #[test]
    fn generating_stops_soon_when_the_game_goes_to_60_and_starts_again_at_30() {
        let mut cadence = Cadence::default();
        assert!(play(&mut cadence, 60, 1));
        assert!(play(&mut cadence, OFF_AT / OFF_STEP - 1, 0), "not on the first odd frames");
        assert!(!play(&mut cadence, 2, 0), "a steady 60: stop within a few frames");
        assert!(!play(&mut cadence, ON_AFTER - 1, 1), "back at 30, but not for a second yet");
        assert!(play(&mut cadence, 3, 1));
    }

    #[test]
    fn a_game_near_one_rate_does_not_flap() {
        // A steady 30 with an odd frame now and then stays on.
        let mut cadence = Cadence::default();
        assert!(play(&mut cadence, 60, 1));
        for _ in 0..50 {
            assert!(play(&mut cadence, 1, 0), "one picture without its repeat");
            assert!(play(&mut cadence, 9, 1));
        }
        // So does one that stands still for a while (a menu, a pause).
        assert!(play(&mut cadence, 1, 40));
        assert!(play(&mut cadence, 30, 1));
        // A steady 60 with a repeat now and then stays off.
        let mut cadence = Cadence::default();
        for _ in 0..50 {
            assert!(!play(&mut cadence, 9, 0));
            assert!(!play(&mut cadence, 1, 1), "one repeated frame");
        }
        // A game wavering between the two (45 a second) settles on off and stays there.
        let mut cadence = Cadence::default();
        assert!(play(&mut cadence, 60, 1));
        let verdicts: Vec<bool> = (0..200)
            .map(|_| {
                play(&mut cadence, 1, 1);
                play(&mut cadence, 1, 0)
            })
            .collect();
        let off_from = verdicts.iter().position(|on| !on).expect("it turns off");
        assert!(off_from < 45, "within about a second, was {off_from} pairs");
        assert!(verdicts[off_from..].iter().all(|on| !on), "and does not come back");
    }

    #[test]
    fn two_frames_a_slot_apart_never_share_a_refresh() {
        let (anchor, now) = (50.0, 50.001);
        let first = next_slot(now + 0.002, HALF, anchor, 0.0, now, 120.0);
        let second = next_slot(first + HALF, HALF, anchor, 0.0, now, 120.0);
        let refresh = |at: f64| ((at - anchor) / HALF).floor();
        assert_eq!(refresh(second) - refresh(first), 1.0);
    }

    #[test]
    fn the_slot_after_the_last_one_survives_a_shifted_anchor() {
        let now = 50.001;
        let first = next_slot(now + 0.002, HALF, 50.0, 0.0, now, 120.0);
        // The next frame sees an anchor one refresh later and 50 microseconds off.
        let second = next_slot(first + HALF, HALF, 50.0 + HALF + 0.00005, first, now + HALF, 120.0);
        assert!((second - first - HALF).abs() < 0.0001, "{first} then {second}");
    }

    #[test]
    fn without_a_fresh_anchor_the_earliest_time_stands() {
        assert_eq!(next_slot(7.25, HALF, 0.0, 0.0, 7.0, 120.0), 7.25, "nothing shown yet");
        assert_eq!(next_slot(7.25, HALF, 6.0, 0.0, 7.0, 120.0), 7.25, "the anchor is a second old");
        assert_eq!(next_slot(7.25, 0.0, 6.99, 0.0, 7.0, 120.0), 7.25, "no frame interval yet");
    }

    /// A frame due at 10 s, shown at `now`, of the current epoch, with the picture on screen.
    fn due(real: bool, now: f64) -> DueFrame {
        DueFrame { real, at: 10.0, now, epoch_ok: true, paused: false, stopping: false }
    }

    const GONE_LATE: DueVerdict = DueVerdict::Drop(Gone::LateGenerated);

    #[test]
    fn a_generated_frame_more_than_4_ms_late_is_lost() {
        let late = 10.0 + GENERATED_LATE + 0.0005;
        assert_eq!(due(false, late).verdict(), GONE_LATE);
        let in_time = 10.0 + GENERATED_LATE - 0.0005;
        assert_eq!(due(false, in_time).verdict(), DueVerdict::Present { wait: GENERATED_WAIT, extra: EXTRA });
        // A real frame is shown however late.
        assert_eq!(due(true, late + 1.0).verdict(), DueVerdict::Present { wait: REAL_WAIT, extra: EXTRA });
        // Late, but not going to be shown anyway: not counted as lost to lateness.
        let old = DueFrame { epoch_ok: false, ..due(false, late) };
        assert_eq!(old.verdict(), DueVerdict::Drop(Gone::Uncounted));
        let hidden = DueFrame { paused: true, ..due(false, late) };
        assert_eq!(hidden.verdict(), DueVerdict::Drop(Gone::Uncounted));
        // Stopping does not hide lateness.
        let stopping = DueFrame { stopping: true, ..due(false, late) };
        assert_eq!(stopping.verdict(), GONE_LATE);
    }

    #[test]
    fn a_generated_frame_exactly_4_ms_late_is_still_shown() {
        // At 0 s, so that `now - at` is exactly the limit; the comparison is strict.
        let frame = DueFrame { at: 0.0, now: GENERATED_LATE, ..due(false, 0.0) };
        assert_eq!(frame.now - frame.at, GENERATED_LATE);
        assert_eq!(frame.verdict(), DueVerdict::Present { wait: GENERATED_WAIT, extra: EXTRA });
    }

    #[test]
    fn a_frame_with_no_time_left_to_wait_is_presented_now() {
        // Woken exactly WAKE_EARLY before its slot: nothing left to wait (the show thread
        // presents at `due_in <= 0`), and the verdict presents it.
        let now = 10.0 - WAKE_EARLY;
        assert_eq!(due_in(10.0, now), 0.0);
        assert_eq!(due(false, now).verdict(), DueVerdict::Present { wait: GENERATED_WAIT, extra: EXTRA });
        assert_eq!(due(true, now).verdict(), DueVerdict::Present { wait: REAL_WAIT, extra: EXTRA });
    }

    #[test]
    fn a_real_frame_of_an_earlier_epoch_is_a_handover_drop() {
        assert_eq!(admit(true, false), Some(Gone::Handover));
        assert_eq!(admit(false, false), Some(Gone::Uncounted));
        assert_eq!(admit(true, true), None);
        assert_eq!(admit(false, true), None);
        // Reaching its slot after the queue was cleared, it was counted then.
        let old = DueFrame { epoch_ok: false, ..due(true, 10.0) };
        assert_eq!(old.verdict(), DueVerdict::Drop(Gone::Uncounted));
    }

    #[test]
    fn a_hidden_picture_skips_real_frames_only() {
        let real = DueFrame { paused: true, ..due(true, 10.0) };
        assert_eq!(real.verdict(), DueVerdict::Drop(Gone::Hidden));
        let old = DueFrame { epoch_ok: false, ..real };
        assert_eq!(old.verdict(), DueVerdict::Drop(Gone::Hidden), "hidden even when old");
        let generated = DueFrame { paused: true, ..due(false, 10.0) };
        assert_eq!(generated.verdict(), DueVerdict::Drop(Gone::Uncounted));
        let stopping = DueFrame { stopping: true, ..due(true, 10.0) };
        assert_eq!(stopping.verdict(), DueVerdict::Drop(Gone::Uncounted));
    }

    /// The queue as `apple::framegen` keeps it: frames are pushed, then the oldest give way.
    #[test]
    fn the_seventh_due_frame_pushes_out_the_oldest() {
        let mut queue = std::collections::VecDeque::new();
        let mut gone = Vec::new();
        // Real, generated, real, ...: the first, a real one, is the oldest.
        for index in 0..MAX_DUE + 1 {
            queue.push_back((index, index % 2 == 0));
            for _ in 0..evictions(queue.len()) {
                gone.extend(queue.pop_front());
            }
        }
        assert_eq!(gone, [(0, true)], "one superseded real frame");
        assert_eq!(queue.len(), MAX_DUE);
        assert_eq!(queue.front(), Some(&(1, false)));
        assert_eq!(evictions(MAX_DUE), 0);
        assert_eq!(evictions(MAX_DUE + 2), 2);
    }
}

/// Whole streams played through a [`Pacer`] on a clock of the test's own: frames arrive with
/// jitter, the processor takes the time the test says, the display refreshes at 120 Hz. The
/// two threads of `apple::framegen` are modelled as far as the pacer sees them: one frame is
/// handled at a time, a frame that arrives meanwhile replaces the one waiting, and frames go
/// straight to the screen while nothing is generated.
#[cfg(test)]
mod sim {
    use super::{
        Arrival, DueFrame, DueVerdict, GENERATED_LATE, Gone, MAX_GAP_US, Pacer, REST_FRAMES, Turn, WAKE_EARLY, due_in,
    };
    use crate::dedup::Seen;

    const FRAME_US: u64 = 16_667;
    const REFRESH: f64 = 1.0 / 120.0;
    /// The clock starts here, so that no time is taken for "nothing shown yet".
    const START_US: u64 = 100_000_000;
    /// What a frame's turn takes when nothing is made, the look for a repeat mostly.
    const LOOK_US: u64 = 300;
    /// A processor that keeps up: what an M5 takes for 1080p.
    const FAST_US: u64 = 11_000;

    const NEW: Seen = Seen { repeat: false, cut: false, still: false };
    const REPEAT: Seen = Seen { repeat: true, cut: false, still: false };
    const CUT: Seen = Seen { repeat: false, cut: true, still: false };
    const STILL: Seen = Seen { repeat: false, cut: false, still: true };

    /// xorshift64: the same stream every run.
    struct Rng(u64);

    impl Rng {
        fn below(&mut self, limit: u64) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0 % limit
        }
    }

    /// A stream in the making: frames [`FRAME_US`] apart, each up to `jitter_us` late.
    struct Stream {
        frames: Vec<(u64, Seen)>,
        next_us: u64,
        jitter_us: u64,
        rng: Rng,
        /// A picture can be made between its frames.
        able: bool,
    }

    impl Stream {
        fn new(jitter_us: u64) -> Self {
            Self {
                frames: Vec::new(),
                next_us: START_US,
                jitter_us,
                rng: Rng(0x9E37_79B9_7F4A_7C15),
                able: true,
            }
        }

        fn push(&mut self, seen: Seen) -> &mut Self {
            let late = self.rng.below(self.jitter_us + 1);
            self.frames.push((self.next_us + late, seen));
            self.next_us += FRAME_US;
            self
        }

        /// `pictures` pictures of a game at 30: each followed by its repeat.
        fn thirty(&mut self, pictures: u32) -> &mut Self {
            for _ in 0..pictures {
                self.push(NEW).push(REPEAT);
            }
            self
        }

        fn sixty(&mut self, pictures: u32) -> &mut Self {
            for _ in 0..pictures {
                self.push(NEW);
            }
            self
        }

        /// Nothing arrives for this long.
        fn hole(&mut self, us: u64) -> &mut Self {
            self.next_us += us;
            self
        }

        /// The index the next frame pushed will have.
        fn len(&self) -> usize {
            self.frames.len()
        }
    }

    /// A frame on its way to the screen.
    #[derive(Clone, Copy, Debug)]
    struct Shown {
        /// Seconds on the test's clock.
        at: f64,
        /// The frame of the stream it is, or for a generated one the frame it comes before.
        frame: usize,
        generated: bool,
    }

    #[derive(Default)]
    struct Played {
        /// What the pacer scheduled, in the order it did.
        shown: Vec<Shown>,
        /// Frames that went straight to the screen.
        direct: Vec<usize>,
        left_out: Vec<usize>,
        held: Vec<usize>,
        /// Frames that were to go through the pacer and were replaced before their turn.
        lost: Vec<usize>,
        /// The frame at which each rest started.
        rests: Vec<usize>,
        skipped: u32,
        /// [`Pacer::behind`] as it stood once each frame had arrived, by frame.
        behind: Vec<bool>,
    }

    impl Played {
        fn generated_before(&self, frame: usize) -> bool {
            self.shown.iter().any(|shown| shown.generated && shown.frame == frame)
        }

        fn made_in(&self, frames: std::ops::Range<usize>) -> usize {
            self.shown.iter().filter(|shown| shown.generated && frames.contains(&shown.frame)).count()
        }
    }

    /// Plays `stream`; `cost` is what the processor takes for the frame with the index given.
    fn play(pacer: &mut Pacer, stream: &Stream, cost: impl FnMut(usize) -> u64) -> Played {
        play_on(pacer, stream, 0.0, cost)
    }

    /// [`play`] on a display that puts a frame on screen `hops` refreshes later than the first
    /// one after its slot, as a window that is composited may.
    fn play_on(pacer: &mut Pacer, stream: &Stream, hops: f64, mut cost: impl FnMut(usize) -> u64) -> Played {
        let frames = &stream.frames;
        let mut played = Played { behind: vec![false; frames.len()], ..Played::default() };
        // When the pacer's thread is free, and whether frames come to it to be shown.
        let (mut free_us, mut through) = (0u64, pacer.always);
        // When the last frame that went straight to the screen reached it.
        let mut direct_at = 0.0f64;
        let mut next = 0;
        while next < frames.len() {
            free_us = free_us.max(frames[next].0);
            // The newest frame that has arrived by now; the ones before it were replaced.
            let mut index = next;
            while index + 1 < frames.len() && frames[index + 1].0 <= free_us {
                index += 1;
            }
            let behind = pacer.behind();
            played.behind[next..index].fill(behind);
            if through {
                played.lost.extend(next..index);
            } else {
                played.direct.extend(next..index);
            }
            next = index + 1;
            let (at_us, seen) = frames[index];
            let step = pacer.frame(Arrival { at_us, seen, shown: !through, able: stream.able });
            free_us += LOOK_US;
            if step.held {
                played.held.push(index);
            }
            match step.turn {
                Turn::LeftOut => {
                    if through {
                        played.left_out.push(index);
                    } else {
                        played.direct.push(index);
                    }
                }
                Turn::Watched => {
                    played.direct.push(index);
                    direct_at = (at_us as f64 / 1e6 / REFRESH).ceil() * REFRESH;
                }
                Turn::Show { between } => {
                    if between {
                        let took_us = cost(index);
                        free_us += took_us;
                        if pacer.ran(took_us + LOOK_US) {
                            played.rests.push(index);
                        }
                    }
                    let now = free_us as f64 / 1e6;
                    // The last time something reached the screen: the refresh after the time
                    // it was due, or after it arrived when it went straight there.
                    let on_screen = |due: f64| ((due / REFRESH).ceil() + hops) * REFRESH;
                    let scheduled = played.shown.iter().rev().take(8).map(|shown| on_screen(shown.at));
                    let anchor = scheduled
                        .chain([direct_at])
                        .filter(|at| *at <= now)
                        .fold(0.0, f64::max);
                    let slots = pacer.place(between, now, anchor, 120.0);
                    played.skipped += u32::from(slots.skipped);
                    if let Some(at) = slots.generated {
                        played.shown.push(Shown { at, frame: index, generated: true });
                    }
                    played.shown.push(Shown { at: slots.real, frame: index, generated: false });
                }
            }
            played.behind[index] = pacer.behind();
            // What the decode callback reads for the frames after this one.
            through = pacer.always || pacer.generating();
        }
        played
    }

    /// Every frame scheduled is due after the one before it.
    fn assert_in_order(played: &Played) {
        for pair in played.shown.windows(2) {
            assert!(pair[1].at > pair[0].at, "{:?} then {:?}", pair[0], pair[1]);
        }
    }

    /// Pairs of frames in a row that are due in one refresh of the display, where only one of
    /// them can be seen.
    fn sharing_a_refresh(played: &Played) -> usize {
        let refresh = |shown: &Shown| (shown.at / REFRESH).floor();
        played.shown.windows(2).filter(|pair| refresh(&pair[1]) <= refresh(&pair[0])).count()
    }

    #[test]
    fn a_game_at_30_is_shown_at_an_even_60() {
        let mut stream = Stream::new(3_000);
        stream.thirty(600);
        for hops in [0.0, 1.0] {
            evenly_at_60(&stream, &play_on(&mut Pacer::new(false), &stream, hops, |_| FAST_US));
        }
    }

    fn evenly_at_60(stream: &Stream, played: &Played) {
        assert_in_order(played);
        assert!(played.lost.is_empty() && played.rests.is_empty() && played.skipped == 0);
        assert_eq!(sharing_a_refresh(played), 0);
        // Two seconds in, the stream's first second having gone to finding the rate.
        let settled: Vec<&Shown> = played.shown.iter().filter(|shown| shown.frame >= 120).collect();
        assert!(settled.len() > 900, "{} frames", settled.len());
        for pair in settled.windows(2) {
            assert_ne!(pair[0].generated, pair[1].generated, "a real frame, then a generated one");
            let gap = pair[1].at - pair[0].at;
            assert!((gap - 2.0 * REFRESH).abs() < 0.002, "{gap} s between {:?} {:?}", pair[0], pair[1]);
        }
        // Each picture is on screen within its processing time, half the time between two
        // pictures and a slot of waiting for the grid.
        for shown in settled.iter().filter(|shown| !shown.generated) {
            let delay = shown.at - stream.frames[shown.frame].0 as f64 / 1e6;
            assert!(delay < 0.045, "frame {} waited {delay} s", shown.frame);
        }
    }

    /// A game at 30 through the pacer, then each slot through the show thread's due verdict.
    /// The thread wakes once nothing is left to wait, up to a millisecond later, and `late`
    /// more seconds after that for the frame with the index given. What was presented, and
    /// what was dropped and why.
    fn through_the_show_thread(mut late: impl FnMut(usize) -> f64) -> (Played, Played, Vec<(Shown, Gone)>) {
        let mut stream = Stream::new(3_000);
        stream.thirty(600);
        let played = play(&mut Pacer::new(false), &stream, |_| FAST_US);
        assert!(played.shown.len() > 900, "{} frames", played.shown.len());
        let mut rng = Rng(0x2545_F491_4F6C_DD1D);
        let mut presented = Played::default();
        let mut dropped = Vec::new();
        for (index, shown) in played.shown.iter().enumerate() {
            let woken = due_in(shown.at, 0.0);
            let now = woken + (1 + rng.below(1_000)) as f64 / 1e6 + late(index);
            assert!(due_in(shown.at, now) <= 0.0);
            let frame = DueFrame { real: !shown.generated, at: shown.at, now, epoch_ok: true, paused: false, stopping: false };
            match frame.verdict() {
                DueVerdict::Present { .. } => presented.shown.push(*shown),
                DueVerdict::Drop(gone) => dropped.push((*shown, gone)),
            }
        }
        (played, presented, dropped)
    }

    /// Taken at most half a millisecond past its slot, every frame is presented, in order, one
    /// to a refresh.
    #[test]
    fn a_game_at_30_through_the_show_thread_keeps_order_and_one_frame_a_refresh() {
        let (played, presented, dropped) = through_the_show_thread(|_| 0.0);
        assert!(dropped.is_empty(), "{dropped:?}");
        assert_eq!(presented.shown.len(), played.shown.len());
        assert_in_order(&presented);
        assert_eq!(sharing_a_refresh(&presented), 0);
    }

    /// Every third frame taken up to 10 ms more than [`GENERATED_LATE`] past its slot: the late generated ones are
    /// lost to lateness, and every real one is still presented, in order, one to a refresh.
    #[test]
    fn a_late_show_thread_loses_only_generated_frames() {
        let mut rng = Rng(0x5851_F42D_4C95_7F2D);
        let (played, presented, dropped) = through_the_show_thread(|index| {
            // Past the early wake-up, then past the limit.
            if index % 3 == 0 { WAKE_EARLY + GENERATED_LATE + (1 + rng.below(10_000)) as f64 / 1e6 } else { 0.0 }
        });
        let late = played.shown.iter().step_by(3);
        assert!(late.clone().any(|shown| !shown.generated), "some real frames are late too");
        assert_eq!(dropped.len(), late.filter(|shown| shown.generated).count());
        assert!(dropped.len() > 100, "{} dropped", dropped.len());
        for (shown, gone) in &dropped {
            assert!(shown.generated, "{shown:?} dropped");
            assert_eq!(*gone, Gone::LateGenerated, "{shown:?}");
        }
        let real = |p: &Played| p.shown.iter().filter(|shown| !shown.generated).count();
        assert_eq!(real(&presented), real(&played), "every real frame is presented");
        assert_eq!(presented.shown.len() + dropped.len(), played.shown.len());
        assert_in_order(&presented);
        assert_eq!(sharing_a_refresh(&presented), 0);
    }

    #[test]
    fn a_game_at_60_goes_straight_to_the_screen() {
        let mut stream = Stream::new(3_000);
        stream.sixty(1_200);
        let played = play(&mut Pacer::new(false), &stream, |_| FAST_US);
        assert!(played.shown.is_empty(), "nothing waits for a slot");
        assert_eq!(played.direct.len(), 1_200);
    }

    #[test]
    fn asked_to_generate_at_any_rate_a_game_at_60_is_shown_at_120() {
        let mut stream = Stream::new(2_000);
        stream.sixty(600);
        // A processor that makes a frame within the 16.7 ms there are.
        let played = play(&mut Pacer::new(true), &stream, |_| 6_000);
        assert_in_order(&played);
        assert!(played.made_in(120..600) > 440, "made {}", played.made_in(120..600));
    }

    #[test]
    fn nothing_is_generated_across_a_cut_or_in_front_of_a_still_picture() {
        let mut stream = Stream::new(2_000);
        stream.thirty(100);
        let cut = stream.len();
        stream.push(CUT).push(REPEAT).thirty(50);
        let still = stream.len();
        for _ in 0..20 {
            stream.push(STILL).push(REPEAT);
        }
        let moving = stream.len();
        stream.thirty(50);
        let played = play(&mut Pacer::new(false), &stream, |_| FAST_US);
        assert_in_order(&played);
        assert!(played.lost.is_empty());
        assert!(played.generated_before(cut - 2) && played.generated_before(cut + 2));
        assert!(!played.generated_before(cut), "the cut");
        assert_eq!(played.made_in(still..moving), 0, "the still stretch");
        assert_eq!(played.held.len(), 21);
        assert_eq!(played.made_in(moving..moving + 100), 50, "and on again at once");
    }

    #[test]
    fn nothing_is_generated_across_a_hole_in_the_stream() {
        let mut stream = Stream::new(2_000);
        stream.thirty(100);
        let after = stream.len();
        stream.hole(2 * MAX_GAP_US).thirty(100);
        let played = play(&mut Pacer::new(false), &stream, |_| FAST_US);
        assert_in_order(&played);
        assert!(!played.generated_before(after), "across the hole");
        assert!(played.generated_before(after + 2), "the pair after it");
    }

    #[test]
    fn after_a_long_stall_the_rate_is_found_again_before_anything_is_generated() {
        let mut stream = Stream::new(2_000);
        stream.thirty(100);
        let after = stream.len();
        stream.hole(700_000).thirty(100);
        let played = play(&mut Pacer::new(false), &stream, |_| FAST_US);
        assert_in_order(&played);
        assert_eq!(played.made_in(after..after + 58), 0, "a second of looking first");
        assert!(played.made_in(after + 60..after + 200) > 60);
    }

    #[test]
    fn one_run_held_up_does_not_rest_the_processor() {
        let mut stream = Stream::new(2_000);
        stream.thirty(600);
        // Long enough to carry the average over the time between two pictures if taken whole.
        let played = play(&mut Pacer::new(false), &stream, |frame| match frame {
            400 | 700 | 1_000 => 400_000,
            _ => FAST_US,
        });
        assert_in_order(&played);
        assert!(played.rests.is_empty(), "rested at {:?}", played.rests);
        assert!(played.behind.iter().all(|behind| !behind));
        assert!(played.lost.len() <= 3 * 26, "lost {:?}", played.lost);
        assert!(played.made_in(1_100..1_200) == 50, "and generating goes on");
    }

    #[test]
    fn a_processor_too_slow_rests_longer_each_time_and_is_trusted_again_when_it_keeps_up() {
        let mut stream = Stream::new(2_000);
        stream.thirty(8_000);
        // Too slow for the 33 ms between two pictures, then quick, then too slow once more.
        let (recovers, slow_again) = (10_600, 14_400);
        let played = play(&mut Pacer::new(false), &stream, |frame| {
            if frame < recovers || frame >= slow_again { 40_000 } else { FAST_US }
        });
        assert_in_order(&played);
        let first: Vec<usize> = played.rests.iter().copied().filter(|at| *at < recovers).collect();
        let waits: Vec<usize> = first.windows(2).map(|pair| pair[1] - pair[0]).collect();
        assert!(waits.len() >= 6, "rests at {:?}", played.rests);
        assert!(waits[..4].windows(2).all(|pair| pair[1] > pair[0] + 250), "longer each time: {waits:?}");
        assert_eq!(waits[4], waits[5], "up to a limit: {waits:?}");
        assert!(played.behind[first[0] + 1..recovers].iter().all(|behind| *behind), "said so throughout");

        // Quick again: it is trusted once it has kept up for a while, not at the first good run.
        let last = *first.last().expect("rested");
        let proved = (last..slow_again).find(|at| !played.behind[*at]).expect("the flag comes down");
        let kept_up = played.made_in(last..proved);
        assert!((REST_FRAMES as usize..REST_FRAMES as usize + 60).contains(&kept_up), "made {kept_up}");
        assert!(played.made_in(slow_again - 400..slow_again) == 200, "generating by then");

        // Too slow once more: the rests start short again.
        let second: Vec<usize> = played.rests.iter().copied().filter(|at| *at >= slow_again).collect();
        assert!(second.len() >= 2, "rests at {:?}", played.rests);
        let again = second[1] - second[0];
        assert!(again.abs_diff(waits[0]) < 100, "as short as the first time: {again}, {waits:?}");
    }

    #[test]
    fn a_stall_takes_the_too_slow_flag_down_with_the_rate() {
        let mut stream = Stream::new(2_000);
        stream.thirty(200);
        let after = stream.len();
        stream.hole(700_000).sixty(200);
        let played = play(&mut Pacer::new(false), &stream, |_| 40_000);
        assert!(played.behind[after - 1], "too slow before the stall");
        assert!(played.behind[after..].iter().all(|behind| !behind), "not said of a game at 60");
    }

    /// Seen live on 2026-11-28: in a quiet scene a repeat now and then passes for a new
    /// picture, the rhythm breaks, and the frame interval is taken afresh from one gap. Frames
    /// arrive in bursts, so that gap can be a few milliseconds, less than any processor takes.
    #[test]
    fn a_broken_rhythm_in_a_bursty_stream_does_not_make_the_processor_look_slow() {
        let mut stream = Stream::new(13_000);
        stream.thirty(100);
        for picture in 0..2_000 {
            stream.push(NEW).push(if picture % 7 == 3 { STILL } else { REPEAT });
        }
        let played = play(&mut Pacer::new(false), &stream, |_| 13_700);
        assert_in_order(&played);
        assert!(played.made_in(200..4_200) > 1_500, "generating: made {}", played.made_in(200..4_200));
        assert!(played.rests.is_empty(), "rested at {:?}", played.rests);
        assert!(played.behind.iter().all(|behind| !behind));
    }

    /// The same, where the rhythm stays broken for a while: a game that drops to 20 pictures a
    /// second in stretches, each picture sent three times, so repeats are not left out and the
    /// interval stays the one taken at the break until the average has come right.
    #[test]
    fn a_rhythm_that_stays_broken_does_not_make_the_processor_look_slow() {
        let mut stream = Stream::new(13_000);
        stream.thirty(100);
        for _ in 0..80 {
            stream.thirty(10);
            for _ in 0..25 {
                stream.push(NEW).push(REPEAT).push(REPEAT);
            }
        }
        let played = play(&mut Pacer::new(false), &stream, |_| 13_700);
        assert_in_order(&played);
        assert!(played.rests.is_empty(), "rested at {:?}", played.rests);
        assert!(played.behind.iter().all(|behind| !behind));
        assert!(played.made_in(200..stream.len()) > 2_500, "made {}", played.made_in(200..stream.len()));
    }

    /// No processor for these frames (too large, or it failed): every frame is shown as it
    /// comes, repeats included, whether the game is at 30 or frames are asked for at any rate.
    #[test]
    fn where_nothing_can_be_generated_every_frame_is_shown() {
        let mut stream = Stream::new(2_000);
        stream.able = false;
        stream.thirty(300);
        let watched = play(&mut Pacer::new(false), &stream, |_| FAST_US);
        assert_eq!(watched.direct.len(), 600, "straight to the screen");
        assert!(watched.shown.is_empty() && watched.left_out.is_empty());

        let always = play(&mut Pacer::new(true), &stream, |_| FAST_US);
        assert_in_order(&always);
        assert!(always.left_out.is_empty() && always.lost.is_empty());
        assert_eq!(always.shown.iter().filter(|shown| !shown.generated).count(), 600);
        assert_eq!(always.made_in(0..600), 0);
    }

    /// What `android::framegen` adds to [`Played`].
    #[derive(Default)]
    struct OnAndroid {
        played: Played,
        /// Repeats left out whose slot got no generated frame: the frame after them was shown
        /// without one.
        unfilled: Vec<usize>,
        /// For each repeat, cut or still shown with nothing made in front of it: how long from
        /// the thread's turn at it (after the look) to its slot, in seconds.
        waits: Vec<(usize, f64)>,
        /// Real frames waiting for their slot that a newer one took the place of.
        overtaken: Vec<usize>,
    }

    /// A display at 60 Hz, as the SHIELD's.
    const VSYNC: f64 = 1.0 / 60.0;

    /// How long before its slot `android::framegen` hands a real frame over (`REAL_EARLY`).
    const HANDED_EARLY: f64 = 0.003;

    /// A stream through the one thread of `android::framegen`: a frame that arrives while it is
    /// busy replaces the one waiting; frames go straight to the screen while nothing is
    /// generated; before a picture is made, or a frame placed behind the one before, the
    /// thread waits for that one to be handed over (`Due::settle`); a frame the pacer says
    /// takes over is shown at once, and what waited is dropped.
    fn play_android(pacer: &mut Pacer, stream: &Stream, mut cost: impl FnMut(usize) -> u64) -> OnAndroid {
        let frames = &stream.frames;
        let mut out = OnAndroid::default();
        let (mut free_us, mut through) = (0u64, pacer.always);
        let mut direct_at = 0.0f64;
        // A repeat was left out and its slot is still to be filled.
        let mut awaiting = false;
        let mut next = 0;
        while next < frames.len() {
            free_us = free_us.max(frames[next].0);
            let mut index = next;
            while index + 1 < frames.len() && frames[index + 1].0 <= free_us {
                index += 1;
            }
            let played = &mut out.played;
            if through {
                played.lost.extend(next..index);
            } else {
                played.direct.extend(next..index);
            }
            next = index + 1;
            let (at_us, seen) = frames[index];
            let step = pacer.frame(Arrival { at_us, seen, shown: !through, able: stream.able });
            free_us += LOOK_US;
            if step.held {
                played.held.push(index);
            }
            match step.turn {
                Turn::LeftOut if through => {
                    played.left_out.push(index);
                    awaiting = true;
                }
                Turn::LeftOut | Turn::Watched => {
                    played.direct.push(index);
                    direct_at = (at_us as f64 / 1e6 / VSYNC).ceil() * VSYNC;
                }
                Turn::Show { between } => {
                    let turn = free_us as f64 / 1e6;
                    let mut now = turn;
                    if pacer.takes_over() {
                        // What has not been handed over yet goes.
                        while played.shown.last().is_some_and(|last| last.at - HANDED_EARLY > now) {
                            let gone = played.shown.pop().expect("just looked");
                            if !gone.generated {
                                out.overtaken.push(gone.frame);
                            }
                        }
                    } else if let Some(last) = played.shown.last() {
                        now = now.max(last.at - HANDED_EARLY);
                    }
                    if between {
                        let took_us = cost(index);
                        now += took_us as f64 / 1e6;
                        if pacer.ran(took_us + LOOK_US) {
                            played.rests.push(index);
                        }
                    }
                    free_us = (now * 1e6).ceil() as u64;
                    let on_screen = |due: f64| (due / VSYNC).ceil() * VSYNC;
                    let anchor = played
                        .shown
                        .iter()
                        .rev()
                        .take(8)
                        .map(|shown| on_screen(shown.at))
                        .chain([direct_at])
                        .filter(|at| *at <= now)
                        .fold(0.0, f64::max);
                    let slots = pacer.place(between, now, anchor, 60.0);
                    played.skipped += u32::from(slots.skipped);
                    if awaiting && slots.generated.is_none() {
                        out.unfilled.push(index);
                    }
                    awaiting = false;
                    if !between && (step.held || step.repeat) {
                        out.waits.push((index, slots.real - turn));
                    }
                    if let Some(at) = slots.generated {
                        played.shown.push(Shown { at, frame: index, generated: true });
                    }
                    played.shown.push(Shown { at: slots.real, frame: index, generated: false });
                }
            }
            through = pacer.always || pacer.generating();
        }
        out
    }

    /// What a SHIELD TV takes to make a 1080p frame: a guess, it has not been measured.
    const TEGRA_US: u64 = 14_000;

    #[test]
    fn on_android_a_game_at_30_with_exact_repeats_has_every_left_out_slot_filled() {
        let mut stream = Stream::new(3_000);
        stream.thirty(600);
        let out = play_android(&mut Pacer::new(false).fill_only(), &stream, |_| TEGRA_US);
        let played = &out.played;
        assert_in_order(played);
        assert!(played.lost.is_empty() && played.rests.is_empty(), "lost {:?}", played.lost);
        assert!(played.made_in(120..1_200) > 500, "made {}", played.made_in(120..1_200));
        assert!(played.left_out.len() > 500, "{} left out", played.left_out.len());
        assert!(out.unfilled.is_empty(), "left out with nothing in their place: {:?}", out.unfilled);
        // As evenly as on Apple, a slot a refresh.
        let settled: Vec<&Shown> = played.shown.iter().filter(|shown| shown.frame >= 120).collect();
        for pair in settled.windows(2) {
            assert_ne!(pair[0].generated, pair[1].generated);
            assert!((pair[1].at - pair[0].at - VSYNC).abs() < 0.002, "{:?} then {:?}", pair[0], pair[1]);
        }
    }

    /// The SHIELD's log (2026-12-03): a game at 30 that the detector found standing still at
    /// every picture, with the repeats left out, so 116 frames in 5 s were never shown and
    /// nothing came in their place.
    #[test]
    fn on_android_a_still_picture_at_30_shows_its_repeats() {
        let mut stream = Stream::new(3_000);
        for _ in 0..300 {
            stream.push(STILL).push(REPEAT);
        }
        let before = play_android(&mut Pacer::new(false), &stream, |_| TEGRA_US);
        assert_eq!(before.played.made_in(0..600), 0);
        assert!(before.unfilled.len() > 200, "the bad decision: {} unfilled", before.unfilled.len());

        let out = play_android(&mut Pacer::new(false).fill_only(), &stream, |_| TEGRA_US);
        assert_eq!(out.played.made_in(0..600), 0);
        assert!(out.played.left_out.is_empty(), "left out {:?}", out.played.left_out);
        assert!(out.unfilled.is_empty());
        assert!(out.played.lost.is_empty());
        let seen = out.played.direct.len() + out.played.shown.iter().filter(|shown| !shown.generated).count();
        assert_eq!(seen, 600, "every frame shown");
        assert!(out.waits.iter().all(|(_, wait)| *wait <= VSYNC), "{:?}", out.waits);
    }

    /// Cuts and stretches of a still picture in a game at 30 with motion in between: nothing is
    /// made across them, the frame is shown within a refresh of the thread's turn at it, and
    /// only the repeat just before each cut or still stretch is left out with nothing in its
    /// place (it was left out before the picture after it was seen).
    #[test]
    fn on_android_a_cut_or_a_still_is_not_held_back_behind_the_frame_before() {
        let mut stream = Stream::new(3_000);
        stream.thirty(100);
        let mut breaks = 0;
        for round in 0..20 {
            stream.thirty(20);
            if round % 2 == 0 {
                stream.push(CUT).push(REPEAT);
            } else {
                for _ in 0..10 {
                    stream.push(STILL).push(REPEAT);
                }
            }
            breaks += 1;
        }
        stream.thirty(20);
        for cost in [8_000, TEGRA_US, 20_000] {
            let before = play_android(&mut Pacer::new(false), &stream, |_| cost);
            let out = play_android(&mut Pacer::new(false).fill_only(), &stream, |_| cost);
            let played = &out.played;
            assert_in_order(played);
            // Slower than that, the thread is still busy when a repeat arrives, and the
            // picture after it replaces it.
            if cost <= TEGRA_US {
                assert!(played.lost.is_empty(), "lost {:?} with {cost} us", played.lost);
            }
            assert!(played.made_in(200..stream.len()) > 300, "made {}", played.made_in(200..stream.len()));
            assert!(out.unfilled.len() <= breaks, "{} unfilled, {breaks} breaks", out.unfilled.len());
            assert!(before.unfilled.len() > out.unfilled.len() + 50, "{} unfilled before", before.unfilled.len());
            let longest = |o: &OnAndroid| o.waits.iter().map(|(_, wait)| *wait).fold(0.0, f64::max);
            assert!(longest(&out) <= VSYNC, "waited {} s with {cost} us", longest(&out));
            if cost >= TEGRA_US {
                assert!(longest(&before) > VSYNC, "the bad decision: {} s", longest(&before));
            }
        }
    }
}
