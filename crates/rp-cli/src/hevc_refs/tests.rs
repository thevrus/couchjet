//! hevc-refs against ffmpeg's `trace_headers` (the committed `*.expected` and `*.poc` files, see
//! testdata/make_clips.sh), a dropped access unit, and hand-built bitstreams for the syntax
//! x265 never produces (SPS RPSs, inter-RPS prediction, long-term pictures).

use super::*;

fn clip_path(name: &str) -> std::path::PathBuf {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    match name {
        "hevc_8bit" | "hevc_10bit" => root.join("../rp-media/testdata").join(format!("{name}.h265")),
        _ => root.join("testdata").join(format!("{name}.h265")),
    }
}

fn read(name: &str) -> Vec<u8> {
    std::fs::read(clip_path(name)).unwrap()
}

fn expected(name: &str, ext: &str) -> Vec<String> {
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata").join(format!("{name}.{ext}"));
    std::fs::read_to_string(p).unwrap().lines().map(str::to_string).collect()
}

/// The oracle's line format for one AU.
fn oracle_line(au: &Au) -> String {
    let lsb = au.poc_lsb.map_or("-".to_string(), |l| l.to_string());
    let rps = match &au.rps {
        None => "-".to_string(),
        Some(r) if r.num_delta_pocs() == 0 => "none".to_string(),
        Some(r) => r.neg.iter().chain(&r.pos).map(|(d, u)| format!("{d}:{}", *u as u8)).collect::<Vec<_>>().join(","),
    };
    format!("type={} slices={} lsb={lsb} rps={rps}", au.nal_type, au.slices)
}

#[test]
fn every_au_of_every_clip_matches_ffmpeg_trace_headers() {
    let mut total = 0;
    for name in ["hevc_8bit", "hevc_10bit", "p_1slice", "p_4slices", "b_frames", "poc_wrap"] {
        let a = analyze(&read(name)).unwrap();
        let (want, want_poc) = (expected(name, "expected"), expected(name, "poc"));
        assert_eq!(a.aus.len(), want.len(), "{name}: AU count");
        for (au, (line, poc)) in a.aus.iter().zip(want.iter().zip(&want_poc)) {
            assert_eq!(oracle_line(au), *line, "{name} au={}", au.n);
            assert_eq!(au.poc.map(|p| p.to_string()), Some(poc.clone()), "{name} au={}: POC", au.n);
            assert!(au.missing.is_empty(), "{name} au={}: {:?}", au.n, au.missing);
        }
        assert!(a.gaps.is_empty(), "{name}");
        total += a.aus.len();
    }
    assert_eq!(total, 60 + 60 + 120 * 3 + 300);
}

#[test]
fn slices_per_frame_and_idr_counts() {
    let a = analyze(&read("p_4slices")).unwrap();
    assert_eq!((a.aus.len(), a.idrs), (120, 1));
    assert_eq!(a.slice_histogram, BTreeMap::from([(4, 120)]));
    let a = analyze(&read("p_1slice")).unwrap();
    assert_eq!(a.slice_histogram, BTreeMap::from([(1, 120)]));
    let out = render(&a);
    assert!(out.contains("no missing references"));
    assert!(out.contains("usual POC step: 1, no larger step anywhere"), "{out}");
}

/// The clip's NAL units grouped per access unit (each starts at its access unit delimiter).
fn au_groups(data: &[u8]) -> Vec<Vec<&[u8]>> {
    let mut groups: Vec<Vec<&[u8]>> = vec![];
    for nal in split_annexb(data) {
        if (nal[0] >> 1) & 0x3f == 35 {
            groups.push(vec![]);
        }
        groups.last_mut().expect("the clip starts with an AUD").push(nal);
    }
    groups
}

fn join(groups: &[Vec<&[u8]>]) -> Vec<u8> {
    groups.iter().flatten().flat_map(|n| [&[0u8, 0, 0, 1][..], n].concat()).collect()
}

