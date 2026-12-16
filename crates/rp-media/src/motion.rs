//! The arithmetic behind the Android frame generator (`android::framegen`), which makes the
//! picture halfway between two decoded ones on the GPU.
//!
//! The work itself is done by the shaders in `android/shaders`. What is here is everything about
//! them that does not need a GPU: the sizes of the textures, how a motion vector is stored in a
//! byte, the constants the shaders are compiled with ([`glsl_defines`]), and a plain CPU version
//! of each step. The CPU versions are the reference the shaders were written from and are what
//! the tests exercise; nothing calls them while streaming.
//!
//! The steps, for an earlier picture E and a later one L:
//!
//! 1. Luma at a quarter of the picture's size, then halved twice: three levels ([`sizes`]).
//! 2. Block matching from the coarsest level to the finest, one vector for every [`BLOCK`]
//!    pixels of a level, in both directions: where each block of E is found in L (forward) and
//!    where each block of L is found in E (backward). The coarsest level searches every shift up
//!    to [`COARSE_RADIUS`] ([`search`]); each finer one starts from the level above and looks one
//!    pixel around it ([`search`] again, then [`refine`] at the finest).
//! 3. A 3x3 median over the vectors ([`median9`]), which removes single wrong ones.
//! 4. At full size, E is fetched half a vector back along the forward motion and L half a
//!    vector back along the backward motion, and the two are averaged. Where the two directions
//!    disagree, or the two fetched colours do, something was covered or uncovered and no motion
//!    describes it; where the picture did not change there is nothing to move. Both get the
//!    later picture as it is ([`keep`]).

/// The finest luma level is the picture divided by this.
pub const DOWN: u32 = 4;
/// Luma levels: the finest, and two more, each half the one before.
pub const LEVELS: usize = 3;
/// One vector for every `BLOCK` x `BLOCK` pixels of a level.
pub const BLOCK: u32 = 4;
/// A block is compared at `TAPS` x `TAPS` points, two pixels apart, each the mean of the four
/// pixels around it: 8x8 pixels of the level, twice the block, so neighbours overlap.
#[cfg(test)]
pub const TAPS: usize = 4;
/// The coarsest level tries every shift up to this many of its pixels each way: 48 pixels of a
/// 1080p picture, between two pictures of a game at 30.
pub const COARSE_RADIUS: i32 = 3;
/// What a shift costs per pixel away from where the search started, in luma (0 to 1): half an
/// 8-bit level. Keeps the vectors of a featureless area from wandering.
pub const PENALTY: f32 = 0.002;
/// A block whose cost is below this was found exactly, and is not placed between pixels.
pub const EXACT: f32 = 0.002;
/// A vector component `v`, in pixels of its level, is stored as the byte `v * FLOW_SCALE +
/// FLOW_ZERO`: quarter pixels, up to 31 either way.
pub const FLOW_SCALE: f32 = 4.0;
pub const FLOW_ZERO: f32 = 128.0;
/// Quarter-size luma that changed by less than `STILL_LO` between the two pictures stands
/// still and is shown as it is in the later one; from `STILL_HI` it is moved.
pub const STILL_LO: f32 = 1.0 / 255.0;
pub const STILL_HI: f32 = 3.0 / 255.0;
/// The forward and backward vectors of a point should be opposite. Their sum, in pixels of the
/// finest level: up to `APART_LO` they agree, from `APART_HI` they do not.
pub const APART_LO: f32 = 1.0;
pub const APART_HI: f32 = 3.0;
/// The two colours fetched for a point should be alike. Their luma difference: up to
/// `UNLIKE_LO` they are, from `UNLIKE_HI` they are not.
pub const UNLIKE_LO: f32 = 0.08;
pub const UNLIKE_HI: f32 = 0.25;

/// The exchanges that leave the median of nine values in place 4: each pair is put in order,
/// smaller first. `android/shaders/median.frag` does the same exchanges, in this order.
#[cfg(test)]
pub const MEDIAN_NETWORK: [(usize, usize); 20] = [
    (0, 3), (1, 4), (2, 5), (0, 1), (0, 2), (4, 5), (3, 5),
    (1, 2), (3, 4), (1, 3), (1, 6), (4, 6), (2, 6),
    (2, 3), (4, 7), (2, 4), (3, 7),
    (4, 8), (3, 8), (3, 4),
];

/// Texture sizes for a picture, finest level first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sizes {
    pub luma: [(u32, u32); LEVELS],
    /// The vectors of each level.
    pub flow: [(u32, u32); LEVELS],
}

