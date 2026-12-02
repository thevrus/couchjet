//! The drawable ledger: the pure count of Metal drawables in flight, and the rules for a layer
//! that stops handing them out. `policy::PresentPolicy` owns the ledger and the stuck state that
//! these verdicts set; `present::Flight` calls `nextDrawable` and runs the probe.
//! Nothing here reads a clock, takes a lock or touches the layer.

use std::time::Duration;

/// Swap-queue depth: one drawable on screen, two that may be on their way there. A presented
/// drawable stays busy until it reaches the screen, and on a composited window that takes
/// longer than a 60 fps frame interval (measured 18 to 26 ms), so with two drawables every
/// frame would have to wait for the one before it. The price of the third is that a frame can
/// queue behind another in the compositor.
const DIRECT_DRAWABLES: usize = 3;

/// Swap-queue depth under the display link, which hands out a drawable per refresh.
const LINK_DRAWABLES: usize = 2;

/// If the "drawable shown" callback has not arrived after this long, assume it never will
/// (window hidden, display asleep) and stop holding frames back on its account.
const PRESENT_STALE_US: u64 = 100_000;

/// A `nextDrawable` call slower than this (or one that returns nothing) marks the layer stuck;
/// a layer that refused at once is asked again after [`STUCK_PROBE`].
const DRAWABLE_SLOW: Duration = Duration::from_millis(20);
const STUCK_PROBE: Duration = Duration::from_millis(250);

/// What one `nextDrawable` call says about the layer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Asked {
    /// Answered in time: nothing changes.
    Fine,
    /// Took longer than [`DRAWABLE_SLOW`], with a drawable or not. A call that blocked once may
    /// block for a second the next time, on a thread that must not wait: close the layer
    /// until something re-opens it and make sure the recovery probe runs.
    Slow,
    /// Refused at once (no size yet, for instance): cheap to ask again `retry_in` from now.
    Refused { retry_in: Duration },
}

impl Asked {
    /// The verdict on a call that took `took` and handed out a drawable or not.
    pub(super) fn of(took: Duration, got: bool) -> Self {
        if took > DRAWABLE_SLOW {
            Self::Slow
        } else if got {
            Self::Fine
        } else {
            Self::Refused {
                retry_in: STUCK_PROBE,
            }
        }
    }
}

/// Drawables between "claimed for a frame" and "reported shown".
#[derive(Debug)]
pub(super) struct DrawableLedger {
    /// Drawables that may be on their way to the screen at once: all but one.
    busy: u32,
    /// Drawables claimed for a frame and not yet reported shown.
    count: u32,
    /// When a drawable was last claimed or shown, µs since the sink's epoch.
    since_us: u64,
}

impl DrawableLedger {
    /// The swap-queue depth: `asked` (the `RP_MEDIA_MAX_DRAWABLES` override) when it is 2 or 3,
    /// otherwise what the present mode wants.
    pub(super) fn depth(asked: Option<usize>, display_link: bool) -> usize {
        asked
            .filter(|n| (2..=3).contains(n))
            .unwrap_or(if display_link {
                LINK_DRAWABLES
            } else {
                DIRECT_DRAWABLES
            })
    }

    /// An empty ledger for a layer with `depth` drawables (see [`DrawableLedger::depth`]).
    pub(super) fn new(depth: usize) -> Self {
        Self {
            busy: depth as u32 - 1,
            count: 0,
            since_us: 0,
        }
    }

    /// How many drawables may be on their way to the screen at once for a frame allowed
    /// `extra` beyond the layer's count; `nextDrawable` may then have to wait for one to come
    /// back.
    pub(super) fn cap(&self, extra: u32) -> u32 {
        self.busy + extra
    }

    /// Claims a drawable if fewer than `cap` are claimed (or the "shown" callbacks are
    /// overdue). False: none is free yet.
    pub(super) fn claim(&mut self, now_us: u64, cap: u32) -> bool {
        if self.count >= cap && now_us.saturating_sub(self.since_us) > PRESENT_STALE_US {
            self.count = 0; // stop waiting for callbacks that are not coming
        }
        if self.count < cap {
            self.count += 1;
            self.since_us = now_us;
            true
        } else {
            false
        }
    }

    /// The earliest time a claim under `cap` can succeed if no drawable is reported shown
    /// before then: 0 when one is free now, otherwise the moment the stale rule forgives the
    /// claims.
    pub(super) fn free_at(&self, cap: u32) -> u64 {
        if self.count < cap {
            0
        } else {
            self.since_us.saturating_add(PRESENT_STALE_US + 1)
        }
    }

    /// A drawable reached the screen (or was skipped): its claim is given back.
    pub(super) fn shown(&mut self, now_us: u64) {
        self.since_us = now_us;
        self.count = self.count.saturating_sub(1);
    }

    /// Gives back the claim of a frame that was not presented after all.
    pub(super) fn release(&mut self) {
        self.count = self.count.saturating_sub(1);
    }
}

#[cfg(test)]
mod tests {
    use super::{Asked, DRAWABLE_SLOW, DrawableLedger, PRESENT_STALE_US, STUCK_PROBE};
    use std::time::Duration;

    fn claim(l: &mut DrawableLedger, now_us: u64, extra: u32) -> bool {
        l.claim(now_us, l.cap(extra))
    }