#[test]
fn a_dropped_au_is_reported_missing_with_the_aus_that_still_reference_it() {
    for name in ["p_1slice", "p_4slices"] {
        let data = read(name);
        let mut groups = au_groups(&data);
        // Drop POC 30 (AU 30). Pictures 31 and 32 list it in their RPS (-1 and -2).
        groups.remove(30);
        let a = analyze(&join(&groups)).unwrap();
        assert_eq!(a.aus.len(), 119, "{name}");
        // After the drop AU 30 is POC 31 and AU 31 is POC 32.
        // The P chain stays tainted until the CRA at AU 59 (originally 60): intra, unused refs only.
        let want = Gap { poc: 30, first_ref: 30, last_ref: 31, ref_count: 2, last_used: Some(31), gap_au: 30, recovery: Recovery { clean_from: Some(59), first_clean: Some(59), not_clean: 29, unknown_only: false, empty: false } };
        assert_eq!(a.gaps, vec![want], "{name}");
        assert_eq!(a.aus[59].nal_type, CRA_NUT, "{name}");
        assert_eq!(a.aus[59].quality, Quality::Clean, "{name}");
        assert!(a.aus[30..59].iter().all(|x| x.quality == Quality::Tainted), "{name}");
        assert_eq!(a.gaps[0].stopped_after(), 2);
        assert_eq!(a.holes.len(), 1, "{name}: {:?}", a.holes);
        assert_eq!((a.holes[0].after_poc, a.holes[0].before_poc, a.holes[0].recovery.clean_from), (29, 31, Some(59)), "{name}");
        let missing: Vec<_> = a.aus.iter().filter(|x| !x.missing.is_empty()).map(|x| (x.n, x.poc.unwrap(), x.missing.clone())).collect();
        assert_eq!(missing, [(30, 31, vec![30]), (31, 32, vec![30])], "{name}");
        let out = render(&a);
        assert!(out.contains("au=30 poc=31 type=1"), "{out}");
        assert!(out.contains("MISSING=[30]"), "{out}");
        assert!(out.contains("direct references stopped 2 AUs after it"), "{out}");
        assert!(out.contains("clean from au=59 on (type=21 CRA, intra refresh), 29 AUs not clean from au=30"), "{out}");
        assert!(out.contains("POC hole: step 2 between POC 29 and 31"), "{out}");
        assert!(out.contains("missing POC 30: first referenced au=30, last referenced au=31 (2 AUs list it"), "{out}");
        assert!(!out.contains("no missing references"));
        assert!(out.contains("usual POC step: 1 (the smallest in the file"), "{out}");
    }
}

#[test]
fn a_dropped_au_before_a_cra_is_listed_by_the_cra_but_never_used() {
    // Drop POC 59, the last picture before the CRA at POC 60: the CRA's RPS keeps -1 and -2 (not
    // used by it), and the pictures after it reference only 60 and later.
    let data = read("p_1slice");
    let mut groups = au_groups(&data);
    groups.remove(59);
    let a = analyze(&join(&groups)).unwrap();
    assert_eq!(a.idrs, 1);
    assert_eq!(a.gaps.len(), 1, "{:?}", a.gaps);
    let g = &a.gaps[0];
    assert_eq!((g.poc, g.first_ref, g.last_used), (59, 59, None), "{g:?}");
}

#[test]
fn a_drop_after_the_cra_never_recovers_in_a_clip_with_no_later_irap() {
    for name in ["p_1slice", "p_4slices"] {
        let data = read(name);
        let mut groups = au_groups(&data);
        groups.remove(90);
        let a = analyze(&join(&groups)).unwrap();
        assert_eq!(a.aus.len(), 119, "{name}");
        assert_eq!(a.gaps.len(), 1, "{name}: {:?}", a.gaps);
        let g = &a.gaps[0];
        assert_eq!((g.poc, g.gap_au, g.recovery.clean_from, g.recovery.not_clean), (90, 90, None, 29), "{name}");
        assert!(a.aus[90..].iter().all(|x| x.quality == Quality::Tainted), "{name}");
        let out = render(&a);
        assert!(out.contains("never clean before the next loss point / IDR / end of file"), "{out}");
        assert!(out.contains("IDRs after the first: 0"), "{out}");
        assert!(!out.contains("FLAG"), "a CRA in mid-stream is not a sequence start: {out}");
    }
}

// ---------------------------------------------------------------------------------------------
// Bit reader and helpers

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
    assert!(b.bit().is_err());
}