pub fn sizes(width: u32, height: u32) -> Sizes {
    let mut luma = [(width.div_ceil(DOWN).max(1), height.div_ceil(DOWN).max(1)); LEVELS];
    for level in 1..LEVELS {
        let (w, h) = luma[level - 1];
        luma[level] = (w.div_ceil(2), h.div_ceil(2));
    }
    Sizes { luma, flow: luma.map(|(w, h)| (w.div_ceil(BLOCK), h.div_ceil(BLOCK))) }
}

/// The byte a vector component is stored as.
#[cfg(test)]
pub fn encode(v: f32) -> u8 {
    (v * FLOW_SCALE + FLOW_ZERO).round().clamp(0.0, 255.0) as u8
}

#[cfg(test)]
pub fn decode(byte: u8) -> f32 {
    (f32::from(byte) - FLOW_ZERO) / FLOW_SCALE
}

/// The lines that give the shaders their version and the constants above.
pub fn glsl_defines() -> String {
    format!(
        "#version 300 es\n\
         #define COARSE_RADIUS {COARSE_RADIUS}\n\
         #define PENALTY {PENALTY:?}\n\
         #define EXACT {EXACT:?}\n\
         #define FLOW_SCALE {FLOW_SCALE:?}\n\
         #define FLOW_ZERO {FLOW_ZERO:?}\n\
         #define STILL_LO {STILL_LO:?}\n\
         #define STILL_HI {STILL_HI:?}\n\
         #define APART_LO {APART_LO:?}\n\
         #define APART_HI {APART_HI:?}\n\
         #define UNLIKE_LO {UNLIKE_LO:?}\n\
         #define UNLIKE_HI {UNLIKE_HI:?}\n"
    )
}

/// One luma level, values 0 to 1, row by row.
#[cfg(test)]
pub struct Luma<'a> {
    pub samples: &'a [f32],
    pub width: usize,
    pub height: usize,
}

#[cfg(test)]
impl Luma<'_> {
    /// The value at (`x`, `y`) as a GPU reads it with linear filtering: pixel `i` has its
    /// centre at `i + 0.5`, and past the edge the edge repeats.
    pub fn at(&self, x: f32, y: f32) -> f32 {
        let (x, y) = (x - 0.5, y - 0.5);
        let (x0, y0) = (x.floor(), y.floor());
        let (fx, fy) = (x - x0, y - y0);
        let pixel = |x: f32, y: f32| {
            let x = (x.max(0.0) as usize).min(self.width - 1);
            let y = (y.max(0.0) as usize).min(self.height - 1);
            self.samples[y * self.width + x]
        };
        let top = pixel(x0, y0) * (1.0 - fx) + pixel(x0 + 1.0, y0) * fx;
        let bottom = pixel(x0, y0 + 1.0) * (1.0 - fx) + pixel(x0 + 1.0, y0 + 1.0) * fx;
        top * (1.0 - fy) + bottom * fy
    }
}

/// How unlike the block of `reference` around `centre` and the block of `other` moved by
/// `shift` are: the mean difference over the block's taps.
#[cfg(test)]
pub fn cost(reference: &Luma, other: &Luma, centre: (f32, f32), shift: (f32, f32)) -> f32 {
    let mut sum = 0.0;
    for j in 0..TAPS {
        for i in 0..TAPS {
            let (tx, ty) = (i as f32 * 2.0 - 3.0, j as f32 * 2.0 - 3.0);
            let (x, y) = (centre.0 + tx, centre.1 + ty);
            sum += (reference.at(x, y) - other.at(x + shift.0, y + shift.1)).abs();
        }
    }
    sum / (TAPS * TAPS) as f32
}

/// Where the block of `reference` around `centre` is found in `other`: the best of every whole
/// shift up to `radius` around `predicted`, each one's cost raised by [`PENALTY`] per pixel
/// from `predicted`. With `or_none`, no motion at all wins when it is at least as good.
#[cfg(test)]
pub fn search(
    reference: &Luma,
    other: &Luma,
    centre: (f32, f32),
    predicted: (f32, f32),
    radius: i32,
    or_none: bool,
) -> (f32, f32) {
    let (mut best, mut least) = (predicted, f32::MAX);
    for oy in -radius..=radius {
        for ox in -radius..=radius {
            let shift = (predicted.0 + ox as f32, predicted.1 + oy as f32);
            let c = cost(reference, other, centre, shift) + PENALTY * (ox.abs() + oy.abs()) as f32;
            if c < least {
                (least, best) = (c, shift);
            }
        }
    }
    if or_none && predicted != (0.0, 0.0) && cost(reference, other, centre, (0.0, 0.0)) <= least {
        best = (0.0, 0.0);
    }
    best
}

