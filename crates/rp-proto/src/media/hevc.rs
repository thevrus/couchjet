//! Which pictures an H.265 access unit references: an allocation-free reader of the parameter
//! sets and the first slice segment header, with POC per H.265 8.3.1.
//!
//! [`HevcRefs::configure`] takes the profile header (VPS/SPS/PPS in Annex-B); after that,
//! [`HevcRefs::picture`] gives each access unit's [`Pic`]: its POC and the POCs of the
//! short-term pictures it predicts from, from the RPS (7.3.7) in its slice header. The video
//! loss concealment in rp-core uses it to skip frames whose references never arrived, and
//! `rp hevc-refs` uses it to analyse dumps.
//!
//! Syntax read: SPS 7.3.2.2 up to the long-term reference pictures, PPS 7.3.2.3 up to
//! num_extra_slice_header_bits, slice segment header 7.3.6.1 up to the long-term entries.
//! Emulation prevention is skipped while reading, so nothing is copied; parameter sets live in
//! fixed slots, so nothing is allocated after [`HevcRefs::new`].

use std::fmt;

/// Most entries of one short-term RPS. NumDeltaPocs is at most sps_max_dec_pic_buffering_minus1,
/// which is at most 15 (MaxDpbSize 16).
pub const MAX_REFS: usize = 16;
/// num_short_term_ref_pic_sets is at most 64.
const MAX_SPS_SETS: usize = 64;
/// num_long_term_ref_pics_sps is at most 32.
const MAX_LT_SPS: usize = 32;
/// SPSs kept at once (ids 0..=15 are legal; a stream uses one or two).
const SPS_SLOTS: usize = 4;
/// pps_pic_parameter_set_id is 0..=63.
const PPS_IDS: usize = 64;

pub const BLA_W_LP: u8 = 16;
pub const IDR_W_RADL: u8 = 19;
pub const IDR_N_LP: u8 = 20;
pub const CRA_NUT: u8 = 21;
const RSV_IRAP_VCL23: u8 = 23;
const SPS_NUT: u8 = 33;
const PPS_NUT: u8 = 34;
pub const EOS_NUT: u8 = 36;
pub const EOB_NUT: u8 = 37;

/// IRAP: BLA, IDR, CRA and the reserved IRAP types 22 and 23.
pub fn is_irap(nal_type: u8) -> bool {
    (BLA_W_LP..=RSV_IRAP_VCL23).contains(&nal_type)
}

pub fn is_idr(nal_type: u8) -> bool {
    nal_type == IDR_W_RADL || nal_type == IDR_N_LP
}

pub fn is_rasl(nal_type: u8) -> bool {
    nal_type == 8 || nal_type == 9
}

/// The slice NAL types this reader parses (the reserved VCL types are not).
fn is_slice(nal_type: u8) -> bool {
    matches!(nal_type, 0..=9 | 16..=21)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HevcError {
    /// The data ended inside the syntax.
    Truncated,
    /// A value outside its legal range, or syntax this reader does not handle.
    Syntax(&'static str),
    /// A slice names a PPS, or a PPS an SPS, that was not seen (or no longer has a slot).
    MissingParamSet,
    /// A picture before the first IRAP that starts a coded video sequence: its POC is unknown.
    BeforeIrap,
    /// The access unit holds no slice, or starts with a slice that is not its first.
    NoPicture,
}

impl fmt::Display for HevcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated => f.write_str("ran out of bits"),
            Self::Syntax(s) => f.write_str(s),
            Self::MissingParamSet => f.write_str("a parameter set that was not seen"),
            Self::BeforeIrap => f.write_str("a picture before the first IRAP"),
            Self::NoPicture => f.write_str("no first slice segment of a picture"),
        }
    }
}

impl std::error::Error for HevcError {}

type R<T> = Result<T, HevcError>;

// ---------------------------------------------------------------------------------------------
// Bits

/// Reads a NAL payload MSB first, dropping emulation prevention bytes (`00 00 03` loses its
/// `03`) as it goes.
pub struct Bits<'a> {
    data: &'a [u8],
    /// Next byte of `data` to load.
    pos: usize,
    cur: u8,
    /// Bits of `cur` not read yet.
    left: u8,
    /// Zero bytes just before `pos`.
    zeros: u8,
}

