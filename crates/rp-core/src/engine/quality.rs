//! The picture sizes a session can ask for, and the bitrates that go with each: the one table
//! the session start, a picture change, the fallback above 1080p and the loss step-down all read.

use std::fmt;
use std::str::FromStr;

/// A stream height. The width follows at 16:9.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Height {
    P360,
    P540,
    P720,
    P1080,
    P1440,
    P2160,
}

/// 1080p bitrate for [`crate::SessionConfig::high_quality`]: Couchjet's "Sharpest" target
/// (docs/roadmap.md). A PS5 sends about half of what is asked. Live on a PS5 Pro (2026-11-26,
/// game camera turning, three 30 s runs each): 35 Mbps asked gave 18-21 received, 50 gave
/// 19-28, with no loss, decode errors or stalls.
const HIGH_QUALITY_1080_KBPS: u32 = 50_000;

/// One row of the table.
struct Row {
    rows: u32,
    /// Asked when the config leaves the bitrate open. 1080p asks 30 Mbps, twice its console
    /// preset, as a PS5 sends about half of what is asked.
    start_kbps: u32,
    /// The console's own preset for the size: where a loss step-down lands. `None`: not a
    /// rung. Below 540p the picture is not worth keeping a game on, and the sizes above 1080p
    /// step to 1080p.
    rung_kbps: Option<u32>,
}

impl Height {
    /// Smallest first.
    pub const ALL: [Height; 6] = [Height::P360, Height::P540, Height::P720, Height::P1080, Height::P1440, Height::P2160];

    const fn row(self) -> Row {
        match self {
            Height::P360 => Row { rows: 360, start_kbps: 2_000, rung_kbps: None },
            Height::P540 => Row { rows: 540, start_kbps: 6_000, rung_kbps: Some(6_000) },
            Height::P720 => Row { rows: 720, start_kbps: 10_000, rung_kbps: Some(10_000) },
            Height::P1080 => Row { rows: 1080, start_kbps: 30_000, rung_kbps: Some(15_000) },
            Height::P1440 => Row { rows: 1440, start_kbps: 30_000, rung_kbps: None },
            Height::P2160 => Row { rows: 2160, start_kbps: 30_000, rung_kbps: None },
        }
    }

    pub const fn rows(self) -> u32 {
        self.row().rows
    }

    pub const fn width(self) -> u32 {
        self.rows() * 16 / 9
    }

    /// Where a stream of this size goes when the console refuses it or connects and sends no
    /// picture: above 1080p a console may do either (a PS5 Pro does both, live runs 2026-11-26
    /// and 2026-11-27), so such a stream gets a no-video deadline, says `Streaming` only with
    /// its first frame, and restarts at 1080p. `None`: the size is not in doubt.
    pub(crate) fn fallback(self) -> Option<Height> {
        (self > Height::P1080).then_some(Height::P1080)
    }

    /// The bitrate asked when the config leaves it open.
    pub(crate) fn start_kbps(self, high_quality: bool) -> u32 {
        match self {
            Height::P1080 if high_quality => HIGH_QUALITY_1080_KBPS,
            h => h.row().start_kbps,
        }
    }

    /// The loss step-down's rungs, largest first, with their bitrates.
    pub(crate) fn ladder() -> impl Iterator<Item = (Height, u32)> {
        Height::ALL.into_iter().rev().filter_map(|h| h.row().rung_kbps.map(|k| (h, k)))
    }
}

impl fmt::Display for Height {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}p", self.rows())
    }
}

/// A height that is not in [`Height::ALL`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BadHeight(pub u32);

impl fmt::Display for BadHeight {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "no {}p stream: use 360|540|720|1080|1440|2160", self.0)
    }
}

impl std::error::Error for BadHeight {}

impl TryFrom<u32> for Height {
    type Error = BadHeight;

    fn try_from(rows: u32) -> Result<Self, BadHeight> {
        Height::ALL.into_iter().find(|h| h.rows() == rows).ok_or(BadHeight(rows))
    }
}

/// Plain rows: `"1080"`.
impl FromStr for Height {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, String> {
        let rows = s.parse::<u32>().map_err(|_| format!("{s}: use 360|540|720|1080|1440|2160"))?;
        Height::try_from(rows).map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn widths_are_16_by_9() {
        let w: Vec<_> = Height::ALL.iter().map(|h| (h.width(), h.rows())).collect();
        assert_eq!(w, [(640, 360), (960, 540), (1280, 720), (1920, 1080), (2560, 1440), (3840, 2160)]);
    }

    #[test]
    fn only_the_listed_heights_parse() {
        assert_eq!("1440".parse(), Ok(Height::P1440));
        assert_eq!(Height::try_from(900), Err(BadHeight(900)));
        assert!("1080p".parse::<Height>().is_err());
    }

    #[test]
    fn the_ladder_runs_1080_to_540_on_console_presets() {
        let l: Vec<_> = Height::ladder().collect();
        assert_eq!(l, [(Height::P1080, 15_000), (Height::P720, 10_000), (Height::P540, 6_000)]);
    }

    #[test]
    fn a_rung_never_asks_more_than_the_start_of_its_size() {
        for (h, k) in Height::ladder() {
            assert!(k <= h.start_kbps(false), "{h}");
        }
    }
}
