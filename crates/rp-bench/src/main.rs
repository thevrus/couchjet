//! `rp-bench count <file.rprec>`: replay a recording, print its counters, and fail when the
//! replay does not match what the live run recorded.
//! `rp-bench synth <out.rprec> [--seed N] [--h265]`: write a seeded synthetic recording.

use rp_bench::synth::{Case, DEFAULT_SEED};
use std::path::Path;
use std::process::ExitCode;

const USAGE: &str = "usage:
  rp-bench count <file.rprec>                      replay; print counters; exit 1 on a mismatch
  rp-bench synth <out.rprec> [--seed N] [--h265]   write a synthetic recording (default seed
                                                   0x5eedc0de, H.264; --h265: the cut capture
                                                   with loss concealment)";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let r = match args.as_slice() {
        ["count", file] => count(Path::new(file)),
        ["synth", out, rest @ ..] => synth_opts(rest).and_then(|(seed, h265)| synth(Path::new(out), seed, h265)),
        _ => Err(USAGE.into()),
    };
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("rp-bench: {e}");
            ExitCode::FAILURE
        }
    }
}

fn synth_opts(rest: &[&str]) -> Result<(u64, bool), String> {
    let (mut seed, mut h265) = (DEFAULT_SEED, false);
    let mut it = rest.iter();
    while let Some(&flag) = it.next() {
        match flag {
            "--seed" => {
                let n = it.next().ok_or("--seed: missing value")?;
                seed = n.parse().map_err(|e| format!("--seed {n}: {e}"))?;
            }
            "--h265" => h265 = true,
            f => return Err(format!("unknown flag {f}\n{USAGE}")),
        }
    }
    Ok((seed, h265))
}

fn count(file: &Path) -> Result<(), String> {
    let b = rp_bench::count(file).map_err(|e| format!("{}: {e}", file.display()))?;
    print!("{}", b.counters());
    b.replay.check()?;
    println!("replay matches the recording");
    Ok(())
}

fn synth(out: &Path, seed: u64, h265: bool) -> Result<(), String> {
    let case = if h265 { Case::h265(None, false).map_err(|e| format!("the H.265 capture: {e}"))? } else { Case::h264() };
    rp_bench::synth::generate_case(out, seed, &case).map_err(|e| format!("{}: {e}", out.display()))?;
    println!("wrote {} (seed {seed:#x})", out.display());
    Ok(())
}