impl<'a> Bits<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0, cur: 0, left: 0, zeros: 0 }
    }

    fn load(&mut self) -> R<u8> {
        let b = *self.data.get(self.pos).ok_or(HevcError::Truncated)?;
        self.pos += 1;
        Ok(b)
    }

    pub fn bit(&mut self) -> R<u32> {
        if self.left == 0 {
            let mut b = self.load()?;
            if self.zeros >= 2 && b == 3 {
                self.zeros = 0;
                b = self.load()?;
            }
            self.zeros = if b == 0 { self.zeros.saturating_add(1) } else { 0 };
            self.cur = b;
            self.left = 8;
        }
        self.left -= 1;
        Ok(u32::from(self.cur >> self.left & 1))
    }

    pub fn flag(&mut self) -> R<bool> {
        Ok(self.bit()? == 1)
    }

    /// u(n), `n` <= 32.
    pub fn u(&mut self, n: u32) -> R<u32> {
        let mut v = 0u64;
        for _ in 0..n {
            v = v << 1 | u64::from(self.bit()?);
        }
        Ok(v as u32)
    }

    pub fn skip(&mut self, n: usize) -> R<()> {
        for _ in 0..n {
            self.bit()?;
        }
        Ok(())
    }

    /// ue(v).
    pub fn ue(&mut self) -> R<u32> {
        let mut zeros = 0;
        while self.bit()? == 0 {
            zeros += 1;
            if zeros > 32 {
                return Err(HevcError::Syntax("exp-Golomb code longer than 32 bits"));
            }
        }
        let v = (1u64 << zeros) - 1 + u64::from(self.u(zeros)?);
        u32::try_from(v).map_err(|_| HevcError::Syntax("ue(v) out of range"))
    }

    /// se(v).
    pub fn se(&mut self) -> R<i32> {
        let k = i64::from(self.ue()?);
        Ok(if k % 2 == 1 { (k + 1) / 2 } else { -(k / 2) } as i32)
    }
}

/// `ceil(log2(n))`, 0 for n <= 1.
fn ceil_log2(n: u32) -> u32 {
    if n <= 1 { 0 } else { 32 - (n - 1).leading_zeros() }
}

// ---------------------------------------------------------------------------------------------
// Annex-B

/// Index just past the next `00 00 01` at or after `from`.
fn next_start(data: &[u8], from: usize) -> Option<usize> {
    let mut i = from;
    while i + 3 <= data.len() {
        if data[i + 2] > 1 {
            i += 3;
        } else if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            return Some(i + 3);
        } else {
            i += 1;
        }
    }
    None
}

/// The NAL units of an Annex-B stream, without start codes (and without the zero bytes that
/// lead the next start code). Bytes before the first start code are ignored.
pub fn nal_units(data: &[u8]) -> NalUnits<'_> {
    NalUnits { data, next: next_start(data, 0) }
}

pub struct NalUnits<'a> {
    data: &'a [u8],
    next: Option<usize>,
}

impl<'a> Iterator for NalUnits<'a> {
    type Item = &'a [u8];

    fn next(&mut self) -> Option<&'a [u8]> {
        loop {
            let s = self.next?;
            let after = next_start(self.data, s);
            self.next = after;
            let mut e = after.map_or(self.data.len(), |n| n - 3);
            while e > s && self.data[e - 1] == 0 {
                e -= 1;
            }
            if e > s {
                return Some(&self.data[s..e]);
            }
        }
    }
}

/// The NAL type of the first slice NAL of an Annex-B access unit, read from its NAL header
/// alone (so even when its slice header does not parse).
pub fn first_slice_type(au: &[u8]) -> Option<u8> {
    nal_units(au).map(|n| (n[0] >> 1) & 0x3f).find(|&t| is_slice(t))
}

// ---------------------------------------------------------------------------------------------
// Short-term reference picture sets

/// A short-term reference picture set: `(delta POC to the current picture, used_by_curr_pic)`,
/// negative pictures nearest first, then positive ones nearest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rps {
    n_neg: u8,
    n_pos: u8,
    delta: [i32; MAX_REFS],
    used: [bool; MAX_REFS],
}

impl Default for Rps {
    fn default() -> Self {
        Self::EMPTY
    }
}

