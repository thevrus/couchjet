//! The present policy: whether a frame that wants a drawable draws now, waits for one or is
//! given up, and why. A pure state machine over the [`DrawableLedger`] and the layer's stuck
//! state; `present::Flight` is its adapter: it keeps the policy under one mutex, reads the
//! clock, calls `nextDrawable`, renders, sleeps between polls and runs the recovery probe.
//! Nothing here reads a clock, takes a lock or touches the layer.
//!
//! These are the rules the presenter has always had, moved here unchanged so they can be
//! traced with a synthetic clock (see the tests). A frame answered [`Decision::Wait`] keeps its
//! thread: the thread polls ([`Event::Poll`]) until a drawable is free or the frame's own
//! `hold_us` has passed. Several frames may wait or draw at once (the decode callback, the
//! frame-generation thread and the caller of `set_presenting` each bring their own).
//!
//! It also decides what a decoded frame does while the sink is hidden (`set_presenting(false)`):
//! the newest is kept for the moment presenting resumes, and any it replaces is passed over.

use core::time::Duration;

use super::ledger::{Asked, Claim, DrawableLedger};
use crate::skip::Skip;

/// Microseconds since the sink's epoch (`Shared::us`).
pub(super) type Us = u64;

/// A frame, as the adapter numbers them. The policy never sees the image.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct FrameId(pub u64);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Kind {
    /// A decoded frame of the stream.
    Real,
    /// A frame made by frame generation: losing one loses no stream frame.
    Generated,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Event {
    /// New stream parameters: the layer gets a fresh try.
    Configure,
    /// The sink presents again: the layer gets a fresh try, and the frame kept while hidden is
    /// shown ([`Decision::ShowKept`]).
    Visible,
    /// The sink stops presenting (`set_presenting(false)`): decoded frames are kept or passed
    /// over instead of shown. The layer's stuck state and frames already on their way are left
    /// as they are.
    Hidden,
    /// The decoder output a frame, before it goes to any present path. `keepable`: the adapter
    /// can keep it while hidden (false without a presenter, where there is no image).
    Decoded { keepable: bool },
    /// A frame wants a drawable. It may wait up to `hold_us` for one and may claim `extra`
    /// drawables beyond the usual limit (see [`DrawableLedger::claim`]).
    Frame {
        id: FrameId,
        kind: Kind,
        hold_us: u32,
        extra: u32,
    },
    /// The thread of a frame answered [`Decision::Wait`] looks again.
    Poll { id: FrameId },
    /// `nextDrawable` returned for a frame answered [`Decision::Draw`], after `took_us`
    /// (rounded up, so "slower than the limit" means what it did on the unrounded time).
    Asked {
        id: FrameId,
        took_us: u64,
        got: bool,
    },
    /// The frame was presented.
    Drawn { id: FrameId },
    /// The frame got a drawable but was not presented, for `why`.
    Refused { id: FrameId, why: Skip },
    /// The presented handler ran: a drawable reached the screen or was skipped.
    Shown,
    /// The recovery probe's `nextDrawable` returned, with a drawable or not.
    Probed { got: bool },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Decision {
    /// Nothing for the caller to do.
    Idle,
    /// The frame holds a drawable claim: take a drawable and draw.
    Draw,
    /// No drawable is free yet: keep the frame and send [`Event::Poll`] shortly.
    Wait,
    /// The frame is given up for this reason (already [`Skip::GeneratedLate`] for a generated
    /// frame); its claim, if it had one, is given back.
    Skip(Skip),
    /// A decoded frame goes on to the present path.
    Show,
    /// Hidden: keep the decoded frame for [`Event::Visible`]. `replaced`: it takes the place of
    /// a kept one, which is passed over (`skipped_hidden`).
    Keep { replaced: bool },
    /// Hidden, and the decoded frame cannot be kept: passed over (`skipped_hidden`).
    PassOver,
    /// Presenting resumed: show the frame kept while hidden.
    ShowKept,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Step {
    pub decision: Decision,
    /// The layer is closed until the recovery probe gets a drawable: make sure the probe runs
    /// (after [`Event::Probed`]: keep probing).
    pub probe: bool,
}

/// What the stats and the recovery probe read.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Snapshot {
    /// Not presenting: the display link pauses, frame generation gives due frames up.
    pub hidden: bool,
    /// Closed by a slow `nextDrawable`: only a shown drawable, a probe or a fresh try re-opens.
    pub slow: bool,
    /// `nextDrawable` calls made by recovery probes (`SinkStats::layer_probes`).
    pub probes: u64,
    /// Probes that got a drawable and re-opened the layer (`SinkStats::layer_recoveries`).
    pub recoveries: u64,
}

/// Whether the layer may be asked for a drawable.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Gate {
    Open,
    /// Refused at once: not asked again before `until`.
    Stuck {
        until: Us,
    },
    /// Answered slowly: not asked again until a drawable is shown, the probe gets one or the
    /// sink starts over. A call that blocked once may block for a second the next time.
    Slow,
}

impl Gate {
    fn closed(self, now: Us) -> bool {
        match self {
            Gate::Open => false,
            Gate::Stuck { until } => now < until,
            Gate::Slow => true,
        }
    }
}

/// A frame between [`Event::Frame`] and the decision that ends it.
#[derive(Clone, Copy, Debug)]
struct Pending {
    id: FrameId,
    kind: Kind,
    extra: u32,
    /// `Some(deadline)` while waiting for a claim; `None` once it holds one and draws.
    waiting: Option<Us>,
}

/// Frames that can be pending at once without the list allocating: one per drawing thread.
const PENDING: usize = 4;

#[derive(Debug)]
pub(super) struct PresentPolicy {
    ledger: DrawableLedger,
    gate: Gate,
    pending: Vec<Pending>,
    /// Between [`Event::Hidden`] and [`Event::Visible`].
    hidden: bool,
    /// The adapter keeps a decoded frame for [`Event::Visible`].
    kept: bool,
    probes: u64,
    recoveries: u64,
}

impl PresentPolicy {
    /// A policy for a layer with `depth` drawables (see [`DrawableLedger::depth`]).
    pub(super) fn new(depth: usize) -> Self {
        Self {
            ledger: DrawableLedger::new(depth),
            gate: Gate::Open,
            pending: Vec::with_capacity(PENDING),
            hidden: false,
            kept: false,
            probes: 0,
            recoveries: 0,
        }
    }

