//! The reader's syntax pieces on hand-built bitstreams, and [`HevcRefs::picture`] on a cut of a
//! live PS5 capture. The ffmpeg oracle tests that guard the whole parser run in rp-cli
//! (`hevc_refs::tests::every_au_of_every_clip_matches_ffmpeg_trace_headers`), through it.

use super::*;

// ---------------------------------------------------------------------------------------------
// Bits and Annex-B

#[test]
fn exp_golomb_and_fixed_width_reads() {
    // 1 | 010 | 011 | 00100 | 00101 | 00110 -> ue 0, 1, 2, 3, 4, 5
    let mut b = Bits::new(&[0b1010_0110, 0b0100_0010, 0b1001_1000]);
    assert_eq!((0..6).map(|_| b.ue().unwrap()).collect::<Vec<_>>(), [0, 1, 2, 3, 4, 5]);
    // se: k=1 -> 1, k=2 -> -1, k=3 -> 2, k=4 -> -2
    let mut b = Bits::new(&[0b0100_1100, 0b1000_0101, 0b0000_0000]);
    assert_eq!((0..4).map(|_| b.se().unwrap()).collect::<Vec<_>>(), [1, -1, 2, -2]);
    let mut b = Bits::new(&[0xa5, 0xff]);
    assert_eq!((b.u(4).unwrap(), b.u(8).unwrap(), b.u(4).unwrap()), (0xa, 0x5f, 0xf));
    assert_eq!(b.bit(), Err(HevcError::Truncated));
}

#[test]
fn emulation_prevention_bytes_are_skipped_while_reading() {
    let read_all = |d: &[u8]| {
        let mut b = Bits::new(d);
        let mut out = vec![];
        while let Ok(v) = b.u(8) {
            out.push(v as u8);
        }
        out
    };
    assert_eq!(read_all(&[0, 0, 3, 1, 0, 0, 3, 0, 0, 3]), [0, 0, 1, 0, 0, 0, 0]);
    assert_eq!(read_all(&[0, 3, 0, 0, 3]), [0, 3, 0, 0]);
    // After a skipped 03 the zero count starts again: 00 00 03 00 03 keeps the second 03.
    assert_eq!(read_all(&[0, 0, 3, 0, 3, 7]), [0, 0, 0, 3, 7]);
}

#[test]
fn annexb_split_drops_start_codes_and_trailing_zeros() {
    let s = [9, 0, 0, 0, 1, 0x40, 1, 7, 0, 0, 1, 0x42, 1, 8, 0, 0, 0, 1, 0x44, 1, 0, 0, 1];
    assert_eq!(nal_units(&s).collect::<Vec<_>>(), [&[0x40u8, 1, 7][..], &[0x42, 1, 8], &[0x44, 1]]);
    assert_eq!(nal_units(b"no start codes").count(), 0);
    assert_eq!(first_slice_type(&[0, 0, 1, 0x40, 1, 0, 0, 1, 0x28, 1, 0xaf]), Some(20));
    assert_eq!(first_slice_type(&[0, 0, 1, 0x40, 1]), None);
}

#[test]
fn poc_msb_wraps_both_ways_and_prev_tid0_ignores_non_reference_pictures() {
    let mut st = PocState { prev_lsb: 0, prev_msb: 0, started: true, pending_start: false };
    let max = 16;
    let mut seq = vec![];
    for lsb in [6, 12, 15, 1, 3] {
        seq.push(derive_poc(&mut st, 1, 0, lsb, max, false));
    }
    assert_eq!(seq, [6, 12, 15, 17, 19]);
    // A sub-layer non-reference picture (TRAIL_N) does not move prevTid0Pic ...
    assert_eq!(derive_poc(&mut st, 0, 0, 9, max, false), 25, "9 after 3: 6 apart, same MSB cycle");
    assert_eq!(derive_poc(&mut st, 1, 0, 5, max, false), 21, "so 5 is judged against 3, not 9");
    // ... and a step back across the wrap goes to the previous cycle.
    let mut st = PocState { prev_lsb: 1, prev_msb: 16, started: true, pending_start: false };
    assert_eq!(derive_poc(&mut st, 1, 0, 15, max, false), 15);
    // An IDR resets to 0.
    assert_eq!(derive_poc(&mut st, IDR_N_LP, 0, 0, max, true), 0);
}

