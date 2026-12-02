//! A fixed-bucket latency histogram for one hot-path measurement, cumulative since it was made.
//! Recording is one relaxed atomic add into a bucket and one `fetch_max`; nothing allocates.
//! Pure counting: no clock, lock or GPU object.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// Bucket width: percentiles are accurate to about this much.
const BUCKET_US: u64 = 1_000;
/// Buckets of [`BUCKET_US`] up to 100 ms, then one for everything slower.
const BUCKETS: usize = 101;

/// Counts of microsecond durations in 1 ms buckets, `[0, 1 ms)` to `[99, 100 ms)`, plus one for
/// 100 ms and over.
#[derive(Debug)]
pub struct LatencyHistogram {
    buckets: [AtomicU64; BUCKETS],
    /// The slowest recorded, which bounds the open last bucket.
    max_us: AtomicU64,
}

impl Default for LatencyHistogram {
    fn default() -> Self {
        Self {
            buckets: std::array::from_fn(|_| AtomicU64::new(0)),
            max_us: AtomicU64::new(0),
        }
    }
}

impl LatencyHistogram {
    pub fn record(&self, us: u64) {
        let at = usize::try_from(us / BUCKET_US).map_or(BUCKETS - 1, |b| b.min(BUCKETS - 1));
        self.buckets[at].fetch_add(1, Relaxed);
        self.max_us.fetch_max(us, Relaxed);
    }

    /// The `p`th percentile (0 to 100) of what was recorded, in microseconds: the upper edge of
    /// its bucket, never above the slowest recorded, and the slowest for the 100 ms-and-over
    /// bucket. 0 before the first record.
    pub fn percentile_us(&self, p: u32) -> u64 {
        let counts: [u64; BUCKETS] = std::array::from_fn(|i| self.buckets[i].load(Relaxed));
        let total: u64 = counts.iter().sum();
        if total == 0 {
            return 0;
        }
        // The smallest bucket whose running count reaches `p` percent of the total (at least 1).
        let rank = (total * u64::from(p.min(100))).div_ceil(100).max(1);
        let mut seen = 0;
        let max_us = self.max_us.load(Relaxed);
        for (i, n) in counts.into_iter().enumerate() {
            seen += n;
            if seen >= rank && i < BUCKETS - 1 {
                return ((i as u64 + 1) * BUCKET_US).min(max_us);
            }
        }
        max_us
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentiles_are_bucket_edges_within_a_millisecond() {
        let h = LatencyHistogram::default();
        assert_eq!(h.percentile_us(50), 0, "nothing recorded");
        // 1..=100 ms, one each: p50 is in [50, 51 ms), p90 in [90, 91 ms).
        for ms in 1..=100u64 {
            h.record(ms * 1_000 + 300);
        }
        assert_eq!(h.percentile_us(50), 51_000);
        assert_eq!(h.percentile_us(90), 91_000);
        assert_eq!(h.percentile_us(100), 100_300, "the open bucket ends at the max");
    }

    #[test]
    fn a_single_sample_is_its_own_percentile_and_slow_ones_land_in_the_last_bucket() {
        let h = LatencyHistogram::default();
        h.record(55_400);
        assert_eq!(h.percentile_us(0), 55_400);
        assert_eq!(h.percentile_us(90), 55_400);
        let slow = LatencyHistogram::default();
        for _ in 0..9 {
            slow.record(2_500);
        }
        slow.record(u64::MAX);
        assert_eq!(slow.percentile_us(50), 3_000);
        assert_eq!(slow.percentile_us(100), u64::MAX);
    }
}
