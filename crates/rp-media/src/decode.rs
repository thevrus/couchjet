//! The codec-neutral half of a decoder back end, shared by every platform that feeds an
//! Annex-B decoder (Media Foundation on Windows, `AMediaCodec` on Android): the access-unit
//! rewrite, the IDR gate, and the counters behind [`SinkStats`].

use std::sync::atomic::Ordering::Relaxed;
use std::sync::atomic::{AtomicBool, AtomicU64};

use crate::SinkStats;
use crate::annexb::{self, AuInfo, ParamSets};

// ---------------------------------------------------------------------------------------------
// Access units

/// Rewrites one Annex-B access unit into the form a hardware decoder takes (the Media Foundation MFT and `AMediaCodec` alike): Annex-B with 4-byte
/// start codes, access unit delimiters removed, and the current parameter sets in front of every
/// IRAP picture (the decoder reads them in-band; repeating them at each IRAP costs a few dozen bytes
/// and makes every IRAP a clean entry point, including after an in-band parameter change).
///
/// In-band parameter sets update `params`, exactly as [`annexb::convert_au`] does. `scratch` and
/// `out` are caller-owned and reused, so a warm call does not allocate.
pub(crate) fn annexb_input_au(
    hevc: bool,
    au: &[u8],
    params: &mut ParamSets,
    scratch: &mut Vec<u8>,
    out: &mut Vec<u8>,
) -> AuInfo {
    const START: [u8; 4] = [0, 0, 0, 1];
    let info = annexb::convert_au(hevc, au, params, scratch);
    out.clear();
    if info.slices == 0 {
        return info;
    }
    if info.irap && params.is_complete(hevc) {
        for ps in [&params.vps, &params.sps, &params.pps] {
            if !ps.is_empty() {
                out.extend_from_slice(&START);
                out.extend_from_slice(ps);
            }
        }
    }
    // `convert_au` wrote 4-byte big-endian lengths; each becomes a 4-byte start code.
    let mut i = 0;
    while let Some(len) = scratch.get(i..i + 4) {
        let len = u32::from_be_bytes([len[0], len[1], len[2], len[3]]) as usize;
        let Some(nal) = scratch.get(i + 4..i + 4 + len) else {
            break; // cannot happen: `convert_au` wrote both
        };
        out.extend_from_slice(&START);
        out.extend_from_slice(nal);
        i += 4 + len;
    }
    info
}

/// What `submit` does with an access unit, given what [`annexb_input_au`] found in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Step {
    /// No picture (parameter sets or SEI only): not counted as a frame.
    Skip,
    /// A non-IRAP picture while the sink needs an IDR: dropped and counted.
    DropWaitingIdr,
    Decode,
}

pub(crate) fn step(waiting_idr: bool, info: &AuInfo) -> Step {
    if info.slices == 0 {
        Step::Skip
    } else if waiting_idr && !info.irap {
        Step::DropWaitingIdr
    } else {
        Step::Decode
    }
}
// ---------------------------------------------------------------------------------------------
// Counters

/// The atomics behind [`SinkStats`], shared by the decode and present threads.
#[derive(Default)]
pub(crate) struct Counters {
    pub submitted: AtomicU64,
    pub decoded: AtomicU64,
    pub presented: AtomicU64,
    pub dropped_waiting_idr: AtomicU64,
    pub dropped_by_decoder: AtomicU64,
    pub dropped_no_drawable: AtomicU64,
    pub dropped_superseded: AtomicU64,
    pub skipped_hidden: AtomicU64,
    pub decode_errors: AtomicU64,
    pub frame_copies: AtomicU64,
    pub software_decode_samples: AtomicU64,
    pub gpu_copies: AtomicU64,
    pub sessions: AtomicU64,
    pub input_buffers: AtomicU64,
    pub last_submit_us: AtomicU64,
    pub submit_us_sum: AtomicU64,
    pub max_submit_us: AtomicU64,
    pub last_decode_us: AtomicU64,
    pub decode_us_sum: AtomicU64,
    pub last_present_us: AtomicU64,
    pub present_us_sum: AtomicU64,
    pub last_total_us: AtomicU64,
    pub total_us_sum: AtomicU64,
    pub max_drawable_wait_us: AtomicU64,
    /// Generated frames presented, and whether they are held back for being made too slowly.
    /// Only the Android backend makes any.
    pub generated: AtomicU64,
    /// Repeats decoded and never shown because a generated frame took their slot.
    pub framegen_left_out: AtomicU64,
    pub framegen_behind: AtomicBool,
    pub width: AtomicU64,
    pub height: AtomicU64,
    pub pixel_format: AtomicU64,
}