    pub(super) fn snapshot(&self) -> Snapshot {
        Snapshot {
            hidden: self.hidden,
            slow: self.gate == Gate::Slow,
            probes: self.probes,
            recoveries: self.recoveries,
        }
    }

    pub(super) fn step(&mut self, now: Us, event: Event) -> Step {
        let mut probe = false;
        let decision = match event {
            Event::Configure => {
                self.gate = Gate::Open;
                Decision::Idle
            }
            Event::Visible => {
                self.gate = Gate::Open;
                self.hidden = false;
                if core::mem::take(&mut self.kept) {
                    Decision::ShowKept
                } else {
                    Decision::Idle
                }
            }
            Event::Hidden => {
                self.hidden = true;
                Decision::Idle
            }
            Event::Decoded { keepable } => match (self.hidden, keepable) {
                (false, _) => Decision::Show,
                (true, false) => Decision::PassOver,
                (true, true) => Decision::Keep {
                    replaced: core::mem::replace(&mut self.kept, true),
                },
            },
            Event::Frame {
                id,
                kind,
                hold_us,
                extra,
            } => {
                let until = now.saturating_add(u64::from(hold_us));
                self.pending.push(Pending {
                    id,
                    kind,
                    extra,
                    waiting: Some(until),
                });
                self.claim(now, self.pending.len() - 1, &mut probe)
            }
            Event::Poll { id } => match self.find(id) {
                Some(at) if self.pending[at].waiting.is_some() => self.claim(now, at, &mut probe),
                _ => Decision::Idle,
            },
            Event::Asked { id, took_us, got } => {
                match Asked::of(Duration::from_micros(took_us), got) {
                    Asked::Fine => {}
                    Asked::Slow => {
                        self.gate = Gate::Slow;
                        probe = true;
                    }
                    Asked::Refused { retry_in } => {
                        let until = now.saturating_add(retry_in.as_micros() as u64);
                        self.gate = Gate::Stuck { until };
                    }
                }
                let found = self.find(id);
                // Only a frame answered `Draw` asks; one unknown here would be a frame that
                // got a drawable and is counted nowhere.
                debug_assert!(found.is_some(), "Asked for unknown frame {id:?}");
                match found {
                    Some(_) if got => Decision::Draw,
                    Some(at) => self.give_up(at, Skip::LayerRefused),
                    None => Decision::Idle,
                }
            }
            Event::Drawn { id } => {
                if let Some(at) = self.find(id) {
                    self.pending.swap_remove(at);
                }
                Decision::Idle
            }
            Event::Refused { id, why } => match self.find(id) {
                Some(at) => self.give_up(at, why),
                None => Decision::Idle,
            },
            Event::Shown => {
                self.gate = Gate::Open; // drawables are moving again
                self.ledger.shown(now);
                Decision::Idle
            }
            Event::Probed { got } => {
                self.probes += 1;
                if got && self.gate == Gate::Slow {
                    self.gate = Gate::Open;
                    self.recoveries += 1;
                }
                probe = self.gate == Gate::Slow;
                Decision::Idle
            }
        };
        Step { decision, probe }
    }

    fn find(&self, id: FrameId) -> Option<usize> {
        self.pending.iter().position(|p| p.id == id)
    }

    /// One claim attempt for the waiting frame at `at`. A claim granted while the layer is
    /// closed is given straight back: the claim moves the ledger's stale clock all the same.
    fn claim(&mut self, now: Us, at: usize, probe: &mut bool) -> Decision {
        let Pending { extra, waiting, .. } = self.pending[at];
        let out_of_time = waiting.is_some_and(|until| now >= until);
        match self.ledger.claim(now, extra, out_of_time) {
            Claim::Wait => Decision::Wait,
            Claim::Drop => {
                let kind = self.pending.swap_remove(at).kind;
                Decision::Skip(reason(kind, Skip::PoolFull))
            }
            Claim::Draw if self.gate.closed(now) => {
                *probe = self.gate == Gate::Slow;
                self.give_up(at, Skip::LayerStuck)
            }
            Claim::Draw => {
                self.pending[at].waiting = None;
                Decision::Draw
            }
        }
    }

    /// Ends the frame at `at`, which holds a claim, for `why`.
    fn give_up(&mut self, at: usize, why: Skip) -> Decision {
        self.ledger.release();
        let kind = self.pending.swap_remove(at).kind;
        Decision::Skip(reason(kind, why))
    }
}

