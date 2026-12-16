//! Repeated-frame detection.
//!
//! The console streams at 60 fps even when the game renders 30: every picture then arrives
//! twice. The second one is encoded again, so it is close to the first but rarely the same
//! bytes, because the encoder keeps refining parts of the picture. A fixed "this much changed"
//! threshold cannot tell such a refinement from a small real movement. Scale can: a repeat
//! differs from its original far less than a new picture differs from the one before. So the
//! detector follows how much new pictures usually change (the motion level) and calls a frame
//! a repeat when it changed only a small share of that.
//!
//! The level starts at nothing and falls back to nothing while the picture stands still, so
//! for the first pictures of a movement repeats pass for new pictures: about ten at the
//! strength of refinement the tests use.
//!
//! Three things keep the level honest. A frame is also measured against how much the last new
//! picture changed: the level alone comes down too slowly when motion slows sharply, and
//! every other picture of a slow pan passed for a repeat for a third of a second. A few
//! frames right after the slowdown still do. A new picture only ever raises the level, which comes
//! down by decay alone: there, a repeat taken for a new picture pulled the level down towards
//! itself, and repeats that differ by more than the floor were then never recognised. And the
//! limit on what one picture counts for is taken from the floor at least, so the level can
//! rise again after it has decayed to nothing.
//!
//! The thresholds are in 8-bit luma levels. They have not been checked
//! against a stream from our own console yet.
//!
//! A cut is a different test from that level. The sampled luma is averaged down to a
//! 128×72 picture and split into 32 blocks. Each block is slid over the new picture, and the
//! pair is a cut when the median of those best matches is still poor. A pan finds its blocks
//! nearby, so a fast camera turn is motion. Nothing is blended across a cut.

/// Every `STEP`-th luma sample is looked at, in both directions: a sixteenth of the plane,
/// 130 000 samples of a 1080p picture. A quarter would also work; the mean over a sixteenth
/// is as steady, and an unoptimised build has to get through it within a frame too.
const STEP: usize = 4;

/// Below this mean difference a frame is a repeat whatever came before.
const IDENTICAL: f64 = 0.02;

/// A frame is a repeat when its mean difference is below this share of the motion level.
const REPEAT_SHARE: f64 = 0.25;

/// The motion level counts as at least this, so a nearly still picture does not flap.
const MIN_MOTION: f64 = 0.12;

/// Share of each new picture's difference that goes into the motion level.
const TRACKING: f64 = 0.3;

/// One picture counts for at most this multiple of the motion level: a cut or a flash is many
/// times larger than ordinary motion, and taken whole it would make the pictures after it look
/// like repeats.
const SPIKE: f64 = 2.5;

/// The motion level shrinks by this every frame, so it comes down after motion stops.
const DECAY: f64 = 0.93;

/// A sampled value counts as changed when it moved by more than this many levels.
const CHANGED: u8 = 6;

/// The picture a cut is judged on: a box average of the sampled luma, wide by tall.
const GRID_W: usize = 128;
const GRID_H: usize = 72;
/// Blocks the search slides, across then down. 16×18 of them fill the grid: 32 blocks.
const BLOCK_W: usize = 16;
const BLOCK_H: usize = 18;
/// How far a block may slide, in grid pixels, and the step between tries.
const SEARCH_X: i32 = 12;
const SEARCH_Y: i32 = 6;
const SEARCH_STEP: i32 = 2;
/// Median best-match error, in luma of 0 to 1, above which the pair is a cut. Measured on
/// 30 fps console capture: ordinary pairs stayed under 0.043 and cuts landed at 0.12 to 0.13.
const CUT_MEDIAN: f32 = 0.07;

/// A new picture that differs from the one before by this little is the same picture again as
/// far as the eye goes: an encoder still refining a still screen, a clock ticking in a corner.
/// A picture made in front of it would show no motion.
const STILL_MEAN: f64 = 0.3;
const STILL_SHARE: f64 = 0.0005;

/// What a frame is next to the last new picture.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Seen {
    /// The same picture sent again.
    pub repeat: bool,
    /// A new picture with nothing in common with the one before.
    pub cut: bool,
    /// A new picture that barely differs from the one before.
    pub still: bool,
}

