//! `rp hevc-refs <file.h265>`: which pictures does each access unit of an Annex-B HEVC dump
//! reference, and which of those never appear in the dump?
//!
//! Built to measure what the console does after the client reports a lost frame without asking
//! for an IDR: drop an access unit (or let `rp stream --drop-frame-every N` do it) and see
//! whether, and for how many frames, later pictures still list the lost POC in their
//! reference picture set.
//!
//! Self-contained: bit reader with exp-Golomb, emulation-prevention removal, Annex-B splitter,
//! and the H.265 parameter-set and slice-header syntax up to the short-term RPS (SPS 7.3.2.2,
//! PPS 7.3.2.3, slice segment header 7.3.6.1, st_ref_pic_set 7.3.7), with POC per 8.3.1.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

pub fn run(rest: &[&str]) -> Result<(), String> {
    let [path] = rest else {
        return Err("usage: rp hevc-refs <file.h265>".into());
    };
    let data = std::fs::read(path).map_err(|e| format!("read {path}: {e}"))?;
    print!("{}", render(&analyze(&data)?));
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Bits

/// Reads an RBSP (emulation prevention already removed) MSB first.
struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
}

type R<T> = Result<T, String>;

impl<'a> Bits<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn bit(&mut self) -> R<u32> {
        let byte = *self.data.get(self.pos / 8).ok_or("ran out of bits")?;
        let b = (byte >> (7 - self.pos % 8)) & 1;
        self.pos += 1;
        Ok(b as u32)
    }

    fn flag(&mut self) -> R<bool> {
        Ok(self.bit()? == 1)
    }

    /// `n` <= 32 bits, u(n).
    fn u(&mut self, n: u32) -> R<u32> {
        let mut v = 0u64;
        for _ in 0..n {
            v = v << 1 | self.bit()? as u64;
        }
        Ok(v as u32)
    }

    fn skip(&mut self, n: usize) -> R<()> {
        if self.pos + n > self.data.len() * 8 {
            return Err("ran out of bits".into());
        }
        self.pos += n;
        Ok(())
    }

    /// ue(v).
    fn ue(&mut self) -> R<u32> {
        let mut zeros = 0;
        while self.bit()? == 0 {
            zeros += 1;
            if zeros > 32 {
                return Err("exp-Golomb code longer than 32 bits".into());
            }
        }
        let v = (1u64 << zeros) - 1 + self.u(zeros)? as u64;
        u32::try_from(v).map_err(|_| "ue(v) out of range".to_string())
    }

    /// se(v).
    fn se(&mut self) -> R<i32> {
        let k = self.ue()? as i64;
        Ok(if k % 2 == 1 { (k + 1) / 2 } else { -(k / 2) } as i32)
    }
}

/// `ceil(log2(n))`, 0 for n <= 1.
fn ceil_log2(n: u32) -> u32 {
    if n <= 1 { 0 } else { 32 - (n - 1).leading_zeros() }
}

/// RBSP of a NAL payload (after the two header bytes): `00 00 03` loses its `03`.
fn unescape(payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len());
    let mut zeros = 0;
    for &b in payload {
        if zeros >= 2 && b == 3 {
            zeros = 0;
            continue;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        out.push(b);
    }
    out
}

/// The NAL units of an Annex-B stream, without start codes (and without the zero bytes that
/// lead the next start code). Bytes before the first start code are ignored.
fn split_annexb(data: &[u8]) -> Vec<&[u8]> {
    let mut starts = vec![];
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            starts.push(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut nals = vec![];
    for (k, &s) in starts.iter().enumerate() {
        let mut e = starts.get(k + 1).map_or(data.len(), |&n| n - 3);
        while e > s && data[e - 1] == 0 {
            e -= 1;
        }
        if e > s {
            nals.push(&data[s..e]);
        }
    }
    nals
}

// ---------------------------------------------------------------------------------------------
// Parameter sets

/// A short-term reference picture set: `(delta POC to the current picture, used_by_curr_pic)`,
/// negative pictures nearest first, then positive ones nearest first.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Rps {
    neg: Vec<(i32, bool)>,
    pos: Vec<(i32, bool)>,
}

impl Rps {
    fn num_delta_pocs(&self) -> usize {
        self.neg.len() + self.pos.len()
    }
}

