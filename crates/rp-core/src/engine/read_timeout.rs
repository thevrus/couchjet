//! The stream socket's read timeout, set only when the current one would oversleep the wait
//! or is under half of it. A timeout is set to three quarters of the wait (whole
//! milliseconds), so a countdown to a deadline re-sets about once per factor of 4/3, not once
//! per ms, and a recv-paced loop mostly reuses it: one syscall per datagram (the recv)
//! instead of two. Waking early is harmless; the loop re-checks its timers. Oversleeping is
//! not, so the timeout never exceeds the wait (but for the floor).

use std::time::Duration;

/// See the module docs.
#[derive(Default)]
pub(super) struct ReadTimeout(Option<Duration>);

impl ReadTimeout {
    pub(super) const FLOOR_US: u64 = 200;

    /// The timeout to set for a wait of `wait_us`, or None if the socket already has it.
    pub(super) fn update(&mut self, wait_us: u64) -> Option<Duration> {
        let wait_us = wait_us.max(Self::FLOOR_US);
        if let Some(cur) = self.0 {
            let cur_us = cur.as_micros() as u64;
            if cur_us <= wait_us && cur_us * 2 >= wait_us {
                return None;
            }
        }
        let d = Duration::from_micros((wait_us * 3 / 4 / 1000 * 1000).max(Self::FLOOR_US));
        // Under ~1.33 ms the new value rounds down to the floor; skip a no-op setsockopt.
        if self.0 == Some(d) {
            return None;
        }
        self.0 = Some(d);
        Some(d)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_timeout_never_oversleeps_and_is_set_rarely() {
        let us = Duration::from_micros;
        let mut rt = ReadTimeout::default();
        // First call always sets: three quarters of the wait in whole ms, never under the floor.
        assert_eq!(rt.update(200), Some(us(200)));
        assert_eq!(rt.update(300), None);
        assert_eq!(rt.update(100_000), Some(us(75_000)));
        // Within [wait / 2, wait]: reused.
        assert_eq!(rt.update(150_000), None);
        assert_eq!(rt.update(75_000), None);
        // Would oversleep: re-set.
        assert_eq!(rt.update(74_999), Some(us(56_000)));

        // A shrinking wait never leaves the timeout above it (floor aside).
        let mut rt = ReadTimeout::default();
        let mut cur = 0;
        for wait in (200..=100_000u64).rev() {
            if let Some(d) = rt.update(wait) {
                cur = d.as_micros() as u64;
            }
            assert!(cur <= wait, "timeout {cur} us oversleeps a {wait} us wait");
        }

        // A countdown from 100 ms in 1 ms steps re-sets O(log) times, not every ms.
        let mut rt = ReadTimeout::default();
        let sets = (200..=100_000u64).rev().step_by(1000).filter(|&w| rt.update(w).is_some()).count();
        assert!(sets <= 12, "{sets} sets over a 100 ms countdown");

        // A growing wait re-sets once it passes double the current timeout.
        let mut rt = ReadTimeout::default();
        assert_eq!(rt.update(10_000), Some(us(7_000)));
        assert_eq!(rt.update(14_000), None);
        assert_eq!(rt.update(14_001), Some(us(10_000)));

        // A short wait that would re-set to the same floor value is not a re-set.
        let mut rt = ReadTimeout::default();
        assert_eq!(rt.update(200), Some(us(200)));
        assert_eq!(rt.update(999), None);
        assert_eq!(rt.update(1_000), None);
        assert_eq!(rt.update(1_333), None);
    }
}