impl Rps {
    const EMPTY: Rps = Rps { n_neg: 0, n_pos: 0, delta: [0; MAX_REFS], used: [false; MAX_REFS] };

    pub fn num_delta_pocs(&self) -> usize {
        usize::from(self.n_neg + self.n_pos)
    }

    /// Every entry: the negative pictures, then the positive ones.
    pub fn entries(&self) -> impl Iterator<Item = (i32, bool)> + '_ {
        (0..self.num_delta_pocs()).map(|i| (self.delta[i], self.used[i]))
    }

    pub fn neg(&self) -> impl Iterator<Item = (i32, bool)> + '_ {
        self.entries().take(usize::from(self.n_neg))
    }

    pub fn pos(&self) -> impl Iterator<Item = (i32, bool)> + '_ {
        self.entries().skip(usize::from(self.n_neg))
    }

    fn push(&mut self, d: i32, used: bool, negative: bool) -> R<()> {
        let i = self.num_delta_pocs();
        if i == MAX_REFS {
            return Err(HevcError::Syntax("short-term RPS with more than 16 pictures"));
        }
        if negative && self.n_pos > 0 {
            return Err(HevcError::Syntax("negative RPS entry after a positive one"));
        }
        self.delta[i] = d;
        self.used[i] = used;
        if negative { self.n_neg += 1 } else { self.n_pos += 1 }
        Ok(())
    }

    /// The set predicted from this one (inter RPS prediction, 7-61 and 7-62): each picture
    /// moved by `delta_rps`, plus `delta_rps` itself as entry `num_delta_pocs()`; `used` and
    /// `use_delta` have one flag per entry of this set and one for that extra entry.
    fn predicted(&self, delta_rps: i32, used: &[bool], use_delta: &[bool]) -> R<Rps> {
        let mut out = Rps::EMPTY;
        let n = self.num_delta_pocs();
        let (nneg, npos) = (usize::from(self.n_neg), usize::from(self.n_pos));
        let d = |j: usize| self.delta[j] + delta_rps;
        // (7-61): negative pictures, from the reference set's positive ones nearest the current
        // picture, then deltaRps itself, then its negative ones.
        for j in (0..npos).rev() {
            if d(nneg + j) < 0 && use_delta[nneg + j] {
                out.push(d(nneg + j), used[nneg + j], true)?;
            }
        }
        if delta_rps < 0 && use_delta[n] {
            out.push(delta_rps, used[n], true)?;
        }
        for j in 0..nneg {
            if d(j) < 0 && use_delta[j] {
                out.push(d(j), used[j], true)?;
            }
        }
        // (7-62): the same for positive pictures.
        for j in (0..nneg).rev() {
            if d(j) > 0 && use_delta[j] {
                out.push(d(j), used[j], false)?;
            }
        }
        if delta_rps > 0 && use_delta[n] {
            out.push(delta_rps, used[n], false)?;
        }
        for j in 0..npos {
            if d(nneg + j) > 0 && use_delta[nneg + j] {
                out.push(d(nneg + j), used[nneg + j], false)?;
            }
        }
        Ok(out)
    }
}

/// st_ref_pic_set(`idx`) (7.3.7) with `sets` the SPS's sets so far; `idx == sets.len()` in a
/// slice header is the slice's own set.
fn st_ref_pic_set(b: &mut Bits, idx: usize, num_sets: usize, sets: &[Rps]) -> R<Rps> {
    let inter = idx != 0 && b.flag()?;
    let mut out = Rps::EMPTY;
    if !inter {
        let (nn, np) = (b.ue()? as usize, b.ue()? as usize);
        if nn + np > MAX_REFS {
            return Err(HevcError::Syntax("short-term RPS with more than 16 pictures"));
        }
        let mut acc = 0i32;
        for _ in 0..nn {
            acc -= b.ue()? as i32 + 1;
            out.push(acc, b.flag()?, true)?;
        }
        acc = 0;
        for _ in 0..np {
            acc += b.ue()? as i32 + 1;
            out.push(acc, b.flag()?, false)?;
        }
        return Ok(out);
    }
    let delta_idx = if idx == num_sets { b.ue()? as usize + 1 } else { 1 };
    let r = sets.get(idx.wrapping_sub(delta_idx)).ok_or(HevcError::Syntax("st_ref_pic_set: RefRpsIdx out of range"))?;
    let sign = b.bit()?;
    let abs = b.ue()? as i32 + 1;
    let delta_rps = if sign == 1 { -abs } else { abs };
    let n = r.num_delta_pocs();
    let (mut used, mut use_delta) = ([false; MAX_REFS + 1], [true; MAX_REFS + 1]);
    for j in 0..=n {
        used[j] = b.flag()?;
        if !used[j] {
            use_delta[j] = b.flag()?;
        }
    }
    r.predicted(delta_rps, &used[..=n], &use_delta[..=n])
}