/// The finest level's search: `predicted` and the four shifts one pixel from it. When
/// `predicted` is the best of them and not an exact find ([`EXACT`]), the vector is placed
/// between the pixels, where a parabola through the three costs along each axis has its lowest
/// point. No motion at all wins when it is at least as good.
#[cfg(test)]
pub fn refine(reference: &Luma, other: &Luma, centre: (f32, f32), predicted: (f32, f32)) -> (f32, f32) {
    let at = |ox: f32, oy: f32| cost(reference, other, centre, (predicted.0 + ox, predicted.1 + oy));
    let (here, left, right, up, down) = (at(0.0, 0.0), at(-1.0, 0.0), at(1.0, 0.0), at(0.0, -1.0), at(0.0, 1.0));
    let (mut best, mut least) = ((0.0, 0.0), here);
    for (c, o) in [(left, (-1.0, 0.0)), (right, (1.0, 0.0)), (up, (0.0, -1.0)), (down, (0.0, 1.0))] {
        if c + PENALTY < least {
            (least, best) = (c + PENALTY, o);
        }
    }
    if best == (0.0, 0.0) && here > EXACT {
        best = (lowest(left, here, right), lowest(up, here, down));
    }
    if predicted != (0.0, 0.0) && cost(reference, other, centre, (0.0, 0.0)) <= least {
        return (0.0, 0.0);
    }
    (predicted.0 + best.0, predicted.1 + best.1)
}

/// Where between -0.5 and 0.5 a parabola through the costs at -1, 0 and 1 is lowest.
#[cfg(test)]
fn lowest(before: f32, here: f32, after: f32) -> f32 {
    let bend = before - 2.0 * here + after;
    if bend > 1e-5 { (0.5 * (before - after) / bend).clamp(-0.5, 0.5) } else { 0.0 }
}

/// The median of nine values, by [`MEDIAN_NETWORK`].
#[cfg(test)]
pub fn median9(mut v: [f32; 9]) -> f32 {
    for (a, b) in MEDIAN_NETWORK {
        if v[a] > v[b] {
            v.swap(a, b);
        }
    }
    v[4]
}