    #[test]
    fn claims_stop_at_the_swap_queue_and_expire_when_callbacks_stop() {
        let mut l = DrawableLedger::new(3);
        assert!(claim(&mut l, 1_000, 0));
        assert!(claim(&mut l, 1_000, 0));
        assert!(!claim(&mut l, 2_000, 0), "both spare drawables are out");
        l.shown(3_000);
        assert!(claim(&mut l, 3_000, 0), "one came back");
        assert!(!claim(&mut l, 3_000 + PRESENT_STALE_US, 0));
        assert!(
            claim(&mut l, 3_001 + PRESENT_STALE_US, 0),
            "overdue callbacks"
        );
    }

    #[test]
    fn a_claim_beyond_the_limit_does_not_starve_the_callers_that_take_none() {
        let mut l = DrawableLedger::new(3);
        for _ in 0..3 {
            assert!(claim(&mut l, 1_000, 1));
        }
        assert!(!claim(&mut l, 1_000, 1), "three are out");
        l.shown(2_000);
        assert!(
            !claim(&mut l, 2_000, 0),
            "two out is the limit without the extra one"
        );
        l.shown(3_000);
        assert!(claim(&mut l, 3_000, 0), "back under it");
        assert!(claim(&mut l, 3_000, 1));
        assert!(
            claim(&mut l, 3_001 + PRESENT_STALE_US, 0),
            "overdue callbacks free a caller that takes no extra, too"
        );
    }

    #[test]
    fn the_override_sets_the_depth_only_when_it_is_two_or_three() {
        for link in [false, true] {
            assert_eq!(DrawableLedger::depth(Some(2), link), 2);
            assert_eq!(DrawableLedger::depth(Some(3), link), 3);
        }
        for asked in [None, Some(0), Some(1), Some(4)] {
            assert_eq!(DrawableLedger::depth(asked, false), 3, "direct: {asked:?}");
            assert_eq!(DrawableLedger::depth(asked, true), 2, "link: {asked:?}");
        }
    }

    #[test]
    fn two_drawables_leave_one_in_flight() {
        let mut l = DrawableLedger::new(2);
        assert!(claim(&mut l, 0, 0));
        assert!(!claim(&mut l, 0, 0), "the cap is one");
        assert!(claim(&mut l, 0, 1), "and one more with an extra");
        assert!(!claim(&mut l, 0, 1));
    }

    #[test]
    fn free_at_is_now_with_room_and_the_stale_time_without() {
        let mut l = DrawableLedger::new(2);
        assert_eq!(l.free_at(l.cap(0)), 0);
        assert!(claim(&mut l, 1_000, 0));
        assert_eq!(l.free_at(l.cap(0)), 1_001 + PRESENT_STALE_US);
        assert_eq!(l.free_at(l.cap(1)), 0, "an extra claim still fits");
        assert!(!claim(&mut l, PRESENT_STALE_US + 1_000, 0));
        assert!(claim(&mut l, 1_001 + PRESENT_STALE_US, 0), "free at that time");
        l.release();
        assert_eq!(l.free_at(l.cap(0)), 0);
    }

    #[test]
    fn the_stale_reset_needs_a_full_ledger_and_strictly_more_than_the_limit() {
        let mut l = DrawableLedger::new(2);
        assert!(claim(&mut l, 1_000, 0));
        // Exactly PRESENT_STALE_US after the last claim is not overdue yet.
        assert!(!claim(&mut l, 1_000 + PRESENT_STALE_US, 0));
        assert!(claim(&mut l, 1_001 + PRESENT_STALE_US, 0));
        // A refused claim does not move the clock: the next one is overdue from the same start.
        let mut l = DrawableLedger::new(2);
        assert!(claim(&mut l, 0, 0));
        assert!(!claim(&mut l, 50_000, 0));
        assert!(claim(&mut l, PRESENT_STALE_US + 1, 0));
    }

    #[test]
    fn a_shown_drawable_restarts_the_stale_clock() {
        let mut l = DrawableLedger::new(2);
        assert!(claim(&mut l, 0, 1) && claim(&mut l, 0, 1));
        l.shown(90_000);
        // Still one out, the cap without an extra: 60 ms since the last return is not stale,
        // though 150 ms have passed since the last claim.
        assert!(!claim(&mut l, 150_000, 0));
        assert!(claim(&mut l, 90_001 + PRESENT_STALE_US, 0));
    }

    #[test]
    fn returns_never_go_below_zero() {
        let mut l = DrawableLedger::new(2);
        l.release();
        l.shown(5);
        assert!(claim(&mut l, 5, 0));
        assert!(!claim(&mut l, 5, 0), "one claim, not three");
    }

    #[test]
    fn only_a_call_slower_than_the_limit_closes_the_layer() {
        assert_eq!(
            Asked::of(DRAWABLE_SLOW, true),
            Asked::Fine,
            "the limit itself is fine"
        );
        let over = DRAWABLE_SLOW + Duration::from_micros(1);
        assert_eq!(Asked::of(over, true), Asked::Slow, "even with a drawable");
        assert_eq!(Asked::of(over, false), Asked::Slow);
        assert_eq!(
            Asked::of(Duration::ZERO, false),
            Asked::Refused {
                retry_in: STUCK_PROBE
            }
        );
        assert_eq!(
            Asked::of(DRAWABLE_SLOW, false),
            Asked::Refused {
                retry_in: STUCK_PROBE
            }
        );
    }
}