// ---------------------------------------------------------------------------------------------
// Parameter sets

#[derive(Debug, Clone)]
struct Sps {
    id: u32,
    separate_colour_plane: bool,
    log2_max_poc_lsb: u32,
    rps_sets: [Rps; MAX_SPS_SETS],
    num_sets: usize,
    long_term_present: bool,
    /// Entries of the SPS's long-term candidate list.
    num_lt_sps: u32,
    /// used_by_curr_pic_lt_sps_flag of each candidate.
    lt_sps_used: [bool; MAX_LT_SPS],
}

impl Sps {
    fn sets(&self) -> &[Rps] {
        &self.rps_sets[..self.num_sets]
    }
}

/// profile_tier_level(1, `max_sub_layers_minus1`): skipped over.
fn profile_tier_level(b: &mut Bits, max_sub_layers_minus1: u32) -> R<()> {
    // general: 2 + 1 + 5, 32 compatibility flags, 4 flags, 43 + 1 bits, level_idc.
    b.skip(88 + 8)?;
    let (mut prof, mut lvl) = ([false; 8], [false; 8]);
    for i in 0..max_sub_layers_minus1 as usize {
        prof[i] = b.flag()?;
        lvl[i] = b.flag()?;
    }
    if max_sub_layers_minus1 > 0 {
        b.skip(2 * (8 - max_sub_layers_minus1 as usize))?;
    }
    for i in 0..max_sub_layers_minus1 as usize {
        if prof[i] {
            b.skip(88)?;
        }
        if lvl[i] {
            b.skip(8)?;
        }
    }
    Ok(())
}

/// scaling_list_data() (7.3.4): skipped over.
fn scaling_list_data(b: &mut Bits) -> R<()> {
    for size_id in 0..4 {
        for _matrix_id in (0..6).step_by(if size_id == 3 { 3 } else { 1 }) {
            if !b.flag()? {
                b.ue()?;
            } else {
                if size_id > 1 {
                    b.se()?;
                }
                for _ in 0..64.min(1 << (4 + (size_id << 1))) {
                    b.se()?;
                }
            }
        }
    }
    Ok(())
}

