//! The admit rule on synthetic pictures, and on the cut live capture.

use super::*;
use rp_proto::hevc::{IDR_W_RADL, Pocs};

const FRAME_US: u64 = 16_667;

fn pic(poc: i64, used: &[i64]) -> Pic {
    Pic {
        nal_type: 1,
        poc,
        chain_known: true,
        irap: false,
        starts_sequence: false,
        poc_lsb: Some(poc as u32),
        rps: None,
        used_st: Pocs::from_slice(used),
        long_term: 0,
        long_term_used: 0,
        max_poc_lsb: 16,
    }
}

/// [`RefGate::judge`] with the frame-index step a console sending one frame index per picture
/// would give: the POC step since the last picture (1 when there is none to go by).
fn j(g: &mut RefGate, now_us: u64, pic: Result<Pic, HevcError>, irap: bool) -> bool {
    let step = match (&pic, g.last_poc) {
        (Ok(p), Some(prev)) if !p.irap && p.poc > prev => (p.poc - prev) as u16,
        _ => 1,
    };
    g.judge(now_us, pic, Some(step), || irap)
}

fn idr(poc: i64) -> Pic {
    Pic { nal_type: IDR_W_RADL, irap: true, starts_sequence: true, poc_lsb: None, ..pic(poc, &[]) }
}

/// Judges `pics` one frame apart from `t0`; what was admitted.
fn run(g: &mut RefGate, t0: u64, pics: &[Pic]) -> Vec<bool> {
    pics.iter().enumerate().map(|(i, p)| j(g, t0 + i as u64 * FRAME_US, Ok(*p), false)).collect()
}

#[test]
fn a_dependent_chain_is_skipped_until_a_picture_predicts_only_from_delivered_ones() {
    let mut g = RefGate::new(false);
    assert_eq!(run(&mut g, 0, &[idr(0), pic(1, &[0])]), [true, true]);
    // POC 2 is lost. 3 uses it, 4 uses 3, 5 uses 4 and 1, 6 uses only 1: admitted, and 7 on it.
    g.loss();
    let got = run(&mut g, 100_000, &[pic(3, &[2]), pic(4, &[3]), pic(5, &[4, 1]), pic(6, &[1]), pic(7, &[6])]);
    assert_eq!(got, [false, false, false, true, true]);
    assert!(g.run.is_none(), "the admitted frame ended the run");
    assert!(!g.wants_idr(1_000_000));
}

/// The decoder never sees skipped pictures, so it derives each POC from the last delivered one;
/// with a 4-bit LSB that holds only within 8 POCs of it.
#[test]
fn after_a_skip_of_more_than_half_the_poc_lsb_range_even_an_intact_reference_is_not_enough() {
    let mut g = RefGate::new(false);
    assert_eq!(run(&mut g, 0, &[idr(0), pic(1, &[0])]), [true, true]);
    // POC 2 is lost; 3..=11 hang on it (9 frames).
    let chain: Vec<Pic> = (3..=11).map(|p| pic(p, &[p - 1])).collect();
    assert!(run(&mut g, 100_000, &chain).iter().all(|&a| !a));
    // 12 predicts only from 1, which the decoder has, but 12 - 1 > 8: still held back.
    assert!(!j(&mut g, 300_000, Ok(pic(12, &[1])), false));
    assert!(g.wants_idr(300_000));
    // Within 8 of the last delivered picture it would have passed.
    let mut g = RefGate::new(false);
    run(&mut g, 0, &[idr(0), pic(1, &[0])]);
    let chain: Vec<Pic> = (3..=8).map(|p| pic(p, &[p - 1])).collect();
    assert!(run(&mut g, 100_000, &chain).iter().all(|&a| !a));
    assert!(j(&mut g, 300_000, Ok(pic(9, &[1])), false));
}

#[test]
fn a_run_wants_an_idr_from_150_ms_until_an_admitted_frame_or_an_irap() {
    let mut g = RefGate::new(false);
    run(&mut g, 0, &[idr(0), pic(1, &[0])]);
    let t = 1_000_000;
    assert!(!j(&mut g, t, Ok(pic(3, &[2])), false));
    assert!(!g.wants_idr(t + IDR_AFTER_US - 1));
    assert!(g.wants_idr(t + IDR_AFTER_US));
    g.idr_asked();
    assert!(g.run.is_some_and(|r| r.idr_asked && r.skipped == 1));
    // An IDR ends it and resets the sequence: POC 1 of the old one is gone.
    assert!(j(&mut g, t + 200_000, Ok(idr(0)), false));
    assert!(!g.wants_idr(t + 400_000));
    assert!(j(&mut g, t + 220_000, Ok(pic(1, &[0])), false));
    assert!(!j(&mut g, t + 240_000, Ok(pic(2, &[-5])), false), "a POC from before the IDR");
}