/// How a frame differs from the last new picture over the sampled luma.
#[derive(Clone, Copy)]
struct Difference {
    /// Mean absolute difference, in 8-bit levels.
    mean: f64,
    /// Share of the samples that changed by more than [`CHANGED`] levels.
    changed: f64,
}

/// One plane of a picture with 8-bit samples: `height` rows of `stride` bytes. `width` is in
/// samples, each one byte in a luma plane.
pub struct Plane<'a> {
    pub bytes: &'a [u8],
    pub stride: usize,
    pub width: usize,
    pub height: usize,
}

impl Plane<'_> {
    /// Puts the sampled bytes into `out`, row by row. Leaves it empty when `bytes` is too
    /// short for the size given.
    fn sample(&self, out: &mut Vec<u8>) {
        out.clear();
        let fits = self.width > 0
            && self.width <= self.stride
            && self.height > 0
            && self.bytes.len() >= self.stride * (self.height - 1) + self.width;
        if !fits {
            return;
        }
        for y in (0..self.height).step_by(STEP) {
            let row = &self.bytes[y * self.stride..][..self.width];
            out.extend(row.iter().step_by(STEP));
        }
    }
}

/// How many samples the detector takes from a picture of `size`, across and down: every
/// [`STEP`]-th one, starting with the first.
pub fn sampled_size(size: (usize, usize)) -> (usize, usize) {
    (size.0.div_ceil(STEP), size.1.div_ceil(STEP))
}

/// Tells repeats from new pictures. Give it every frame of the stream, in order.
#[derive(Default)]
pub struct Detector {
    /// Sampled luma of the last new picture, and that picture's size.
    reference: Vec<u8>,
    size: (usize, usize),
    /// Sampled luma of the frame in hand.
    sampled: Vec<u8>,
    motion: f64,
    /// How much the last new picture differed from the one before it.
    last_new: f64,
    /// How the frame last looked at differed from the picture it was compared with.
    measured: Option<Difference>,
    /// [`GRID_W`]×[`GRID_H`] luma of the last new picture, each sample in 0..1. Empty until
    /// a picture has been kept.
    grid: Vec<f32>,
}

impl Detector {
    /// True when the frame with the luma plane `frame` repeats the last new picture. A new
    /// picture becomes the one later frames are compared with.
    pub fn is_repeat(&mut self, frame: &Plane) -> bool {
        self.look(frame).repeat
    }

    /// What the frame with the luma plane `frame` is next to the last new picture. A new
    /// picture becomes the one later frames are compared with.
    pub fn look(&mut self, frame: &Plane) -> Seen {
        frame.sample(&mut self.sampled);
        self.judge((frame.width, frame.height))
    }

    /// [`Detector::look`] for a frame whose luma cannot be read where it is (a GPU-only
    /// buffer): `fill` puts the samples a [`Plane`] of `size` would give into the vector it is
    /// handed, [`sampled_size`] of them, row by row, in 8-bit video range. Left empty, the
    /// frame counts as a new picture with nothing to compare it with.
    pub fn look_sampled(&mut self, size: (usize, usize), fill: impl FnOnce(&mut Vec<u8>)) -> Seen {
        self.sampled.clear();
        fill(&mut self.sampled);
        self.judge(size)
    }

    /// What the frame whose samples are in `self.sampled` is, for a picture of `size`.
    fn judge(&mut self, size: (usize, usize)) -> Seen {
        let difference = self.difference(size);
        self.measured = difference;
        let repeat = self.classify(difference.map(|d| d.mean));
        // A repeat keeps the last new picture, so its grid would be thrown away.
        let grid = (!repeat).then(|| coarse(&self.sampled, sampled_size(size))).flatten();
        let cut = difference.is_some() && grid.as_ref().is_some_and(|grid| shot_cut(&self.grid, grid));
        if !repeat {
            self.grid = grid.unwrap_or_default();
            std::mem::swap(&mut self.reference, &mut self.sampled);
            self.size = size;
        }
        let new = difference.filter(|_| !repeat);
        Seen {
            repeat,
            cut,
            still: new.is_some_and(|d| d.mean < STILL_MEAN && d.changed < STILL_SHARE),
        }
    }

