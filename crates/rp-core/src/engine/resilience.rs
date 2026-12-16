//! Staying up on a bad link: one quality level down on sustained loss, and bounded retries when
//! the link drops. Quality only goes down; the next session starts at the chosen level again.
//!
//! A step cannot happen inside a running stream. The congestion control only
//! reports received/lost counts to the console every 200 ms. Bitrate and size go out once, in
//! the launch spec. No client message changes them mid-stream:
//! the protocol's `BitratePayload` is a debug option nothing sends. So a step is a short,
//! controlled restart: a clean DISCONNECT, the console's refusal window (10-14 s), a new session.
//!
//! The loss watch that decides a step lives with the stream (`stream::loss_watch`). Pure state,
//! time passed in, so the retry machine is unit-tested without a console.

use crate::Height;
use std::time::{Duration, Instant};

/// What a stream is launched with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Level {
    pub height: Height,
    pub kbps: u32,
}

/// The rungs: the console's presets, 1080p down to 540p (`Height::ladder`).
fn ladder() -> impl Iterator<Item = Level> {
    Height::ladder().map(|(height, kbps)| Level { height, kbps })
}

/// The next rung down: no taller and strictly less bitrate. 1440p and "Sharpest" 1080p (50 Mbps)
/// both step to 1080p at 15 Mbps first, so the size only shrinks from there.
///
/// A manual bitrate can sit below the rung of its own size or between two rungs. Then the next
/// size down is asked at the same share of its preset (5 Mbps at 1080p becomes 3.3 at 720p),
/// never a preset above what the person chose, and never a skipped size or no step at all.
pub(crate) fn lower(l: Level) -> Option<Level> {
    let by_preset = ladder().find(|r| r.height <= l.height && r.kbps < l.kbps);
    // At the smallest size only the preset is left to step to (20 Mbps at 540p becomes 6).
    let Some(next_size) = ladder().find(|r| r.height < l.height) else { return by_preset };
    match by_preset {
        Some(r) if r.height >= next_size.height => Some(r),
        _ => {
            // The preset of the size being left, which `l.kbps` is a share of.
            let from = ladder().find(|r| r.height <= l.height)?;
            let kbps = (u64::from(l.kbps) * u64::from(next_size.kbps) / u64::from(from.kbps)) as u32;
            Some(Level { height: next_size.height, kbps: kbps.min(next_size.kbps) })
        }
    }
}

/// Wait before a new session after the last one ended: the console answers 403 "in use" for
/// 10-14 s after a disconnect. The rest of that window is covered by the busy retries of the
/// session start.
pub(crate) const RECONNECT_WAIT: Duration = Duration::from_secs(6);
/// Sessions tried per drop.
const RECONNECT_TRIES: u32 = 4;
/// No new try starts later than this after the drop. A try that finds the link back takes ~2 s;
/// one that does not can take up to ~25 s (connect, login and handshake timeouts).
const RECONNECT_BUDGET: Duration = Duration::from_secs(30);
/// A stream that stayed up this long was a real recovery: the next drop gets a fresh budget.
/// Shorter, and it is the same drop still going (connect, then lose it again).
pub(crate) const STABLE: Duration = Duration::from_secs(15);

/// Retries after a drop (or a quality step).
#[derive(Default)]
pub(crate) struct Reconnect {
    since: Option<Instant>,
    tries: u32,
}

impl Reconnect {
    /// After every attempt. `up_for`: how long its stream was up, if it came up at all. One
    /// that stayed up ends the drop: the next one gets a fresh budget.
    pub(crate) fn ended(&mut self, up_for: Option<Duration>) {
        if up_for.is_some_and(|d| d >= STABLE) {
            *self = Self::default();
        }
    }

    /// The stream ended and may come back: how long to wait before the next try, or None to
    /// give up.
    pub(crate) fn next(&mut self, now: Instant) -> Option<Duration> {
        let since = *self.since.get_or_insert(now);
        if self.tries >= RECONNECT_TRIES || now.duration_since(since) + RECONNECT_WAIT > RECONNECT_BUDGET {
            return None;
        }
        self.tries += 1;
        Some(RECONNECT_WAIT)
    }

    /// A quality step: a deliberate restart, not part of a drop. Each gets a fresh budget, or
    /// a 1440p start stepping three times inside 30 s would end as "connection lost".
    pub(crate) fn step_restart(&mut self) {
        *self = Self::default();
    }

