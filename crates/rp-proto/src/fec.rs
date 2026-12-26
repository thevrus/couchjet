//! Reed-Solomon erasure decoding over GF(2^8), with a Cauchy coding matrix (w = 8).
//!
//! Field: GF(2^8) with primitive polynomial x^8+x^4+x^3+x^2+1 (0x11d), the standard
//! choice for w = 8. Coding matrix entry (i, j) = 1 / (i XOR (m + j)) for parity row
//! i < m and data column j < k. Like any Cauchy matrix over GF(2^8), k + m must be <= 256 and
//! more than m erasures fail.
//!
//! Decoding is equivalent to inverting the first k surviving rows but works only on the
//! erased data units: with t erased data units it uses the first t surviving parity units,
//! computes syndromes in place in those parity slots, inverts a t x t Cauchy submatrix and
//! writes the erased units. Cost O(t*k*unit_size + t^3) instead of O(k^3). All scratch is
//! preallocated by [`FecDecoder::new`]; [`FecDecoder::decode`] does not allocate.

/// Primitive polynomial for w = 8.
pub const PRIM_POLY: u16 = 0x11d;
/// A Cauchy matrix over GF(2^w) needs k + m <= 2^w.
pub const MAX_UNITS: usize = 256;

const fn build_tables() -> ([u8; 512], [u8; 256]) {
    let mut exp = [0u8; 512];
    let mut log = [0u8; 256];
    let mut x: u16 = 1;
    let mut i = 0;
    while i < 255 {
        exp[i] = x as u8;
        exp[i + 255] = x as u8;
        log[x as usize] = i as u8;
        x <<= 1;
        if x & 0x100 != 0 {
            x ^= PRIM_POLY;
        }
        i += 1;
    }
    exp[510] = exp[0];
    (exp, log)
}

const TABLES: ([u8; 512], [u8; 256]) = build_tables();
const EXP: [u8; 512] = TABLES.0;
const LOG: [u8; 256] = TABLES.1;

const fn build_mul() -> [[u8; 256]; 256] {
    let mut t = [[0u8; 256]; 256];
    let mut a = 1;
    while a < 256 {
        let mut b = 1;
        while b < 256 {
            t[a][b] = EXP[LOG[a] as usize + LOG[b] as usize];
            b += 1;
        }
        a += 1;
    }
    t
}

/// Full multiplication table: `MUL[a][b] = a * b`.
static MUL: [[u8; 256]; 256] = build_mul();

pub fn gf_mul(a: u8, b: u8) -> u8 {
    MUL[a as usize][b as usize]
}

/// Multiplicative inverse; `gf_inv(0)` is 0 (never used).
pub fn gf_inv(a: u8) -> u8 {
    if a == 0 { 0 } else { EXP[255 - LOG[a as usize] as usize] }
}

/// `cauchy_original_coding_matrix` entry for parity row `i`, data column `j`.
pub fn cauchy_entry(m: usize, i: usize, j: usize) -> u8 {
    gf_inv((i ^ (m + j)) as u8)
}

/// `dst ^= c * src` over the region.
fn mul_add_region(dst: &mut [u8], src: &[u8], c: u8) {
    match c {
        0 => {}
        1 => dst.iter_mut().zip(src).for_each(|(d, s)| *d ^= s),
        _ => mul_add_region_c(dst, src, c),
    }
}

/// `dst ^= c * src` one byte at a time through the full table.
fn mul_add_region_scalar(dst: &mut [u8], src: &[u8], c: u8) {
    let row = &MUL[c as usize];
    dst.iter_mut().zip(src).for_each(|(d, s)| *d ^= row[*s as usize]);
}

#[cfg(not(all(target_arch = "aarch64", target_feature = "neon")))]
use mul_add_region_scalar as mul_add_region_c;

/// `dst ^= c * src`, 16 bytes at a time. Multiplication distributes over XOR, so
/// `c * s = c * (s & 15) ^ c * (s & 0xf0)`: two 16-entry tables cover every `s`, and one
/// `TBL` instruction looks up 16 nibbles at once.
#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
fn mul_add_region_c(dst: &mut [u8], src: &[u8], c: u8) {
    use std::arch::aarch64::{vandq_u8, vdupq_n_u8, veorq_u8, vld1q_u8, vqtbl1q_u8, vshrq_n_u8, vst1q_u8};
    let row = &MUL[c as usize];
    let lo: [u8; 16] = std::array::from_fn(|i| row[i]);
    let hi: [u8; 16] = std::array::from_fn(|i| row[i << 4]);
    let n = dst.len().min(src.len());
    let (dst, src) = (&mut dst[..n], &src[..n]);
    let (d16, d_tail) = dst.as_chunks_mut::<16>();
    let (s16, s_tail) = src.as_chunks::<16>();
    // SAFETY: the cfg guarantees NEON, and every load and store goes through a
    // 16-byte array reference.
    unsafe {
        let (tl, th, mask) = (vld1q_u8(lo.as_ptr()), vld1q_u8(hi.as_ptr()), vdupq_n_u8(0x0f));
        for (d, s) in d16.iter_mut().zip(s16) {
            let s = vld1q_u8(s.as_ptr());
            let p = veorq_u8(vqtbl1q_u8(tl, vandq_u8(s, mask)), vqtbl1q_u8(th, vshrq_n_u8::<4>(s)));
            vst1q_u8(d.as_mut_ptr(), veorq_u8(vld1q_u8(d.as_ptr()), p));
        }
    }
    mul_add_region_scalar(d_tail, s_tail, c);
}