    /// What [`Detector::look`] went by for the frame it was last given: the mean difference
    /// from the last new picture in 8-bit levels, and the share of the samples that changed.
    /// `None` when there was nothing to compare with. For a trace of its calls.
    pub fn measured(&self) -> Option<(f64, f64)> {
        self.measured.map(|d| (d.mean, d.changed))
    }

    /// Forgets the stream so far: the next frame is a new picture.
    pub fn reset(&mut self) {
        self.measured = None;
        self.reference.clear();
        self.grid.clear();
        self.motion = 0.0;
        self.last_new = 0.0;
    }

    /// `None` when there is nothing to compare with: the first frame, or a new size.
    fn difference(&self, size: (usize, usize)) -> Option<Difference> {
        if self.reference.is_empty() || self.size != size || self.sampled.len() != self.reference.len() {
            return None;
        }
        let (mut sum, mut changed) = (0u64, 0u64);
        for (now, then) in self.sampled.iter().zip(&self.reference) {
            let moved = now.abs_diff(*then);
            sum += u64::from(moved);
            changed += u64::from(moved > CHANGED);
        }
        let samples = self.reference.len() as f64;
        Some(Difference {
            mean: sum as f64 / samples,
            changed: changed as f64 / samples,
        })
    }

    fn classify(&mut self, difference: Option<f64>) -> bool {
        let Some(difference) = difference else {
            return false;
        };
        self.motion *= DECAY;
        // Measured against the last new picture too, so that motion slowing down sharply is
        // not taken for repeats while the level is still coming down.
        let usual = self.motion.min(self.last_new).max(MIN_MOTION);
        let repeat = difference <= IDENTICAL || difference < REPEAT_SHARE * usual;
        if !repeat {
            self.last_new = difference;
            let seen = difference.min(SPIKE * self.motion.max(MIN_MOTION));
            if seen > self.motion {
                self.motion += TRACKING * (seen - self.motion);
            }
        }
        repeat
    }
}

/// Box-averages `samples`, a packed luma image of `size`, down to the cut grid. `None` when
/// the buffer is not that image.
fn coarse(samples: &[u8], size: (usize, usize)) -> Option<Vec<f32>> {
    let (width, height) = size;
    if width == 0 || height == 0 || samples.len() != width * height {
        return None;
    }
    let mut grid = vec![0.0; GRID_W * GRID_H];
    for y in 0..GRID_H {
        let y0 = y * height / GRID_H;
        let y1 = (y0 + 1).max((y + 1) * height / GRID_H);
        for x in 0..GRID_W {
            let x0 = x * width / GRID_W;
            let x1 = (x0 + 1).max((x + 1) * width / GRID_W);
            let mut sum = 0u64;
            let mut count = 0u64;
            for row in y0..y1 {
                for sample in &samples[row * width + x0..row * width + x1] {
                    sum += u64::from(*sample);
                    count += 1;
                }
            }
            grid[y * GRID_W + x] = sum as f32 / count as f32 / 255.0;
        }
    }
    Some(grid)
}