/// st_ref_pic_set(`idx`) (7.3.7) with `sets` the SPS's sets so far; `idx == num_sets` is the
/// slice header's own set.
fn st_ref_pic_set(b: &mut Bits, idx: usize, num_sets: usize, sets: &[Rps]) -> R<Rps> {
    let inter = idx != 0 && b.flag()?;
    if !inter {
        let (nn, np) = (b.ue()?, b.ue()?);
        if nn > 16 || np > 16 {
            return Err(format!("st_ref_pic_set: {nn} negative and {np} positive pictures"));
        }
        let mut rps = Rps::default();
        let mut acc = 0i32;
        for _ in 0..nn {
            acc -= b.ue()? as i32 + 1;
            rps.neg.push((acc, b.flag()?));
        }
        acc = 0;
        for _ in 0..np {
            acc += b.ue()? as i32 + 1;
            rps.pos.push((acc, b.flag()?));
        }
        return Ok(rps);
    }
    let delta_idx = if idx == num_sets { b.ue()? as usize + 1 } else { 1 };
    let r = sets.get(idx.wrapping_sub(delta_idx)).ok_or("st_ref_pic_set: RefRpsIdx out of range")?;
    let sign = b.bit()?;
    let abs = b.ue()? as i32 + 1;
    let delta_rps = if sign == 1 { -abs } else { abs };
    let n = r.num_delta_pocs();
    let (mut used, mut use_delta) = (vec![false; n + 1], vec![true; n + 1]);
    for j in 0..=n {
        used[j] = b.flag()?;
        if !used[j] {
            use_delta[j] = b.flag()?;
        }
    }
    let nneg = r.neg.len();
    let mut out = Rps::default();
    // (7-61): negative pictures, from the reference set's positive ones nearest the current
    // picture, then deltaRps itself, then its negative ones.
    for j in (0..r.pos.len()).rev() {
        let d = r.pos[j].0 + delta_rps;
        if d < 0 && use_delta[nneg + j] {
            out.neg.push((d, used[nneg + j]));
        }
    }
    if delta_rps < 0 && use_delta[n] {
        out.neg.push((delta_rps, used[n]));
    }
    for j in 0..nneg {
        let d = r.neg[j].0 + delta_rps;
        if d < 0 && use_delta[j] {
            out.neg.push((d, used[j]));
        }
    }
    // (7-62): the same for positive pictures.
    for j in (0..nneg).rev() {
        let d = r.neg[j].0 + delta_rps;
        if d > 0 && use_delta[j] {
            out.pos.push((d, used[j]));
        }
    }
    if delta_rps > 0 && use_delta[n] {
        out.pos.push((delta_rps, used[n]));
    }
    for j in 0..r.pos.len() {
        let d = r.pos[j].0 + delta_rps;
        if d > 0 && use_delta[nneg + j] {
            out.pos.push((d, used[nneg + j]));
        }
    }
    Ok(out)
}

#[derive(Debug, Default)]
struct Sps {
    chroma_format_idc: u32,
    separate_colour_plane: bool,
    width: u32,
    height: u32,
    log2_max_poc_lsb: u32,
    /// CtbLog2SizeY.
    log2_ctb: u32,
    rps_sets: Vec<Rps>,
    long_term_present: bool,
    /// Entries of the SPS's long-term candidate list.
    num_lt_sps: u32,
    /// used_by_curr_pic_lt_sps_flag of each candidate.
    lt_sps_used: Vec<bool>,
    temporal_mvp: bool,
}