/// `(src, dst)` views of two distinct units in the frame buffer.
fn two_units(buf: &mut [u8], src: usize, dst: usize, stride: usize, len: usize) -> (&[u8], &mut [u8]) {
    debug_assert_ne!(src, dst);
    if src < dst {
        let (a, b) = buf.split_at_mut(dst * stride);
        (&a[src * stride..src * stride + len], &mut b[..len])
    } else {
        let (a, b) = buf.split_at_mut(src * stride);
        (&b[..len], &mut a[dst * stride..dst * stride + len])
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FecError {
    /// `stride < unit_size`, buffer too small or an erasure index out of range.
    InvalidData,
    /// More erasures than parity units, k + m > 256, or more units than the decoder was sized for.
    Failed,
}

impl std::fmt::Display for FecError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::InvalidData => "invalid FEC input",
            Self::Failed => "FEC failed",
        })
    }
}

impl std::error::Error for FecError {}

/// Preallocated erasure decoder for frames of up to `max_units` (source + parity) units.
pub struct FecDecoder {
    max_units: usize,
    erased: Vec<bool>,
    data_erased: Vec<usize>,
    parity_rows: Vec<usize>,
    a: Vec<u8>,
    inv: Vec<u8>,
}

impl FecDecoder {
    pub fn new(max_units: usize) -> Self {
        let max_units = max_units.min(MAX_UNITS);
        // t <= m <= max_units / 2 is not guaranteed (fec may exceed source), so size for max.
        Self {
            max_units,
            erased: vec![false; max_units],
            data_erased: Vec::with_capacity(max_units),
            parity_rows: Vec::with_capacity(max_units),
            a: vec![0; max_units * max_units],
            inv: vec![0; max_units * max_units],
        }
    }

    /// Reconstructs the erased source units of `frame_buf`, where unit `i`
    /// (`0..k` source, `k..k+m` parity) lives at `i * stride` and is `unit_size` bytes.
    /// Surviving parity units are used as scratch and are clobbered.
    pub fn decode(
        &mut self,
        frame_buf: &mut [u8],
        unit_size: usize,
        stride: usize,
        k: usize,
        m: usize,
        erasures: &[usize],
    ) -> Result<(), FecError> {
        let n = k + m;
        if stride < unit_size || frame_buf.len() < (n.max(1) - 1) * stride + unit_size {
            return Err(FecError::InvalidData);
        }
        if k == 0 || m == 0 || n > MAX_UNITS || n > self.max_units {
            return Err(FecError::Failed);
        }
        self.erased[..n].fill(false);
        for &e in erasures {
            if e >= n {
                return Err(FecError::InvalidData);
            }
            self.erased[e] = true;
        }
        if erasures.len() > m {
            return Err(FecError::Failed);
        }
        self.data_erased.clear();
        self.data_erased.extend((0..k).filter(|&j| self.erased[j]));
        let t = self.data_erased.len();
        if t == 0 {
            return Ok(());
        }
        self.parity_rows.clear();
        self.parity_rows.extend((k..n).filter(|&r| !self.erased[r]).take(t));
        if self.parity_rows.len() < t {
            return Err(FecError::Failed);
        }

        // Syndromes in place: S_r = P_r ^ sum_{surviving j} C[r][j] * D_j.
        for &r in &self.parity_rows {
            let i = r - k;
            for (j, &erased) in self.erased.iter().enumerate().take(k) {
                if !erased {
                    let (src, dst) = two_units(frame_buf, j, r, stride, unit_size);
                    mul_add_region(dst, src, cauchy_entry(m, i, j));
                }
            }
        }

        // A[a][b] = C[parity_rows[a]][data_erased[b]]; invert into `inv`.
        let a = &mut self.a[..t * t];
        let inv = &mut self.inv[..t * t];
        for (ra, &r) in self.parity_rows.iter().enumerate() {
            for (cb, &e) in self.data_erased.iter().enumerate() {
                a[ra * t + cb] = cauchy_entry(m, r - k, e);
            }
        }
        invert(a, inv, t)?;

        // D_e[b] = sum_a inv[b][a] * S_a.
        for (b, &e) in self.data_erased.iter().enumerate() {
            frame_buf[e * stride..e * stride + unit_size].fill(0);
            for (ai, &r) in self.parity_rows.iter().enumerate() {
                let (src, dst) = two_units(frame_buf, r, e, stride, unit_size);
                mul_add_region(dst, src, inv[b * t + ai]);
            }
        }
        Ok(())
    }
}