// ---------------------------------------------------------------------------------------------
// Hand-built bitstreams

#[derive(Default)]
struct W {
    bits: Vec<bool>,
}

impl W {
    fn u(&mut self, n: u32, v: u32) -> &mut Self {
        (0..n).rev().for_each(|i| self.bits.push(i < 32 && v >> i & 1 == 1));
        self
    }
    fn flag(&mut self, v: bool) -> &mut Self {
        self.u(1, v as u32)
    }
    fn ue(&mut self, v: u32) -> &mut Self {
        let k = v + 1;
        let n = 32 - k.leading_zeros();
        self.u(n - 1, 0).u(n, k)
    }
    /// NAL unit with header, emulation prevention and the RBSP trailing bits.
    fn nal(&mut self, nal_type: u8) -> Vec<u8> {
        self.flag(true);
        while !self.bits.len().is_multiple_of(8) {
            self.flag(false);
        }
        let mut out = vec![nal_type << 1, 1];
        let mut zeros = 0;
        for byte in self.bits.chunks(8).map(|c| c.iter().fold(0u8, |a, &b| a << 1 | b as u8)) {
            if zeros >= 2 && byte <= 3 {
                out.push(3);
                zeros = 0;
            }
            zeros = if byte == 0 { zeros + 1 } else { 0 };
            out.push(byte);
        }
        out
    }
}

/// SPS: 64x64, CTB 16, 4-bit POC LSB, three short-term RPSs:
/// 0: -1 -3 +2 all used;  1: inter from 0, deltaRps -1;  2: inter from 1, deltaRps +2.
/// `lt`: one long-term candidate in the SPS.
fn sps(lt: bool) -> Vec<u8> {
    let mut w = W::default();
    w.u(4, 0).u(3, 0).u(1, 1).u(96, 0); // vps id, no sub-layers, nesting flag, profile_tier_level
    w.ue(0).ue(1).ue(64).ue(64).flag(false); // sps id, 4:2:0, size, no conformance window
    w.ue(0).ue(0).ue(0); // bit depths, log2_max_pic_order_cnt_lsb_minus4 = 0
    w.flag(true).ue(1).ue(0).ue(0); // sub-layer ordering info
    w.ue(0).ue(1).ue(0).ue(0).ue(0).ue(0); // CB 8..16, TB, hierarchy depths
    w.flag(false).flag(false).flag(false).flag(false); // scaling list, amp, sao, pcm
    w.ue(3);
    w.ue(2).ue(1).ue(0).flag(true).ue(1).flag(true).ue(1).flag(true); // set 0
    // set 1: inter, deltaRps -1; used flags j0..j3 = 1, 0 (use_delta 1), 1, 0 (use_delta 0)
    w.flag(true).flag(true).ue(0).flag(true).flag(false).flag(true).flag(true).flag(false).flag(false);
    // set 2: inter, deltaRps +2; all four used
    w.flag(true).flag(false).ue(1).flag(true).flag(true).flag(true).flag(true);
    w.flag(lt);
    if lt {
        w.ue(1).u(4, 9).flag(true);
    }
    w.flag(true); // sps_temporal_mvp_enabled_flag
    w.nal(33)
}

fn pps() -> Vec<u8> {
    let mut w = W::default();
    w.ue(0).ue(0).flag(false).flag(false).u(3, 0);
    w.nal(34)
}

fn slice(nal_type: u8, f: impl FnOnce(&mut W)) -> Vec<u8> {
    let mut w = W::default();
    f(&mut w);
    w.nal(nal_type)
}

fn annexb(nals: &[Vec<u8>]) -> Vec<u8> {
    nals.iter().flat_map(|n| [&[0u8, 0, 0, 1][..], n].concat()).collect()
}

fn idr() -> Vec<u8> {
    slice(IDR_W_RADL, |w| {
        w.flag(true).flag(false).ue(0).ue(2); // first, no_output_of_prior_pics, pps, I slice
    })
}

fn entries(r: &Rps) -> Vec<(i32, bool)> {
    r.entries().collect()
}