impl Sps {
    fn pic_size_in_ctbs(&self) -> u32 {
        let ctb = 1u32 << self.log2_ctb;
        self.width.div_ceil(ctb) * self.height.div_ceil(ctb)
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

/// SPS (7.3.2.2) up to sps_temporal_mvp_enabled_flag. `rbsp` starts after the NAL header.
fn parse_sps(rbsp: &[u8]) -> R<(u32, Sps)> {
    let b = &mut Bits::new(rbsp);
    let mut s = Sps::default();
    b.skip(4)?; // sps_video_parameter_set_id
    let max_sub_layers_minus1 = b.u(3)?;
    b.skip(1)?; // sps_temporal_id_nesting_flag
    profile_tier_level(b, max_sub_layers_minus1)?;
    let id = b.ue()?;
    s.chroma_format_idc = b.ue()?;
    if s.chroma_format_idc == 3 {
        s.separate_colour_plane = b.flag()?;
    }
    s.width = b.ue()?;
    s.height = b.ue()?;
    if b.flag()? {
        for _ in 0..4 {
            b.ue()?; // conformance window offsets
        }
    }
    b.ue()?; // bit_depth_luma_minus8
    b.ue()?; // bit_depth_chroma_minus8
    let log2_max_lsb_minus4 = b.ue()?;
    if log2_max_lsb_minus4 > 12 {
        return Err(format!("log2_max_pic_order_cnt_lsb_minus4 {log2_max_lsb_minus4}"));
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
    s.log2_ctb = log2_min_cb + b.ue()?;
    if s.log2_ctb > 6 {
        return Err(format!("CtbLog2SizeY {}", s.log2_ctb));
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
    let num_sets = b.ue()?;
    if num_sets > 64 {
        return Err(format!("num_short_term_ref_pic_sets {num_sets}"));
    }
    for i in 0..num_sets as usize {
        let set = st_ref_pic_set(b, i, num_sets as usize, &s.rps_sets)?;
        s.rps_sets.push(set);
    }
    s.long_term_present = b.flag()?;
    if s.long_term_present {
        s.num_lt_sps = b.ue()?;
        if s.num_lt_sps > 32 {
            return Err(format!("num_long_term_ref_pics_sps {}", s.num_lt_sps));
        }
        for _ in 0..s.num_lt_sps {
            b.skip(s.log2_max_poc_lsb as usize)?; // lt_ref_pic_poc_lsb_sps
            s.lt_sps_used.push(b.flag()?); // used_by_curr_pic_lt_sps_flag
        }
    }
    s.temporal_mvp = b.flag()?;
    Ok((id, s))
}

#[derive(Debug)]
struct Pps {
    sps_id: u32,
    dependent_slice_segments_enabled: bool,
    output_flag_present: bool,
    num_extra_slice_header_bits: u32,
}

/// PPS (7.3.2.3) up to num_extra_slice_header_bits.
fn parse_pps(rbsp: &[u8]) -> R<(u32, Pps)> {
    let b = &mut Bits::new(rbsp);
    let id = b.ue()?;
    let sps_id = b.ue()?;
    let dependent_slice_segments_enabled = b.flag()?;
    let output_flag_present = b.flag()?;
    let num_extra_slice_header_bits = b.u(3)?;
    Ok((id, Pps { sps_id, dependent_slice_segments_enabled, output_flag_present, num_extra_slice_header_bits }))
}

// ---------------------------------------------------------------------------------------------
// Slice segment headers

const BLA_W_LP: u8 = 16;
const IDR_W_RADL: u8 = 19;
const IDR_N_LP: u8 = 20;
const CRA_NUT: u8 = 21;
const RSV_IRAP_VCL23: u8 = 23;
const EOS_NUT: u8 = 36;
const EOB_NUT: u8 = 37;

fn is_irap(t: u8) -> bool {
    (BLA_W_LP..=RSV_IRAP_VCL23).contains(&t)
}

fn is_idr(t: u8) -> bool {
    t == IDR_W_RADL || t == IDR_N_LP
}

fn is_rasl(t: u8) -> bool {
    t == 8 || t == 9
}

/// What a slice segment header says, up to the short-term RPS.
#[derive(Debug, Default)]
struct Slice {
    nal_type: u8,
    temporal_id: u8,
    first_in_pic: bool,
    dependent: bool,
    segment_address: u32,
    pps_id: u32,
    slice_type: u32,
    poc_lsb: u32,
    /// `None` for an IDR, which has no RPS in its header.
    rps: Option<Rps>,
    /// Long-term entries (SPS candidates and explicit ones); parsed, not resolved to POCs.
    long_term: u32,
    /// How many of them have used_by_curr_pic_lt set.
    long_term_used: u32,
}

fn parse_slice(
    nal_type: u8,
    temporal_id: u8,
    rbsp: &[u8],
    spss: &BTreeMap<u32, Sps>,
    ppss: &BTreeMap<u32, Pps>,
) -> R<Slice> {
    let b = &mut Bits::new(rbsp);
    let mut s = Slice { nal_type, temporal_id, first_in_pic: b.flag()?, ..Default::default() };
    if is_irap(nal_type) {
        b.skip(1)?; // no_output_of_prior_pics_flag
    }
    s.pps_id = b.ue()?;
    let pps = ppss.get(&s.pps_id).ok_or_else(|| format!("slice uses PPS {} that was not seen", s.pps_id))?;
    let sps = spss.get(&pps.sps_id).ok_or_else(|| format!("PPS {} uses SPS {} that was not seen", s.pps_id, pps.sps_id))?;
    if !s.first_in_pic {
        s.dependent = pps.dependent_slice_segments_enabled && b.flag()?;
        s.segment_address = b.u(ceil_log2(sps.pic_size_in_ctbs()))?;
    }
    if s.dependent {
        return Ok(s);
    }
    b.skip(pps.num_extra_slice_header_bits as usize)?;
    s.slice_type = b.ue()?;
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
    let num_sets = sps.rps_sets.len();
    s.rps = Some(if !b.flag()? {
        st_ref_pic_set(b, num_sets, num_sets, &sps.rps_sets)?
    } else {
        let idx = if num_sets > 1 { b.u(ceil_log2(num_sets as u32))? as usize } else { 0 };
        sps.rps_sets.get(idx).ok_or("short_term_ref_pic_set_idx out of range")?.clone()
    });
    if sps.long_term_present {
        let num_lt_sps = if sps.num_lt_sps > 0 { b.ue()? } else { 0 };
        let num_lt_pics = b.ue()?;
        if num_lt_sps > sps.num_lt_sps || num_lt_pics > 32 {
            return Err(format!("{num_lt_sps} + {num_lt_pics} long-term pictures"));
        }
        for i in 0..num_lt_sps + num_lt_pics {
            let used = if i < num_lt_sps {
                let idx = if sps.num_lt_sps > 1 { b.u(ceil_log2(sps.num_lt_sps))? as usize } else { 0 }; // lt_idx_sps
                *sps.lt_sps_used.get(idx).ok_or("lt_idx_sps out of range")?
            } else {
                b.skip(sps.log2_max_poc_lsb as usize)?; // poc_lsb_lt
                b.flag()? // used_by_curr_pic_lt_flag
            };
            s.long_term_used += used as u32;
            if b.flag()? {
                b.ue()?; // delta_poc_msb_cycle_lt
            }
        }
        s.long_term = num_lt_sps + num_lt_pics;
    }
    Ok(s)
}

// ---------------------------------------------------------------------------------------------
// Analysis

/// Whether a picture was predicted only from intact pictures, judged from the RPS used set
/// alone: num_ref_idx_active and reference list modification are not parsed, so a picture can be
/// listed tainted while it actually predicts from clean references only (an upper bound).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Quality {
    /// Every used_by_curr short-term reference is a decoded, clean picture (an IRAP with unused
    /// references only is clean too).
    Clean,
    /// "Tainted (RPS used set)": a used_by_curr short-term reference is missing or itself
    /// tainted. An upper bound, see above.
    Tainted,
    /// The picture has a USED long-term reference (not resolved) or uses an Unknown picture, and no
    /// used reference is missing or Tainted: it cannot be told; never counted as clean, but it
    /// does not taint what uses it.
    /// Also the quality of pictures that are not decoded (before the first IRAP, skipped RASL).
    Unknown,
}

impl Quality {
    fn name(self) -> &'static str {
        match self {
            Quality::Clean => "clean",
            Quality::Tainted => "tainted (RPS used set)",
            Quality::Unknown => "unknown",
        }
    }
}

/// One access unit (one picture: its slice segments).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Au {
    pub n: usize,
    /// `None` before the first IRAP picture, whose POC chain is unknown.
    pub poc: Option<i64>,
    pub nal_type: u8,
    pub slices: usize,
    /// The first slice's slice_pic_order_cnt_lsb; `None` for an IDR.
    pub poc_lsb: Option<u32>,
    /// The header's short-term RPS; `None` for an IDR.
    rps: Option<Rps>,
    /// POCs of the RPS entries with used_by_curr_pic / without.
    pub refs: Vec<i64>,
    pub other: Vec<i64>,
    /// RPS POCs that no earlier picture of this coded video sequence provided.
    pub missing: Vec<i64>,
    pub long_term: u32,
    /// Long-term entries with used_by_curr_pic_lt set; only these make a picture Unknown.
    pub long_term_used: u32,
    /// A RASL picture of a CRA/BLA that starts the stream or a sequence: not decodable, so not
    /// counted as a picture.
    pub skipped_rasl: bool,
    pub starts_sequence: bool,
    pub quality: Quality,
}

/// A picture that later pictures reference but the dump never contained.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Gap {
    pub poc: i64,
    /// First and last AU whose RPS lists it, and how many AUs do.
    pub first_ref: usize,
    pub last_ref: usize,
    pub ref_count: usize,
    /// Last AU that lists it as used_by_curr_pic (it is actually predicted from).
    pub last_used: Option<usize>,
    /// The AU slot where it should have been: the first AU of the sequence with a higher POC.
    pub gap_au: usize,
    pub recovery: Recovery,
}