#[test]
fn emulation_prevention_and_start_codes() {
    assert_eq!(unescape(&[0, 0, 3, 1, 0, 0, 3, 0, 0, 3]), [0, 0, 1, 0, 0, 0, 0]);
    assert_eq!(unescape(&[0, 3, 0, 0, 3]), [0, 3, 0, 0]);
    let s = [9, 0, 0, 0, 1, 0x40, 1, 7, 0, 0, 1, 0x42, 1, 8, 0, 0, 0, 1, 0x44, 1];
    assert_eq!(split_annexb(&s), [&[0x40u8, 1, 7][..], &[0x42, 1, 8], &[0x44, 1]]);
}

#[test]
fn poc_msb_wraps_both_ways_and_prev_tid0_ignores_non_reference_pictures() {
    let mut st = PocState { prev_lsb: 0, prev_msb: 0, started: true, pending_start: false };
    let s = |lsb, nal_type, temporal_id| Slice { nal_type, temporal_id, poc_lsb: lsb, ..Default::default() };
    let max = 16;
    let mut seq = vec![];
    for lsb in [6, 12, 15, 1, 3] {
        seq.push(derive_poc(&mut st, &s(lsb, 1, 0), max, false));
    }
    assert_eq!(seq, [6, 12, 15, 17, 19]);
    // A sub-layer non-reference picture (TRAIL_N) does not move prevTid0Pic ...
    assert_eq!(derive_poc(&mut st, &s(9, 0, 0), max, false), 25, "9 after 3: 6 apart, same MSB cycle");
    assert_eq!(derive_poc(&mut st, &s(5, 1, 0), max, false), 21, "so 5 is judged against 3, not 9");
    // ... and a step back across the wrap goes to the previous cycle.
    let mut st = PocState { prev_lsb: 1, prev_msb: 16, started: true, pending_start: false };
    assert_eq!(derive_poc(&mut st, &s(15, 1, 0), max, false), 15);
    // An IDR resets to 0.
    assert_eq!(derive_poc(&mut st, &s(0, IDR_N_LP, 0), max, true), 0);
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

/// SPS: 64x64, CTB 16 (16 CTBs per picture), 4-bit POC LSB, three short-term RPSs:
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
    // set 0
    w.ue(2).ue(1).ue(0).flag(true).ue(1).flag(true).ue(1).flag(true);
    // set 1: inter, deltaRps -1 (sign 1, abs-1 = 0); used flags j0..j3 = 1, 0 (use_delta 1), 1, 0 (use_delta 0)
    w.flag(true).flag(true).ue(0).flag(true).flag(false).flag(true).flag(true).flag(false).flag(false);
    // set 2: inter, deltaRps +2 (sign 0, abs-1 = 1); all four used
    w.flag(true).flag(false).ue(1).flag(true).flag(true).flag(true).flag(true);
    w.flag(lt);
    if lt {
        w.ue(1).u(4, 9).flag(true);
    }
    w.flag(true); // sps_temporal_mvp_enabled_flag
    w.nal(33)
}

fn pps(dependent_slices: bool, extra_bits: u32) -> Vec<u8> {
    let mut w = W::default();
    w.ue(0).ue(0).flag(dependent_slices).flag(false).u(3, extra_bits);
    w.nal(34)
}

#[test]
fn sps_rps_sets_including_inter_prediction() {
    let nal = sps(false);
    let (_, s) = parse_sps(&unescape(&nal[2..])).unwrap();
    assert_eq!(s.log2_max_poc_lsb, 4);
    assert_eq!((s.width, s.height, s.log2_ctb, s.pic_size_in_ctbs()), (64, 64, 4, 16));
    assert!(s.temporal_mvp && !s.long_term_present);
    let r = |neg: &[(i32, bool)], pos: &[(i32, bool)]| Rps { neg: neg.to_vec(), pos: pos.to_vec() };
    assert_eq!(s.rps_sets[0], r(&[(-1, true), (-3, true)], &[(2, true)]));
    // set 1: candidates -2 (used), -4 (not used, kept), +1 (used); deltaRps itself dropped.
    assert_eq!(s.rps_sets[1], r(&[(-2, true), (-4, false)], &[(1, true)]));
    // set 2: 0 vanishes, -2, +3, and deltaRps +2 itself.
    assert_eq!(s.rps_sets[2], r(&[(-2, true)], &[(2, true), (3, true)]));
}

/// A slice segment of a picture.
fn slice(nal_type: u8, f: impl FnOnce(&mut W)) -> Vec<u8> {
    let mut w = W::default();
    f(&mut w);
    w.nal(nal_type)
}

