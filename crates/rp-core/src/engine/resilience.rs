//! Staying up on a bad link: one quality level down on sustained loss, and bounded retries when
//! the link drops. Quality only goes down; the next session starts at the chosen level again.
//!
//! A step cannot happen inside a running stream. The congestion control only
//! reports received/lost counts to the console every 200 ms. Bitrate and size go out once, in
//! the launch spec. No client message changes them mid-stream:
//! the protocol's `BitratePayload` is a debug option nothing sends. So a step is a short,
//! controlled restart: a clean DISCONNECT, the console's refusal window (10-14 s), a new session.
//!
//! Pure state, time passed in, so both machines are unit-tested without a console.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// What a stream is launched with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Level {
    pub height: u32,
    pub kbps: u32,
}

/// Rungs below the starting level: the console's presets, 1080p down to 540p.
/// Below 540p the picture is not worth keeping a game on.
const LADDER: [Level; 3] =
    [Level { height: 1080, kbps: 15_000 }, Level { height: 720, kbps: 10_000 }, Level { height: 540, kbps: 6_000 }];

/// The next rung down: no taller and strictly less bitrate. 1440p and "Sharpest" 1080p (50 Mbps)
/// both step to 1080p at 15 Mbps first, so the size only shrinks from there.
pub(crate) fn lower(l: Level) -> Option<Level> {
    LADDER.into_iter().find(|r| r.height <= l.height && r.kbps < l.kbps)
}

const SECOND_US: u64 = 1_000_000;
/// After a stream connects: skip the IDR burst and the console's own rate settling.
const WARMUP_US: u64 = 3 * SECOND_US;
/// Loss over the last 5 s above 2%...
const WINDOW_S: usize = 5;
const MAX_LOSS: f64 = 0.02;
/// ...and above 2% in at least 3 of those seconds, so one burst (a microwave, a neighbour's
/// scan) does not cost a restart.
const BAD_SECONDS: usize = 3;
/// Packets every second of the window must have; fewer and the ratio means nothing (a 1080p
/// stream sends a few thousand a second).
const MIN_PACKETS: u64 = 300;

/// One per stream attempt that has a lower level to go to. Fed every congestion report; says
/// once when to step down.
pub(crate) struct LossWatch {
    start_us: u64,
    /// Completed whole seconds since warmup, (lost, total), plus the current one at the back.
    secs: VecDeque<(u64, u64)>,
    /// Index of the second at the back.
    cur: Option<u64>,
    fired: bool,
}

impl LossWatch {
    /// For a stream that connected at `start_us` (the stream's clock).
    pub(crate) fn new(start_us: u64) -> Self {
        Self { start_us, secs: VecDeque::new(), cur: None, fired: false }
    }

    /// Counts since the last report, at `now_us`. True once: time to step down.
    pub(crate) fn feed(&mut self, now_us: u64, lost: u64, received: u64) -> bool {
        if self.fired || now_us < self.start_us + WARMUP_US {
            return false;
        }
        let sec = (now_us - self.start_us - WARMUP_US) / SECOND_US;
        // A second just ended: judge the completed ones before counting into the new one.
        let mut step = false;
        match self.cur {
            Some(c) if sec > c => {
                step = self.judge();
                // Silent seconds count as empty, not as clean: they fail MIN_PACKETS.
                for _ in c..sec {
                    self.secs.push_back((0, 0));
                }
            }
            None => self.secs.push_back((0, 0)),
            _ => {}
        }
        self.cur = Some(sec);
        while self.secs.len() > WINDOW_S + 1 {
            self.secs.pop_front();
        }
        if let Some(b) = self.secs.back_mut() {
            b.0 += lost;
            b.1 += lost + received;
        }
        self.fired = step;
        step
    }

    /// Over the last `WINDOW_S` seconds; called as a new one starts, before it is pushed.
    fn judge(&self) -> bool {
        if self.secs.len() < WINDOW_S {
            return false;
        }
        let (mut lost, mut total, mut bad, mut full) = (0u64, 0u64, 0usize, true);
        for &(l, t) in self.secs.iter().rev().take(WINDOW_S) {
            lost += l;
            total += t;
            bad += (t > 0 && l as f64 > t as f64 * MAX_LOSS) as usize;
            full &= t >= MIN_PACKETS;
        }
        full && lost as f64 > total as f64 * MAX_LOSS && bad >= BAD_SECONDS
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

    const HQ: Level = Level { height: 1080, kbps: 50_000 };

    /// Feeds `secs` seconds at 5 reports a second with `loss` (0..1), 1000 packets a second.
    /// Returns the second it stepped down in.
    fn run(w: &mut LossWatch, from_s: u64, secs: u64, loss: f64) -> Option<u64> {
        for i in 0..secs * 5 {
            let t = (from_s * 5 + i) * 200_000;
            let lost = (200.0 * loss) as u64;
            if w.feed(t, lost, 200 - lost) {
                return Some(t / SECOND_US);
            }
        }
        None
    }

    #[test]
    fn ladder_steps_size_last() {
        assert_eq!(lower(HQ), Some(Level { height: 1080, kbps: 15_000 }));
        assert_eq!(lower(Level { height: 1440, kbps: 30_000 }), Some(Level { height: 1080, kbps: 15_000 }));
        assert_eq!(lower(Level { height: 1080, kbps: 15_000 }), Some(Level { height: 720, kbps: 10_000 }));
        assert_eq!(lower(Level { height: 720, kbps: 10_000 }), Some(Level { height: 540, kbps: 6_000 }));
        assert_eq!(lower(Level { height: 540, kbps: 6_000 }), None);
    }

    #[test]
    fn sustained_loss_steps_down_after_the_window() {
        let mut w = LossWatch::new(0);
        let at = run(&mut w, 0, 30, 0.05).expect("steps down");
        // Warmup (3 s) plus a full 5 s window, judged when the next second starts.
        assert!((8..=9).contains(&at), "{at}");
        assert_eq!(run(&mut w, 30, 30, 0.05), None, "fires once");
    }

    #[test]
    fn loss_during_warmup_is_ignored() {
        let mut w = LossWatch::new(0);
        assert_eq!(run(&mut w, 0, 3, 0.5), None);
        assert_eq!(run(&mut w, 3, 30, 0.0), None);
    }

    #[test]
    fn one_bad_second_or_loss_just_under_two_percent_does_not_step() {
        let mut w = LossWatch::new(0);
        assert_eq!(run(&mut w, 0, 10, 0.0), None);
        // One second at 20%: the 5 s average is 4%, but only one second was bad.
        assert_eq!(run(&mut w, 10, 1, 0.2), None);
        assert_eq!(run(&mut w, 11, 10, 0.0), None);
        assert_eq!(run(&mut w, 21, 60, 0.015), None);
    }

    #[test]
    fn too_few_packets_never_step() {
        let mut w = LossWatch::new(0);
        for i in 0..200u64 {
            assert!(!w.feed(i * 200_000, 5, 5));
        }
    }

    #[test]
    fn a_silent_gap_does_not_count_as_loss_or_as_clean() {
        let mut w = LossWatch::new(0);
        assert_eq!(run(&mut w, 0, 6, 0.05), None, "window not full yet");
        // 10 s with no reports, then loss again: the gap's empty seconds hold the step back
        // until five real seconds of loss are in the window.
        let at = run(&mut w, 16, 20, 0.05).expect("steps down");
        assert!(at >= 16 + 5, "{at}");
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
