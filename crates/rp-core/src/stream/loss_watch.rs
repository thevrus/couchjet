//! Sustained loss on a running stream means a restart one quality level down; `engine::resilience`
//! has the levels and why a step is a restart. Pure state, time passed in.

use std::collections::VecDeque;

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
pub(super) struct LossWatch {
    start_us: u64,
    /// Completed whole seconds since warmup, (lost, total), plus the current one at the back.
    secs: VecDeque<(u64, u64)>,
    /// Index of the second at the back.
    cur: Option<u64>,
    fired: bool,
}

impl LossWatch {
    /// For a stream that connected at `start_us` (the stream's clock).
    pub(super) fn new(start_us: u64) -> Self {
        Self { start_us, secs: VecDeque::new(), cur: None, fired: false }
    }

    /// Counts since the last report, at `now_us`. True once: time to step down.
    pub(super) fn feed(&mut self, now_us: u64, lost: u64, received: u64) -> bool {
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