fn stream(nals: &[Vec<u8>]) -> Vec<u8> {
    nals.iter().flat_map(|n| [&[0u8, 0, 0, 1][..], n].concat()).collect()
}

fn idr() -> Vec<u8> {
    slice(IDR_W_RADL, |w| {
        w.flag(true).flag(false).ue(0).ue(2); // first, no_output_of_prior_pics, pps, I slice
    })
}

#[test]
fn slices_select_sps_rps_by_index_or_carry_an_inter_predicted_one() {
    let by_idx = slice(1, |w| {
        w.flag(true).ue(0).ue(1).u(4, 4).flag(true).u(2, 2); // lsb 4, sps flag, idx 2 (2 bits for 3 sets)
    });
    let explicit_inter = slice(1, |w| {
        w.flag(true).ue(0).ue(1).u(4, 5).flag(false); // lsb 5, explicit set
        // inter, delta_idx_minus1 0 (-> set 2), deltaRps -1, used j0..j2, j3 unused but kept.
        w.flag(true).ue(0).flag(true).ue(0).flag(true).flag(true).flag(true).flag(false).flag(true);
    });
    let a = analyze(&stream(&[sps(false), pps(false, 0), idr(), by_idx, explicit_inter])).unwrap();
    let au = &a.aus[1];
    assert_eq!((au.poc, au.poc_lsb), (Some(4), Some(4)));
    assert_eq!((au.refs.clone(), au.other.clone()), (vec![2, 6, 7], vec![]));
    assert_eq!(au.missing, [2, 6, 7], "only POC 0 was decoded");
    // set 2 = [-2 t | +2 t, +3 t], deltaRps -1: neg (-1 unused), (-3 used); pos (+1), (+2) used.
    let au = &a.aus[2];
    assert_eq!(au.poc, Some(5));
    assert_eq!((au.refs.clone(), au.other.clone()), (vec![2, 6, 7], vec![4]));
    assert_eq!(oracle_line(au), "type=1 slices=1 lsb=5 rps=-1:0,-3:1,1:1,2:1");
}

#[test]
fn extra_header_bits_dependent_segments_and_slice_addresses() {
    let first = slice(1, |w| {
        w.flag(true).ue(0).u(2, 0b11).ue(1).u(4, 1).flag(true).u(2, 0); // 2 extra bits, lsb 1, idx 0
    });
    let second = slice(1, |w| {
        w.flag(false).ue(0).flag(false).u(4, 8).u(2, 0).ue(1).u(4, 1).flag(true).u(2, 0); // not dependent, address 8 of 16
    });
    let dependent = slice(1, |w| {
        w.flag(false).ue(0).flag(true).u(4, 12);
    });
    let a = analyze(&stream(&[sps(false), pps(true, 2), slice(IDR_N_LP, |w| {
        w.flag(true).flag(false).ue(0).u(2, 0).ue(2);
    }), first, second, dependent])).unwrap();
    assert_eq!(a.aus.len(), 2);
    assert_eq!((a.aus[1].slices, a.aus[1].poc), (3, Some(1)));
}

#[test]
fn long_term_entries_are_parsed_and_reported() {
    let lt_slice = slice(1, |w| {
        w.flag(true).ue(0).ue(1).u(4, 3).flag(true).u(2, 1); // lsb 3, SPS RPS 1
        w.ue(1).ue(1); // one SPS candidate, one explicit long-term picture
        w.flag(true).ue(2); // the SPS one: (one candidate: no index) msb present, cycle 2
        w.u(4, 7).flag(true).flag(false); // the explicit one: lsb 7, used, no msb
    });
    let a = analyze(&stream(&[sps(true), pps(false, 0), idr(), lt_slice])).unwrap();
    assert_eq!(a.aus[1].long_term, 2);
    assert_eq!(a.aus[1].refs, [1, 4], "-2 and +1 from set 1");
    assert_eq!(a.aus[1].other, [-1]);
    assert!(render(&a).contains("long-term refs present (2, 2 used, not checked)"));
}

