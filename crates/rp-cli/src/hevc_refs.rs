//! `rp hevc-refs <file.h265>`: which pictures does each access unit of an Annex-B HEVC dump
//! reference, and which of those never appear in the dump?
//!
//! Built to measure what the console does after the client reports a lost frame without asking
//! for an IDR: drop an access unit (or let `rp stream --drop-frame-every N` do it) and see
//! whether, and for how many frames, later pictures still list the lost POC in their
//! reference picture set.
//!
//! The bitstream is read by [`rp_proto::hevc`] (parameter sets, slice headers, RPS, POC), the
//! same reader the client's loss concealment uses; this module keeps the analysis on top: what
//! is missing, what is tainted, and how long until the picture is clean again.

use rp_proto::hevc::{self, HevcRefs, IDR_N_LP, IDR_W_RADL, Nal, Rps, is_idr, is_irap, is_rasl};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

#[cfg(test)]
use rp_proto::hevc::{CRA_NUT, EOS_NUT};

type R<T> = Result<T, String>;

pub fn run(rest: &[&str]) -> Result<(), String> {
    let [path] = rest else {
        return Err("usage: rp hevc-refs <file.h265>".into());
    };
    let data = std::fs::read(path).map_err(|e| format!("read {path}: {e}"))?;
    print!("{}", render(&analyze(&data)?));
    Ok(())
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

pub fn analyze(data: &[u8]) -> R<Analysis> {
    let mut refs = HevcRefs::new();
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

    for nal in hevc::nal_units(data) {
        let n = aus.len();
        let nal_type = (nal[0] >> 1) & 0x3f;
        let pic = match refs.nal(nal) {
            Ok(Nal::Picture(p)) => p,
            Ok(Nal::SliceSegment) => {
                let Some(au) = aus.last_mut() else {
                    return Err("the stream starts in the middle of a picture".into());
                };
                au.slices += 1;
                continue;
            }
            Ok(_) => continue,
            Err(e) if nal_type >= 32 => return Err(format!("NAL {nal_type}: {e}")),
            Err(e) => return Err(format!("slice NAL {nal_type} after AU {n}: {e}")),
        };
        let mut au = Au {
            n,
            poc: None,
            nal_type,
            slices: 1,
            poc_lsb: pic.poc_lsb,
            rps: pic.rps,
            refs: vec![],
            other: vec![],
            missing: vec![],
            long_term: pic.long_term,
            long_term_used: pic.long_term_used,
            skipped_rasl: false,
            starts_sequence: pic.starts_sequence,
            quality: Quality::Unknown,
        };
        if pic.starts_sequence {
            skip_rasl = !is_idr(nal_type);
            decoded.clear();
            tainted.clear();
            unknown.clear();
            seq += 1;
        }
        if pic.chain_known {
            let poc = pic.poc;
            au.poc = Some(poc);
            if is_rasl(nal_type) && skip_rasl {
                au.skipped_rasl = true;
            } else {
                for (d, used) in pic.rps.iter().flat_map(Rps::entries) {
                    let p = poc + d as i64;
                    if used { au.refs.push(p) } else { au.other.push(p) }
                    if !decoded.contains(&p) {
                        au.missing.push(p);
                        missing_refs.entry((seq, p)).or_default().push((n, used));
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
        hevc::CRA_NUT => "CRA",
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