/// SPS (7.3.2.2) up to the long-term reference pictures into `s`. `payload` starts after the NAL
/// header.
fn parse_sps(payload: &[u8], s: &mut Sps) -> R<()> {
    let b = &mut Bits::new(payload);
    b.skip(4)?; // sps_video_parameter_set_id
    let max_sub_layers_minus1 = b.u(3)?;
    if max_sub_layers_minus1 > 6 {
        return Err(HevcError::Syntax("sps_max_sub_layers_minus1 above 6"));
    }
    b.skip(1)?; // sps_temporal_id_nesting_flag
    profile_tier_level(b, max_sub_layers_minus1)?;
    s.id = b.ue()?;
    if s.id > 15 {
        return Err(HevcError::Syntax("sps_seq_parameter_set_id above 15"));
    }
    let chroma_format_idc = b.ue()?;
    s.separate_colour_plane = chroma_format_idc == 3 && b.flag()?;
    b.ue()?; // pic_width_in_luma_samples
    b.ue()?; // pic_height_in_luma_samples
    if b.flag()? {
        for _ in 0..4 {
            b.ue()?; // conformance window offsets
        }
    }
    b.ue()?; // bit_depth_luma_minus8
    b.ue()?; // bit_depth_chroma_minus8
    let log2_max_lsb_minus4 = b.ue()?;
    if log2_max_lsb_minus4 > 12 {
        return Err(HevcError::Syntax("log2_max_pic_order_cnt_lsb_minus4 above 12"));
    }
    s.log2_max_poc_lsb = log2_max_lsb_minus4 + 4;
    let ordering_info_for_all = b.flag()?;
    let first = if ordering_info_for_all { 0 } else { max_sub_layers_minus1 };
    for _ in first..=max_sub_layers_minus1 {
        b.ue()?; // max_dec_pic_buffering_minus1
        b.ue()?; // max_num_reorder_pics
        b.ue()?; // max_latency_increase_plus1
    }
    let log2_min_cb = b.ue()? + 3;
    if log2_min_cb + b.ue()? > 6 {
        return Err(HevcError::Syntax("CtbLog2SizeY above 6"));
    }
    b.ue()?; // log2_min_luma_transform_block_size_minus2
    b.ue()?; // log2_diff_max_min_luma_transform_block_size
    b.ue()?; // max_transform_hierarchy_depth_inter
    b.ue()?; // max_transform_hierarchy_depth_intra
    if b.flag()? && b.flag()? {
        scaling_list_data(b)?; // scaling_list_enabled_flag, sps_scaling_list_data_present_flag
    }
    b.skip(2)?; // amp_enabled_flag, sample_adaptive_offset_enabled_flag
    if b.flag()? {
        // pcm_enabled_flag
        b.skip(8)?;
        b.ue()?;
        b.ue()?;
        b.skip(1)?;
    }
    let num_sets = b.ue()? as usize;
    if num_sets > MAX_SPS_SETS {
        return Err(HevcError::Syntax("num_short_term_ref_pic_sets above 64"));
    }
    s.num_sets = 0;
    for i in 0..num_sets {
        let set = st_ref_pic_set(b, i, num_sets, s.sets())?;
        s.rps_sets[i] = set;
        s.num_sets = i + 1;
    }
    s.long_term_present = b.flag()?;
    s.num_lt_sps = 0;
    if s.long_term_present {
        let n = b.ue()?;
        if n as usize > MAX_LT_SPS {
            return Err(HevcError::Syntax("num_long_term_ref_pics_sps above 32"));
        }
        for i in 0..n as usize {
            b.skip(s.log2_max_poc_lsb as usize)?; // lt_ref_pic_poc_lsb_sps
            s.lt_sps_used[i] = b.flag()?; // used_by_curr_pic_lt_sps_flag
        }
        s.num_lt_sps = n;
    }
    Ok(()) // sps_temporal_mvp_enabled_flag and the rest: not needed
}

#[derive(Debug, Clone, Copy)]
struct Pps {
    sps_id: u32,
    output_flag_present: bool,
    num_extra_slice_header_bits: u32,
}

/// PPS (7.3.2.3) up to num_extra_slice_header_bits: its id and the set.
fn parse_pps(payload: &[u8]) -> R<(usize, Pps)> {
    let b = &mut Bits::new(payload);
    let id = b.ue()? as usize;
    let sps_id = b.ue()?;
    if id >= PPS_IDS || sps_id > 15 {
        return Err(HevcError::Syntax("PPS or SPS id out of range"));
    }
    b.skip(1)?; // dependent_slice_segments_enabled_flag: only later slice segments use it
    let output_flag_present = b.flag()?;
    let num_extra_slice_header_bits = b.u(3)?;
    Ok((id, Pps { sps_id, output_flag_present, num_extra_slice_header_bits }))
}

// ---------------------------------------------------------------------------------------------
// Slice segment headers

/// What a first slice segment header says, up to the long-term entries.
#[derive(Debug, Clone, Copy, Default)]
struct Slice {
    poc_lsb: u32,
    /// `None` for an IDR, which has no RPS in its header.
    rps: Option<Rps>,
    /// Long-term entries (SPS candidates and explicit ones); parsed, not resolved to POCs.
    long_term: u32,
    /// How many of them have used_by_curr_pic_lt set.
    long_term_used: u32,
}