/// True when sliding each block of `previous` over `current` still leaves a poor median
/// match. Both are the cut grid.
fn shot_cut(previous: &[f32], current: &[f32]) -> bool {
    if previous.len() != GRID_W * GRID_H || current.len() != previous.len() {
        return false;
    }
    let mut errors = [0.0f32; (GRID_W / BLOCK_W) * (GRID_H / BLOCK_H)];
    let mut block = 0;
    for by in (0..GRID_H).step_by(BLOCK_H) {
        for bx in (0..GRID_W).step_by(BLOCK_W) {
            let mut best = f32::MAX;
            let mut dy = -SEARCH_Y;
            while dy <= SEARCH_Y {
                let mut dx = -SEARCH_X;
                while dx <= SEARCH_X {
                    let fits = bx as i32 + dx >= 0
                        && by as i32 + dy >= 0
                        && bx as i32 + dx + BLOCK_W as i32 <= GRID_W as i32
                        && by as i32 + dy + BLOCK_H as i32 <= GRID_H as i32;
                    if fits {
                        let mut sad = 0.0f32;
                        for ky in 0..BLOCK_H {
                            let row_a = (by + ky) * GRID_W + bx;
                            let row_b = ((by as i32 + dy) as usize + ky) * GRID_W + (bx as i32 + dx) as usize;
                            for kx in 0..BLOCK_W {
                                sad += (previous[row_a + kx] - current[row_b + kx]).abs();
                            }
                        }
                        best = best.min(sad / (BLOCK_W * BLOCK_H) as f32);
                    }
                    dx += SEARCH_STEP;
                }
                dy += SEARCH_STEP;
            }
            errors[block] = best;
            block += 1;
        }
    }
    errors.sort_by(|left, right| left.partial_cmp(right).unwrap_or(std::cmp::Ordering::Equal));
    let middle = errors.len() / 2;
    0.5 * (errors[middle - 1] + errors[middle]) > CUT_MEDIAN
}

#[cfg(test)]
mod tests {
    use super::{Detector, Plane, Seen};

    const W: usize = 64;
    const H: usize = 36;
    /// Rows are wider than the picture, as decoded planes are.
    const STRIDE: usize = 80;

    /// A smooth pattern `shift` pixels along, so it can move by a fraction of a pixel.
    fn pan(shift: f64) -> Vec<u8> {
        let mut bytes = vec![0u8; STRIDE * H];
        for y in 0..H {
            for x in 0..W {
                let wave = ((x as f64 - shift) / 5.0).sin() * ((y as f64) / 7.0).cos();
                bytes[y * STRIDE + x] = (128.0 + 100.0 * wave) as u8;
            }
        }
        bytes
    }

    /// [`pan`] with `refine` added to every third sample, the way an encoder touches up a
    /// picture it sends again.
    fn picture(shift: usize, refine: u8) -> Vec<u8> {
        let mut bytes = pan(shift as f64);
        for (index, byte) in bytes.iter_mut().enumerate() {
            if index % 3 == 0 {
                *byte += refine;
            }
        }
        bytes
    }

    fn repeat(detector: &mut Detector, bytes: &[u8]) -> bool {
        detector.is_repeat(&Plane {
            bytes,
            stride: STRIDE,
            width: W,
            height: H,
        })
    }

    #[test]
    fn a_30_fps_game_in_a_60_fps_stream_is_new_repeat_new_repeat() {
        let mut detector = Detector::default();
        // The motion level has to rise first; until then refined copies pass for new pictures.
        for step in 0..12 {
            assert!(!repeat(&mut detector, &picture(step * 3, 0)), "picture {step}");
            repeat(&mut detector, &picture(step * 3, 2));
        }
        for step in 12..40 {
            assert!(!repeat(&mut detector, &picture(step * 3, 0)), "picture {step}");
            assert!(repeat(&mut detector, &picture(step * 3, 2)), "its refined copy");
        }
    }

    #[test]
    fn every_frame_of_a_60_fps_game_is_new() {
        let mut detector = Detector::default();
        for step in 0..40 {
            assert!(!repeat(&mut detector, &picture(step * 2, (step % 3) as u8)), "{step}");
        }
    }

    #[test]
    fn a_pan_that_slows_sharply_is_taken_for_repeats_only_for_a_few_frames() {
        for slow in [2.0, 1.0, 0.5, 0.25] {
            let mut detector = Detector::default();
            let mut at = 0.0;
            for _ in 0..60 {
                at += 6.0;
                assert!(!repeat(&mut detector, &pan(at)));
            }
            // The reference stays where it was while frames pass for repeats, so the first
            // slow frames add up until they have moved far enough to be a new picture.
            let slowed: Vec<bool> = (0..60)
                .map(|_| {
                    at += slow;
                    repeat(&mut detector, &pan(at))
                })
                .collect();
            assert!(!slowed[12..].contains(&true), "repeats after slowing to {slow}: {slowed:?}");
        }
    }