#[test]
fn sps_rps_sets_including_inter_prediction() {
    let mut refs = HevcRefs::new();
    refs.configure(&annexb(&[sps(false)])).unwrap();
    let s = refs.sps[0].as_ref().unwrap();
    assert_eq!(s.log2_max_poc_lsb, 4);
    assert!(!s.long_term_present);
    assert_eq!(entries(&s.sets()[0]), [(-1, true), (-3, true), (2, true)]);
    assert_eq!(s.sets()[0].neg().count(), 2);
    // set 1: candidates -2 (used), -4 (not used, kept), +1 (used); deltaRps itself dropped.
    assert_eq!(entries(&s.sets()[1]), [(-2, true), (-4, false), (1, true)]);
    // set 2: 0 vanishes, -2, +3, and deltaRps +2 itself.
    assert_eq!(entries(&s.sets()[2]), [(-2, true), (2, true), (3, true)]);
    assert_eq!(s.sets()[2].pos().collect::<Vec<_>>(), [(2, true), (3, true)]);
}

#[test]
fn pictures_carry_poc_and_used_short_term_pocs() {
    let by_idx = slice(1, |w| {
        w.flag(true).ue(0).ue(1).u(4, 4).flag(true).u(2, 2); // lsb 4, SPS set 2
    });
    let explicit_inter = slice(1, |w| {
        w.flag(true).ue(0).ue(1).u(4, 5).flag(false); // lsb 5, explicit set
        // inter, delta_idx_minus1 0 (-> set 2), deltaRps -1, used j0..j2, j3 unused but kept.
        w.flag(true).ue(0).flag(true).ue(0).flag(true).flag(true).flag(true).flag(false).flag(true);
    });
    let mut refs = HevcRefs::new();
    refs.configure(&annexb(&[sps(false), pps()])).unwrap();
    let p = refs.picture(&annexb(&[idr()])).unwrap();
    assert_eq!((p.poc, p.irap, p.starts_sequence, p.poc_lsb, p.rps), (0, true, true, None, None));
    let p = refs.picture(&annexb(&[by_idx])).unwrap();
    assert_eq!((p.poc, p.poc_lsb, p.irap, p.starts_sequence), (4, Some(4), false, false));
    assert_eq!(p.used_st.as_slice(), [2, 6, 7]);
    let p = refs.picture(&annexb(&[explicit_inter])).unwrap();
    assert_eq!(p.poc, 5);
    // set 2 = [-2 | +2, +3], deltaRps -1: -1 (unused), -3, +1, +2.
    assert_eq!(entries(&p.rps.unwrap()), [(-1, false), (-3, true), (1, true), (2, true)]);
    assert_eq!(p.used_st.as_slice(), [2, 6, 7]);
    assert!(!p.used_lt());
}

#[test]
fn long_term_entries_are_counted_used_or_not() {
    let lt = |used| {
        slice(1, move |w| {
            w.flag(true).ue(0).ue(1).u(4, 1).flag(false);
            w.flag(false).ue(1).ue(0).ue(0).flag(true); // -1, used
            w.ue(1).ue(1); // the SPS candidate, one explicit long-term picture
            w.flag(true).ue(2); // the SPS one: msb present, cycle 2
            w.u(4, 7).flag(used).flag(false); // the explicit one
        })
    };
    for used in [false, true] {
        let mut refs = HevcRefs::new();
        refs.configure(&annexb(&[sps(true), pps()])).unwrap();
        refs.picture(&annexb(&[idr()])).unwrap();
        let p = refs.picture(&annexb(&[lt(used)])).unwrap();
        // The SPS candidate is used (its flag in the SPS), the explicit one when `used`.
        assert_eq!((p.long_term, p.long_term_used), (2, 1 + used as u32));
        assert!(p.used_lt());
        assert_eq!(p.used_st.as_slice(), [0]);
    }
}

