//! Why a decoded frame that reached the presenter was not drawn: the [`Skip`] reasons, their
//! atomic counters and the snapshot of them in [`crate::SinkStats::skips`]. Pure counting; no
//! clock, lock or GPU object. The Apple presenter bumps one reason at each place it gives a
//! frame up for want of a drawable.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// Why a frame was not drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Skip {
    /// Every drawable was in flight and the frame's wait ran out.
    PoolFull,
    /// A frame made by frame generation was given up: it missed its slot or could not be drawn.
    /// No stream frame was lost, so this is not part of [`SkipCounts::real_drops`].
    GeneratedLate,
    /// The layer was marked slow or refused earlier and is not asked again yet.
    LayerStuck,
    /// `nextDrawable` returned nothing.
    LayerRefused,
    /// The presenter lock stayed busy for the whole try.
    PresenterBusy,
    /// No render pipeline (or no presenter) yet.
    NoPipeline,
    /// The drawable was handed out before the layer was reconfigured.
    StaleDrawable,
    /// A plane of the frame could not become a texture.
    Texture,
    /// No command buffer or render encoder.
    Commands,
    /// Replaced by a newer frame while the window settled (after it was shown again, or a new
    /// stream began) and before any frame reached the glass. Not a drop: the window was not
    /// showing frames yet. Not part of [`SkipCounts::real_drops`], nor of
    /// [`SkipCounts::log_fields`].
    Settling,
}

impl Skip {
    /// Every reason, in the order of [`SkipCounts::iter`].
    pub const ALL: [Skip; 10] = [
        Skip::PoolFull,
        Skip::GeneratedLate,
        Skip::LayerStuck,
        Skip::LayerRefused,
        Skip::PresenterBusy,
        Skip::NoPipeline,
        Skip::StaleDrawable,
        Skip::Texture,
        Skip::Commands,
        Skip::Settling,
    ];

    /// A stable snake_case name, for log lines.
    pub fn name(self) -> &'static str {
        match self {
            Skip::PoolFull => "pool_full",
            Skip::GeneratedLate => "generated_late",
            Skip::LayerStuck => "layer_stuck",
            Skip::LayerRefused => "layer_refused",
            Skip::PresenterBusy => "presenter_busy",
            Skip::NoPipeline => "no_pipeline",
            Skip::StaleDrawable => "stale_drawable",
            Skip::Texture => "texture",
            Skip::Commands => "commands",
            Skip::Settling => "settling",
        }
    }

    /// The reason loses a frame of the stream: not a generated frame, and not one replaced
    /// before the window showed frames.
    pub fn is_real_drop(self) -> bool {
        !matches!(self, Skip::GeneratedLate | Skip::Settling)
    }
}

/// Per-reason counts at one moment, as reported in [`crate::SinkStats::skips`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SkipCounts([u64; Skip::ALL.len()]);

impl SkipCounts {
    pub fn get(&self, reason: Skip) -> u64 {
        self.0[reason as usize]
    }

    /// Frames of the stream lost to a drawable shortage: every reason but
    /// [`Skip::GeneratedLate`]. This is `SinkStats::dropped_no_drawable` on Apple.
    pub fn real_drops(&self) -> u64 {
        self.iter()
            .filter(|(r, _)| r.is_real_drop())
            .map(|(_, n)| n)
            .sum()
    }

    /// `(reason, count)` for every reason.
    pub fn iter(&self) -> impl Iterator<Item = (Skip, u64)> + '_ {
        Skip::ALL.into_iter().map(|r| (r, self.get(r)))
    }

    /// Counts accumulated since `earlier`.
    pub fn since(&self, earlier: &SkipCounts) -> SkipCounts {
        let mut out = *self;
        for (n, before) in out.0.iter_mut().zip(earlier.0) {
            *n = n.saturating_sub(before);
        }
        out
    }

    /// `skip_<name>=<count>` for every reason but [`Skip::Settling`], space separated. Settling
    /// came later and log lines print it at their end, so the existing fields keep their
    /// places.
    pub fn log_fields(&self) -> String {
        self.iter()
            .filter(|&(r, _)| r != Skip::Settling)
            .map(|(r, n)| format!("skip_{}={n}", r.name()))
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// The live counters behind [`SkipCounts`].
#[derive(Debug, Default)]
pub struct SkipCounters([AtomicU64; Skip::ALL.len()]);

impl SkipCounters {
    pub fn add(&self, reason: Skip) {
        self.0[reason as usize].fetch_add(1, Relaxed);
    }

    pub fn snapshot(&self) -> SkipCounts {
        let mut out = SkipCounts::default();
        for (n, live) in out.0.iter_mut().zip(&self.0) {
            *n = live.load(Relaxed);
        }
        out
    }

    /// [`SkipCounts::real_drops`] of the live counters.
    pub fn real_drops(&self) -> u64 {
        self.snapshot().real_drops()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn real_drops_sum_every_reason_but_generated_late_and_settling() {
        let c = SkipCounters::default();
        for (i, r) in Skip::ALL.into_iter().enumerate() {
            for _ in 0..=i {
                c.add(r);
            }
        }
        let s = c.snapshot();
        let total: u64 = s.iter().map(|(_, n)| n).sum();
        assert_eq!(s.get(Skip::GeneratedLate), 2);
        assert_eq!(s.get(Skip::Settling), 10);
        assert_eq!(s.real_drops(), total - 2 - 10);
        assert_eq!(c.real_drops(), s.real_drops());
    }

    #[test]
    fn generated_frames_alone_are_no_drop() {
        let c = SkipCounters::default();
        c.add(Skip::GeneratedLate);
        c.add(Skip::GeneratedLate);
        assert_eq!(c.snapshot().get(Skip::GeneratedLate), 2);
        assert_eq!(c.real_drops(), 0);
    }

    #[test]
    fn all_lists_each_reason_at_its_own_index() {
        for (i, r) in Skip::ALL.into_iter().enumerate() {
            assert_eq!(r as usize, i);
        }
    }

    #[test]
    fn since_subtracts_per_reason() {
        let c = SkipCounters::default();
        c.add(Skip::PoolFull);
        let before = c.snapshot();
        c.add(Skip::PoolFull);
        c.add(Skip::Texture);
        let d = c.snapshot().since(&before);
        assert_eq!(
            (d.get(Skip::PoolFull), d.get(Skip::Texture), d.real_drops()),
            (1, 1, 2)
        );
    }

    #[test]
    fn log_fields_name_every_reason_but_settling_in_their_old_order() {
        let line = SkipCounts::default().log_fields();
        assert_eq!(line.split(' ').count(), Skip::ALL.len() - 1);
        assert!(
            line.starts_with("skip_pool_full=0 skip_generated_late=0 "),
            "{line}"
        );
        assert!(line.ends_with(" skip_commands=0"), "{line}");
    }
}
