//! H.265 loss concealment: after a lost frame, hold back only the frames that predict from a
//! picture the decoder never got, instead of every frame until the next IDR.
//!
//! [`RefGate`] reads each assembled access unit's slice header ([`rp_proto::hevc`]) and keeps
//! the POCs delivered to the decoder in the current coded video sequence. A frame passes when
//! every short-term picture it predicts from was delivered; otherwise it is skipped, and its POC
//! never joins the set, so what predicts from it is skipped too. The decoder therefore never
//! gets a frame with a missing reference, and its own failure path keeps meaning a real decoder
//! failure. An IDR is asked for only when skipping goes on ([`IDR_AFTER_US`]).
//! docs/video-loss-concealment.md has the measurements behind it.

use rp_proto::hevc::{self, HevcError, HevcRefs, Pic};

/// POCs remembered as delivered. The console's RPS lists 9 pictures; a reference older than
/// this ring counts as missing, which only skips a frame that might have decoded.
const DELIVERED: usize = 32;
/// A run of skipped frames this long without an admitted one asks for an IDR.
pub(crate) const IDR_AFTER_US: u64 = 150_000;

/// Frames skipped since the last admitted one.
#[derive(Debug, Clone, Copy)]
struct Run {
    start_us: u64,
    skipped: u32,
    /// Skipped without POC tracking (a header that did not parse after a loss): ask for an
    /// IDR at once, as before concealment.
    blind: bool,
    idr_asked: bool,
}

pub(crate) struct RefGate {
    /// Boxed: the parameter-set slots are ~20 KB, allocated once here.
    refs: Box<HevcRefs>,
    /// POC tracking cannot be trusted: before the first IRAP, after an access unit whose header
    /// did not parse, after a POC that does not follow the frame-index step, or after a profile
    /// switch, until the next IRAP that parses. Frames are then judged the old
    /// way: all pass until a loss, then none but IRAPs.
    blind: bool,
    /// A loss happened since the last IRAP (reported by the assembler, or seen as a missing
    /// reference).
    lost: bool,
    delivered: [i64; DELIVERED],
    len: usize,
    next: usize,
    /// Frame index of the last access unit judged, and the POC of the last one whose POC was
    /// derived (delivered or skipped): the console sends one frame index per picture, so the
    /// two advance together while POC derivation holds.
    last_index: Option<u16>,
    last_poc: Option<i64>,
    /// POC of the last picture delivered: the decoder derives each POC from it alone, since it
    /// never sees the skipped ones.
    last_delivered: Option<i64>,
    run: Option<Run>,
    v: bool,
}

impl RefGate {
    pub(crate) fn new(verbose: bool) -> Self {
        Self {
            refs: Box::new(HevcRefs::new()),
            blind: true,
            lost: false,
            delivered: [0; DELIVERED],
            len: 0,
            next: 0,
            last_index: None,
            last_poc: None,
            last_delivered: None,
            run: None,
            v: verbose,
        }
    }

    /// A profile header: its VPS/SPS/PPS. One that does not parse leaves the frames that need
    /// it to fail their parse, which takes the safe path. A new profile is a new picture size
    /// and possibly new parameter sets: POC tracking restarts at the next IRAP that parses.
    pub(crate) fn configure(&mut self, header: &[u8]) {
        self.blind = true;
        if let Err(e) = self.refs.configure(header) {
            log!(self.v, "loss concealment: profile header did not parse ({e}); IDR wait after a loss");
        }
    }

    /// The assembler reported a lost frame.
    pub(crate) fn loss(&mut self) {
        self.lost = true;
    }

    /// Whether the access unit `au`, frame `frame_index`, assembled at `now_us`, may go to the
    /// decoder.
    pub(crate) fn admit(&mut self, now_us: u64, frame_index: u16, au: &[u8]) -> bool {
        let index_delta = self.last_index.map(|l| frame_index.wrapping_sub(l));
        self.last_index = Some(frame_index);
        let pic = self.refs.picture(au);
        let irap = || hevc::first_slice_type(au).is_some_and(hevc::is_irap);
        self.judge(now_us, pic, index_delta, irap)
    }