/// GLSL's `smoothstep`.
#[cfg(test)]
fn smoothstep(lo: f32, hi: f32, x: f32) -> f32 {
    let t = ((x - lo) / (hi - lo)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// How much of a point of the generated picture is the later picture as it is (1) instead of
/// the two pictures moved halfway and averaged (0).
///
/// - `moved`: how much the quarter-size luma changed there between the two pictures.
/// - `forward`, `backward`: the two vectors there, in pixels of the finest level.
/// - `unlike`: the luma difference between the two colours fetched along them.
#[cfg(test)]
pub fn keep(moved: f32, forward: (f32, f32), backward: (f32, f32), unlike: f32) -> f32 {
    let still = 1.0 - smoothstep(STILL_LO, STILL_HI, moved);
    let apart = (forward.0 + backward.0).hypot(forward.1 + backward.1);
    let agree = (1.0 - smoothstep(APART_LO, APART_HI, apart)) * (1.0 - smoothstep(UNLIKE_LO, UNLIKE_HI, unlike));
    still.max(1.0 - agree)
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: usize = 96;
    const H: usize = 64;

    /// A picture with detail at several scales and no repeating pattern within the search
    /// range, `shift` pixels along. Smooth, so it can move by part of a pixel.
    fn picture(shift: (f32, f32)) -> Vec<f32> {
        let mut samples = vec![0.0; W * H];
        for y in 0..H {
            for x in 0..W {
                let (u, v) = (x as f32 - shift.0, y as f32 - shift.1);
                let wave = (u / 5.3).sin() * (v / 7.1).cos() + 0.6 * ((u + 2.0 * v) / 11.7).sin()
                    + 0.4 * ((3.0 * u - v) / 23.0).cos();
                samples[y * W + x] = 0.5 + 0.2 * wave;
            }
        }
        samples
    }

    fn luma(samples: &[f32]) -> Luma<'_> {
        Luma { samples, width: W, height: H }
    }

    const CENTRE: (f32, f32) = (48.0, 32.0);

    #[test]
    fn sizes_for_1080p_and_for_sizes_that_do_not_divide() {
        let s = sizes(1920, 1080);
        assert_eq!(s.luma, [(480, 270), (240, 135), (120, 68)]);
        assert_eq!(s.flow, [(120, 68), (60, 34), (30, 17)]);
        let odd = sizes(1281, 721);
        assert_eq!(odd.luma[0], (321, 181));
        assert!(sizes(1, 1).flow.iter().all(|size| *size == (1, 1)));
    }

    #[test]
    fn a_vector_survives_its_byte_to_a_quarter_pixel() {
        assert_eq!(decode(encode(0.0)), 0.0, "no motion is exact");
        for quarter in -124..=124 {
            let v = quarter as f32 / 4.0;
            assert_eq!(decode(encode(v)), v);
        }
        assert!((decode(encode(1.6)) - 1.6).abs() <= 0.125);
        assert_eq!(decode(encode(1000.0)), 31.75, "too large: the largest there is");
        assert_eq!(decode(encode(-1000.0)), -32.0);
    }

    #[test]
    fn linear_filtering_reads_pixel_centres_exactly_and_repeats_the_edge() {
        let samples = picture((0.0, 0.0));
        let l = luma(&samples);
        assert_eq!(l.at(10.5, 20.5), samples[20 * W + 10]);
        let between = (samples[20 * W + 10] + samples[20 * W + 11]) / 2.0;
        assert!((l.at(11.0, 20.5) - between).abs() < 1e-6);
        assert_eq!(l.at(-5.0, 0.5), samples[0]);
        assert_eq!(l.at(W as f32 + 9.0, H as f32 + 9.0), samples[W * H - 1]);
    }

    #[test]
    fn the_full_search_finds_a_shift_in_both_directions() {
        let earlier = picture((0.0, 0.0));
        for shift in [(2.0, -1.0), (-3.0, 3.0), (0.0, 2.0), (1.0, 0.0)] {
            let later = picture(shift);
            let (e, l) = (luma(&earlier), luma(&later));
            let forward = search(&e, &l, CENTRE, (0.0, 0.0), COARSE_RADIUS, false);
            assert_eq!(forward, shift, "forward");
            let backward = search(&l, &e, CENTRE, (0.0, 0.0), COARSE_RADIUS, false);
            assert_eq!(backward, (-shift.0, -shift.1), "backward");
        }
    }

    #[test]
    fn a_finer_level_corrects_the_level_above_by_a_pixel() {
        let (earlier, later) = (picture((0.0, 0.0)), picture((5.0, -3.0)));
        let (e, l) = (luma(&earlier), luma(&later));
        // The level above said (2, -2), which is (4, -4) here: one pixel off each way.
        assert_eq!(search(&e, &l, CENTRE, (4.0, -4.0), 1, true), (5.0, -3.0));
    }

    #[test]
    fn a_picture_that_stands_still_has_no_motion_whatever_was_predicted() {
        let still = picture((0.0, 0.0));
        let (e, l) = (luma(&still), luma(&still));
        assert_eq!(search(&e, &l, CENTRE, (2.0, 2.0), 1, true), (0.0, 0.0));
        assert_eq!(refine(&e, &l, CENTRE, (1.0, 0.0)), (0.0, 0.0));
        assert_eq!(search(&e, &l, CENTRE, (0.0, 0.0), COARSE_RADIUS, false), (0.0, 0.0));
        assert_eq!(refine(&e, &l, CENTRE, (0.0, 0.0)), (0.0, 0.0), "exactly, not nearly");
    }

    #[test]
    fn motion_of_less_than_a_pixel_is_not_rounded_away() {
        let (earlier, later) = (picture((0.0, 0.0)), picture((0.4, -0.3)));
        let found = refine(&luma(&earlier), &luma(&later), CENTRE, (0.0, 0.0));
        assert!((found.0 - 0.4).abs() < 0.3 && (found.1 + 0.3).abs() < 0.3, "found as {found:?}");
        assert_ne!(found, (0.0, 0.0));
    }

    #[test]
    fn the_finest_search_lands_between_pixels() {
        let earlier = picture((0.0, 0.0));
        for shift in [(2.3, 1.0), (1.75, -1.2), (3.0, 0.4)] {
            let later = picture(shift);
            let (e, l) = (luma(&earlier), luma(&later));
            let predicted = (shift.0.round(), shift.1.round());
            let found = refine(&e, &l, CENTRE, predicted);
            // Each axis is fitted on its own, so being off along one pulls the other a little
            // (0.25 of a pixel here for a shift of (3.0, 0.4)); a vector is stored in quarter
            // pixels anyway.
            assert!(
                (found.0 - shift.0).abs() < 0.3 && (found.1 - shift.1).abs() < 0.3,
                "{shift:?} found as {found:?}"
            );
        }
        // A prediction one pixel off is corrected along that axis.
        let later = picture((3.0, 1.0));
        assert_eq!(refine(&luma(&earlier), &luma(&later), CENTRE, (2.0, 1.0)), (3.0, 1.0));
    }

    /// xorshift64: the same values every run.
    fn random(state: &mut u64) -> u64 {
        *state ^= *state << 13;
        *state ^= *state >> 7;
        *state ^= *state << 17;
        *state
    }

    #[test]
    fn the_network_leaves_the_median_in_the_middle() {
        let mut state = 0x9E37_79B9_7F4A_7C15;
        for round in 0..20_000 {
            // Few distinct values in some rounds, so ties are covered.
            let range = if round % 2 == 0 { 4 } else { 1_000 };
            let values: [f32; 9] = std::array::from_fn(|_| (random(&mut state) % range) as f32);
            let mut sorted = values;
            sorted.sort_by(f32::total_cmp);
            assert_eq!(median9(values), sorted[4], "{values:?}");
        }
    }

    #[test]
    fn a_single_wrong_vector_among_its_neighbours_is_removed() {
        assert_eq!(median9([2.0, 2.0, 2.0, 2.0, -31.0, 2.0, 2.0, 2.0, 2.0]), 2.0);
        // An edge between two motions stays where it is.
        assert_eq!(median9([0.0, 0.0, 5.0, 0.0, 0.0, 5.0, 0.0, 0.0, 5.0]), 0.0);
        assert_eq!(median9([0.0, 5.0, 5.0, 0.0, 5.0, 5.0, 0.0, 5.0, 5.0]), 5.0);
    }

    /// The `S(vA, vB)` exchanges in the shader, in order.
    fn shader_network(source: &str) -> Vec<(usize, usize)> {
        let index = |name: &str| name.trim().strip_prefix('v').and_then(|n| n.parse().ok());
        source
            .lines()
            .filter(|line| !line.trim_start().starts_with("#define"))
            .flat_map(|line| line.split("S(").skip(1))
            .filter_map(|call| {
                let (a, b) = call.split(')').next()?.split_once(',')?;
                Some((index(a)?, index(b)?))
            })
            .collect()
    }

    #[test]
    fn the_median_shader_does_the_same_exchanges() {
        let source = include_str!("android/shaders/median.frag");
        assert_eq!(shader_network(source), MEDIAN_NETWORK);
        assert!(source.contains("median = v4;"), "and takes the middle one");
    }

    #[test]
    fn the_shaders_get_their_constants_from_here() {
        let defines = glsl_defines();
        assert!(defines.starts_with("#version 300 es\n"));
        for line in ["#define COARSE_RADIUS 3\n", "#define FLOW_SCALE 4.0\n", "#define FLOW_ZERO 128.0\n", "#define PENALTY 0.002\n"] {
            assert!(defines.contains(line), "{line} missing from {defines}");
        }
        // A shader that named its own version or constants would no longer follow these.
        for source in [
            include_str!("android/shaders/quad.vert"),
            include_str!("android/shaders/blit.frag"),
            include_str!("android/shaders/sample.frag"),
            include_str!("android/shaders/luma.frag"),
            include_str!("android/shaders/half.frag"),
            include_str!("android/shaders/match.frag"),
            include_str!("android/shaders/median.frag"),
            include_str!("android/shaders/warp.frag"),
        ] {
            assert!(!source.contains("#version"));
            for name in ["FLOW_SCALE", "FLOW_ZERO", "PENALTY", "EXACT", "STILL_LO", "APART_LO", "UNLIKE_LO"] {
                assert!(!source.contains(&format!("#define {name}")), "{name} defined in a shader");
            }
        }
    }

    #[test]
    fn what_stands_still_or_cannot_be_followed_is_shown_as_it_is() {
        let (forward, backward) = ((4.0, -2.0), (-4.0, 2.0));
        assert_eq!(keep(0.0, forward, backward, 0.0), 1.0, "nothing changed there");
        assert_eq!(keep(0.2, forward, backward, 0.01), 0.0, "moved, and both directions agree");
        assert_eq!(keep(0.2, forward, (4.0, 2.0), 0.01), 1.0, "the directions disagree");
        assert_eq!(keep(0.2, forward, backward, 0.5), 1.0, "the two colours have nothing in common");
        let partly = keep(0.2, forward, (-4.0, 4.0), 0.01);
        assert!(partly > 0.0 && partly < 1.0, "two pixels apart: {partly}");
        // More disagreement never means less of the real picture.
        let mut last = 0.0;
        for step in 0..40 {
            let k = keep(0.2, (step as f32 * 0.1, 0.0), (0.0, 0.0), 0.0);
            assert!(k >= last);
            last = k;
        }
    }
}
