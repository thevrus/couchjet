//! The live counters behind [`SinkStats`], one set for every back end. The decode, output and
//! present threads bump them; [`SinkCounters::snapshot`] reads them into a [`SinkStats`], and is
//! the one place the drop total is summed. A back end leaves at 0 what it has no source for.

use std::sync::atomic::Ordering::Relaxed;
use std::sync::atomic::{AtomicBool, AtomicU64};

use crate::SinkStats;
#[cfg(any(target_vendor = "apple", test))]
use crate::skip::Skip;
use crate::skip::SkipCounters;

#[derive(Default)]
pub(crate) struct SinkCounters {
    pub submitted: AtomicU64,
    pub decoded: AtomicU64,
    pub presented: AtomicU64,
    pub dropped_waiting_idr: AtomicU64,
    pub dropped_by_decoder: AtomicU64,
    /// Bumped directly where a back end has no reasons, and by [`SinkCounters::skip`] for a
    /// reason that loses a stream frame.
    pub dropped_no_drawable: AtomicU64,
    pub dropped_superseded: AtomicU64,
    /// Decoded frames frame generation forgets when it hands presenting back (a frame or two
    /// each time). Reported as superseded, but kept apart from `dropped_superseded` because
    /// the picture-filter governor reads that one: these are the cost of switching, not a
    /// sign that the GPU is behind.
    pub dropped_handover: AtomicU64,
    /// Frames not drawn, by reason. Only the Apple presenter has reasons.
    skips: SkipCounters,
    pub framegen_uncounted: AtomicU64,
    pub framegen_left_out: AtomicU64,
    pub replaced_held: AtomicU64,
    pub skipped_hidden: AtomicU64,
    pub decode_errors: AtomicU64,
    pub frame_copies: AtomicU64,
    pub software_decode_samples: AtomicU64,
    pub gpu_copies: AtomicU64,
    pub sessions: AtomicU64,
    pub input_buffers: AtomicU64,
    pub last_submit_us: AtomicU64,
    pub submit_us_sum: AtomicU64,
    pub max_submit_us: AtomicU64,
    pub last_decode_us: AtomicU64,
    pub decode_us_sum: AtomicU64,
    pub last_present_us: AtomicU64,
    pub present_us_sum: AtomicU64,
    pub last_total_us: AtomicU64,
    pub total_us_sum: AtomicU64,
    pub on_glass: AtomicU64,
    pub glass_unreported: AtomicU64,
    pub last_glass_us: AtomicU64,
    pub glass_us_sum: AtomicU64,
    pub max_drawable_wait_us: AtomicU64,
    pub max_claim_to_shown_us: AtomicU64,
    pub generated: AtomicU64,
    pub framegen_behind: AtomicBool,
    pub display_ticks: AtomicU64,
    pub width: AtomicU64,
    pub height: AtomicU64,
    pub pixel_format: AtomicU64,
}

impl SinkCounters {
    pub fn add(c: &AtomicU64) {
        c.fetch_add(1, Relaxed);
    }

    /// Stores `us` as the last value and adds it to the sum.
    pub fn record(last: &AtomicU64, sum: &AtomicU64, us: u64) {
        last.store(us, Relaxed);
        sum.fetch_add(us, Relaxed);
    }

    /// Counts a frame not drawn for `reason`; one that loses a stream frame is also a
    /// `dropped_no_drawable`. Only the Apple presenter has reasons.
    #[cfg(any(target_vendor = "apple", test))]
    pub fn skip(&self, reason: Skip) {
        self.skips.add(reason);
        if reason.is_real_drop() {
            Self::add(&self.dropped_no_drawable);
        }
    }