#[test]
fn errors_before_the_first_irap_without_parameter_sets_and_on_bad_input() {
    let p_pic = slice(1, |w| {
        w.flag(true).ue(0).ue(1).u(4, 3).flag(true).u(2, 0);
    });
    let mut refs = HevcRefs::new();
    assert_eq!(refs.picture(&annexb(std::slice::from_ref(&p_pic))), Err(HevcError::MissingParamSet));
    refs.configure(&annexb(&[sps(false), pps()])).unwrap();
    assert_eq!(refs.picture(&annexb(std::slice::from_ref(&p_pic))), Err(HevcError::BeforeIrap));
    assert_eq!(refs.picture(&annexb(&[pps()])), Err(HevcError::NoPicture));
    assert_eq!(refs.picture(b"no start codes"), Err(HevcError::NoPicture));
    assert!(refs.configure(&[0, 0, 1, 0x42, 1, 0xff]).is_err(), "a truncated SPS");
    // The good SPS is still there.
    assert!(refs.picture(&annexb(&[idr()])).is_ok());
    // A later slice segment first in the AU is not a picture.
    let second = slice(1, |w| {
        w.flag(false).ue(0);
    });
    assert_eq!(refs.picture(&annexb(&[second])), Err(HevcError::NoPicture));
    // A slice cut inside its header.
    assert_eq!(refs.picture(&[0, 0, 1, 0x02, 1, 0x80 | 0x40]), Err(HevcError::Truncated));
}

#[test]
fn an_end_of_sequence_makes_the_next_cra_start_a_sequence() {
    let cra = || {
        slice(CRA_NUT, |w| {
            w.flag(true).flag(false).ue(0).ue(2).u(4, 6).flag(true).u(2, 1);
        })
    };
    let mut refs = HevcRefs::new();
    refs.configure(&annexb(&[sps(false), pps()])).unwrap();
    refs.picture(&annexb(&[idr()])).unwrap();
    let p = refs.picture(&annexb(&[cra()])).unwrap();
    assert!(p.irap && !p.starts_sequence, "a CRA mid-stream");
    assert_eq!(refs.nal(&W::default().nal(EOS_NUT)), Ok(Nal::EndOfSequence));
    let p = refs.picture(&annexb(&[cra()])).unwrap();
    assert!(p.irap && p.starts_sequence);
    assert_eq!(p.poc, 6, "a sequence start: POC = its LSB");
}

// ---------------------------------------------------------------------------------------------
// A live capture

/// testdata/phase0_cut.h265 (see make_phase0_cut.py): the profile header, then AUs 0..=259 of
/// a 1080p60 PS5 capture with two dropped frames, slice NALs cut after their headers.
pub(crate) fn phase0_cut() -> (Vec<u8>, Vec<Vec<u8>>) {
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/phase0_cut.h265");
    let data = std::fs::read(p).unwrap();
    let (mut header, mut aus) = (vec![], vec![]);
    for nal in nal_units(&data) {
        let unit = [&[0u8, 0, 0, 1][..], nal].concat();
        if (nal[0] >> 1) & 0x3f >= 32 { header.extend(unit) } else { aus.push(unit) }
    }
    (header, aus)
}

#[test]
fn a_live_capture_gives_the_pocs_and_references_of_its_analysis() {
    let (header, aus) = phase0_cut();
    assert_eq!(aus.len(), 260);
    let mut refs = HevcRefs::new();
    refs.configure(&header).unwrap();
    let pics: Vec<Pic> = aus.iter().map(|au| refs.picture(au).unwrap()).collect();
    // Two IDRs: the first frame, and the one asked for at connect.
    let idrs: Vec<usize> = (0..pics.len()).filter(|&i| pics[i].starts_sequence).collect();
    assert_eq!(idrs, [0, 53]);
    assert!(pics.iter().all(|p| p.irap == p.starts_sequence && !p.used_lt()));
    // Each picture predicts from the one before it, except right after a drop: 121 (POC 69)
    // still uses the lost 68, 122 (POC 70) uses 67, the last picture before the loss.
    let at = |i: usize| (pics[i].poc, pics[i].used_st.as_slice().to_vec());
    assert_eq!(at(120), (67, vec![66]));
    assert_eq!(at(121), (69, vec![68]));
    assert_eq!(at(122), (70, vec![67]));
    assert_eq!(at(240), (189, vec![188]));
    assert_eq!(at(241), (190, vec![187]));
    assert_eq!(at(259), (208, vec![207]));
    assert_eq!(pics[121].rps.unwrap().num_delta_pocs(), 9);
    // A 4-bit POC LSB: MSB inference holds only across gaps under 8 pictures.
    assert!(pics.iter().all(|p| p.max_poc_lsb == 16));
}