/// The slice segment header (7.3.6.1) of a picture's first slice; `payload` starts after the
/// NAL header and holds at least the header.
fn parse_first_slice(b: &mut Bits, nal_type: u8, pps: &Pps, sps: &Sps) -> R<Slice> {
    let mut s = Slice::default();
    // dependent_slice_segment_flag and slice_segment_address are absent in a first slice.
    b.skip(pps.num_extra_slice_header_bits as usize)?;
    b.ue()?; // slice_type
    if pps.output_flag_present {
        b.skip(1)?; // pic_output_flag
    }
    if sps.separate_colour_plane {
        b.skip(2)?; // colour_plane_id
    }
    if is_idr(nal_type) {
        return Ok(s);
    }
    s.poc_lsb = b.u(sps.log2_max_poc_lsb)?;
    let sets = sps.sets();
    s.rps = Some(if !b.flag()? {
        st_ref_pic_set(b, sets.len(), sets.len(), sets)?
    } else {
        let idx = if sets.len() > 1 { b.u(ceil_log2(sets.len() as u32))? as usize } else { 0 };
        *sets.get(idx).ok_or(HevcError::Syntax("short_term_ref_pic_set_idx out of range"))?
    });
    if sps.long_term_present {
        let num_lt_sps = if sps.num_lt_sps > 0 { b.ue()? } else { 0 };
        let num_lt_pics = b.ue()?;
        if num_lt_sps > sps.num_lt_sps || num_lt_pics > 32 {
            return Err(HevcError::Syntax("too many long-term pictures"));
        }
        for i in 0..num_lt_sps + num_lt_pics {
            let used = if i < num_lt_sps {
                let idx = if sps.num_lt_sps > 1 { b.u(ceil_log2(sps.num_lt_sps))? as usize } else { 0 }; // lt_idx_sps
                *sps.lt_sps_used[..sps.num_lt_sps as usize].get(idx).ok_or(HevcError::Syntax("lt_idx_sps out of range"))?
            } else {
                b.skip(sps.log2_max_poc_lsb as usize)?; // poc_lsb_lt
                b.flag()? // used_by_curr_pic_lt_flag
            };
            s.long_term_used += u32::from(used);
            if b.flag()? {
                b.ue()?; // delta_poc_msb_cycle_lt
            }
        }
        s.long_term = num_lt_sps + num_lt_pics;
    }
    Ok(s)
}

// ---------------------------------------------------------------------------------------------
// POC

#[derive(Debug, Clone, Copy)]
struct PocState {
    /// prevTid0Pic's slice_pic_order_cnt_lsb and PicOrderCntMsb.
    prev_lsb: u32,
    prev_msb: i64,
    /// An IRAP picture with NoRaslOutputFlag has been seen: the POC chain is known.
    started: bool,
    /// The next picture starts a sequence regardless of type (stream start, after end of
    /// sequence).
    pending_start: bool,
}

impl PocState {
    const START: PocState = PocState { prev_lsb: 0, prev_msb: 0, started: false, pending_start: true };
}

/// PicOrderCntVal (8.3.1) of a picture of `nal_type` / `temporal_id` with `poc_lsb`, updating
/// `st`. `no_rasl_output` is NoRaslOutputFlag of an IRAP picture.
fn derive_poc(st: &mut PocState, nal_type: u8, temporal_id: u8, poc_lsb: u32, max_lsb: u32, no_rasl_output: bool) -> i64 {
    let msb = if is_irap(nal_type) && no_rasl_output {
        0
    } else {
        let (lsb, p_lsb, p_msb) = (i64::from(poc_lsb), i64::from(st.prev_lsb), st.prev_msb);
        let m = i64::from(max_lsb);
        if lsb < p_lsb && p_lsb - lsb >= m / 2 {
            p_msb + m
        } else if lsb > p_lsb && lsb - p_lsb > m / 2 {
            p_msb - m
        } else {
            p_msb
        }
    };
    // prevTid0Pic: temporal id 0, and neither RASL, RADL nor a sub-layer non-reference picture.
    let sub_layer_non_ref = nal_type <= 14 && nal_type.is_multiple_of(2);
    if temporal_id == 0 && !is_rasl(nal_type) && !(6..=7).contains(&nal_type) && !sub_layer_non_ref {
        st.prev_lsb = poc_lsb;
        st.prev_msb = msb;
    }
    msb + i64::from(poc_lsb)
}

// ---------------------------------------------------------------------------------------------
// Pictures

/// Up to [`MAX_REFS`] POCs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Pocs {
    n: u8,
    v: [i64; MAX_REFS],
}

