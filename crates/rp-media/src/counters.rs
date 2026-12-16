//! The live counters behind [`SinkStats`], one set for every back end. The decode, output and
//! present threads bump them; [`SinkCounters::snapshot`] reads them into a [`SinkStats`], and is
//! the one place the drop total is summed. A back end leaves at 0 what it has no source for.

use std::sync::atomic::Ordering::Relaxed;
use std::sync::atomic::AtomicU64;

use crate::SinkStats;
#[cfg(any(target_vendor = "apple", test))]
use crate::skip::Skip;
use crate::skip::SkipCounters;

/// The event counters, each a [`SinkStats`] count of the same name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Count {
    Submitted,
    Decoded,
    Presented,
    DroppedWaitingIdr,
    DroppedByDecoder,
    /// Bumped directly where a back end has no reasons, and by [`SinkCounters::skip`] for a
    /// reason that loses a stream frame.
    DroppedNoDrawable,
    DroppedSuperseded,
    /// Decoded frames frame generation forgets when it hands presenting back (a frame or two
    /// each time). Reported as superseded, but kept apart from `dropped_superseded` because
    /// the picture-filter governor reads that one: these are the cost of switching, not a
    /// sign that the GPU is behind.
    DroppedHandover,
    FramegenUncounted,
    FramegenLeftOut,
    ReplacedHeld,
    SkippedHidden,
    DecodeErrors,
    FrameCopies,
    SoftwareDecodeSamples,
    GpuCopies,
    Sessions,
    InputBuffers,
    OnGlass,
    GlassUnreported,
    Generated,
    DisplayTicks,
}

impl Count {
    /// `DisplayTicks` stays the last variant.
    const N: usize = Count::DisplayTicks as usize + 1;
}

/// A time with a last value and a sum over its frames.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Timing {
    /// The caller inside `submit`.
    Submit,
    /// `submit` entered → decoded.
    Decode,
    /// Decoded → presented.
    Present,
    /// `arrival` → presented (headless: → decoded).
    Total,
    /// Decoded → on glass.
    Glass,
}

/// A running maximum.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Peak {
    Submit,
    DrawableWait,
    ClaimToShown,
}

/// A current value, overwritten each time.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Level {
    /// Size of the last decoded frame.
    Width,
    Height,
    /// FourCC of the last decoded frame.
    PixelFormat,
    /// Generated frames are held back for being made too slowly: 1, else 0.
    FramegenBehind,
}

#[derive(Default)]
pub(crate) struct SinkCounters {
    counts: [AtomicU64; Count::N],
    /// Last value and sum, by [`Timing`].
    timings: [(AtomicU64, AtomicU64); 5],
    peaks: [AtomicU64; 3],
    /// Frames not drawn, by reason. Only the Apple presenter has reasons.
    skips: SkipCounters,
    levels: [AtomicU64; 4],
}

impl SinkCounters {
    pub fn add(&self, count: Count) {
        self.add_n(count, 1);
    }

    pub fn add_n(&self, count: Count, n: u64) {
        self.counts[count as usize].fetch_add(n, Relaxed);
    }

    pub fn get(&self, count: Count) -> u64 {
        self.counts[count as usize].load(Relaxed)
    }

    /// Stores `us` as the last value and adds it to the sum.
    pub fn record(&self, timing: Timing, us: u64) {
        let (last, sum) = &self.timings[timing as usize];
        last.store(us, Relaxed);
        sum.fetch_add(us, Relaxed);
    }

    pub fn peak(&self, peak: Peak, us: u64) {
        self.peaks[peak as usize].fetch_max(us, Relaxed);
    }

    /// Counts a frame not drawn for `reason`; one that loses a stream frame is also a
    /// `dropped_no_drawable`. Only the Apple presenter has reasons.
    #[cfg(any(target_vendor = "apple", test))]
    pub fn skip(&self, reason: Skip) {
        self.skips.add(reason);
        if reason.is_real_drop() {
            self.add(Count::DroppedNoDrawable);
        }
    }