    #[test]
    fn a_still_picture_repeats_until_it_moves() {
        let mut detector = Detector::default();
        assert!(!repeat(&mut detector, &picture(0, 0)), "the first frame has no original");
        for _ in 0..30 {
            assert!(repeat(&mut detector, &picture(0, 0)));
        }
        assert!(!repeat(&mut detector, &picture(4, 0)));
    }

    #[test]
    fn ordinary_motion_after_a_cut_is_not_taken_for_repeats() {
        let mut detector = Detector::default();
        for step in 0..10 {
            assert!(!repeat(&mut detector, &picture(step * 2, 0)));
        }
        let cut: Vec<u8> = picture(0, 0).iter().map(|v| 255 - v).collect();
        assert!(!repeat(&mut detector, &cut));
        assert!(!repeat(&mut detector, &picture(20, 0)), "the cut back");
        for step in 11..20 {
            assert!(!repeat(&mut detector, &picture(step * 2, 0)), "{step}");
        }
    }

    fn look(detector: &mut Detector, bytes: &[u8]) -> Seen {
        detector.look(&Plane {
            bytes,
            stride: STRIDE,
            width: W,
            height: H,
        })
    }

    #[test]
    fn a_cut_is_told_from_motion() {
        let mut detector = Detector::default();
        assert_eq!(look(&mut detector, &pan(0.0)), Seen::default(), "nothing to compare with");
        for step in 1..10 {
            assert_eq!(look(&mut detector, &pan(f64::from(step))), Seen::default());
        }
        let cut: Vec<u8> = pan(10.0).iter().map(|v| 255 - v).collect();
        assert!(look(&mut detector, &cut).cut);
        assert_eq!(look(&mut detector, &pan(11.0)), Seen { cut: true, ..Seen::default() });
        assert_eq!(look(&mut detector, &pan(12.0)), Seen::default(), "motion again");
    }

    /// A shift large enough that the mean luma test calls it a cut. The blocks still find the
    /// picture, so it is motion. A second picture built differently does not match.
    #[test]
    fn a_fast_pan_is_motion_and_a_different_picture_is_a_cut() {
        fn mix(x: usize, y: usize) -> u8 {
            let n = x.wrapping_mul(374761393) ^ y.wrapping_mul(668265263);
            (n >> 16) as u8
        }
        fn field(shift: usize, turned: bool) -> Vec<u8> {
            let mut bytes = vec![0u8; STRIDE * H];
            for y in 0..H {
                for x in 0..W {
                    let sx = x + shift;
                    bytes[y * STRIDE + x] = if turned { mix(y, sx) } else { mix(sx, y) };
                }
            }
            bytes
        }
        let mut detector = Detector::default();
        assert!(!look(&mut detector, &field(0, false)).cut, "nothing to compare with");
        let shifted = look(&mut detector, &field(4, false));
        assert!(!shifted.repeat && !shifted.cut, "a pan of four pixels: {shifted:?}");
        assert!(look(&mut detector, &field(4, true)).cut, "a different picture");
    }

    /// At 1080p the samples are averaged down to the grid, unlike the small pictures above. A
    /// picture of no repeating pattern, `(dx, dy)` pixels along. `scene` picks a different one.
    fn landscape(dx: f64, dy: f64, scene: f64) -> Vec<u8> {
        const W: usize = 1920;
        const H: usize = 1080;
        const STRIDE: usize = 1984;
        let mut bytes = vec![0u8; STRIDE * H];
        for y in 0..H {
            for x in 0..W {
                let (u, v) = (x as f64 + dx, y as f64 + dy);
                let luma = 128.0
                    + 45.0 * (u / (90.0 + 20.0 * scene) + 0.6 * (v / 70.0).sin()).sin()
                    + 35.0 * (v / 55.0 + u / (140.0 - 30.0 * scene) + scene).sin()
                    + 20.0 * (u / 37.0 - v / 61.0 + 2.0 * scene).sin();
                bytes[y * STRIDE + x] = luma.clamp(0.0, 255.0) as u8;
            }
        }
        bytes
    }