/// What follows a loss, over the window from its AU to the next loss point (the next gap's or
/// hole's AU) or the end of its sequence, skipped RASL pictures left out.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Recovery {
    /// The AU after the last non-clean AU of the window (the window's first AU if all are
    /// clean): from here to the window's end every picture is clean. `None`: the window ends
    /// on a non-clean AU, or is empty.
    pub clean_from: Option<usize>,
    /// The first clean AU of the window; earlier than `clean_from` when it was tainted again.
    pub first_clean: Option<usize>,
    /// Non-clean AUs in the window.
    pub not_clean: usize,
    /// No `clean_from`, and every AU of the window is Unknown (none Tainted, none Clean).
    pub unknown_only: bool,
    /// The window held no AU at all.
    pub empty: bool,
}

/// A step between neighbouring POCs (output order) larger than the smallest step in the file:
/// a picture that was never in the dump, whether or not anything references it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hole {
    /// The POCs on either side of the hole, and the file's smallest POC step.
    pub after_poc: i64,
    pub before_poc: i64,
    pub usual_step: i64,
    /// First AU of the sequence (decode order) with a POC above `after_poc`.
    pub gap_au: usize,
    pub recovery: Recovery,
}

impl Gap {
    /// AUs from the slot after the gap through the last AU that still lists it.
    pub fn stopped_after(&self) -> usize {
        self.last_ref + 1 - self.gap_au
    }
}