impl Counters {
    pub fn add(c: &AtomicU64) {
        c.fetch_add(1, Relaxed);
    }

    /// Stores `us` as the last value and adds it to the sum.
    pub fn record(last: &AtomicU64, sum: &AtomicU64, us: u64) {
        last.store(us, Relaxed);
        sum.fetch_add(us, Relaxed);
    }

    pub fn snapshot(&self) -> SinkStats {
        let g = |c: &AtomicU64| c.load(Relaxed);
        let dropped_waiting_idr = g(&self.dropped_waiting_idr);
        let dropped_by_decoder = g(&self.dropped_by_decoder);
        let dropped_no_drawable = g(&self.dropped_no_drawable);
        let dropped_superseded = g(&self.dropped_superseded);
        SinkStats {
            frames_submitted: g(&self.submitted),
            frames_decoded: g(&self.decoded),
            frames_presented: g(&self.presented),
            frames_dropped: dropped_waiting_idr
                + dropped_by_decoder
                + dropped_no_drawable
                + dropped_superseded,
            dropped_waiting_idr,
            dropped_by_decoder,
            dropped_no_drawable,
            dropped_superseded,
            skipped_hidden: g(&self.skipped_hidden),
            decode_errors: g(&self.decode_errors),
            frame_copies: g(&self.frame_copies),
            software_decode_samples: g(&self.software_decode_samples),
            gpu_copies: g(&self.gpu_copies),
            sessions_created: g(&self.sessions),
            input_buffers: g(&self.input_buffers),
            last_submit_us: g(&self.last_submit_us),
            submit_us_sum: g(&self.submit_us_sum),
            max_submit_us: g(&self.max_submit_us),
            last_decode_us: g(&self.last_decode_us),
            decode_us_sum: g(&self.decode_us_sum),
            last_present_us: g(&self.last_present_us),
            present_us_sum: g(&self.present_us_sum),
            last_total_us: g(&self.last_total_us),
            total_us_sum: g(&self.total_us_sum),
            // No glass-time source yet (PR 3: `GetFrameStatistics`).
            frames_on_glass: 0,
            frames_glass_unreported: 0,
            last_glass_us: 0,
            glass_us_sum: 0,
            max_drawable_wait_us: g(&self.max_drawable_wait_us),
            // Frames are presented as soon as they are drawn, not on a display clock.
            display_ticks: 0,
            frames_generated: g(&self.generated),
            framegen_left_out: g(&self.framegen_left_out),
            framegen_behind: self.framegen_behind.load(Relaxed),
            width: g(&self.width) as u32,
            height: g(&self.height) as u32,
            pixel_format: g(&self.pixel_format) as u32,
            ..Default::default()
        }
    }
}