#[test]
fn a_stream_that_starts_with_a_cra_skips_its_rasl_pictures_and_one_with_no_irap_is_unknown() {
    let trail = |lsb| slice(1, move |w| {
        w.flag(true).ue(0).ue(1).u(4, lsb).flag(true).u(2, 1);
    });
    let rasl = slice(9, |w| {
        w.flag(true).ue(0).ue(1).u(4, 14).flag(true).u(2, 1);
    });
    let cra = slice(CRA_NUT, |w| {
        w.flag(true).flag(false).ue(0).ue(2).u(4, 6).flag(true).u(2, 1);
    });
    let a = analyze(&stream(&[sps(false), pps(false, 0), trail(2), cra, rasl, trail(8)])).unwrap();
    assert_eq!(a.aus[0].poc, None);
    assert!(a.aus[0].refs.is_empty());
    // The CRA starts the sequence: POC = its LSB; the RASL picture is skipped, not "missing".
    assert_eq!((a.aus[1].poc, a.aus[1].starts_sequence), (Some(6), true));
    assert!(a.aus[2].skipped_rasl && a.aus[2].missing.is_empty());
    assert_eq!(a.aus[3].poc, Some(8));
    // Set 1 from POC 8: -2 (6, the CRA, present), -4 (4, kept), +1 (9).
    assert_eq!((a.aus[3].refs.clone(), a.aus[3].other.clone(), a.aus[3].missing.clone()), (vec![6, 9], vec![4], vec![4, 9]));
}

/// A P picture with POC LSB `lsb` and an explicit RPS of negative pictures `(delta, used)`,
/// nearest first.
fn p_pic(lsb: u32, neg: &[(i32, bool)]) -> Vec<u8> {
    slice(1, |w| {
        w.flag(true).ue(0).ue(1).u(4, lsb).flag(false); // first, pps, P slice, lsb, explicit RPS
        w.flag(false).ue(neg.len() as u32).ue(0); // not inter-predicted, nn, np
        let mut prev = 0;
        for &(d, used) in neg {
            w.ue((prev - d - 1) as u32).flag(used);
            prev = d;
        }
    })
}

#[test]
fn the_taint_chain_runs_until_a_picture_predicted_only_from_before_the_gap() {
    // POC 2 never arrives. 3 uses it (tainted), 4 uses 3 (tainted), 5 uses only POC 1 (clean).
    let a = analyze(&stream(&[
        sps(false),
        pps(false, 0),
        idr(),
        p_pic(1, &[(-1, true)]),
        p_pic(3, &[(-1, true), (-2, true)]),
        p_pic(4, &[(-1, true)]),
        p_pic(5, &[(-4, true)]),
    ]))
    .unwrap();
    let q: Vec<_> = a.aus.iter().map(|x| x.quality).collect();
    assert_eq!(q, [Quality::Clean, Quality::Clean, Quality::Tainted, Quality::Tainted, Quality::Clean]);
    let g = &a.gaps[0];
    assert_eq!((g.poc, g.gap_au, g.recovery.clean_from, g.recovery.not_clean), (2, 2, Some(4), 2));
    assert!(render(&a).contains("clean from au=4 on (type=1), 2 AUs not clean from au=2"));
}

#[test]
fn the_au_after_a_gap_that_references_only_a_picture_from_before_it_is_clean() {
    // POC 2 never arrives; 3 lists it without using it and predicts from POC 1 alone.
    let a = analyze(&stream(&[
        sps(false),
        pps(false, 0),
        idr(),
        p_pic(1, &[(-1, true)]),
        p_pic(3, &[(-1, false), (-2, true)]),
        p_pic(4, &[(-1, true)]),
    ]))
    .unwrap();
    assert_eq!(a.aus[2].missing, [2]);
    assert_eq!(a.aus[2].quality, Quality::Clean);
    assert_eq!(a.aus[3].quality, Quality::Clean);
    let g = &a.gaps[0];
    assert_eq!((g.poc, g.last_used, g.gap_au, g.recovery.clean_from, g.recovery.not_clean), (2, None, 2, Some(2), 0));
}

#[test]
fn a_hole_nothing_references_again_is_a_poc_hole_clean_at_once() {
    // POC 2 never arrives and nothing lists it: no gap, only a step of 2 in the POC chain.
    let a = analyze(&stream(&[
        sps(false),
        pps(false, 0),
        idr(),
        p_pic(1, &[(-1, true)]),
        p_pic(3, &[(-2, true)]),
        p_pic(4, &[(-1, true)]),
        p_pic(5, &[(-1, true)]),
    ]))
    .unwrap();
    assert!(a.gaps.is_empty(), "{:?}", a.gaps);
    assert_eq!(a.holes, vec![Hole { after_poc: 1, before_poc: 3, usual_step: 1, gap_au: 2, recovery: Recovery { clean_from: Some(2), first_clean: Some(2), not_clean: 0, unknown_only: false, empty: false } }]);
    let out = render(&a);
    assert!(out.contains("no missing references"), "{out}");
    assert!(out.contains("a lost last picture of a sequence is invisible"), "{out}");
    assert!(out.contains("POC hole: step 2 between POC 1 and 3 (usual step 1), before au=2"), "{out}");
    assert!(out.contains("clean from au=2 on (type=1), 0 AUs not clean from au=2"), "{out}");
}