    /// Between a drop (or a step) and a stream that stayed up.
    pub(crate) fn active(&self) -> bool {
        self.since.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HQ: Level = Level { height: Height::P1080, kbps: 50_000 };

    #[test]
    fn ladder_steps_size_last() {
        assert_eq!(lower(HQ), Some(Level { height: Height::P1080, kbps: 15_000 }));
        assert_eq!(lower(Level { height: Height::P1440, kbps: 30_000 }), Some(Level { height: Height::P1080, kbps: 15_000 }));
        assert_eq!(lower(Level { height: Height::P1080, kbps: 15_000 }), Some(Level { height: Height::P720, kbps: 10_000 }));
        assert_eq!(lower(Level { height: Height::P720, kbps: 10_000 }), Some(Level { height: Height::P540, kbps: 6_000 }));
        assert_eq!(lower(Level { height: Height::P540, kbps: 6_000 }), None);
        // A manual bitrate below the presets still steps down, in size, scaled.
        assert_eq!(lower(Level { height: Height::P1080, kbps: 5_000 }), Some(Level { height: Height::P720, kbps: 3_333 }));
        assert_eq!(lower(Level { height: Height::P1080, kbps: 8_000 }), Some(Level { height: Height::P720, kbps: 5_333 }));
        assert_eq!(lower(Level { height: Height::P720, kbps: 4_000 }), Some(Level { height: Height::P540, kbps: 2_400 }));
        assert_eq!(lower(Level { height: Height::P540, kbps: 3_000 }), None);
        assert_eq!(lower(Level { height: Height::P540, kbps: 20_000 }), Some(Level { height: Height::P540, kbps: 6_000 }));
        // Above the preset of its size, a manual value drops to the preset, not below it.
        assert_eq!(lower(Level { height: Height::P720, kbps: 20_000 }), Some(Level { height: Height::P720, kbps: 10_000 }));
        assert_eq!(lower(Level { height: Height::P1080, kbps: 40_000 }), Some(Level { height: Height::P1080, kbps: 15_000 }));
    }

    #[test]
    fn reconnect_waits_six_seconds_and_is_bounded() {
        let t0 = Instant::now();
        let mut r = Reconnect::default();
        assert!(!r.active());
        r.ended(Some(Duration::from_secs(600)));
        assert_eq!(r.next(t0), Some(RECONNECT_WAIT));
        assert!(r.active());
        assert_eq!(r.next(t0 + Duration::from_secs(7)), Some(RECONNECT_WAIT));
        assert_eq!(r.next(t0 + Duration::from_secs(14)), Some(RECONNECT_WAIT));
        assert_eq!(r.next(t0 + Duration::from_secs(21)), Some(RECONNECT_WAIT));
        assert_eq!(r.next(t0 + Duration::from_secs(22)), None, "four tries");
    }

    #[test]
    fn reconnect_gives_up_past_the_budget() {
        let t0 = Instant::now();
        let mut r = Reconnect::default();
        assert!(r.next(t0).is_some());
        // A slow try (timeouts) used most of the budget: no try that would start past 30 s.
        assert_eq!(r.next(t0 + Duration::from_secs(25)), None);
    }

    #[test]
    fn connect_then_drop_again_does_not_reset_the_budget() {
        // Each try connects, then loses the link within 3 s: one drop, one budget, then the end.
        let t0 = Instant::now();
        let mut r = Reconnect::default();
        let mut t = t0;
        let mut tries = 0;
        loop {
            r.ended(Some(Duration::from_secs(2)));
            if r.next(t).is_none() {
                break;
            }
            tries += 1;
            assert!(tries <= RECONNECT_TRIES, "never ends");
            t += RECONNECT_WAIT + Duration::from_secs(3);
        }
        assert!(t.duration_since(t0) <= RECONNECT_BUDGET + RECONNECT_WAIT, "{:?}", t.duration_since(t0));
    }

    #[test]
    fn three_quick_step_downs_each_get_a_wait() {
        // 1440p -> 1080p/15 -> 720p -> 540p, each step firing ~9 s after the stream came up,
        // under STABLE: the session waits and restarts each time instead of ending.
        let t0 = Instant::now();
        let mut r = Reconnect::default();
        let mut t = t0;
        for step in 0..3 {
            r.ended(Some(Duration::from_secs(9)));
            r.step_restart();
            assert_eq!(r.next(t), Some(RECONNECT_WAIT), "step {step}");
            t += RECONNECT_WAIT + Duration::from_secs(2 + 9);
        }
        // Without the fresh budget the third would have given up: the steps span over 30 s.
        assert!(t.duration_since(t0) > RECONNECT_BUDGET);
        // A real drop right after the last step still has its own bounded budget.
        r.ended(Some(Duration::from_secs(9)));
        assert!(r.next(t).is_some());
    }

    #[test]
    fn a_stream_that_stayed_up_starts_a_fresh_budget() {
        let t0 = Instant::now();
        let mut r = Reconnect::default();
        assert!(r.next(t0).is_some());
        assert_eq!(r.next(t0 + Duration::from_secs(25)), None);
        let t1 = t0 + Duration::from_secs(100);
        r.ended(Some(STABLE));
        assert!(!r.active(), "a stream that stayed up ends the drop");
        assert_eq!(r.next(t1), Some(RECONNECT_WAIT), "a later drop gets a fresh budget");
    }
}