#[test]
fn used_long_term_refs_pass_before_any_loss_and_are_skipped_after_one_until_an_irap() {
    let lt = |poc, used: &[i64]| Pic { long_term: 1, long_term_used: 1, ..pic(poc, used) };
    let mut g = RefGate::new(false);
    assert_eq!(run(&mut g, 0, &[idr(0), lt(1, &[0]), lt(2, &[1])]), [true, true, true]);
    g.loss();
    assert_eq!(run(&mut g, 100_000, &[lt(3, &[2]), pic(4, &[2])]), [false, true], "short-term only is judged as usual");
    // Unused long-term entries do not count.
    assert!(j(&mut g, 200_000, Ok(Pic { long_term: 2, ..pic(5, &[4]) }), false));
    assert_eq!(run(&mut g, 300_000, &[idr(0), lt(1, &[0])]), [true, true], "the IRAP clears the loss");
}

#[test]
fn without_parameter_sets_or_after_a_parse_failure_frames_pass_until_a_loss_then_only_iraps() {
    let mut g = RefGate::new(false);
    let bad = Err(HevcError::Truncated);
    // Nothing parsed yet: all pass while nothing is lost.
    assert!(j(&mut g, 0, Err(HevcError::MissingParamSet), false));
    assert!(j(&mut g, 1, Err(HevcError::BeforeIrap), false));
    g.loss();
    assert!(!j(&mut g, 2, bad, false));
    assert!(g.wants_idr(2), "no POC tracking: an IDR at once, as before concealment");
    // An IRAP whose header did not parse still passes and clears the loss; tracking stays off.
    assert!(j(&mut g, 3, bad, true));
    assert!(g.blind && !g.wants_idr(3));
    assert!(j(&mut g, 4, Ok(pic(9, &[8])), false), "blind and no loss: passes unchecked");
    // A parsed IRAP turns tracking back on.
    assert_eq!(run(&mut g, 10, &[idr(0), pic(1, &[0]), pic(3, &[2])]), [true, true, false]);
    assert!(!g.blind);
    // A failure mid-sequence after a loss: blind skip until an IRAP.
    g.loss();
    assert!(!j(&mut g, 100, bad, false));
    assert!(!j(&mut g, 101, Ok(pic(4, &[1])), false), "blind: refs are not trusted");
    assert!(j(&mut g, 102, Ok(idr(0)), false));
}

#[test]
fn the_delivered_set_forgets_pocs_older_than_its_ring() {
    let mut g = RefGate::new(false);
    let mut pics = vec![idr(0)];
    pics.extend((1..=DELIVERED as i64).map(|p| pic(p, &[p - 1])));
    assert!(run(&mut g, 0, &pics).iter().all(|&a| a));
    assert!(!j(&mut g, 1_000_000, Ok(pic(36, &[0])), false), "POC 0 left the ring");
    assert!(j(&mut g, 1_000_001, Ok(pic(37, &[1])), false));
}

/// The cut live capture through `admit`: exactly the AUs its analysis lists as tainted (121 and
/// 240, the ones right after a drop) are skipped, and no run lasts long enough to want an IDR.
#[test]
fn on_the_live_capture_only_the_aus_after_each_drop_are_skipped() {
    let (header, aus) = super::phase0_cut();
    let mut g = RefGate::new(false);
    g.configure(&header);
    let mut skipped = vec![];
    for (i, au) in aus.iter().enumerate() {
        let t = i as u64 * FRAME_US;
        // One frame index per picture, plus one for each real drop before it.
        let index = (i + 1 + [121, 240].iter().filter(|&&d| d <= i).count()) as u16;
        if !g.admit(t, index, au) {
            skipped.push(i);
        }
        assert!(!g.wants_idr(t + FRAME_US), "au {i}: skipped {skipped:?}");
    }
    assert_eq!(skipped, [121, 240]);
}

/// A CRA that does not start a coded video sequence keeps the POC running, but pictures before
/// it are still no reference for the trailing pictures after it (8.3.2): one that names a
/// pre-CRA POC is held back, though that picture was delivered.
#[test]
fn after_a_mid_sequence_cra_a_picture_referencing_a_pre_cra_poc_is_skipped() {
    let mut g = RefGate::new(false);
    assert_eq!(run(&mut g, 0, &[idr(0), pic(1, &[0]), pic(2, &[1])]), [true, true, true]);
    let cra = Pic { nal_type: 21, irap: true, starts_sequence: false, ..pic(3, &[]) };
    assert_eq!(run(&mut g, 100_000, &[cra, pic(4, &[3]), pic(5, &[4, 2])]), [true, true, false]);
    // The CRA and what follows from it still pass.
    assert!(j(&mut g, 200_000, Ok(pic(6, &[4])), false));
}