/// FourCC of a decoded pixel format, as `SinkStats::pixel_format` reports it.
pub(crate) fn fourcc(format: crate::PixelFormat) -> u32 {
    u32::from_be_bytes(match format {
        crate::PixelFormat::Nv12 => *b"NV12",
        crate::PixelFormat::P010 => *b"P010",
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::annexb::nals;

    const H264_SPS: &[u8] = &[0x67, 0x64, 0x00, 0x2a, 0xac];
    const H264_PPS: &[u8] = &[0x68, 0xee, 0x3c, 0x80];
    const IDR: &[u8] = &[0x65, 0x88, 0x84, 0x21];
    const P: &[u8] = &[0x41, 0x9a, 0x02];
    const AUD: &[u8] = &[0x09, 0xf0];

    fn annexb(units: &[&[u8]], three_byte: bool) -> Vec<u8> {
        let mut v = Vec::new();
        for u in units {
            v.extend_from_slice(if three_byte {
                &[0, 0, 1][..]
            } else {
                &[0, 0, 0, 1]
            });
            v.extend_from_slice(u);
        }
        v
    }

    fn params() -> ParamSets {
        ParamSets {
            vps: Vec::new(),
            sps: H264_SPS.to_vec(),
            pps: H264_PPS.to_vec(),
        }
    }

    #[test]
    fn irap_gets_parameter_sets_and_4_byte_start_codes() {
        let mut ps = params();
        let (mut scratch, mut out) = (Vec::new(), Vec::new());
        let info = annexb_input_au(
            false,
            &annexb(&[AUD, IDR], true),
            &mut ps,
            &mut scratch,
            &mut out,
        );
        assert!(info.irap && !info.params_changed);
        assert_eq!(out, annexb(&[H264_SPS, H264_PPS, IDR], false));
    }

    #[test]
    fn non_irap_is_passed_through_without_parameter_sets() {
        let mut ps = params();
        let (mut scratch, mut out) = (Vec::new(), Vec::new());
        let info = annexb_input_au(
            false,
            &annexb(&[P, P], true),
            &mut ps,
            &mut scratch,
            &mut out,
        );
        assert_eq!((info.irap, info.slices), (false, 2));
        assert_eq!(out, annexb(&[P, P], false));
    }

    #[test]
    fn in_band_parameter_change_is_applied_and_prepended() {
        let mut ps = params();
        let new_sps = [0x67, 0x64, 0x00, 0x33, 0xac];
        let (mut scratch, mut out) = (Vec::new(), Vec::new());
        let au = annexb(&[&new_sps, H264_PPS, IDR], false);
        let info = annexb_input_au(false, &au, &mut ps, &mut scratch, &mut out);
        assert!(info.params_changed && info.irap);
        assert_eq!(ps.sps, new_sps);
        assert_eq!(out, annexb(&[&new_sps, H264_PPS, IDR], false));
        // Every NAL in the output is found again by the splitter.
        assert_eq!(nals(&out).count(), 3);
    }

    #[test]
    fn parameter_sets_only_produce_no_input() {
        let mut ps = ParamSets::default();
        let (mut scratch, mut out) = (Vec::new(), vec![1, 2, 3]);
        let info = annexb_input_au(
            false,
            &annexb(&[H264_SPS, H264_PPS], false),
            &mut ps,
            &mut scratch,
            &mut out,
        );
        assert_eq!(info.slices, 0);
        assert!(out.is_empty());
        assert_eq!(step(false, &info), Step::Skip);
    }

    #[test]
    fn hevc_irap_gets_vps_sps_pps() {
        let vps = [0x40, 0x01, 0x0c];
        let sps = [0x42, 0x01, 0x01];
        let pps = [0x44, 0x01, 0xc1];
        let cra = [0x2a, 0x01, 0xaf]; // type 21 (CRA), first slice
        let mut ps = ParamSets {
            vps: vps.to_vec(),
            sps: sps.to_vec(),
            pps: pps.to_vec(),
        };
        let (mut scratch, mut out) = (Vec::new(), Vec::new());
        let info = annexb_input_au(
            true,
            &annexb(&[&cra], false),
            &mut ps,
            &mut scratch,
            &mut out,
        );
        assert!(info.irap);
        assert_eq!(out, annexb(&[&vps, &sps, &pps, &cra], false));
    }

    #[test]
    fn warm_rewrite_does_not_allocate() {
        let mut ps = params();
        let (mut scratch, mut out) = (Vec::new(), Vec::new());
        let au = annexb(&[AUD, IDR], true);
        annexb_input_au(false, &au, &mut ps, &mut scratch, &mut out);
        let caps = (scratch.capacity(), out.capacity());
        for _ in 0..10 {
            annexb_input_au(false, &au, &mut ps, &mut scratch, &mut out);
        }
        assert_eq!((scratch.capacity(), out.capacity()), caps);
    }

    #[test]
    fn gate_drops_non_idr_while_waiting() {
        let p = AuInfo {
            irap: false,
            slices: 1,
            params_changed: false,
        };
        let idr = AuInfo { irap: true, ..p };
        assert_eq!(step(true, &p), Step::DropWaitingIdr);
        assert_eq!(step(true, &idr), Step::Decode);
        assert_eq!(step(false, &p), Step::Decode);
    }

    #[test]
    fn snapshot_sums_drops() {
        let c = Counters::default();
        Counters::add(&c.dropped_waiting_idr);
        Counters::add(&c.dropped_superseded);
        Counters::add(&c.dropped_superseded);
        Counters::add(&c.skipped_hidden);
        Counters::record(&c.last_decode_us, &c.decode_us_sum, 700);
        Counters::record(&c.last_decode_us, &c.decode_us_sum, 300);
        let s = c.snapshot();
        assert_eq!(s.frames_dropped, 3, "skipped_hidden is not a drop");
        assert_eq!((s.last_decode_us, s.decode_us_sum), (300, 1000));
    }

    #[test]
    fn fourcc_text() {
        let s = SinkStats {
            pixel_format: fourcc(crate::PixelFormat::P010),
            ..SinkStats::default()
        };
        assert_eq!(s.pixel_format_fourcc(), ['P', '0', '1', '0']);
    }
}
