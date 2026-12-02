//! IDR requests and the reference gate.
//!
//! - [`IdrPacer`]: one IDR request right when the stream connects (the console otherwise takes
//!   about 1.5 s to send its first IDR), then at most one per [`IDR_INTERVAL_US`] while one is
//!   needed (the sink's `request_idr()`, or the gate below).
//! - [`IdrGate`]: once any frame is dropped before decode (no pool buffer), every
//!   later non-IDR frame references something the decoder never saw. The gate stops submitting
//!   non-IDR frames until an IDR that arrived after the drop, which reopens it. Frames queued
//!   before the drop still decode.

use std::sync::atomic::{AtomicU64, Ordering};

pub(crate) const IDR_INTERVAL_US: u64 = 250_000;

/// Times are µs on the session clock.
#[derive(Debug, Default)]
pub(crate) struct IdrPacer {
    last_us: Option<u64>,
}

impl IdrPacer {
    /// Stream connected: request now, whatever the rate limit says.
    pub(crate) fn connected(&mut self, now_us: u64) -> bool {
        self.last_us = Some(now_us);
        true
    }

    /// True when an IDR request should be sent now.
    pub(crate) fn poll(&mut self, now_us: u64, needed: bool) -> bool {
        if !needed || self.last_us.is_some_and(|t| now_us.saturating_sub(t) < IDR_INTERVAL_US) {
            return false;
        }
        self.last_us = Some(now_us);
        true
    }
}

/// Positional: the rx thread counts drops and stamps each queued frame with the count so far
/// ([`IdrGate::generation`]); the decode thread admits an IDR of any generation and then only
/// non-IDR frames of the same generation. A drop behind a still-queued IDR therefore stays in
/// force after that IDR decodes.
#[derive(Debug, Default)]
pub(crate) struct IdrGate {
    /// Frames dropped before decode (rx thread).
    drops: AtomicU64,
    /// Generation of the last admitted IDR (decode thread).
    admitted: AtomicU64,
}

impl IdrGate {
    /// rx: a frame was dropped before decode. True when it is the first drop since the last
    /// admitted IDR (the gate just closed).
    pub(crate) fn dropped(&self) -> bool {
        let before = self.drops.fetch_add(1, Ordering::Relaxed);
        before == self.admitted.load(Ordering::Relaxed)
    }

    /// rx: the stamp for a frame queued now.
    pub(crate) fn generation(&self) -> u64 {
        self.drops.load(Ordering::Relaxed)
    }

    /// decode: whether a frame stamped `generation` may be submitted. An IDR always may, and
    /// opens the gate for its generation. Unknown (`None`) counts as non-IDR: submitting it
    /// could decode against a missing reference.
    pub(crate) fn admit(&self, is_idr: Option<bool>, generation: u64) -> bool {
        if is_idr == Some(true) {
            self.admitted.store(generation, Ordering::Relaxed);
            return true;
        }
        generation == self.admitted.load(Ordering::Relaxed)
    }

    /// A drop has happened that no admitted IDR came after: an IDR is needed.
    pub(crate) fn waiting(&self) -> bool {
        self.drops.load(Ordering::Relaxed) != self.admitted.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pacer_requests_on_connect_then_rate_limits() {
        let t0 = 0;
        let mut p = IdrPacer::default();
        assert!(p.connected(t0));
        // Needed again 100 ms later: too soon.
        assert!(!p.poll(t0 + 100_000, true));
        assert!(p.poll(t0 + 250_000, true));
        assert!(!p.poll(t0 + 400_000, true));
        // Not needed: never sent.
        assert!(!p.poll(t0 + 5_000_000, false));
        assert!(p.poll(t0 + 5_000_000, true));
    }

    /// The interval to the µs, on a session clock that is far from zero when the stream
    /// connects (a reconnect late in the session).
    #[test]
    fn pacer_interval_is_exact_on_a_late_session_clock() {
        let t0 = 3_600_000_000;
        let mut p = IdrPacer::default();
        assert!(p.connected(t0));
        assert!(!p.poll(t0 + IDR_INTERVAL_US - 1, true));
        assert!(p.poll(t0 + IDR_INTERVAL_US, true));
        // Each request restarts the interval from itself.
        assert!(!p.poll(t0 + 2 * IDR_INTERVAL_US - 1, true));
        assert!(p.poll(t0 + 2 * IDR_INTERVAL_US, true));
    }

    #[test]
    fn gate_blocks_non_idr_after_a_drop_until_the_next_idr() {
        let g = IdrGate::default();
        assert!(g.admit(Some(false), g.generation()));
        assert!(!g.waiting());
        assert!(g.dropped(), "first drop closes the gate");
        assert!(!g.dropped(), "already closed");
        assert!(g.waiting());
        assert!(!g.admit(Some(false), g.generation()));
        assert!(!g.admit(None, g.generation()));
        assert!(g.admit(Some(true), g.generation()));
        assert!(!g.waiting());
        assert!(g.admit(Some(false), g.generation()));
        // A drop of the IDR itself keeps it closed.
        g.dropped();
        assert!(!g.admit(Some(false), g.generation()));
    }

    /// The 2b policy end to end with a fake sink: frames after a drop never reach the sink until
    /// an IDR does, and while closed the pacer keeps asking (rate-limited).
    #[test]
    fn gate_and_pacer_with_fake_sink() {
        let g = IdrGate::default();
        let mut p = IdrPacer::default();
        let t0 = 0;
        let mut submitted = vec![];
        let mut requests = 0;
        // (frame index, is_idr, dropped before decode)
        let frames = [(0, true, false), (1, false, false), (2, false, true), (3, false, false), (4, false, false), (5, true, false), (6, false, false)];
        for (i, (idx, idr, drop)) in frames.into_iter().enumerate() {
            let now = t0 + 100_000 * i as u64;
            if drop {
                g.dropped();
            } else if g.admit(Some(idr), g.generation()) {
                submitted.push(idx);
            }
            requests += p.poll(now, g.waiting()) as u32;
        }
        assert_eq!(submitted, [0, 1, 5, 6]);
        // Closed at 200 ms (request), 300 ms (too soon), 400 ms (too soon); reopened at 500.
        assert_eq!(requests, 1);
    }
}