#[derive(Debug)]
pub struct Analysis {
    pub aus: Vec<Au>,
    pub gaps: Vec<Gap>,
    pub holes: Vec<Hole>,
    pub idrs: usize,
    /// slices per frame -> number of AUs
    pub slice_histogram: BTreeMap<usize, usize>,
    /// The smallest positive POC step in the file; a larger step is a hole.
    pub usual_step: Option<i64>,
}

struct PocState {
    /// prevTid0Pic's slice_pic_order_cnt_lsb and PicOrderCntMsb.
    prev_lsb: u32,
    prev_msb: i64,
    /// An IRAP picture with NoRaslOutputFlag has been seen: the POC chain is known.
    started: bool,
    /// The next picture starts a sequence regardless of type (stream start, after end of sequence).
    pending_start: bool,
}

/// PicOrderCntVal of `s` (8.3.1), updating `st`. `no_rasl_output` is NoRaslOutputFlag of an
/// IRAP picture.
fn derive_poc(st: &mut PocState, s: &Slice, max_lsb: u32, no_rasl_output: bool) -> i64 {
    let msb = if is_irap(s.nal_type) && no_rasl_output {
        0
    } else {
        let (lsb, p_lsb, p_msb) = (s.poc_lsb as i64, st.prev_lsb as i64, st.prev_msb);
        let m = max_lsb as i64;
        if lsb < p_lsb && p_lsb - lsb >= m / 2 {
            p_msb + m
        } else if lsb > p_lsb && lsb - p_lsb > m / 2 {
            p_msb - m
        } else {
            p_msb
        }
    };
    // prevTid0Pic: temporal id 0, and neither RASL, RADL nor a sub-layer non-reference picture.
    let sub_layer_non_ref = s.nal_type <= 14 && s.nal_type.is_multiple_of(2);
    if s.temporal_id == 0 && !is_rasl(s.nal_type) && !(6..=7).contains(&s.nal_type) && !sub_layer_non_ref {
        st.prev_lsb = s.poc_lsb;
        st.prev_msb = msb;
    }
    msb + s.poc_lsb as i64
}

