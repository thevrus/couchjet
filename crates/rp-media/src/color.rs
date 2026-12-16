//! Y'CbCr → R'G'B' conversion constants, shared by every backend's shader.
//!
//! The result is still gamma-encoded (shown with [`SDR_DISPLAY_GAMMA`]) or PQ-encoded: backends hand it to a surface
//! tagged with the matching colour space and let the compositor do the rest.

use crate::ColorSpace;

/// The curve an SDR picture is shown with: BT.1886, a pure 2.4 power at zero black, not the
/// inverse of the BT.709 camera curve. The Apple presenter gets it from the compositor by tagging
/// its layer `kCGColorSpaceITUR_709`, which converts to linear sRGB as exactly v^2.4 on macOS 27.2
/// (measured 2026-11-27). Anything that linearises SDR frames itself (the saved still) must use
/// this value, or it will not match the live picture.
#[cfg(target_vendor = "apple")]
pub const SDR_DISPLAY_GAMMA: f32 = 2.4;

/// Shader constants: `rgb = y * (t.y - offset.y) + cb * (t.cb - offset.cb) + cr * (t.cr - offset.cr)`
/// where `t` is the normalised texel (`[0, 1]` over the full 8- or 16-bit sample word).
///
/// Laid out as four `float4` so it can be bound as a uniform block as is (64 bytes, 16-aligned).
#[repr(C, align(16))]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct YuvToRgb {
    pub y: [f32; 4],
    pub cb: [f32; 4],
    pub cr: [f32; 4],
    pub offset: [f32; 4],
}

impl YuvToRgb {
    /// `bit_depth` is 8 (NV12, samples fill a byte) or 10 (P010, samples sit in the high bits of
    /// a 16-bit word). `full_range` is the stream's `video_full_range_flag`.
    pub fn new(bit_depth: u8, color: ColorSpace, full_range: bool) -> Self {
        let depth = f64::from(bit_depth.clamp(8, 16));
        let unit = (depth - 8.0).exp2(); // one 8-bit code step, in codes of this depth
        let max_code = depth.exp2() - 1.0;
        // Code value a texel of 1.0 stands for: 255 for 8-bit; 65535 / 64 for 10 bits in 16.
        let texel_one = if bit_depth > 8 {
            65535.0 / (16.0 - depth).exp2()
        } else {
            255.0
        };
        let (y_off, y_gain, c_gain) = if full_range {
            (0.0, texel_one / max_code, texel_one / max_code)
        } else {
            (
                16.0 * unit / texel_one,
                texel_one / (219.0 * unit),
                texel_one / (224.0 * unit),
            )
        };
        let c_off = 128.0 * unit / texel_one;

        let (kr, kb) = match color {
            ColorSpace::Sdr709 => (0.2126, 0.0722),
            ColorSpace::HdrPq2020 => (0.2627, 0.0593),
        };
        let kg = 1.0 - kr - kb;
        let f = |v: f64| v as f32;
        Self {
            y: [f(y_gain), f(y_gain), f(y_gain), 0.0],
            cb: [
                0.0,
                f(-2.0 * kb * (1.0 - kb) / kg * c_gain),
                f(2.0 * (1.0 - kb) * c_gain),
                0.0,
            ],
            cr: [
                f(2.0 * (1.0 - kr) * c_gain),
                f(-2.0 * kr * (1.0 - kr) / kg * c_gain),
                0.0,
                0.0,
            ],
            offset: [f(y_off), f(c_off), f(c_off), 0.0],
        }
    }

    /// The conversion as the shader computes it, for tests.
    pub fn apply(&self, texel: [f32; 3]) -> [f32; 3] {
        let t = [
            texel[0] - self.offset[0],
            texel[1] - self.offset[1],
            texel[2] - self.offset[2],
        ];
        std::array::from_fn(|i| self.y[i] * t[0] + self.cb[i] * t[1] + self.cr[i] * t[2])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Exact for the range end points; primaries are rounded to whole code values, so allow
    /// about one 8-bit code step of error after the matrix gain.
    fn close(a: [f32; 3], b: [f32; 3]) -> bool {
        a.iter().zip(b).all(|(x, y)| (x - y).abs() < 8e-3)
    }

    fn texel8(code: [u8; 3]) -> [f32; 3] {
        code.map(|c| f32::from(c) / 255.0)
    }

    fn texel10(code: [u16; 3]) -> [f32; 3] {
        code.map(|c| f32::from(c << 6) / 65535.0)
    }

    #[test]
    fn limited_range_8_bit_bt709() {
        let m = YuvToRgb::new(8, ColorSpace::Sdr709, false);
        assert!(close(m.apply(texel8([16, 128, 128])), [0.0, 0.0, 0.0]));
        assert!(close(m.apply(texel8([235, 128, 128])), [1.0, 1.0, 1.0]));
        // BT.709 primaries at 100%: red (63,102,240), green (173,42,26), blue (32,240,118).
        assert!(close(m.apply(texel8([63, 102, 240])), [1.0, 0.0, 0.0]));
        assert!(close(m.apply(texel8([173, 42, 26])), [0.0, 1.0, 0.0]));
        assert!(close(m.apply(texel8([32, 240, 118])), [0.0, 0.0, 1.0]));
    }

    #[test]
    fn limited_range_10_bit() {
        for color in [ColorSpace::Sdr709, ColorSpace::HdrPq2020] {
            let m = YuvToRgb::new(10, color, false);
            assert!(close(m.apply(texel10([64, 512, 512])), [0.0, 0.0, 0.0]));
            assert!(close(m.apply(texel10([940, 512, 512])), [1.0, 1.0, 1.0]));
        }
        // BT.2020 red at 100%: Y = 0.2627, Cr = +0.5.
        let m = YuvToRgb::new(10, ColorSpace::HdrPq2020, false);
        let red = [
            64 + (0.2627f32 * 876.0).round() as u16,
            512 - (0.2627f32 / 1.8814 * 896.0).round() as u16,
            960,
        ];
        assert!(close(m.apply(texel10(red)), [1.0, 0.0, 0.0]));
    }

    #[test]
    fn full_range() {
        let m = YuvToRgb::new(8, ColorSpace::Sdr709, true);
        assert!(close(m.apply(texel8([0, 128, 128])), [0.0, 0.0, 0.0]));
        assert!(close(m.apply(texel8([255, 128, 128])), [1.0, 1.0, 1.0]));
        let m = YuvToRgb::new(10, ColorSpace::Sdr709, true);
        assert!(close(m.apply(texel10([1023, 512, 512])), [1.0, 1.0, 1.0]));
    }

    #[test]
    fn layout_matches_the_shader_uniform_block() {
        assert_eq!(std::mem::size_of::<YuvToRgb>(), 64);
        assert_eq!(std::mem::align_of::<YuvToRgb>(), 16);
    }
}