impl Pocs {
    /// The first [`MAX_REFS`] of `pocs`.
    pub fn from_slice(pocs: &[i64]) -> Self {
        let mut p = Self::default();
        pocs.iter().for_each(|&x| p.push(x));
        p
    }

    pub fn as_slice(&self) -> &[i64] {
        &self.v[..usize::from(self.n)]
    }

    /// Never more than [`MAX_REFS`]: they come from one RPS.
    fn push(&mut self, poc: i64) {
        if let Some(slot) = self.v.get_mut(usize::from(self.n)) {
            *slot = poc;
            self.n += 1;
        }
    }
}

/// One picture: what its first slice segment header says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pic {
    pub nal_type: u8,
    /// PicOrderCntVal; meaningful only when `chain_known`.
    pub poc: i64,
    /// An IRAP that starts a coded video sequence came first, so `poc` and the reference POCs
    /// are known. [`HevcRefs::picture`] returns only pictures where it holds.
    pub chain_known: bool,
    pub irap: bool,
    /// An IRAP with NoRaslOutputFlag: IDR, BLA, or a CRA first in the stream or after an end
    /// of sequence. Pictures before it in decode order are no reference for anything after.
    pub starts_sequence: bool,
    /// slice_pic_order_cnt_lsb; `None` for an IDR.
    pub poc_lsb: Option<u32>,
    /// The slice header's short-term RPS; `None` for an IDR.
    pub rps: Option<Rps>,
    /// POCs of the short-term RPS entries the picture predicts from (used_by_curr_pic), when
    /// `chain_known`.
    pub used_st: Pocs,
    /// Long-term entries, and how many of them the picture predicts from.
    pub long_term: u32,
    pub long_term_used: u32,
    /// MaxPicOrderCntLsb of its SPS. POC MSB inference (8.3.1) holds only while the previous
    /// picture of temporal id 0 is less than half of it away.
    pub max_poc_lsb: u32,
}

impl Pic {
    /// The picture predicts from a long-term picture (not resolved to a POC here).
    pub fn used_lt(&self) -> bool {
        self.long_term_used > 0
    }
}

/// What one NAL unit was.
// Returned by value and matched at once; boxing the picture would allocate per access unit.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Nal {
    /// SPS or PPS, now stored.
    ParamSet,
    /// End of sequence or end of bitstream: the next picture starts a sequence.
    EndOfSequence,
    /// The first slice segment of a picture.
    Picture(Pic),
    /// A later slice segment of the current picture (only its first bit is read).
    SliceSegment,
    /// Anything else (VPS, SEI, AUD, reserved types, layers above 0).
    Other,
}

/// Parameter sets and the POC chain of one H.265 stream. Allocates nothing after `new`.
pub struct HevcRefs {
    sps: [Option<Sps>; SPS_SLOTS],
    /// The next slot to overwrite when all are taken by other ids.
    sps_victim: usize,
    pps: [Option<Pps>; PPS_IDS],
    poc: PocState,
}

impl Default for HevcRefs {
    fn default() -> Self {
        Self::new()
    }
}

impl HevcRefs {
    pub fn new() -> Self {
        Self { sps: Default::default(), sps_victim: 0, pps: [None; PPS_IDS], poc: PocState::START }
    }

    /// The parameter sets of a profile header (Annex-B VPS, SPS, PPS). The POC chain carries on.
    pub fn configure(&mut self, header: &[u8]) -> R<()> {
        for nal in nal_units(header) {
            self.nal(nal)?;
        }
        Ok(())
    }

    /// The first picture of an Annex-B access unit: parameter sets before it are stored, and
    /// its slice header is parsed. Only the bytes up to the end of that header are read.
    pub fn picture(&mut self, au: &[u8]) -> R<Pic> {
        let mut at = next_start(au, 0);
        while let Some(s) = at {
            let Some(&h) = au.get(s) else { break };
            let t = (h >> 1) & 0x3f;
            if is_slice(t) {
                // The rest of the AU: the header parse stops long before its end.
                return match self.nal(&au[s..])? {
                    Nal::Picture(p) if p.chain_known => Ok(p),
                    Nal::Picture(_) => Err(HevcError::BeforeIrap),
                    _ => Err(HevcError::NoPicture),
                };
            }
            at = next_start(au, s);
            let mut e = at.map_or(au.len(), |n| n - 3);
            while e > s && au[e - 1] == 0 {
                e -= 1;
            }
            self.nal(&au[s..e])?;
        }
        Err(HevcError::NoPicture)
    }