    pub fn set(&self, level: Level, value: u64) {
        self.levels[level as usize].store(value, Relaxed);
    }

    /// The counters now. The fields with no counter here (the claim-to-shown percentiles and
    /// the layer probe counts) are 0; a back end that has them fills them in.
    pub fn snapshot(&self) -> SinkStats {
        let g = |c: Count| self.get(c);
        let last = |t: Timing| self.timings[t as usize].0.load(Relaxed);
        let sum = |t: Timing| self.timings[t as usize].1.load(Relaxed);
        let peak = |p: Peak| self.peaks[p as usize].load(Relaxed);
        let level = |l: Level| self.levels[l as usize].load(Relaxed);
        let dropped_waiting_idr = g(Count::DroppedWaitingIdr);
        let dropped_by_decoder = g(Count::DroppedByDecoder);
        let dropped_no_drawable = g(Count::DroppedNoDrawable);
        let dropped_handover = g(Count::DroppedHandover);
        let dropped_superseded = g(Count::DroppedSuperseded) + dropped_handover;
        SinkStats {
            frames_submitted: g(Count::Submitted),
            frames_decoded: g(Count::Decoded),
            frames_presented: g(Count::Presented),
            frames_dropped: dropped_waiting_idr
                + dropped_by_decoder
                + dropped_no_drawable
                + dropped_superseded,
            dropped_waiting_idr,
            dropped_by_decoder,
            dropped_no_drawable,
            dropped_superseded,
            dropped_handover,
            framegen_uncounted: g(Count::FramegenUncounted),
            framegen_left_out: g(Count::FramegenLeftOut),
            replaced_held: g(Count::ReplacedHeld),
            skipped_hidden: g(Count::SkippedHidden),
            decode_errors: g(Count::DecodeErrors),
            frame_copies: g(Count::FrameCopies),
            software_decode_samples: g(Count::SoftwareDecodeSamples),
            gpu_copies: g(Count::GpuCopies),
            sessions_created: g(Count::Sessions),
            input_buffers: g(Count::InputBuffers),
            last_submit_us: last(Timing::Submit),
            submit_us_sum: sum(Timing::Submit),
            max_submit_us: peak(Peak::Submit),
            last_decode_us: last(Timing::Decode),
            decode_us_sum: sum(Timing::Decode),
            last_present_us: last(Timing::Present),
            present_us_sum: sum(Timing::Present),
            last_total_us: last(Timing::Total),
            total_us_sum: sum(Timing::Total),
            frames_on_glass: g(Count::OnGlass),
            frames_glass_unreported: g(Count::GlassUnreported),
            last_glass_us: last(Timing::Glass),
            glass_us_sum: sum(Timing::Glass),
            max_drawable_wait_us: peak(Peak::DrawableWait),
            skips: self.skips.snapshot(),
            max_claim_to_shown_us: peak(Peak::ClaimToShown),
            claim_shown_p10_us: 0,
            claim_shown_p50_us: 0,
            claim_shown_p90_us: 0,
            layer_probes: 0,
            layer_recoveries: 0,
            frames_generated: g(Count::Generated),
            framegen_behind: level(Level::FramegenBehind) != 0,
            display_ticks: g(Count::DisplayTicks),
            width: level(Level::Width) as u32,
            height: level(Level::Height) as u32,
            pixel_format: level(Level::PixelFormat) as u32,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_sums_drops() {
        let c = SinkCounters::default();
        c.add(Count::DroppedWaitingIdr);
        c.add_n(Count::DroppedSuperseded, 2);
        c.add(Count::SkippedHidden);
        c.record(Timing::Decode, 700);
        c.record(Timing::Decode, 300);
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
        c.add(Count::DroppedHandover);
        let s = c.snapshot();
        assert_eq!(s.dropped_no_drawable, s.skips.real_drops());
        assert_eq!((s.dropped_no_drawable, s.dropped_superseded), (1, 1));
        assert_eq!(s.frames_dropped, 2);
    }
}