/// Gauss-Jordan inversion of the t x t matrix `a` (destroyed) into `inv`.
fn invert(a: &mut [u8], inv: &mut [u8], t: usize) -> Result<(), FecError> {
    inv.fill(0);
    for i in 0..t {
        inv[i * t + i] = 1;
    }
    for col in 0..t {
        let pivot = (col..t).find(|&r| a[r * t + col] != 0).ok_or(FecError::Failed)?;
        if pivot != col {
            for c in 0..t {
                a.swap(pivot * t + c, col * t + c);
                inv.swap(pivot * t + c, col * t + c);
            }
        }
        let p_inv = gf_inv(a[col * t + col]);
        for c in 0..t {
            a[col * t + c] = gf_mul(a[col * t + c], p_inv);
            inv[col * t + c] = gf_mul(inv[col * t + c], p_inv);
        }
        for r in 0..t {
            let f = a[r * t + col];
            if r != col && f != 0 {
                for c in 0..t {
                    a[r * t + c] ^= gf_mul(f, a[col * t + c]);
                    inv[r * t + c] ^= gf_mul(f, inv[col * t + c]);
                }
            }
        }
    }
    Ok(())
}

/// One-shot decode (allocates a decoder). Prefer a long-lived [`FecDecoder`] on the hot path.
pub fn decode(
    frame_buf: &mut [u8],
    unit_size: usize,
    stride: usize,
    k: usize,
    m: usize,
    erasures: &[usize],
) -> Result<(), FecError> {
    FecDecoder::new(k + m).decode(frame_buf, unit_size, stride, k, m, erasures)
}

