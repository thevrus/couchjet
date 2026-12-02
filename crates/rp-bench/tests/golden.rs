//! The CI gate (section 8.5): the seeded synthetic recording replays to the committed golden
//! counters, matches what its live side recorded, and replays the same every time.

use rp_bench::synth::{DEFAULT_SEED, generate};
use std::path::PathBuf;

fn synthetic(name: &str, seed: u64) -> PathBuf {
    let p = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}-{}.rprec", std::process::id()));
    generate(&p, seed).unwrap();
    p
}

#[test]
fn the_synthetic_recording_replays_to_the_golden_counters() {
    let p = synthetic("golden", DEFAULT_SEED);
    let b = rp_bench::count(&p).unwrap();
    let _ = std::fs::remove_file(&p);
    b.replay.check().unwrap();
    // To regenerate after a deliberate change: `cargo run -p rp-bench -- synth x.rprec`, then
    // `cargo run -p rp-bench -- count x.rprec`, and paste the counter lines.
    assert_eq!(b.counters(), include_str!("golden.txt"));
}

/// Not vacuous: the pattern exercises every path the counters name.
#[test]
fn the_synthetic_recording_exercises_every_path() {
    let p = synthetic("paths", DEFAULT_SEED);
    let b = rp_bench::count(&p).unwrap();
    let _ = std::fs::remove_file(&p);
    let (r, io) = (&b.replay, &b.io);
    assert!(r.net.frames > 100 && r.net.fec > 0 && r.net.corrupt > 0 && r.asm_skipped > 0, "{r:?}");
    assert!(r.idr_asks > 1 && io.audio > 0 && io.rumbles > 0, "{b:?}");
}

#[test]
fn a_recording_replays_the_same_every_time_and_a_seed_makes_the_same_file() {
    let (a, b) = (synthetic("det-a", DEFAULT_SEED), synthetic("det-b", DEFAULT_SEED));
    let other = synthetic("det-c", DEFAULT_SEED + 1);
    let same_file = std::fs::read(&a).unwrap() == std::fs::read(&b).unwrap();
    let (ra, rb, rc) = (rp_bench::count(&a).unwrap(), rp_bench::count(&a).unwrap(), rp_bench::count(&other).unwrap());
    for p in [a, b, other] {
        let _ = std::fs::remove_file(p);
    }
    assert!(same_file, "one seed, one file");
    assert_eq!(ra, rb);
    assert_ne!(ra.counters(), rc.counters(), "another seed, another pattern");
    rc.replay.check().unwrap();
}

/// H.265 loss with the concealment (RefGate) on, and with `idr_wait_on_loss` (the old way),
/// each also with `drop_frame_every`: every replay matches what its live side recorded, and the
/// skips come from RefGate only when it is on.
#[test]
fn h265_loss_replays_with_and_without_concealment() {
    for (drop_every, idr_wait) in [(None, false), (Some(7), false), (None, true), (Some(7), true)] {
        let case = rp_bench::synth::Case::h265(drop_every, idr_wait).unwrap();
        let name = format!("h265-{}-{idr_wait}", drop_every.unwrap_or(0));
        let p = synthetic_case(&name, &case);
        let b = rp_bench::count(&p).unwrap();
        let _ = std::fs::remove_file(&p);
        b.replay.check().unwrap_or_else(|e| panic!("{name}: {e}"));
        let r = &b.replay;
        assert!(r.net.frames > 0 && r.net.corrupt > 0 && r.idr_asks > 1, "{name}: {b:?}");
        // RefGate skips (concealed) only with the concealment on; the old way skips until an IDR.
        if idr_wait {
            assert!(r.net.concealed == 0 && r.asm_skipped > 0, "{name}: {r:?}");
        } else {
            assert!(r.net.concealed > 0 && r.asm_skipped == 0, "{name}: {r:?}");
        }
    }
}

fn synthetic_case(name: &str, case: &rp_bench::synth::Case) -> PathBuf {
    let p = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}-{}.rprec", std::process::id()));
    rp_bench::synth::generate_case(&p, DEFAULT_SEED, case).unwrap();
    p
}
