//! The agent clock (plan 3.1): Unix time in microseconds, made monotonic by anchoring one
//! `(Instant, SystemTime)` pair at start and counting from it with `Instant`.

use std::sync::OnceLock;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

struct Base {
    instant: Instant,
    unix_us: u64,
}

static BASE: OnceLock<Base> = OnceLock::new();

fn base() -> &'static Base {
    BASE.get_or_init(|| {
        let instant = Instant::now();
        let unix_us = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_micros() as u64)
            .unwrap_or(0);
        Base { instant, unix_us }
    })
}

/// Takes the anchor pair. Call once at start, before any frame; later calls change nothing.
pub fn init() {
    base();
}

/// `t` on the agent clock. Instants from before the anchor count backwards from it.
pub fn us(t: Instant) -> u64 {
    let b = base();
    match t.checked_duration_since(b.instant) {
        Some(d) => b.unix_us.saturating_add(d.as_micros() as u64),
        None => b.unix_us.saturating_sub(b.instant.duration_since(t).as_micros() as u64),
    }
}

pub fn now_us() -> u64 {
    us(Instant::now())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn monotonic_and_near_wall_clock() {
        init();
        let t = Instant::now();
        let a = us(t);
        let b = us(t + Duration::from_millis(5));
        // Whole microseconds on each side of the anchor: off by one at most.
        assert!((b - a).abs_diff(5000) <= 1);
        assert!((a - us(t - Duration::from_millis(2))).abs_diff(2000) <= 1);
        let wall = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_micros() as u64;
        assert!(wall.abs_diff(now_us()) < 1_000_000);
    }
}