#[test]
fn long_term_pictures_and_what_uses_them_are_unknown_never_clean() {
    let lt_slice = slice(1, |w| {
        w.flag(true).ue(0).ue(1).u(4, 3).flag(true).u(2, 1);
        w.ue(1).ue(1);
        w.flag(true).ue(2);
        w.u(4, 7).flag(true).flag(false);
    });
    let a = analyze(&stream(&[sps(true), pps(false, 0), idr(), lt_slice])).unwrap();
    assert_eq!((a.aus[0].quality, a.aus[1].quality), (Quality::Clean, Quality::Tainted));
    // Its short-term refs (POC 1 and 4) are missing here, so it is tainted; the point is only
    // that long-term refs alone give Unknown.
    let lt_only = slice(1, |w| {
        w.flag(true).ue(0).ue(1).u(4, 1).flag(false);
        w.flag(false).ue(0).ue(0); // empty explicit RPS
        w.ue(1).ue(1);
        w.flag(true).ue(2);
        w.u(4, 7).flag(true).flag(false);
    });
    // This SPS has long-term pictures, so every slice carries the two counts (both 0 here).
    let on_lt_only = slice(1, |w| {
        w.flag(true).ue(0).ue(1).u(4, 2).flag(false);
        w.flag(false).ue(1).ue(0).ue(0).flag(true); // -1, used
        w.ue(0).ue(0);
    });
    let a = analyze(&stream(&[sps(true), pps(false, 0), idr(), lt_only, on_lt_only])).unwrap();
    assert_eq!(a.aus[1].quality, Quality::Unknown);
    assert_eq!(a.aus[2].quality, Quality::Unknown, "a picture built on an unknown one is unknown, not tainted");
}

#[test]
fn a_lossless_stream_with_a_long_term_picture_shows_no_tainted_aus() {
    // This SPS has long-term pictures, so every slice carries the two counts. AU 1 has one
    // long-term entry (Unknown); 2 uses it, 3 uses 2, 4 uses only the IDR (Clean again).
    let with_lt = |lsb, neg: i32, lt: u32| slice(1, move |w| {
        w.flag(true).ue(0).ue(1).u(4, lsb).flag(false);
        w.flag(false).ue(1).ue(0).ue((-neg - 1) as u32).flag(true);
        w.ue(0).ue(lt); // no SPS candidates, `lt` explicit long-term pictures
        for _ in 0..lt {
            w.u(4, 7).flag(true).flag(false);
        }
    });
    let a = analyze(&stream(&[
        sps(true),
        pps(false, 0),
        idr(),
        with_lt(1, -1, 1),
        with_lt(2, -1, 0),
        with_lt(3, -1, 0),
        with_lt(4, -4, 0),
    ]))
    .unwrap();
    let q: Vec<_> = a.aus.iter().map(|x| x.quality).collect();
    assert_eq!(q, [Quality::Clean, Quality::Unknown, Quality::Unknown, Quality::Unknown, Quality::Clean]);
    assert!(a.aus.iter().all(|x| x.quality != Quality::Tainted));
    assert!(a.gaps.is_empty());
}

#[test]
fn a_gap_is_not_recovered_while_a_later_au_still_uses_the_lost_picture() {
    // POC 2 never arrives. 3 uses only POC 1 (Clean), 4 uses POC 2 (Tainted), 5 uses 3 (Clean).
    let a = analyze(&stream(&[
        sps(false),
        pps(false, 0),
        idr(),
        p_pic(1, &[(-1, true)]),
        p_pic(3, &[(-1, false), (-2, true)]),
        p_pic(4, &[(-2, true), (-1, true)]),
        p_pic(5, &[(-2, true)]),
    ]))
    .unwrap();
    let q: Vec<_> = a.aus.iter().map(|x| x.quality).collect();
    assert_eq!(q, [Quality::Clean, Quality::Clean, Quality::Clean, Quality::Tainted, Quality::Clean]);
    let r = &a.gaps[0].recovery;
    assert_eq!((r.first_clean, r.clean_from, r.not_clean), (Some(2), Some(4), 1));
    let out = render(&a);
    assert!(out.contains("clean from au=4 on (type=1), 1 AUs not clean from au=2; first clean au=2 (type=1) was followed"), "{out}");
}