    /// The counters now. The fields with no counter here (the claim-to-shown percentiles and
    /// the layer probe counts) are 0; a back end that has them fills them in.
    pub fn snapshot(&self) -> SinkStats {
        let g = |c: &AtomicU64| c.load(Relaxed);
        let dropped_waiting_idr = g(&self.dropped_waiting_idr);
        let dropped_by_decoder = g(&self.dropped_by_decoder);
        let dropped_no_drawable = g(&self.dropped_no_drawable);
        let dropped_handover = g(&self.dropped_handover);
        let dropped_superseded = g(&self.dropped_superseded) + dropped_handover;
        SinkStats {
            frames_submitted: g(&self.submitted),
            frames_decoded: g(&self.decoded),
            frames_presented: g(&self.presented),
            frames_dropped: dropped_waiting_idr
                + dropped_by_decoder
                + dropped_no_drawable
                + dropped_superseded,
            dropped_waiting_idr,
            dropped_by_decoder,
            dropped_no_drawable,
            dropped_superseded,
            dropped_handover,
            framegen_uncounted: g(&self.framegen_uncounted),
            framegen_left_out: g(&self.framegen_left_out),
            replaced_held: g(&self.replaced_held),
            skipped_hidden: g(&self.skipped_hidden),
            decode_errors: g(&self.decode_errors),
            frame_copies: g(&self.frame_copies),
            software_decode_samples: g(&self.software_decode_samples),
            gpu_copies: g(&self.gpu_copies),
            sessions_created: g(&self.sessions),
            input_buffers: g(&self.input_buffers),
            last_submit_us: g(&self.last_submit_us),
            submit_us_sum: g(&self.submit_us_sum),
            max_submit_us: g(&self.max_submit_us),
            last_decode_us: g(&self.last_decode_us),
            decode_us_sum: g(&self.decode_us_sum),
            last_present_us: g(&self.last_present_us),
            present_us_sum: g(&self.present_us_sum),
            last_total_us: g(&self.last_total_us),
            total_us_sum: g(&self.total_us_sum),
            frames_on_glass: g(&self.on_glass),
            frames_glass_unreported: g(&self.glass_unreported),
            last_glass_us: g(&self.last_glass_us),
            glass_us_sum: g(&self.glass_us_sum),
            max_drawable_wait_us: g(&self.max_drawable_wait_us),
            skips: self.skips.snapshot(),
            max_claim_to_shown_us: g(&self.max_claim_to_shown_us),
            claim_shown_p10_us: 0,
            claim_shown_p50_us: 0,
            claim_shown_p90_us: 0,
            layer_probes: 0,
            layer_recoveries: 0,
            frames_generated: g(&self.generated),
            framegen_behind: self.framegen_behind.load(Relaxed),
            display_ticks: g(&self.display_ticks),
            width: g(&self.width) as u32,
            height: g(&self.height) as u32,
            pixel_format: g(&self.pixel_format) as u32,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_sums_drops() {
        let c = SinkCounters::default();
        SinkCounters::add(&c.dropped_waiting_idr);
        SinkCounters::add(&c.dropped_superseded);
        SinkCounters::add(&c.dropped_superseded);
        SinkCounters::add(&c.skipped_hidden);
        SinkCounters::record(&c.last_decode_us, &c.decode_us_sum, 700);
        SinkCounters::record(&c.last_decode_us, &c.decode_us_sum, 300);
        let s = c.snapshot();
        assert_eq!(s.frames_dropped, 3, "skipped_hidden is not a drop");
        assert_eq!((s.last_decode_us, s.decode_us_sum), (300, 1000));
    }

    #[test]
    fn real_skips_and_handover_are_drops() {
        let c = SinkCounters::default();
        c.skip(Skip::PoolFull);
        c.skip(Skip::GeneratedLate);
        c.skip(Skip::Settling);
        SinkCounters::add(&c.dropped_handover);
        let s = c.snapshot();
        assert_eq!(s.dropped_no_drawable, s.skips.real_drops());
        assert_eq!((s.dropped_no_drawable, s.dropped_superseded), (1, 1));
        assert_eq!(s.frames_dropped, 2);
    }
}
