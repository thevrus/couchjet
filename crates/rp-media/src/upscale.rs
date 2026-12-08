//! When a spatial upscaler enlarges the picture, and when it has to stop: the platform-neutral
//! half of `docs/android-upscaling.md`. Pure: sizes in, a verdict out, and GPU times the
//! caller measured.
//!
//! It runs only when the picture is enlarged by at least [`MIN_SCALE`] on its longer axis, and
//! only while the pass's GPU time stays under [`BUDGET_US`] at the 95th percentile over a
//! window of [`WINDOW`] timed frames. Once a window has passed, only one frame in
//! [`SAMPLE_EVERY`] is timed, which keeps the cost of the timer queries down.
//!
//! [`crate::latency::LatencyHistogram`] is not used: its 1 ms buckets cannot tell 0.4 ms from
//! 0.9 ms, and the budget is 1 ms.

/// The smallest enlargement worth a pass, as a fraction: 5/4 = 1.25x.
const MIN_SCALE: (u32, u32) = (5, 4);

/// The pass's GPU-time budget at the 95th percentile, in microseconds.
pub const BUDGET_US: u32 = 1_000;

/// Timed frames per verdict: about 6 s at 60 fps, so one hitch does not end it.
pub const WINDOW: usize = 360;

/// Frames per timed frame once a window has passed.
pub const SAMPLE_EVERY: u32 = 8;

/// The picture drawn at `output` is at least 1.25x the stream's `size` on the longer axis.
pub fn enlarges(size: (u32, u32), output: (u32, u32)) -> bool {
    let stream = u64::from(size.0.max(size.1));
    let shown = u64::from(output.0.max(output.1));
    stream > 0 && shown * u64::from(MIN_SCALE.1) >= stream * u64::from(MIN_SCALE.0)
}

/// What a full window of GPU times says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Not enough frames timed yet.
    Pending,
    /// The 95th percentile is under the budget.
    Holds,
    /// It is not, or the times read 0 and say nothing: the pass is to stop.
    Fails,
}

/// GPU times of the upscale pass, a window at a time.
#[derive(Debug, Default)]
pub struct Budget {
    samples: Vec<u32>,
    /// A window has passed: time one frame in [`SAMPLE_EVERY`] from now on.
    passed: bool,
    tick: u32,
    /// The last whole window's 95th percentile.
    p95_us: Option<u32>,
}

impl Budget {
    /// Whether to time this frame's pass. Call once per pass.
    pub fn time_this(&mut self) -> bool {
        self.tick = self.tick.wrapping_add(1);
        !self.passed || self.tick.is_multiple_of(SAMPLE_EVERY)
    }

    /// Records one timed pass, in microseconds.
    pub fn record(&mut self, us: u32) -> Verdict {
        self.samples.push(us);
        if self.samples.len() < WINDOW {
            return Verdict::Pending;
        }
        self.samples.sort_unstable();
        // Nearest rank: the smallest sample with at least 95% of the window at or below it.
        let p95 = self.samples[(self.samples.len() * 95).div_ceil(100) - 1];
        self.samples.clear();
        self.p95_us = Some(p95);
        // Nothing at all measured: a tiled GPU that defers the draw to the swap reports about
        // 0 ns, which proves nothing about its cost.
        if p95 > 0 && p95 < BUDGET_US {
            self.passed = true;
            Verdict::Holds
        } else {
            Verdict::Fails
        }
    }

    /// The last whole window's 95th percentile, once there is one.
    pub fn p95_us(&self) -> Option<u32> {
        self.p95_us
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enlarges_from_a_quarter_up_on_the_longer_axis() {
        // A 1080p phone shows a 1080p stream at its own size.
        assert!(!enlarges((1920, 1080), (1920, 1080)));
        // QHD phone and 2560x1600 tablet: 2560 / 1920 = 1.33.
        assert!(enlarges((1920, 1080), (2560, 1440)));
        // Exactly 1.25 counts; just under does not.
        assert!(enlarges((1920, 1080), (2400, 1350)));
        assert!(!enlarges((1920, 1080), (2399, 1349)));
        // Light quality (540 rows) on a 1080p phone, and 1080p on a 4K TV: 2x.
        assert!(enlarges((960, 540), (1920, 1080)));
        assert!(enlarges((1920, 1080), (3840, 2160)));
        // Portrait buffers compare the same way.
        assert!(enlarges((1080, 1920), (1440, 2560)));
        assert!(!enlarges((0, 0), (1920, 1080)));
    }

    #[test]
    fn a_window_under_budget_holds_and_then_samples() {
        let mut budget = Budget::default();
        for _ in 0..WINDOW - 1 {
            assert!(budget.time_this());
            assert_eq!(budget.record(400), Verdict::Pending);
        }
        assert_eq!(budget.record(400), Verdict::Holds);
        assert_eq!(budget.p95_us(), Some(400));
        let timed = (0..SAMPLE_EVERY * 4).filter(|_| budget.time_this()).count();
        assert_eq!(timed, 4);
    }

    #[test]
    fn the_95th_percentile_decides_not_the_worst_frame() {
        let mut budget = Budget::default();
        // 5% of frames far over budget: still holds.
        let over = WINDOW * 5 / 100;
        for i in 0..WINDOW {
            budget.record(if i < over { 5_000 } else { 600 });
        }
        assert_eq!(budget.p95_us(), Some(600));
        // One more over budget per window tips it.
        let mut budget = Budget::default();
        let mut verdict = Verdict::Pending;
        for i in 0..WINDOW {
            verdict = budget.record(if i <= over { 5_000 } else { 600 });
        }
        assert_eq!(verdict, Verdict::Fails);
    }

    #[test]
    fn times_of_zero_prove_nothing() {
        let mut budget = Budget::default();
        let verdicts: Vec<_> = (0..WINDOW).map(|_| budget.record(0)).collect();
        assert_eq!(verdicts.last(), Some(&Verdict::Fails));
    }

    #[test]
    fn at_the_budget_fails() {
        let mut budget = Budget::default();
        let verdicts: Vec<_> = (0..WINDOW).map(|_| budget.record(BUDGET_US)).collect();
        assert_eq!(verdicts.last(), Some(&Verdict::Fails));
        // A failed window does not switch to sampling.
        assert!((0..SAMPLE_EVERY).all(|_| budget.time_this()));
    }
}