pub fn analyze(data: &[u8]) -> R<Analysis> {
    let (mut spss, mut ppss) = (BTreeMap::new(), BTreeMap::new());
    let mut st = PocState { prev_lsb: 0, prev_msb: 0, started: false, pending_start: true };
    let mut aus: Vec<Au> = vec![];
    // POCs of the pictures decoded in the current coded video sequence.
    let mut decoded: BTreeSet<i64> = BTreeSet::new();
    // POCs of the decoded pictures that are Tainted / Unknown.
    let mut tainted: BTreeSet<i64> = BTreeSet::new();
    let mut unknown: BTreeSet<i64> = BTreeSet::new();
    let mut skip_rasl = false;
    // POC -> AUs (index, used) that list it, for the pictures found missing.
    let mut missing_refs: BTreeMap<(usize, i64), Vec<(usize, bool)>> = BTreeMap::new();
    // Sequence number of each AU, so gaps are kept apart across IDRs.
    let mut seq_of_au: Vec<usize> = vec![];
    let mut seq = 0usize;

    for nal in split_annexb(data) {
        if nal.len() < 2 {
            continue;
        }
        let nal_type = (nal[0] >> 1) & 0x3f;
        let layer = (nal[0] & 1) << 5 | nal[1] >> 3;
        let temporal_id = (nal[1] & 7).saturating_sub(1);
        if layer != 0 {
            continue;
        }
        let rbsp = unescape(&nal[2..]);
        match nal_type {
            33 => {
                let (id, sps) = parse_sps(&rbsp).map_err(|e| format!("SPS: {e}"))?;
                spss.insert(id, sps);
            }
            34 => {
                let (id, pps) = parse_pps(&rbsp).map_err(|e| format!("PPS: {e}"))?;
                ppss.insert(id, pps);
            }
            EOS_NUT | EOB_NUT => st.pending_start = true,
            0..=9 | 16..=21 => {
                let n = aus.len();
                let s = parse_slice(nal_type, temporal_id, &rbsp, &spss, &ppss).map_err(|e| format!("slice NAL {nal_type} after AU {n}: {e}"))?;
                if !s.first_in_pic {
                    let Some(au) = aus.last_mut() else {
                        return Err("the stream starts in the middle of a picture".into());
                    };
                    au.slices += 1;
                    continue;
                }
                let sps = &spss[&ppss[&s.pps_id].sps_id];
                // NoRaslOutputFlag: IDR and BLA always; a CRA at the stream start or after an
                // end of sequence.
                let irap = is_irap(nal_type);
                let no_rasl_output = irap && (nal_type != CRA_NUT || st.pending_start);
                let mut au = Au {
                    n,
                    poc: None,
                    nal_type,
                    slices: 1,
                    poc_lsb: s.rps.as_ref().map(|_| s.poc_lsb),
                    rps: s.rps.clone(),
                    refs: vec![],
                    other: vec![],
                    missing: vec![],
                    long_term: s.long_term,
                    long_term_used: s.long_term_used,
                    skipped_rasl: false,
                    starts_sequence: false,
                    quality: Quality::Unknown,
                };
                if irap && no_rasl_output {
                    st.started = true;
                    st.pending_start = false;
                    skip_rasl = nal_type != IDR_W_RADL && nal_type != IDR_N_LP;
                    decoded.clear();
                    tainted.clear();
                    unknown.clear();
                    au.starts_sequence = true;
                    seq += 1;
                }
                if st.started {
                    let poc = derive_poc(&mut st, &s, 1u32 << sps.log2_max_poc_lsb, irap && no_rasl_output);
                    au.poc = Some(poc);
                    if is_rasl(nal_type) && skip_rasl {
                        au.skipped_rasl = true;
                    } else {
                        if let Some(rps) = &s.rps {
                            for &(d, used) in rps.neg.iter().chain(&rps.pos) {
                                let p = poc + d as i64;
                                if used { au.refs.push(p) } else { au.other.push(p) }
                                if !decoded.contains(&p) {
                                    au.missing.push(p);
                                    missing_refs.entry((seq, p)).or_default().push((n, used));
                                }
                            }
                        }
                        // Tainted wins; then Unknown; else Clean.
                        au.quality = if au.refs.iter().any(|p| !decoded.contains(p) || tainted.contains(p)) {
                            Quality::Tainted
                        } else if au.long_term_used > 0 || au.refs.iter().any(|p| unknown.contains(p)) {
                            Quality::Unknown
                        } else {
                            Quality::Clean
                        };
                        tainted.remove(&poc);
                        unknown.remove(&poc);
                        match au.quality {
                            Quality::Tainted => tainted.insert(poc),
                            Quality::Unknown => unknown.insert(poc),
                            Quality::Clean => false,
                        };
                        decoded.insert(poc);
                    }
                }
                seq_of_au.push(seq);
                aus.push(au);
            }
            _ => {}
        }
    }

    let mut slice_histogram = BTreeMap::new();
    for au in &aus {
        *slice_histogram.entry(au.slices).or_insert(0) += 1;
    }
    let idrs = aus.iter().filter(|a| is_idr(a.nal_type)).count();
    let mut gaps: Vec<(usize, Gap)> = vec![];
    for (&(sq, poc), refs) in &missing_refs {
        let gap_au = aus
            .iter()
            .zip(&seq_of_au)
            .find(|(a, s)| **s == sq && a.poc.is_some_and(|p| p > poc) && !a.skipped_rasl)
            .map_or(refs[0].0, |(a, _)| a.n);
        gaps.push((
            sq,
            Gap {
                poc,
                first_ref: refs[0].0,
                last_ref: refs[refs.len() - 1].0,
                ref_count: refs.len(),
                last_used: refs.iter().rev().find(|r| r.1).map(|r| r.0),
                gap_au: gap_au.min(refs[0].0),
                recovery: Recovery::default(),
            },
        ));
    }
    // POC holes: per sequence, the decoded POCs in output order. The usual step is the smallest
    // positive one over the whole file (a per-sequence mode fails when every other picture is
    // dropped); with B-frames the steps are in output order, so it stays 1 or 2.
    let mut pocs: BTreeMap<usize, Vec<i64>> = BTreeMap::new();
    for (a, &sq) in aus.iter().zip(&seq_of_au) {
        if let (Some(p), false) = (a.poc, a.skipped_rasl) {
            pocs.entry(sq).or_default().push(p);
        }
    }
    for v in pocs.values_mut() {
        v.sort_unstable();
        v.dedup();
    }
    let usual_step = pocs.values().flat_map(|v| v.windows(2).map(|w| w[1] - w[0])).min();
    let mut holes: Vec<(usize, Hole)> = vec![];
    if let Some(usual_step) = usual_step {
        for (&sq, v) in &pocs {
            for w in v.windows(2).filter(|w| w[1] - w[0] > usual_step) {
                let gap_au = aus
                    .iter()
                    .zip(&seq_of_au)
                    .find(|(a, s)| **s == sq && !a.skipped_rasl && a.poc.is_some_and(|p| p > w[0]))
                    .map_or(0, |(a, _)| a.n);
                holes.push((sq, Hole { after_poc: w[0], before_poc: w[1], usual_step, gap_au, recovery: Recovery::default() }));
            }
        }
    }
    // Each loss's recovery window runs to the next loss point or the end of its sequence.
    let mut starts: Vec<usize> = gaps.iter().map(|(_, g)| g.gap_au).chain(holes.iter().map(|(_, h)| h.gap_au)).collect();
    starts.sort_unstable();
    starts.dedup();
    let recovery = |sq: usize, from: usize| {
        let end = starts.iter().copied().find(|&s| s > from).unwrap_or(usize::MAX);
        let win: Vec<&Au> = aus
            .iter()
            .zip(&seq_of_au)
            .skip(from)
            .take_while(|(a, s)| **s == sq && a.n < end)
            .map(|(a, _)| a)
            .filter(|a| !a.skipped_rasl && a.poc.is_some())
            .collect();
        let clean = |a: &&Au| a.quality == Quality::Clean;
        let not_clean = win.iter().filter(|a| !clean(a)).count();
        let clean_from = match win.iter().rposition(|a| !clean(a)) {
            None => win.first().map(|a| a.n),
            Some(i) => win.get(i + 1).map(|a| a.n),
        };
        Recovery {
            clean_from,
            first_clean: win.iter().find(|a| clean(a)).map(|a| a.n),
            not_clean,
            unknown_only: clean_from.is_none() && not_clean > 0 && win.iter().all(|a| a.quality == Quality::Unknown),
            empty: win.is_empty(),
        }
    };
    for (sq, g) in &mut gaps {
        g.recovery = recovery(*sq, g.gap_au);
    }
    for (sq, h) in &mut holes {
        h.recovery = recovery(*sq, h.gap_au);
    }
    let mut gaps: Vec<Gap> = gaps.into_iter().map(|(_, g)| g).collect();
    gaps.sort_by_key(|g| (g.first_ref, g.poc));
    let mut holes: Vec<Hole> = holes.into_iter().map(|(_, h)| h).collect();
    holes.sort_by_key(|h| (h.gap_au, h.after_poc));
    Ok(Analysis { aus, gaps, holes, idrs, slice_histogram, usual_step })
}