    /// [`Self::admit`] on a parsed picture. `index_delta`: frame indexes since the last access
    /// unit judged. `irap` reads the NAL type when the header did not parse.
    fn judge(&mut self, now_us: u64, pic: Result<Pic, HevcError>, index_delta: Option<u16>, irap: impl FnOnce() -> bool) -> bool {
        match pic {
            Ok(p) if p.irap => {
                self.last_poc = Some(p.poc);
                // Pictures before an IRAP are no reference for the trailing pictures after it, and
                // a stale entry could match an aliased POC (RASL pictures, which may reference
                // them, are then skipped: the safe side).
                (self.len, self.next) = (0, 0);
                self.blind = false;
                self.intra(now_us);
                self.deliver(p.poc);
                true
            }
            Ok(p) if !self.blind => {
                // POC MSB inference (8.3.1) holds only across fewer than MaxPicOrderCntLsb / 2
                // pictures. Frames lost whole never update it, so after a longer burst the POC
                // aliases onto an older picture and so would its references. The derived POC
                // must be the last one plus the frame indexes in between; otherwise tracking
                // is off until the next IRAP.
                let coherent = index_delta.zip(self.last_poc).is_some_and(|(d, prev)| {
                    u32::from(d) <= p.max_poc_lsb / 2 && p.poc == prev + i64::from(d)
                });
                self.last_poc = Some(p.poc);
                if !coherent {
                    self.blind = true;
                    self.lost = true;
                    return self.judge_blind(now_us);
                }
                // The decoder's own POC derivation runs from the last delivered picture: a skip
                // of more than half the LSB range would make it misplace this one.
                let half = i64::from(p.max_poc_lsb / 2);
                let decoder_poc_ok = self.last_delivered.is_some_and(|d| p.poc - d > -half && p.poc - d <= half);
                if !decoder_poc_ok {
                    // POC only grows while coherent, so nothing but an IRAP can pass from here:
                    // ask for the IDR at once.
                    self.lost = true;
                    self.skip(now_us, true);
                    return false;
                }
                let refs_here = p.used_st.as_slice().iter().all(|r| self.delivered[..self.len].contains(r));
                if refs_here && !(p.used_lt() && self.lost) {
                    self.deliver(p.poc);
                    self.end_run(now_us);
                    return true;
                }
                // A used long-term picture is not resolved to a POC: after a loss it may be the
                // lost one.
                self.lost = true;
                self.skip(now_us, false);
                false
            }
            Ok(_) | Err(HevcError::BeforeIrap) => self.judge_blind(now_us),
            Err(_) => {
                self.blind = true;
                if irap() {
                    self.intra(now_us);
                    return true;
                }
                self.judge_blind(now_us)
            }
        }
    }

    /// An IRAP picture: decodable on its own.
    fn intra(&mut self, now_us: u64) {
        self.lost = false;
        self.end_run(now_us);
    }

    fn judge_blind(&mut self, now_us: u64) -> bool {
        if self.lost {
            self.skip(now_us, true);
            return false;
        }
        self.end_run(now_us);
        true
    }

    fn deliver(&mut self, poc: i64) {
        self.last_delivered = Some(poc);
        self.delivered[self.next] = poc;
        self.next = (self.next + 1) % DELIVERED;
        self.len = (self.len + 1).min(DELIVERED);
    }

    fn skip(&mut self, now_us: u64, blind: bool) {
        let r = self.run.get_or_insert(Run { start_us: now_us, skipped: 0, blind: false, idr_asked: false });
        r.skipped += 1;
        r.blind |= blind;
    }

    fn end_run(&mut self, now_us: u64) {
        if let Some(r) = self.run.take() {
            log!(
                self.v,
                "concealed loss: skipped {} frames over {} ms (idr asked: {})",
                r.skipped,
                now_us.saturating_sub(r.start_us) / 1000,
                if r.idr_asked { "yes" } else { "no" }
            );
        }
    }

    /// Skipping has gone on for [`IDR_AFTER_US`] (or skips without POC tracking): an IDR is
    /// wanted. The caller's IDR pacer decides when one goes out.
    pub(crate) fn wants_idr(&self, now_us: u64) -> bool {
        self.run.is_some_and(|r| r.blind || now_us.saturating_sub(r.start_us) >= IDR_AFTER_US)
    }

    /// An IDR request went out while [`Self::wants_idr`] held.
    pub(crate) fn idr_asked(&mut self) {
        if let Some(r) = self.run.as_mut() {
            r.idr_asked = true;
        }
    }
}

/// rp-proto's testdata/phase0_cut.h265 (see its make_phase0_cut.py): the profile header
/// (VPS, SPS, PPS), and AUs 0..=259 of a live 1080p60 PS5 capture with two dropped frames, each
/// AU one slice NAL cut after its header.
#[cfg(test)]
pub(crate) fn phase0_cut() -> (Vec<u8>, Vec<Vec<u8>>) {
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../rp-proto/testdata/phase0_cut.h265");
    let data = std::fs::read(p).unwrap();
    let (mut header, mut aus) = (vec![], vec![]);
    for nal in hevc::nal_units(&data) {
        let unit = [&[0u8, 0, 0, 1][..], nal].concat();
        if (nal[0] >> 1) & 0x3f >= 32 { header.extend(unit) } else { aus.push(unit) }
    }
    (header, aus)
}

#[cfg(test)]
mod tests;