/// Computes the m parity units from the k source units in place.
pub fn encode(frame_buf: &mut [u8], unit_size: usize, stride: usize, k: usize, m: usize) -> Result<(), FecError> {
    let n = k + m;
    if stride < unit_size || frame_buf.len() < (n.max(1) - 1) * stride + unit_size {
        return Err(FecError::InvalidData);
    }
    if k == 0 || n > MAX_UNITS {
        return Err(FecError::Failed);
    }
    for i in 0..m {
        let r = k + i;
        frame_buf[r * stride..r * stride + unit_size].fill(0);
        for j in 0..k {
            let (src, dst) = two_units(frame_buf, j, r, stride, unit_size);
            mul_add_region(dst, src, cauchy_entry(m, i, j));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine as _;

    struct Case {
        k: usize,
        m: usize,
        erasures: Vec<usize>,
        unit_size: usize,
        units: Vec<u8>,
    }

    fn cases() -> Vec<Case> {
        let b64 = base64::engine::general_purpose::STANDARD;
        include_str!("../testdata/fec_cases.txt")
            .lines()
            .map(|l| {
                let f: Vec<&str> = l.split(' ').collect();
                Case {
                    k: f[0].parse().unwrap(),
                    m: f[1].parse().unwrap(),
                    erasures: f[2].split(',').map(|e| e.parse().unwrap()).collect(),
                    unit_size: f[3].parse().unwrap(),
                    units: b64.decode(f[4]).unwrap(),
                }
            })
            .collect()
    }

    #[test]
    fn mul_add_region_matches_scalar() {
        let src: Vec<u8> = (0..1437u32).map(|i| (i * 37 + 11) as u8).collect();
        for c in 0..=255u8 {
            for len in [0, 1, 15, 16, 17, 255, 1400, 1437] {
                let mut want: Vec<u8> = (0..len as u32).map(|i| (i * 13) as u8).collect();
                let mut got = want.clone();
                mul_add_region_scalar(&mut want, &src[..len], c);
                mul_add_region(&mut got, &src[..len], c);
                assert_eq!(got, want, "c={c} len={len}");
            }
            // Unequal lengths touch only the shorter prefix.
            for (dl, sl) in [(40, 33), (33, 40)] {
                let mut want = vec![0xa5u8; dl];
                let mut got = want.clone();
                mul_add_region_scalar(&mut want, &src[..sl], c);
                mul_add_region(&mut got, &src[..sl], c);
                assert_eq!(got, want, "c={c} dst={dl} src={sl}");
            }
        }
    }

    #[test]
    fn field_basics() {
        // 2^8 = x^4+x^3+x^2+1 under 0x11d.
        assert_eq!(EXP[8], 0x1d);
        for a in 1..=255u8 {
            assert_eq!(gf_mul(a, gf_inv(a)), 1);
        }
        assert_eq!(gf_mul(0x80, 2), 0x1d);
    }

    /// Every case in `testdata/fec_cases.txt`: copy units at a 16-byte
    /// stride, overwrite erased units with 0x42, decode, compare all source units byte-exact.
    #[test]
    fn fec_vectors() {
        let cases = cases();
        assert_eq!(cases.len(), 64);
        let mut dec = FecDecoder::new(32);
        for (id, c) in cases.iter().enumerate() {
            let n = c.k + c.m;
            assert_eq!(c.units.len(), c.unit_size * n, "case {id}");
            let stride = c.unit_size.div_ceil(16) * 16;
            let mut buf = vec![0u8; stride * n];
            for i in 0..n {
                buf[i * stride..i * stride + c.unit_size]
                    .copy_from_slice(&c.units[i * c.unit_size..(i + 1) * c.unit_size]);
            }
            for &e in &c.erasures {
                buf[e * stride..e * stride + c.unit_size].fill(0x42);
            }
            dec.decode(&mut buf, c.unit_size, stride, c.k, c.m, &c.erasures)
                .unwrap_or_else(|e| panic!("case {id}: {e}"));
            for i in 0..c.k {
                assert_eq!(
                    &buf[i * stride..i * stride + c.unit_size],
                    &c.units[i * c.unit_size..(i + 1) * c.unit_size],
                    "case {id} unit {i}"
                );
            }
        }
    }

    /// The vectors' surviving parity units equal our Cauchy encoding of the source units, i.e.
    /// the matrix matches the captured data. (Erased units in the vectors hold whatever the capture had, so
    /// erased parity units are not compared.)
    #[test]
    fn fec_vectors_encode_matches() {
        for (id, c) in cases().iter().enumerate() {
            let mut buf = c.units.clone();
            encode(&mut buf, c.unit_size, c.unit_size, c.k, c.m).unwrap();
            for r in c.k..c.k + c.m {
                if !c.erasures.contains(&r) {
                    let u = r * c.unit_size..(r + 1) * c.unit_size;
                    assert_eq!(&buf[u.clone()], &c.units[u], "case {id} parity {r}");
                }
            }
        }
    }

    #[test]
    fn too_many_erasures_fail() {
        let mut buf = vec![7u8; 4 * 16];
        encode(&mut buf, 16, 16, 2, 2).unwrap();
        assert_eq!(decode(&mut buf, 16, 16, 2, 2, &[0, 1, 2]), Err(FecError::Failed));
        assert_eq!(decode(&mut buf, 16, 16, 2, 2, &[4]), Err(FecError::InvalidData));
        assert_eq!(decode(&mut buf, 16, 8, 2, 2, &[0]), Err(FecError::InvalidData));
        // Only parity erased: nothing to do.
        assert_eq!(decode(&mut buf, 16, 16, 2, 2, &[2, 3]), Ok(()));
        // Limit k + m <= 256.
        let mut big = vec![0u8; 257];
        assert_eq!(decode(&mut big, 1, 1, 200, 57, &[0]), Err(FecError::Failed));
    }

    #[test]
    fn random_erasure_patterns_roundtrip() {
        let mut seed = 0x1234_5678_9abc_def0u64;
        let mut rnd = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let mut dec = FecDecoder::new(64);
        for _ in 0..200 {
            let k = 1 + (rnd() % 40) as usize;
            let m = 1 + (rnd() % 8) as usize;
            let unit = 1 + (rnd() % 64) as usize;
            let stride = unit.div_ceil(16) * 16;
            let mut buf = vec![0u8; stride * (k + m)];
            for i in 0..k {
                for b in &mut buf[i * stride..i * stride + unit] {
                    *b = rnd() as u8;
                }
            }
            encode(&mut buf, unit, stride, k, m).unwrap();
            let orig = buf.clone();
            let mut erasures: Vec<usize> = vec![];
            let ne = 1 + (rnd() % m as u64) as usize;
            while erasures.len() < ne {
                let e = (rnd() % (k + m) as u64) as usize;
                if !erasures.contains(&e) {
                    erasures.push(e);
                }
            }
            for &e in &erasures {
                buf[e * stride..e * stride + unit].fill(0x42);
            }
            dec.decode(&mut buf, unit, stride, k, m, &erasures).unwrap();
            for i in 0..k {
                assert_eq!(&buf[i * stride..i * stride + unit], &orig[i * stride..i * stride + unit]);
            }
        }
    }
}