// ---------------------------------------------------------------------------------------------
// Output

fn list(v: &[i64]) -> String {
    v.iter().map(i64::to_string).collect::<Vec<_>>().join(",")
}

fn irap_name(t: u8) -> &'static str {
    match t {
        16..=18 => "BLA",
        IDR_W_RADL | IDR_N_LP => "IDR",
        CRA_NUT => "CRA",
        _ => "IRAP",
    }
}

/// An IRAP is intra by construction: say so, so a clean AU there is not read as the console
/// reacting to the loss report.
fn au_kind(aus: &[Au], n: usize) -> String {
    let t = aus[n].nal_type;
    if is_irap(t) { format!("type={t} {}, intra refresh", irap_name(t)) } else { format!("type={t}") }
}

fn recovery_text(aus: &[Au], gap_au: usize, r: &Recovery) -> String {
    if r.empty {
        return format!("no AU from au={gap_au} to the next loss point / end of its sequence");
    }
    match r.clean_from {
        Some(n) => {
            let mut t = format!("clean from au={n} on ({}), {} AUs not clean from au={gap_au}", au_kind(aus, n), r.not_clean);
            if let Some(f) = r.first_clean.filter(|&f| f != n) {
                let _ = write!(t, "; first clean au={f} ({}) was followed by more non-clean AUs", au_kind(aus, f));
            }
            t
        }
        None if r.unknown_only => {
            format!("unknown (long-term refs): {} AUs from au={gap_au} on, none tainted, none clean", r.not_clean)
        }
        None => format!(
            "never clean before the next loss point / IDR / end of file ({} AUs from au={gap_au} not clean{})",
            r.not_clean,
            r.first_clean.map_or(String::new(), |f| format!("; au={f} was clean once ({})", au_kind(aus, f)))
        ),
    }
}

