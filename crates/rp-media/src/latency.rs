//! A fixed-bucket latency histogram for one hot-path measurement, over a fixed window of time:
//! percentiles describe the last whole window, so a bad stretch shows up in the next report and
//! leaves it again a window later instead of being diluted by everything since the start.
//! Recording takes one uncontended lock and allocates nothing. Pure counting: the caller passes
//! the time; no clock or GPU object.

use std::sync::Mutex;

/// Bucket width: percentiles are accurate to about this much.
const BUCKET_US: u64 = 1_000;
/// Buckets of [`BUCKET_US`] up to 100 ms, then one for everything slower.
const BUCKETS: usize = 101;

/// Counts of microsecond durations in 1 ms buckets, `[0, 1 ms)` to `[99, 100 ms)`, plus one for
/// 100 ms and over, per window of `window_us` on the caller's clock.
#[derive(Debug)]
pub struct LatencyHistogram {
    window_us: u64,
    windows: Mutex<Windows>,
}

#[derive(Debug)]
struct Windows {
    /// Where the current window starts.
    start_us: u64,
    current: Counts,
    /// The window before the current one, if it was the one just before.
    last: Counts,
}

#[derive(Debug, Clone, Copy)]
struct Counts {
    buckets: [u32; BUCKETS],
    /// The slowest recorded, which bounds the open last bucket.
    max_us: u64,
    total: u32,
}

impl Counts {
    const EMPTY: Self = Self {
        buckets: [0; BUCKETS],
        max_us: 0,
        total: 0,
    };

    fn record(&mut self, us: u64) {
        let at = usize::try_from(us / BUCKET_US).map_or(BUCKETS - 1, |b| b.min(BUCKETS - 1));
        self.buckets[at] = self.buckets[at].saturating_add(1);
        self.max_us = self.max_us.max(us);
        self.total = self.total.saturating_add(1);
    }

    /// The `p`th percentile: the upper edge of its bucket, never above the slowest recorded,
    /// and the slowest for the 100 ms-and-over bucket. 0 when empty.
    fn percentile_us(&self, p: u32) -> u64 {
        if self.total == 0 {
            return 0;
        }
        // The smallest bucket whose running count reaches `p` percent of the total (at least 1).
        let rank = (u64::from(self.total) * u64::from(p.min(100)))
            .div_ceil(100)
            .max(1);
        let mut seen = 0;
        for (i, &n) in self.buckets.iter().enumerate() {
            seen += u64::from(n);
            if seen >= rank && i < BUCKETS - 1 {
                return ((i as u64 + 1) * BUCKET_US).min(self.max_us);
            }
        }
        self.max_us
    }
}

/// The default window: one second, the period of the session's diagnostics report.
pub const WINDOW_US: u64 = 1_000_000;

impl Default for LatencyHistogram {
    fn default() -> Self {
        Self::new(WINDOW_US)
    }
}

impl LatencyHistogram {
    /// A histogram whose percentiles cover windows of `window_us`, aligned to multiples of it
    /// on the caller's clock.
    pub fn new(window_us: u64) -> Self {
        Self {
            window_us: window_us.max(1),
            windows: Mutex::new(Windows {
                start_us: 0,
                current: Counts::EMPTY,
                last: Counts::EMPTY,
            }),
        }
    }

    /// Records `us`, measured at `now_us`.
    pub fn record(&self, now_us: u64, us: u64) {
        let mut windows = self.lock();
        self.roll(&mut windows, now_us);
        windows.current.record(us);
    }

    /// The `p`th percentile (0 to 100) at `now_us`, in microseconds: over the last whole window,
    /// or over the current one while no whole window has a record (the first window of a stream,
    /// or after a quiet one). 0 when neither has.
    pub fn percentile_us(&self, now_us: u64, p: u32) -> u64 {
        let mut windows = self.lock();
        self.roll(&mut windows, now_us);
        let counts = if windows.last.total > 0 {
            &windows.last
        } else {
            &windows.current
        };
        counts.percentile_us(p)
    }

    /// Moves to the window `now_us` is in.
    fn roll(&self, windows: &mut Windows, now_us: u64) {
        let elapsed = now_us.saturating_sub(windows.start_us);
        if elapsed < self.window_us {
            return;
        }
        windows.last = if elapsed < 2 * self.window_us {
            windows.current
        } else {
            Counts::EMPTY
        };
        windows.current = Counts::EMPTY;
        windows.start_us = now_us - elapsed % self.window_us;
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Windows> {
        self.windows
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: u64 = 1_000_000;

    #[test]
    fn percentiles_are_bucket_edges_within_a_millisecond() {
        let h = LatencyHistogram::new(S);
        assert_eq!(h.percentile_us(0, 50), 0, "nothing recorded");
        // 1..=100 ms, one each: p50 is in [50, 51 ms), p90 in [90, 91 ms).
        for ms in 1..=100u64 {
            h.record(10, ms * 1_000 + 300);
        }
        assert_eq!(h.percentile_us(20, 50), 51_000);
        assert_eq!(h.percentile_us(20, 90), 91_000);
        assert_eq!(
            h.percentile_us(20, 100),
            100_300,
            "the open bucket ends at the max"
        );
    }

    #[test]
    fn a_single_sample_is_its_own_percentile_and_slow_ones_land_in_the_last_bucket() {
        let h = LatencyHistogram::new(S);
        h.record(0, 55_400);
        assert_eq!(h.percentile_us(0, 0), 55_400);
        assert_eq!(h.percentile_us(0, 90), 55_400);
        let slow = LatencyHistogram::new(S);
        for _ in 0..9 {
            slow.record(0, 2_500);
        }
        slow.record(0, u64::MAX);
        assert_eq!(slow.percentile_us(0, 50), 3_000);
        assert_eq!(slow.percentile_us(0, 100), u64::MAX);
    }

    #[test]
    fn percentiles_cover_the_last_whole_window_only() {
        let h = LatencyHistogram::new(S);
        for k in 0..60 {
            h.record(k * 16_000, 40_500); // a slow first second
        }
        assert_eq!(
            h.percentile_us(S - 1, 50),
            40_500,
            "the first window, while it is the only one"
        );
        for k in 0..60 {
            h.record(S + k * 16_000, 12_500);
        }
        assert_eq!(
            h.percentile_us(S + 999_999, 50),
            40_500,
            "the whole window before"
        );
        assert_eq!(
            h.percentile_us(2 * S, 50),
            12_500,
            "the slow second has left"
        );
        assert_eq!(h.percentile_us(2 * S, 90), 12_500);
        // A quiet window: the last whole one is empty, so the one in progress speaks.
        h.record(4 * S + 5, 20_200);
        assert_eq!(h.percentile_us(4 * S + 10, 50), 20_200);
        assert_eq!(h.percentile_us(9 * S, 50), 0, "nothing for a while");
    }
}