    fn look_1080(detector: &mut Detector, bytes: &[u8]) -> Seen {
        detector.look(&Plane {
            bytes,
            stride: 1984,
            width: 1920,
            height: 1080,
        })
    }

    #[test]
    fn at_1080p_pans_within_reach_are_motion_and_the_rest_are_cuts() {
        let from = landscape(0.0, 0.0, 0.0);
        let judge = |next: &[u8]| {
            let mut detector = Detector::default();
            look_1080(&mut detector, &from);
            look_1080(&mut detector, next)
        };
        // Off the search lattice in both directions: 37 by 11 pixels is 2.5 by 0.7 grid pixels.
        let seen = judge(&landscape(37.0, 11.0, 0.0));
        assert!(!seen.repeat && !seen.cut, "an off-lattice pan: {seen:?}");
        // 150 pixels is ten grid pixels, inside the twelve a block may slide.
        let seen = judge(&landscape(150.0, 0.0, 0.0));
        assert!(!seen.repeat && !seen.cut, "a fast pan: {seen:?}");
        // 300 pixels is twenty grid pixels, beyond the reach of a block.
        assert!(judge(&landscape(300.0, 0.0, 0.0)).cut, "a pan past the search");
        assert!(judge(&landscape(0.0, 0.0, 1.0)).cut, "a different scene");
    }

    #[test]
    fn a_screen_that_only_flickers_faintly_is_still() {
        let mut detector = Detector::default();
        assert_eq!(look(&mut detector, &pan(0.0)), Seen::default());
        // One sample in eight two levels up, then back: an encoder refining a menu.
        let mut touched = pan(0.0);
        touched.iter_mut().step_by(32).for_each(|byte| *byte += 2);
        for round in 0..10 {
            let frame = if round % 2 == 0 { &touched } else { &pan(0.0) };
            assert_eq!(look(&mut detector, frame), Seen { still: true, ..Seen::default() });
        }
        assert_eq!(look(&mut detector, &pan(1.0)), Seen::default(), "it moves");
    }

    #[test]
    fn a_new_size_or_a_reset_starts_over() {
        let mut detector = Detector::default();
        let bytes = picture(0, 0);
        assert!(!repeat(&mut detector, &bytes));
        let smaller = Plane {
            bytes: &bytes,
            stride: STRIDE,
            width: W / 2,
            height: H,
        };
        assert!(!detector.is_repeat(&smaller));
        assert!(detector.is_repeat(&smaller));
        detector.reset();
        assert!(!detector.is_repeat(&smaller));
    }

    /// A GPU hands over the samples instead of the plane (Android): the verdicts are the same.
    #[test]
    fn samples_handed_over_are_judged_like_the_plane_they_came_from() {
        let (mut by_plane, mut by_samples) = (Detector::default(), Detector::default());
        assert_eq!(super::sampled_size((W, H)), (16, 9));
        assert_eq!(super::sampled_size((1920, 1080)), (480, 270));
        assert_eq!(super::sampled_size((1921, 1081)), (481, 271));
        let mut repeats = 0;
        for step in 0..40 {
            for refine in [0, 2] {
                let bytes = picture(step * 3, refine);
                let expected = look(&mut by_plane, &bytes);
                let seen = by_samples.look_sampled((W, H), |out| {
                    for y in (0..H).step_by(4) {
                        out.extend(bytes[y * STRIDE..][..W].iter().step_by(4));
                    }
                });
                assert_eq!(seen, expected, "picture {step}, refined by {refine}");
                repeats += u32::from(seen.repeat);
            }
        }
        assert!(repeats > 20, "{repeats} repeats");
        // Nothing handed over: a new picture, and the next one has nothing to be compared with.
        assert_eq!(by_samples.look_sampled((W, H), |_| {}), Seen::default());
        assert!(by_samples.measured().is_none());
    }

    #[test]
    fn a_plane_shorter_than_its_size_is_never_a_repeat() {
        let mut detector = Detector::default();
        let short = Plane {
            bytes: &[0; 10],
            stride: STRIDE,
            width: W,
            height: H,
        };
        assert!(!detector.is_repeat(&short));
        assert!(!detector.is_repeat(&short));
    }
}