/// The reason a frame of `kind` given up for `why` is counted under: a generated frame is
/// never a stream drop.
fn reason(kind: Kind, why: Skip) -> Skip {
    match kind {
        Kind::Real => why,
        Kind::Generated => Skip::GeneratedLate,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cmp::Reverse;
    use std::collections::{BinaryHeap, VecDeque};

    /// `present::DRAWABLE_WAIT`: how long a decode-callback frame may wait.
    const DIRECT_HOLD: u32 = 4_000;
    /// `present::DRAWABLE_POLL`: how often a waiting frame's thread looks again.
    const POLL_US: Us = 250;
    /// `present::RECOVERY_PROBE`.
    const PROBE_US: Us = 500_000;
    /// `pace::{REAL_WAIT, GENERATED_WAIT, EXTRA}`: frames from the framegen show thread.
    const FG_REAL_HOLD: u32 = 6_000;
    const FG_GENERATED_HOLD: u32 = 3_000;
    const FG_EXTRA: u32 = 1;

    fn frame(id: u64) -> Event {
        Event::Frame {
            id: FrameId(id),
            kind: Kind::Real,
            hold_us: DIRECT_HOLD,
            extra: 0,
        }
    }

    fn asked(id: u64, took_us: u64, got: bool) -> Event {
        Event::Asked {
            id: FrameId(id),
            took_us,
            got,
        }
    }

    /// Draws frame `id` at `now` with a quick `nextDrawable`; its claim stays until `Shown`.
    fn draw(p: &mut PresentPolicy, now: Us, id: u64) {
        assert_eq!(p.step(now, frame(id)).decision, Decision::Draw);
        assert_eq!(p.step(now, asked(id, 50, true)).decision, Decision::Draw);
        p.step(now, Event::Drawn { id: FrameId(id) });
    }

    // ---- the gate rules (moved from the `present.rs` and `ledger.rs` tests) ----

    #[test]
    fn a_slow_call_closes_the_layer_until_a_shown_drawable_or_a_probe_reopens_it() {
        let mut p = PresentPolicy::new(3);
        assert_eq!(p.step(0, frame(0)).decision, Decision::Draw);
        let slow = p.step(0, asked(0, 20_001, true));
        assert_eq!(
            slow,
            Step {
                decision: Decision::Draw,
                probe: true
            },
            "drawn all the same"
        );
        p.step(0, Event::Drawn { id: FrameId(0) });
        assert!(p.snapshot().slow);
        // No timed re-open: a frame long after is still given up, and asks for the probe.
        let stuck = p.step(10_000_000, frame(1));
        assert_eq!(
            stuck,
            Step {
                decision: Decision::Skip(Skip::LayerStuck),
                probe: true
            }
        );
        assert!(
            p.step(10_000_000, Event::Probed { got: false }).probe,
            "probe again"
        );
        assert!(
            !p.step(10_000_000, Event::Probed { got: true }).probe,
            "re-opened"
        );
        assert_eq!(
            p.snapshot(),
            Snapshot {
                hidden: false,
                slow: false,
                probes: 2,
                recoveries: 1
            }
        );
        // A probe that finishes after something else re-opened the layer is no recovery.
        p.step(0, frame(2));
        p.step(0, asked(2, 30_000, true));
        p.step(0, Event::Configure);
        assert!(!p.step(0, Event::Probed { got: true }).probe);
        assert_eq!(
            p.snapshot(),
            Snapshot {
                hidden: false,
                slow: false,
                probes: 3,
                recoveries: 1
            }
        );
    }

    #[test]
    fn the_slow_limit_itself_is_fine_and_a_shown_drawable_reopens_a_slow_layer() {
        let mut p = PresentPolicy::new(3);
        p.step(0, frame(0));
        assert!(!p.step(0, asked(0, 20_000, true)).probe);
        assert!(!p.snapshot().slow);
        p.step(0, frame(1));
        p.step(0, asked(1, 20_001, false));
        assert!(p.snapshot().slow);
        p.step(5, Event::Shown);
        assert!(!p.snapshot().slow);
        p.step(0, frame(2));
        p.step(0, asked(2, 20_001, false));
        p.step(5, Event::Visible);
        assert!(!p.snapshot().slow, "Visible gives the layer a fresh try");
    }

    #[test]
    fn a_refusal_closes_the_layer_until_its_retry_time_or_a_shown_drawable() {
        let mut p = PresentPolicy::new(3);
        p.step(10, frame(0));
        let refused = p.step(10, asked(0, 5, false));
        assert_eq!(
            refused,
            Step {
                decision: Decision::Skip(Skip::LayerRefused),
                probe: false
            }
        );
        assert!(!p.snapshot().slow, "a refusal is not a slow call");
        let mut at = |now, id| p.step(now, frame(id)).decision;
        assert_eq!(at(250_009, 1), Decision::Skip(Skip::LayerStuck));
        assert_eq!(at(250_010, 2), Decision::Draw, "time for one try");
        p.step(250_010, asked(2, 5, false));
        assert_eq!(
            p.step(300_000, frame(3)).decision,
            Decision::Skip(Skip::LayerStuck)
        );
        p.step(300_000, Event::Shown);
        assert_eq!(
            p.step(300_001, frame(4)).decision,
            Decision::Draw,
            "shown clears it"
        );
    }

    #[test]
    fn a_full_ledger_drops_before_the_stuck_rule_and_a_stuck_claim_moves_the_stale_clock() {
        // Depth 2: one in flight. Frame 0 drawn at 0 and never shown.
        let mut p = PresentPolicy::new(2);
        draw(&mut p, 0, 0);
        assert_eq!(p.step(10, frame(1)).decision, Decision::Wait);
        assert_eq!(
            p.step(4_009, Event::Poll { id: FrameId(1) }).decision,
            Decision::Wait
        );
        let dropped = p.step(4_010, Event::Poll { id: FrameId(1) }).decision;
        assert_eq!(dropped, Decision::Skip(Skip::PoolFull), "its hold is over");
        // Past the stale limit the claim is forgiven; this frame's layer refuses: stuck to 350_001.
        assert_eq!(p.step(100_001, frame(2)).decision, Decision::Draw);
        p.step(100_001, asked(2, 0, false));
        // Ledger empty: frame 3 claims, is stuck, gives the claim back; again for frame 4.
        assert_eq!(
            p.step(200_002, frame(3)).decision,
            Decision::Skip(Skip::LayerStuck)
        );
        assert_eq!(
            p.step(200_003, frame(4)).decision,
            Decision::Skip(Skip::LayerStuck)
        );
        assert_eq!(p.step(350_001, frame(5)).decision, Decision::Draw);
    }

    #[test]
    fn a_generated_frame_is_only_ever_generated_late() {
        let mut p = PresentPolicy::new(2);
        let generated = |id| Event::Frame {
            id: FrameId(id),
            kind: Kind::Generated,
            hold_us: 0,
            extra: 0,
        };
        assert_eq!(p.step(0, generated(0)).decision, Decision::Draw);
        let refused = Event::Refused {
            id: FrameId(0),
            why: Skip::NoPipeline,
        };
        assert_eq!(
            p.step(0, refused).decision,
            Decision::Skip(Skip::GeneratedLate)
        );
        assert_eq!(p.step(0, generated(1)).decision, Decision::Draw);
        assert_eq!(
            p.step(0, asked(1, 1, false)).decision,
            Decision::Skip(Skip::GeneratedLate)
        );
        p.step(1, Event::Shown); // re-opens the layer the refusal closed
        draw(&mut p, 1, 2);
        assert_eq!(
            p.step(1, generated(3)).decision,
            Decision::Skip(Skip::GeneratedLate),
            "a hold of 0 never waits"
        );
    }

    #[test]
    fn a_refused_render_gives_its_claim_back() {
        let mut p = PresentPolicy::new(2);
        p.step(0, frame(0));
        p.step(0, asked(0, 1, true));
        let refused = p.step(
            0,
            Event::Refused {
                id: FrameId(0),
                why: Skip::StaleDrawable,
            },
        );
        assert_eq!(refused.decision, Decision::Skip(Skip::StaleDrawable));
        assert_eq!(
            p.step(0, frame(1)).decision,
            Decision::Draw,
            "the claim came back"
        );
    }

    #[test]
    fn events_for_frames_it_does_not_know_change_nothing() {
        let mut p = PresentPolicy::new(3);
        for event in [
            Event::Poll { id: FrameId(9) },
            Event::Drawn { id: FrameId(9) },
            Event::Refused {
                id: FrameId(9),
                why: Skip::Texture,
            },
        ] {
            assert_eq!(p.step(0, event).decision, Decision::Idle, "{event:?}");
        }
        assert!(p.pending.is_empty());
        draw(&mut p, 0, 0);
        let late = p.step(0, Event::Poll { id: FrameId(0) }).decision;
        assert_eq!(late, Decision::Idle, "already drawn");
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "Asked for unknown frame")]
    fn asked_for_a_frame_it_does_not_know_is_a_bug() {
        PresentPolicy::new(3).step(0, asked(9, 1, true));
    }

    fn decoded(p: &mut PresentPolicy) -> Decision {
        p.step(0, Event::Decoded { keepable: true }).decision
    }

    #[test]
    fn hidden_keeps_the_newest_decoded_frame_and_visible_shows_it() {
        let mut p = PresentPolicy::new(3);
        assert_eq!(decoded(&mut p), Decision::Show);
        assert_eq!(p.step(0, Event::Visible).decision, Decision::Idle, "nothing kept");
        p.step(0, Event::Hidden);
        assert!(p.snapshot().hidden);
        assert_eq!(decoded(&mut p), Decision::Keep { replaced: false });
        assert_eq!(decoded(&mut p), Decision::Keep { replaced: true });
        assert_eq!(decoded(&mut p), Decision::Keep { replaced: true });
        p.step(0, Event::Hidden);
        assert_eq!(decoded(&mut p), Decision::Keep { replaced: true }, "hiding twice keeps it");
        assert_eq!(p.step(0, Event::Visible).decision, Decision::ShowKept);
        assert!(!p.snapshot().hidden);
        assert_eq!(decoded(&mut p), Decision::Show);
        assert_eq!(p.step(0, Event::Visible).decision, Decision::Idle, "shown once");
        // Nothing to keep without a presenter: every hidden frame is passed over.
        p.step(0, Event::Hidden);
        let headless = Event::Decoded { keepable: false };
        assert_eq!(p.step(0, headless).decision, Decision::PassOver);
        assert_eq!(p.step(0, Event::Visible).decision, Decision::Idle);
    }

    #[test]
    fn hiding_leaves_the_layer_state_and_frames_in_flight_alone() {
        let mut p = PresentPolicy::new(3);
        p.step(0, frame(0));
        p.step(0, asked(0, 30_000, true)); // slow: closed until shown, probed, or Visible
        p.step(0, Event::Drawn { id: FrameId(0) });
        p.step(0, Event::Hidden);
        assert!(p.snapshot().slow, "still closed, so the probe keeps running");
        p.step(1, Event::Shown);
        assert!(!p.snapshot().slow && p.snapshot().hidden, "a late shown re-opens, not unhides");
        // A frame already on its way while hidden is decided as before.
        assert_eq!(p.step(2, frame(1)).decision, Decision::Draw);
    }

    // ---- traces: today's behaviour, pinned ----
    //
    // A discrete-event model of today's executor on a synthetic clock: each source is one
    // thread that brings a frame, polls every `POLL_US` while it waits, blocks in
    // `nextDrawable` for the time the trace says, and only then takes its next frame. PR 5 and
    // PR 6 change the expected numbers in the same diff as the rule.

    #[derive(Clone, Copy, Debug)]
    struct Arrival {
        t: Us,
        thread: usize,
        kind: Kind,
        hold_us: u32,
        extra: u32,
    }

    /// When the presented handler runs for a frame drawn at `t`.
    #[derive(Clone, Copy, Debug)]
    enum Glass {
        After(Us),
        /// The display takes one drawable per refresh, first in first out, and reports it one
        /// refresh after the refresh it was drawn in.
        Vsync {
            period_us: f64,
        },
    }

    #[derive(Clone, Debug)]
    struct Trace {
        depth: usize,
        arrivals: Vec<Arrival>,
        glass: Glass,
        /// Shown callbacks due in `[from, to)` come at `to` instead (`Us::MAX`: never).
        blackouts: Vec<(Us, Us)>,
        /// `(from, took)`: the first `nextDrawable` at or after `from` takes `took` µs.
        slow_asks: Vec<(Us, Us)>,
        /// `nextDrawable` calls that start in `[from, to)` return nothing.
        refusals: Vec<(Us, Us)>,
        /// The first renders find no pipeline.
        no_pipeline: u32,
        probe_gets: bool,
        script: Vec<(Us, Event)>,
    }

    #[derive(Debug, Default, PartialEq, Eq)]
    struct Outcome {
        frames: u32,
        drawn: u32,
        skips: [u32; Skip::ALL.len()],
        /// Drawn and not yet shown, at most.
        max_in_flight: u32,
        /// The longest a thread spent on one frame.
        max_block_us: Us,
        /// Real frames of each thread were drawn in arrival order.
        order_ok: bool,
    }

    impl Outcome {
        fn n(&self, why: Skip) -> u32 {
            self.skips[why as usize]
        }

        fn real_drops(&self) -> u32 {
            Skip::ALL
                .iter()
                .filter(|r| r.is_real_drop())
                .map(|&r| self.n(r))
                .sum()
        }
    }

    /// xorshift64: seeded, no dependency.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn below(&mut self, n: u64) -> u64 {
            self.next() % n.max(1)
        }

        /// Uniform in `-span..=span`.
        fn jitter(&mut self, span: Us) -> i64 {
            self.below(2 * span + 1) as i64 - span as i64
        }
    }

    impl Trace {
        fn new(depth: usize) -> Self {
            Self {
                depth,
                arrivals: Vec::new(),
                glass: Glass::After(16_700),
                blackouts: Vec::new(),
                slow_asks: Vec::new(),
                refusals: Vec::new(),
                no_pipeline: 0,
                probe_gets: true,
                script: Vec::new(),
            }
        }

        /// Real decode-callback frames at `hz` from `from` for `secs`, each moved by up to
        /// `jitter_us` either way.
        fn frames(mut self, hz: f64, jitter_us: Us, seed: u64, from: Us, secs: f64) -> Self {
            let mut rng = Rng(seed | 1);
            for i in 0..(hz * secs).round() as u64 {
                let t = (from as f64 + i as f64 * 1e6 / hz).round() as i64;
                let t = (t + rng.jitter(jitter_us)).max(0) as Us;
                self = self.arrive(t, 0, Kind::Real, DIRECT_HOLD, 0);
            }
            self
        }

        fn arrive(mut self, t: Us, thread: usize, kind: Kind, hold_us: u32, extra: u32) -> Self {
            self.arrivals.push(Arrival {
                t,
                thread,
                kind,
                hold_us,
                extra,
            });
            self
        }

        fn glass(mut self, glass: Glass) -> Self {
            self.glass = glass;
            self
        }

        fn at(mut self, t: Us, event: Event) -> Self {
            self.script.push((t, event));
            self
        }

        fn run(&self) -> Outcome {
            let mut arrivals = self.arrivals.clone();
            arrivals.sort_by_key(|a| a.t);
            let mut sim = Sim::new(self, arrivals);
            sim.run();
            sim.out
        }
    }

    #[derive(Clone, Copy, Debug)]
    enum Happening {
        Arrive(usize),
        Poll(usize),
        Asked(usize),
        Shown,
        Script(usize),
        Probe,
    }

    struct Sim<'a> {
        trace: &'a Trace,
        p: PresentPolicy,
        /// Today's presenter as it was before the policy, fed the same events in lockstep.
        oracle: Oracle,
        arrivals: Vec<Arrival>,
        heap: BinaryHeap<Reverse<(Us, usize)>>,
        happenings: Vec<Happening>,
        busy: Vec<bool>,
        queue: Vec<VecDeque<usize>>,
        started: Vec<Us>,
        asked_at: Vec<Us>,
        ended: Vec<bool>,
        last_drawn: Vec<Option<usize>>,
        slow_asks: Vec<(Us, Us)>,
        no_pipeline: u32,
        probing: bool,
        last_refresh: u64,
        in_flight: u32,
        out: Outcome,
    }

    impl<'a> Sim<'a> {
        fn new(trace: &'a Trace, arrivals: Vec<Arrival>) -> Self {
            let threads = arrivals.iter().map(|a| a.thread + 1).max().unwrap_or(1);
            let n = arrivals.len();
            let mut sim = Self {
                trace,
                p: PresentPolicy::new(trace.depth),
                oracle: Oracle::new(trace.depth),
                heap: BinaryHeap::new(),
                happenings: Vec::new(),
                busy: vec![false; threads],
                queue: vec![VecDeque::new(); threads],
                started: vec![0; n],
                asked_at: vec![0; n],
                ended: vec![false; n],
                last_drawn: vec![None; threads],
                slow_asks: trace.slow_asks.clone(),
                no_pipeline: trace.no_pipeline,
                probing: false,
                last_refresh: 0,
                in_flight: 0,
                out: Outcome {
                    frames: n as u32,
                    order_ok: true,
                    ..Outcome::default()
                },
                arrivals,
            };
            for i in 0..n {
                sim.at(sim.arrivals[i].t, Happening::Arrive(i));
            }
            for (k, &(t, _)) in trace.script.iter().enumerate() {
                sim.at(t, Happening::Script(k));
            }
            sim
        }

        /// Feeds `event` to the policy and to the oracle; their answers must be the same.
        fn step(&mut self, t: Us, event: Event) -> Step {
            let step = self.p.step(t, event);
            let old = self.oracle.step(t, event);
            assert_eq!(
                step, old,
                "at {t} on {event:?}: the policy differs from c609d62"
            );
            assert_eq!(
                self.p.snapshot(),
                self.oracle.snapshot(),
                "at {t} on {event:?}"
            );
            step
        }

        fn at(&mut self, t: Us, happening: Happening) {
            self.heap.push(Reverse((t, self.happenings.len())));
            self.happenings.push(happening);
        }

        fn run(&mut self) {
            while let Some(Reverse((t, k))) = self.heap.pop() {
                match self.happenings[k] {
                    Happening::Arrive(i) => {
                        let thread = self.arrivals[i].thread;
                        if self.busy[thread] {
                            self.queue[thread].push_back(i);
                        } else {
                            self.busy[thread] = true;
                            self.started[i] = t;
                            let a = self.arrivals[i];
                            let id = FrameId(i as u64);
                            let (kind, hold_us, extra) = (a.kind, a.hold_us, a.extra);
                            let step = self.step(
                                t,
                                Event::Frame {
                                    id,
                                    kind,
                                    hold_us,
                                    extra,
                                },
                            );
                            self.follow(t, i, step);
                        }
                    }
                    Happening::Poll(i) => {
                        let step = self.step(
                            t,
                            Event::Poll {
                                id: FrameId(i as u64),
                            },
                        );
                        self.follow(t, i, step);
                    }
                    Happening::Asked(i) => self.asked(t, i),
                    Happening::Shown => {
                        self.step(t, Event::Shown);
                        self.in_flight -= 1;
                    }
                    Happening::Script(k) => {
                        self.step(t, self.trace.script[k].1);
                    }
                    Happening::Probe => {
                        let got = self.trace.probe_gets;
                        // The probe of a layer that never recovers would run forever: the
                        // trace ends with its last frame.
                        let frames_left = self.ended.iter().any(|&e| !e);
                        if frames_left
                            && self.p.snapshot().slow
                            && self.step(t, Event::Probed { got }).probe
                        {
                            self.at(t + PROBE_US, Happening::Probe);
                        } else {
                            self.probing = false;
                        }
                    }
                }
            }
            assert!(self.ended.iter().all(|&e| e), "every frame ended");
            assert!(self.p.pending.is_empty(), "nothing pending");
            let ended = self.out.drawn + self.out.skips.iter().sum::<u32>();
            assert_eq!(ended, self.out.frames, "conservation");
        }

        /// What frame `i`'s thread does with `step` at `t`.
        fn follow(&mut self, t: Us, i: usize, step: Step) {
            if step.probe && !self.probing {
                self.probing = true;
                self.at(t + PROBE_US, Happening::Probe);
            }
            match step.decision {
                Decision::Wait => {
                    let until = self.started[i] + Us::from(self.arrivals[i].hold_us);
                    assert!(t < until, "frame {i} told to wait past its hold");
                    self.at(t + POLL_US, Happening::Poll(i));
                }
                Decision::Draw => {
                    self.asked_at[i] = t;
                    let took = match self.slow_asks.iter().position(|&(from, _)| t >= from) {
                        Some(k) => self.slow_asks.remove(k).1,
                        None => 50,
                    };
                    self.at(t + took, Happening::Asked(i));
                }
                Decision::Skip(why) => {
                    self.out.skips[why as usize] += 1;
                    self.end(t, i);
                }
                Decision::Idle
                | Decision::Show
                | Decision::Keep { .. }
                | Decision::PassOver
                | Decision::ShowKept => panic!("frame {i} got {:?}", step.decision),
            }
        }

        fn asked(&mut self, t: Us, i: usize) {
            let from = self.asked_at[i];
            let got = !self
                .trace
                .refusals
                .iter()
                .any(|&(a, b)| (a..b).contains(&from));
            let id = FrameId(i as u64);
            let step = self.step(
                t,
                Event::Asked {
                    id,
                    took_us: t - from,
                    got,
                },
            );
            if step.decision != Decision::Draw {
                return self.follow(t, i, step);
            }
            if step.probe && !self.probing {
                self.probing = true;
                self.at(t + PROBE_US, Happening::Probe);
            }
            let event = if self.no_pipeline > 0 {
                self.no_pipeline -= 1;
                Event::Refused {
                    id,
                    why: Skip::NoPipeline,
                }
            } else {
                Event::Drawn { id }
            };
            if let Decision::Skip(why) = self.step(t, event).decision {
                self.out.skips[why as usize] += 1;
                return self.end(t, i);
            }
            self.out.drawn += 1;
            self.in_flight += 1;
            self.out.max_in_flight = self.out.max_in_flight.max(self.in_flight);
            let thread = self.arrivals[i].thread;
            if self.arrivals[i].kind == Kind::Real {
                if self.last_drawn[thread].is_some_and(|j| j > i) {
                    self.out.order_ok = false;
                }
                self.last_drawn[thread] = Some(i);
            }
            let mut shown = match self.trace.glass {
                Glass::After(us) => t + us,
                Glass::Vsync { period_us } => {
                    let refresh =
                        ((t as f64 / period_us).floor() as u64 + 2).max(self.last_refresh + 1);
                    self.last_refresh = refresh;
                    (refresh as f64 * period_us).round() as Us
                }
            };
            for &(from, to) in &self.trace.blackouts {
                if (from..to).contains(&shown) {
                    shown = to;
                }
            }
            if shown != Us::MAX {
                self.at(shown, Happening::Shown);
            }
            self.end(t, i);
        }

        fn end(&mut self, t: Us, i: usize) {
            assert!(!self.ended[i], "frame {i} ended twice");
            self.ended[i] = true;
            self.out.max_block_us = self.out.max_block_us.max(t - self.started[i]);
            let thread = self.arrivals[i].thread;
            self.busy[thread] = false;
            if let Some(next) = self.queue[thread].pop_front() {
                self.at(t, Happening::Arrive(next));
            }
        }
    }

    /// The presenter's rules as they were before the policy, copied from c609d62
    /// (`present.rs`: `Flight::{claim_soon, shown, release, next_drawable, probe_result,
    /// unstick}` over `stuck_until_us`; `ledger.rs`: `DrawableLedger::claim`, `Asked::of`), each
    /// call recast as the event that stands for it. It shares no code with the policy, so the
    /// traces check every per-frame decision against the old presenter. Keep it frozen: PR 5
    /// and PR 6 change the policy's numbers on purpose and retire this check with them.
    struct Oracle {
        busy: u32,
        count: u32,
        since_us: Us,
        /// `ledger::OPEN` (0), a retry time, or `ledger::SLOW` (`Us::MAX`).
        stuck_until_us: Us,
        /// Frames between `Frame` and their end: deadline, extra, generated.
        frames: std::collections::HashMap<u64, (Us, u32, bool)>,
        probes: u64,
        recoveries: u64,
    }

    impl Oracle {
        const SLOW: Us = Us::MAX;

        fn new(depth: usize) -> Self {
            let frames = Default::default();
            let busy = depth as u32 - 1;
            Self {
                busy,
                count: 0,
                since_us: 0,
                stuck_until_us: 0,
                frames,
                probes: 0,
                recoveries: 0,
            }
        }

        fn snapshot(&self) -> Snapshot {
            let slow = self.stuck_until_us == Self::SLOW;
            // Hidden lived outside the presenter then; the traces never hide.
            Snapshot {
                hidden: false,
                slow,
                probes: self.probes,
                recoveries: self.recoveries,
            }
        }

        fn give_up(&mut self, id: u64, why: Skip) -> Decision {
            self.count = self.count.saturating_sub(1); // `Flight::release`
            let generated = self.frames.remove(&id).expect("known frame").2;
            Decision::Skip(if generated { Skip::GeneratedLate } else { why })
        }

        fn step(&mut self, now: Us, event: Event) -> Step {
            let mut probe = false;
            let decision = match event {
                Event::Configure | Event::Visible => {
                    self.stuck_until_us = 0;
                    Decision::Idle
                }
                Event::Frame {
                    id,
                    kind,
                    hold_us,
                    extra,
                } => {
                    let entry = (now + Us::from(hold_us), extra, kind == Kind::Generated);
                    self.frames.insert(id.0, entry);
                    self.claim(now, id.0, &mut probe)
                }
                // `Us::MAX`: it already holds a claim (set below).
                Event::Poll { id } if self.frames.get(&id.0).is_some_and(|f| f.0 != Us::MAX) => {
                    self.claim(now, id.0, &mut probe)
                }
                Event::Asked { id, took_us, got } if self.frames.contains_key(&id.0) => {
                    if took_us > 20_000 {
                        self.stuck_until_us = Self::SLOW;
                        probe = true;
                    } else if !got {
                        self.stuck_until_us = now + 250_000;
                    }
                    if got {
                        Decision::Draw
                    } else {
                        self.give_up(id.0, Skip::LayerRefused)
                    }
                }
                Event::Drawn { id } => {
                    self.frames.remove(&id.0);
                    Decision::Idle
                }
                Event::Refused { id, why } if self.frames.contains_key(&id.0) => {
                    self.give_up(id.0, why)
                }
                Event::Shown => {
                    self.stuck_until_us = 0;
                    self.since_us = now;
                    self.count = self.count.saturating_sub(1);
                    Decision::Idle
                }
                Event::Probed { got } => {
                    self.probes += 1;
                    if got && self.stuck_until_us == Self::SLOW {
                        self.stuck_until_us = 0;
                        self.recoveries += 1;
                    }
                    probe = self.stuck_until_us == Self::SLOW;
                    Decision::Idle
                }
                Event::Poll { .. } | Event::Asked { .. } | Event::Refused { .. } => Decision::Idle,
                Event::Hidden | Event::Decoded { .. } => {
                    unreachable!("hidden lived outside the presenter then; the traces never hide")
                }
            };
            Step { decision, probe }
        }

        /// One pass of `claim_soon`, then `next_drawable`'s stuck check for a granted claim.
        fn claim(&mut self, now: Us, id: u64, probe: &mut bool) -> Decision {
            let (deadline, extra, generated) = self.frames[&id];
            let limit = self.busy + extra;
            if self.count >= limit && now.saturating_sub(self.since_us) > 100_000 {
                self.count = 0;
            }
            if self.count < limit {
                self.count += 1;
                self.since_us = now;
                if now < self.stuck_until_us {
                    *probe = self.stuck_until_us == Self::SLOW;
                    return self.give_up(id, Skip::LayerStuck);
                }
                // Still waiting for its drawable: Asked ends it.
                self.frames.insert(id, (Us::MAX, extra, generated));
                Decision::Draw
            } else if now >= deadline {
                self.frames.remove(&id);
                Decision::Skip(if generated {
                    Skip::GeneratedLate
                } else {
                    Skip::PoolFull
                })
            } else {
                Decision::Wait
            }
        }
    }

    /// The numbers a trace is pinned to: drawn, then the drop reasons that occur.
    fn pinned(o: &Outcome) -> (u32, u32, u32, u32, u32, u32) {
        (
            o.drawn,
            o.n(Skip::PoolFull),
            o.n(Skip::GeneratedLate),
            o.n(Skip::LayerStuck),
            o.n(Skip::LayerRefused),
            o.n(Skip::NoPipeline),
        )
    }

    /// Prints every trace's outcome: `cargo test -p rp-media traces_print -- --ignored --nocapture`.
    #[test]
    #[ignore = "prints the traces' numbers for re-pinning"]
    fn traces_print() {
        for depth in [3, 2] {
            for (name, trace) in traces(depth) {
                let o = trace.run();
                println!(
                    "depth {depth} {name}: {:?} in_flight={} block={}",
                    pinned(&o),
                    o.max_in_flight,
                    o.max_block_us
                );
            }
        }
    }

    const SECOND: Us = 1_000_000;

    fn traces(depth: usize) -> Vec<(&'static str, Trace)> {
        let steady = || Trace::new(depth).frames(60.0, 3_000, 7, 0, 10.0);
        // Hidden for 2 s from 1 s: no frames reach the presenter. Visible at 3 s, then the
        // layer's shown callbacks stay away for `quiet` and its first `nextDrawable` takes 30 ms.
        let space = |quiet: Us| {
            let mut t = Trace::new(depth)
                .frames(60.0, 0, 1, 0, 1.0)
                .frames(60.0, 0, 1, 3 * SECOND, 3.0)
                .at(3 * SECOND, Event::Visible);
            t.blackouts.push((3 * SECOND, 3 * SECOND + quiet));
            t.slow_asks.push((3 * SECOND, 30_000));
            t
        };
        let lost = {
            let mut t = Trace::new(depth)
                .frames(60.0, 0, 1, 0, 2.0)
                .at(SECOND, Event::Visible);
            t.blackouts.push((SECOND, Us::MAX));
            t
        };
        let startup = {
            let mut t = Trace::new(depth).at(0, Event::Configure);
            for k in 0..5 {
                t = t.arrive(k * 1_000, 0, Kind::Real, DIRECT_HOLD, 0);
            }
            t = t.frames(60.0, 0, 1, 16_667, 1.0);
            t.no_pipeline = 2;
            t.slow_asks.push((0, 40_000));
            t
        };
        let handover = {
            // Ten rounds of 1 s generating (show thread 1: real at 30 Hz, generated between,
            // `extra` 1) then 0.5 s of decode-callback frames at 60 Hz (thread 0, `extra` 0),
            // the first of which lands while the show thread still holds a due frame.
            let mut t = Trace::new(depth);
            for round in 0..10u64 {
                let base = round * 1_500_000;
                for k in 0..60u64 {
                    let at = base + k * 16_667;
                    let (kind, hold) = if k % 2 == 0 {
                        (Kind::Real, FG_REAL_HOLD)
                    } else {
                        (Kind::Generated, FG_GENERATED_HOLD)
                    };
                    t = t.arrive(at, 1, kind, hold, FG_EXTRA);
                }
                for k in 0..30u64 {
                    t = t.arrive(
                        base + SECOND - 2_000 + k * 16_667,
                        0,
                        Kind::Real,
                        DIRECT_HOLD,
                        0,
                    );
                }
            }
            t
        };
        let burst = {
            let mut t = Trace::new(depth);
            for b in 0..100u64 {
                for k in 0..3u64 {
                    t = t.arrive(b * 50_000 + k * 1_000, 0, Kind::Real, DIRECT_HOLD, 0);
                }
            }
            t
        };
        vec![
            ("c-steady", steady()),
            ("c-slow-glass", steady().glass(Glass::After(33_000))),
            (
                "c-beat",
                Trace::new(depth)
                    .frames(60.0, 0, 1, 0, 60.0)
                    .glass(Glass::Vsync {
                        period_us: 1e6 / 59.94,
                    }),
            ),
            ("b-short", space(200_000)),
            ("b-long", space(1_200_000)),
            ("b-lost-callback", lost),
            ("a-startup", startup),
            ("d-handover", handover),
            ("d-burst", burst),
        ]
    }

    fn trace(depth: usize, name: &str) -> Outcome {
        let (_, t) = traces(depth)
            .into_iter()
            .find(|(n, _)| *n == name)
            .expect(name);
        t.run()
    }

    /// Today's numbers: (drawn, PoolFull, GeneratedLate, LayerStuck, LayerRefused, NoPipeline)
    /// per trace at depth 3 and depth 2.
    #[test]
    fn traces_pin_todays_numbers() {
        type Pin = (u32, u32, u32, u32, u32, u32);
        let expected: [(&str, [Pin; 2]); 9] = [
            // 60 Hz with 3 ms jitter, shown after 16.7 ms: no drop at depth 3; at depth 2 a
            // frame that comes more than 4 ms before the last one is shown is dropped.
            ("c-steady", [(600, 0, 0, 0, 0, 0), (507, 93, 0, 0, 0, 0)]),
            // Shown after 33 ms: the capacity boundary.
            (
                "c-slow-glass",
                [(559, 41, 0, 0, 0, 0), (285, 315, 0, 0, 0, 0)],
            ),
            // 60.0 Hz against a 59.94 Hz display for 60 s: the display takes 3.6 fewer.
            ("c-beat", [(3596, 4, 0, 0, 0, 0), (1798, 1802, 0, 0, 0, 0)]),
            // The slow first call closes the layer until the first shown callback at +0.2 s.
            ("b-short", [(228, 0, 0, 12, 0, 0), (216, 17, 0, 7, 0, 0)]),
            // ... or until the probe at +0.53 s; then the stale rule paces the draws.
            ("b-long", [(180, 29, 0, 31, 0, 0), (167, 47, 0, 26, 0, 0)]),
            (
                "b-lost-callback",
                [(77, 43, 0, 0, 0, 0), (67, 53, 0, 0, 0, 0)],
            ),
            // A slow first call and no pipeline: nothing is shown, so the layer stays closed
            // until the probe, half a second of frames.
            ("a-startup", [(27, 0, 0, 36, 0, 2), (26, 1, 0, 36, 0, 2)]),
            ("d-handover", [(900, 0, 0, 0, 0, 0), (880, 20, 0, 0, 0, 0)]),
            // Three frames in 2 ms every 50 ms: the ones beyond the in-flight cap drop.
            ("d-burst", [(200, 100, 0, 0, 0, 0), (100, 200, 0, 0, 0, 0)]),
        ];
        for (name, [deep, shallow]) in expected {
            for (depth, want) in [(3, deep), (2, shallow)] {
                let o = trace(depth, name);
                assert_eq!(pinned(&o), want, "{name} at depth {depth}");
                assert!(o.order_ok, "{name} at depth {depth}: drawn out of order");
                assert_eq!(o.real_drops(), want.1 + want.3 + want.4 + want.5);
            }
        }
    }

    #[test]
    fn a_frame_that_waits_blocks_its_thread_for_its_whole_hold() {
        // Today's cost of a full ledger: the decode callback is the thread that waits.
        assert_eq!(trace(3, "d-burst").max_block_us, Us::from(DIRECT_HOLD));
        assert_eq!(
            trace(3, "c-steady").max_block_us,
            50,
            "no wait when one is free"
        );
    }

    #[test]
    fn with_timely_callbacks_in_flight_stays_within_the_cap_plus_extra() {
        for depth in [3, 2] {
            for name in [
                "c-steady",
                "c-slow-glass",
                "c-beat",
                "d-burst",
                "d-handover",
            ] {
                let o = trace(depth, name);
                let extra = if name == "d-handover" { FG_EXTRA } else { 0 };
                let cap = depth as u32 - 1 + extra;
                assert!(
                    o.max_in_flight <= cap,
                    "{name} at depth {depth}: {}",
                    o.max_in_flight
                );
            }
        }
        // Lost callbacks: the stale rule lets more out than the cap. Today's behaviour.
        assert!(trace(3, "b-lost-callback").max_in_flight > 2);
    }

    /// Seeded random traces at both depths: two threads, both kinds, every hold and extra, slow
    /// and refused calls, late callbacks, missing pipelines, fresh tries and probes. The
    /// harness checks that no frame waits past its hold, that every frame ends exactly once
    /// (conservation) and that nothing is left pending; each thread draws in order.
    #[test]
    fn random_traces_keep_the_invariants() {
        for seed in 1..=200u64 {
            let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
            for depth in [3, 2] {
                let mut t = Trace::new(depth).glass(Glass::After(5_000 + rng.below(45_000)));
                let mut at = 0;
                for _ in 0..200 {
                    at += rng.below(20_000);
                    let thread = rng.below(2) as usize;
                    let kind = if rng.below(3) == 0 {
                        Kind::Generated
                    } else {
                        Kind::Real
                    };
                    let holds = [0, FG_GENERATED_HOLD, DIRECT_HOLD, FG_REAL_HOLD];
                    let hold = holds[rng.below(4) as usize];
                    t = t.arrive(at, thread, kind, hold, rng.below(2) as u32);
                }
                for _ in 0..3 {
                    let from = rng.below(at);
                    t.slow_asks.push((from, rng.below(40_000)));
                    t.refusals.push((from, from + rng.below(30_000)));
                    t.blackouts.push((from, from + rng.below(300_000)));
                    let fresh = [Event::Visible, Event::Configure][rng.below(2) as usize];
                    t = t.at(rng.below(at), fresh);
                }
                t.no_pipeline = rng.below(3) as u32;
                t.probe_gets = rng.below(2) == 0;
                assert!(t.run().order_ok, "seed {seed} depth {depth}");
            }
        }
    }
}