    /// One NAL unit (without its start code).
    pub fn nal(&mut self, nal: &[u8]) -> R<Nal> {
        let [h0, h1, ..] = *nal else { return Ok(Nal::Other) };
        let nal_type = (h0 >> 1) & 0x3f;
        let layer = (h0 & 1) << 5 | h1 >> 3;
        let temporal_id = (h1 & 7).saturating_sub(1);
        if layer != 0 {
            return Ok(Nal::Other);
        }
        let payload = &nal[2..];
        match nal_type {
            SPS_NUT => {
                self.store_sps(payload)?;
                Ok(Nal::ParamSet)
            }
            PPS_NUT => {
                let (id, pps) = parse_pps(payload)?;
                self.pps[id] = Some(pps);
                Ok(Nal::ParamSet)
            }
            EOS_NUT | EOB_NUT => {
                self.poc.pending_start = true;
                Ok(Nal::EndOfSequence)
            }
            t if is_slice(t) => self.slice(t, temporal_id, payload),
            _ => Ok(Nal::Other),
        }
    }

    fn store_sps(&mut self, payload: &[u8]) -> R<()> {
        // Stored only once it parsed whole: a bad SPS leaves the slots as they were.
        let mut s = Sps {
            id: 0,
            separate_colour_plane: false,
            log2_max_poc_lsb: 4,
            rps_sets: [Rps::EMPTY; MAX_SPS_SETS],
            num_sets: 0,
            long_term_present: false,
            num_lt_sps: 0,
            lt_sps_used: [false; MAX_LT_SPS],
        };
        parse_sps(payload, &mut s)?;
        let slot = match self.sps.iter().position(|x| x.as_ref().is_some_and(|x| x.id == s.id)) {
            Some(i) => i,
            None => match self.sps.iter().position(Option::is_none) {
                Some(i) => i,
                None => {
                    let i = self.sps_victim;
                    self.sps_victim = (i + 1) % SPS_SLOTS;
                    i
                }
            },
        };
        self.sps[slot] = Some(s);
        Ok(())
    }

    fn slice(&mut self, nal_type: u8, temporal_id: u8, payload: &[u8]) -> R<Nal> {
        let b = &mut Bits::new(payload);
        if !b.flag()? {
            return Ok(Nal::SliceSegment);
        }
        let irap = is_irap(nal_type);
        if irap {
            b.skip(1)?; // no_output_of_prior_pics_flag
        }
        let pps_id = b.ue()? as usize;
        let pps = *self.pps.get(pps_id).and_then(Option::as_ref).ok_or(HevcError::MissingParamSet)?;
        let sps =
            self.sps.iter().flatten().find(|s| s.id == pps.sps_id).ok_or(HevcError::MissingParamSet)?;
        let s = parse_first_slice(b, nal_type, &pps, sps)?;
        let max_lsb = 1u32 << sps.log2_max_poc_lsb;
        // NoRaslOutputFlag: IDR and BLA always; a CRA at the stream start or after an end of
        // sequence.
        let starts_sequence = irap && (nal_type != CRA_NUT || self.poc.pending_start);
        if starts_sequence {
            self.poc.started = true;
            self.poc.pending_start = false;
        }
        let mut pic = Pic {
            nal_type,
            poc: 0,
            chain_known: self.poc.started,
            irap,
            starts_sequence,
            poc_lsb: s.rps.map(|_| s.poc_lsb),
            rps: s.rps,
            used_st: Pocs::default(),
            long_term: s.long_term,
            long_term_used: s.long_term_used,
            max_poc_lsb: max_lsb,
        };
        if pic.chain_known {
            pic.poc = derive_poc(&mut self.poc, nal_type, temporal_id, s.poc_lsb, max_lsb, starts_sequence);
            if let Some(rps) = &s.rps {
                for (d, used) in rps.entries() {
                    if used {
                        pic.used_st.push(pic.poc + i64::from(d));
                    }
                }
            }
        }
        Ok(Nal::Picture(pic))
    }
}

#[cfg(test)]
#[path = "hevc/tests.rs"]
mod tests;