#[test]
fn a_drop_every_other_picture_gives_a_hole_per_drop_against_the_smallest_step() {
    // POCs 0, 1, 3, 5, 7: the mode of the steps is 2, the smallest is 1.
    let a = analyze(&stream(&[
        sps(false),
        pps(false, 0),
        idr(),
        p_pic(1, &[(-1, true)]),
        p_pic(3, &[(-2, true)]),
        p_pic(5, &[(-2, true)]),
        p_pic(7, &[(-2, true)]),
    ]))
    .unwrap();
    let h: Vec<_> = a.holes.iter().map(|h| (h.after_poc, h.before_poc, h.usual_step)).collect();
    assert_eq!(h, [(1, 3, 1), (3, 5, 1), (5, 7, 1)]);
}

#[test]
fn a_short_sequence_with_a_hole_is_judged_against_the_steps_of_the_whole_file() {
    // The second sequence has two pictures, POC 0 and 2: alone its only step would be "usual".
    let a = analyze(&stream(&[
        sps(false),
        pps(false, 0),
        idr(),
        p_pic(1, &[(-1, true)]),
        p_pic(2, &[(-1, true)]),
        idr(),
        p_pic(2, &[(-2, true)]),
    ]))
    .unwrap();
    assert_eq!(a.holes.len(), 1, "{:?}", a.holes);
    let h = &a.holes[0];
    assert_eq!((h.after_poc, h.before_poc, h.usual_step, h.gap_au), (0, 2, 1, 4));
}

#[test]
fn bla_and_cra_after_eos_sequence_starts_are_flagged_like_idrs() {
    let cra = || slice(CRA_NUT, |w| {
        w.flag(true).flag(false).ue(0).ue(2).u(4, 6).flag(true).u(2, 1);
    });
    let eos = W::default().nal(EOS_NUT);
    let a = analyze(&stream(&[sps(false), pps(false, 0), idr(), p_pic(1, &[(-1, true)]), eos, cra()])).unwrap();
    assert!(a.aus[2].starts_sequence);
    let out = render(&a);
    assert!(out.contains("IDRs after the first: 0, BLA / CRA-after-EOS sequence starts: 1  <-- FLAG"), "{out}");
}

#[test]
fn only_a_used_long_term_reference_makes_a_picture_unknown() {
    let lt = |used| slice(1, move |w| {
        w.flag(true).ue(0).ue(1).u(4, 1).flag(false);
        w.flag(false).ue(1).ue(0).ue(0).flag(true); // -1, used
        w.ue(0).ue(1); // no SPS candidate, one explicit long-term picture
        w.u(4, 7).flag(used).flag(false);
    });
    let a = analyze(&stream(&[sps(true), pps(false, 0), idr(), lt(false)])).unwrap();
    assert_eq!((a.aus[1].long_term, a.aus[1].long_term_used, a.aus[1].quality), (1, 0, Quality::Clean));
    let a = analyze(&stream(&[sps(true), pps(false, 0), idr(), lt(true)])).unwrap();
    assert_eq!((a.aus[1].long_term, a.aus[1].long_term_used, a.aus[1].quality), (1, 1, Quality::Unknown));
}

#[test]
fn a_later_idr_is_flagged_in_the_summary() {
    let a = analyze(&stream(&[sps(false), pps(false, 0), idr(), p_pic(1, &[(-1, true)]), idr()])).unwrap();
    let out = render(&a);
    assert!(out.contains("IDRs after the first: 1  <-- FLAG"), "{out}");
}

#[test]
fn bad_input_is_an_error_not_a_panic() {
    assert!(analyze(&[0, 0, 1, 0x02, 0x01, 0x80]).is_err(), "a slice before any parameter set");
    assert!(analyze(&[0, 0, 1, 0x42, 1, 0xff]).is_err(), "a truncated SPS");
    assert_eq!(analyze(b"no start codes here").unwrap().aus.len(), 0);
}