pub fn render(a: &Analysis) -> String {
    let mut o = String::new();
    for au in &a.aus {
        let poc = au.poc.map_or("?".to_string(), |p| p.to_string());
        let _ = write!(
            o,
            "au={} poc={} type={} slices={} refs=[{}] other=[{}] MISSING=[{}]",
            au.n,
            poc,
            au.nal_type,
            au.slices,
            list(&au.refs),
            list(&au.other),
            list(&au.missing)
        );
        let _ = write!(o, " quality={}", au.quality.name());
        if au.long_term > 0 {
            let _ = write!(o, " long-term refs present ({}, {} used, not checked)", au.long_term, au.long_term_used);
        }
        if au.skipped_rasl {
            o.push_str(" RASL skipped (its CRA starts a sequence)");
        }
        if au.poc.is_none() {
            o.push_str(" before the first IRAP: POC unknown, refs not checked");
        }
        o.push('\n');
    }
    let _ = writeln!(o, "\nsummary");
    let _ = writeln!(o, "  AUs: {}", a.aus.len());
    let _ = writeln!(o, "  IDRs: {}", a.idrs);
    let first_start = a.aus.iter().find(|x| x.starts_sequence).map(|x| x.n);
    let later = |idr: bool| a.aus.iter().filter(|x| x.starts_sequence && Some(x.n) != first_start && is_idr(x.nal_type) == idr).count();
    let (later_idrs, later_other) = (later(true), later(false));
    let other = if later_other > 0 { format!(", BLA / CRA-after-EOS sequence starts: {later_other}") } else { String::new() };
    if later_idrs + later_other > 0 {
        let _ = writeln!(
            o,
            "  IDRs after the first: {later_idrs}{other}  <-- FLAG: each starts a new sequence, so the measurement \
             after a loss is cut short (a live capture asks for an IDR when the assembler sees real loss)"
        );
    } else {
        let _ = writeln!(o, "  IDRs after the first: 0");
    }
    let hist: Vec<_> = a.slice_histogram.iter().map(|(s, n)| format!("{s} slice(s): {n} AUs")).collect();
    let _ = writeln!(o, "  slices per frame: {}", hist.join(", "));
    match a.usual_step {
        Some(s) if a.holes.is_empty() => {
            let _ = writeln!(
                o,
                "  usual POC step: {s}, no larger step anywhere (a drop pattern that removes every other picture \
                 from the start would look the same: check the client's drop log)"
            );
        }
        Some(s) => {
            let _ = writeln!(o, "  usual POC step: {s} (the smallest in the file; every larger step is a hole)");
        }
        None => {}
    }
    if a.gaps.is_empty() {
        let _ = writeln!(o, "  no missing references");
        let _ = writeln!(
            o,
            "  caveat: a dropped picture that nothing references again leaves no trace here except a POC hole, \
             and a lost last picture of a sequence is invisible"
        );
    }
    for g in &a.gaps {
        let used = g.last_used.map_or("never used by curr".to_string(), |u| format!("last used by curr au={u}"));
        let _ = writeln!(
            o,
            "  missing POC {}: first referenced au={}, last referenced au={} ({} AUs list it; {}); \
             the gap sits before au={}, direct references stopped {} AUs after it",
            g.poc,
            g.first_ref,
            g.last_ref,
            g.ref_count,
            used,
            g.gap_au,
            g.stopped_after()
        );
        let _ = writeln!(o, "    {}", recovery_text(&a.aus, g.gap_au, &g.recovery));
    }
    for h in &a.holes {
        let _ = writeln!(
            o,
            "  POC hole: step {} between POC {} and {} (usual step {}), before au={}",
            h.before_poc - h.after_poc,
            h.after_poc,
            h.before_poc,
            h.usual_step,
            h.gap_au
        );
        let _ = writeln!(o, "    {}", recovery_text(&a.aus, h.gap_au, &h.recovery));
    }
    let _ = writeln!(
        o,
        "  holes are inferred from POC steps (steps larger than the smallest in the file); cross-check them with the \
         client's \"drop-frame-every: dropping frame N\" log lines"
    );
    let _ = writeln!(
        o,
        "  tainted (RPS used set) is an upper bound: num_ref_idx_active and list modification are not parsed, so a \
         picture can be listed tainted while predicting only from clean refs"
    );
    o
}

#[cfg(test)]
mod tests;
