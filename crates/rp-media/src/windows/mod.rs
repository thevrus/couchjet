//! Windows backend: Media Foundation decoder MFT → D3D11 texture → our own D3D11 flip-model
//! swap chain. Design and sources: `docs/windows-video-backend.md`.
//!
//! - [`MfSink`] is the [`VideoSink`](crate::VideoSink). It drives the in-box decoder MFT
//!   synchronously on the caller's thread (`ProcessInput`, then `ProcessOutput` until it asks
//!   for more input), with our D3D11 device handed over through `IMFDXGIDeviceManager` and low-
//!   latency mode on. Decoded frames stay in the decoder's textures: no CPU copy.
//! - With a window ([`MfSink::with_hwnd`]) a present thread takes the newest decoded frame from a
//!   one-slot mailbox, converts Y'CbCr to RGB in one pixel-shader pass that reads the decoder's
//!   texture directly, and presents on a `FLIP_DISCARD` swap chain with a frame-latency waitable
//!   object and a maximum frame latency of 1.
//! - [`window`] is a bare Win32 window for examples and tests.
//!
//! The platform-neutral logic (access-unit rewrite, IDR gating, geometry, present arguments,
//! mailbox, counters, codec capabilities) is compiled on every host under `cfg(test)` and
//! unit-tested there; only the COM / D3D11 code needs Windows.

use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::Duration;

use crate::annexb::{self, AuInfo, ParamSets};
use crate::{Codec, SinkStats};

#[cfg(target_os = "windows")]
mod decode;
#[cfg(target_os = "windows")]
mod gpu;
#[cfg(target_os = "windows")]
mod present;
#[cfg(target_os = "windows")]
pub mod window;

#[cfg(target_os = "windows")]
pub use decode::{MfSink, decoder_caps};
#[cfg(target_os = "windows")]
pub use present::PresentOptions;

// ---------------------------------------------------------------------------------------------
// Access units

/// Rewrites one Annex-B access unit into the form the decoder MFT takes: Annex-B with 4-byte
/// start codes, access unit delimiters removed, and the current parameter sets in front of every
/// IRAP picture (the MFT reads them in-band; repeating them at each IRAP costs a few dozen bytes
/// and makes every IRAP a clean entry point, including after an in-band parameter change).
///
/// In-band parameter sets update `params`, exactly as [`annexb::convert_au`] does. `scratch` and
/// `out` are caller-owned and reused, so a warm call does not allocate.
pub(crate) fn mf_input_au(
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

/// What `submit` does with an access unit, given what [`mf_input_au`] found in it.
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
// Media types and geometry

/// `MF_MT_FRAME_SIZE` and friends: width in the high 32 bits, height in the low 32.
pub(crate) fn pack_size(width: u32, height: u32) -> u64 {
    (u64::from(width) << 32) | u64::from(height)
}

#[cfg(test)]
pub(crate) fn unpack_size(v: u64) -> (u32, u32) {
    ((v >> 32) as u32, v as u32)
}

/// A rectangle in texels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Rect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

/// The visible part of a decoded texture: `MF_MT_MINIMUM_DISPLAY_APERTURE` when the output type
/// has one (offset and size; the fractional parts of `MFOffset` are ignored), else the SPS size,
/// clamped to the texture. The coded picture is usually taller than the visible one (1088 coded
/// rows for 1080 visible) and decoder textures can be larger still (pool alignment).
pub(crate) fn visible_rect(
    aperture: Option<(i16, i16, i32, i32)>,
    sps_size: (u32, u32),
    texture: (u32, u32),
) -> Rect {
    let (x, y, w, h) = match aperture {
        Some((x, y, w, h)) if w > 0 && h > 0 => (
            u32::try_from(x).unwrap_or(0),
            u32::try_from(y).unwrap_or(0),
            w as u32,
            h as u32,
        ),
        _ => (0, 0, sps_size.0, sps_size.1),
    };
    let x = x.min(texture.0);
    let y = y.min(texture.1);
    Rect {
        x,
        y,
        w: w.min(texture.0 - x),
        h: h.min(texture.1 - y),
    }
}

/// Shader constants that map the output quad's `[0, 1]` texture coordinates onto `visible` in a
/// `texture`-sized texture: `scale_offset` = (scale.xy, offset.xy) and `clamp` = (min.xy,
/// max.xy). The clamp keeps bilinear taps one luma texel (half a chroma texel) inside the visible
/// rectangle, so rows the encoder padded never bleed into the picture's edge.
pub(crate) fn crop_constants(visible: Rect, texture: (u32, u32)) -> ([f32; 4], [f32; 4]) {
    let (tw, th) = (texture.0.max(1) as f32, texture.1.max(1) as f32);
    let (x0, y0) = (visible.x as f32 / tw, visible.y as f32 / th);
    let (x1, y1) = (
        (visible.x + visible.w) as f32 / tw,
        (visible.y + visible.h) as f32 / th,
    );
    let (mx, my) = (1.0 / tw, 1.0 / th);
    let lo = |a: f32, b: f32, m: f32| {
        if b - a > 2.0 * m {
            a + m
        } else {
            (a + b) / 2.0
        }
    };
    let hi = |a: f32, b: f32, m: f32| {
        if b - a > 2.0 * m {
            b - m
        } else {
            (a + b) / 2.0
        }
    };
    (
        [x1 - x0, y1 - y0, x0, y0],
        [
            lo(x0, x1, mx),
            lo(y0, y1, my),
            hi(x0, x1, mx),
            hi(y0, y1, my),
        ],
    )
}

/// A viewport in back-buffer pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Viewport {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

/// The largest rectangle with the picture's aspect ratio centred in the back buffer (black bars
/// on the long sides).
pub(crate) fn letterbox(picture: (u32, u32), target: (u32, u32)) -> Viewport {
    let (pw, ph) = (picture.0.max(1) as f32, picture.1.max(1) as f32);
    let (tw, th) = (target.0 as f32, target.1 as f32);
    let scale = (tw / pw).min(th / ph);
    let (w, h) = ((pw * scale).round(), (ph * scale).round());
    Viewport {
        x: ((tw - w) / 2.0).floor(),
        y: ((th - h) / 2.0).floor(),
        w,
        h,
    }
}

/// `MF_MT_VIDEO_NOMINAL_RANGE`: `MFNominalRange_0_255` (1) is full range; everything else,
/// including unknown (0) and absent, is the broadcast 16–235 range Remote Play streams use.
pub(crate) fn full_range(nominal_range: Option<u32>) -> bool {
    nominal_range == Some(1)
}

// ---------------------------------------------------------------------------------------------
// Presentation

/// `DXGI_PRESENT_ALLOW_TEARING` (dxgi.h).
pub(crate) const PRESENT_ALLOW_TEARING: u32 = 0x200;

/// How frames reach the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PresentMode {
    /// Show each frame the moment it is drawn, tearing allowed where the system supports it
    /// (lowest latency). Falls back to [`PresentMode::Smooth`] where tearing is unsupported.
    #[default]
    Immediate,
    /// Wait for vertical blank: no tearing, up to one refresh more latency.
    Smooth,
}

/// `IDXGISwapChain::Present` arguments: (sync interval, flags).
pub(crate) fn present_args(mode: PresentMode, tearing_supported: bool) -> (u32, u32) {
    match mode {
        PresentMode::Immediate if tearing_supported => (0, PRESENT_ALLOW_TEARING),
        // Without tearing support a sync interval of 0 still waits for the compositor on a
        // flip-model swap chain, so vsync is the honest choice.
        PresentMode::Immediate | PresentMode::Smooth => (1, 0),
    }
}

/// A one-slot, newest-wins handoff from the decode thread to the present thread.
pub(crate) struct Mailbox<T> {
    slot: Mutex<MailboxState<T>>,
    ready: Condvar,
}

struct MailboxState<T> {
    item: Option<T>,
    closed: bool,
}

impl<T> Mailbox<T> {
    pub fn new() -> Self {
        Self {
            slot: Mutex::new(MailboxState {
                item: None,
                closed: false,
            }),
            ready: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, MailboxState<T>> {
        self.slot.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Leaves `item` for the present thread. Returns the item it replaced, which nobody saw.
    pub fn put(&self, item: T) -> Option<T> {
        let old = self.lock().item.replace(item);
        self.ready.notify_one();
        old
    }

    /// Waits up to `timeout` for an item. `None` on timeout or once closed.
    pub fn take(&self, timeout: Duration) -> Option<T> {
        let guard = self.lock();
        let (mut guard, _) = self
            .ready
            .wait_timeout_while(guard, timeout, |s| s.item.is_none() && !s.closed)
            .unwrap_or_else(|e| e.into_inner());
        if guard.closed {
            None
        } else {
            guard.item.take()
        }
    }

    /// Wakes the present thread for good and returns what was left in the slot.
    pub fn close(&self) -> Option<T> {
        let mut guard = self.lock();
        guard.closed = true;
        let left = guard.item.take();
        drop(guard);
        self.ready.notify_all();
        left
    }

    pub fn is_closed(&self) -> bool {
        self.lock().closed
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

// ---------------------------------------------------------------------------------------------
// Capabilities

/// What this machine can decode, from a one-time probe ([`decoder_caps`] on Windows).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DecoderCaps {
    /// Media Foundation started. False on Windows "N" editions without the Media Feature Pack.
    pub media_foundation: bool,
    pub h264: bool,
    /// An HEVC decoder MFT is installed (the HEVC Video Extensions from the Microsoft Store).
    pub hevc: bool,
}

impl DecoderCaps {
    /// Codecs to offer the console, best first.
    pub fn codecs(&self) -> Vec<Codec> {
        let mut v = Vec::new();
        if self.hevc {
            v.extend([Codec::H265Hdr, Codec::H265]);
        }
        if self.h264 {
            v.push(Codec::H264);
        }
        v
    }

    /// A plain-language hint for the user when something is missing, or `None`.
    pub fn hint(&self) -> Option<&'static str> {
        if !self.media_foundation {
            Some(
                "Video playback needs the Media Feature Pack. Add it in Settings > Apps > \
                 Optional features, then restart.",
            )
        } else if !self.h264 && !self.hevc {
            Some("No video decoder was found. Update Windows and your graphics driver.")
        } else if !self.hevc {
            Some(
                "For 4K and HDR, install HEVC Video Extensions from the Microsoft Store. \
                 Until then games stream in 1080p.",
            )
        } else {
            None
        }
    }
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
        let info = mf_input_au(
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
        let info = mf_input_au(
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
        let info = mf_input_au(false, &au, &mut ps, &mut scratch, &mut out);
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
        let info = mf_input_au(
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
        let info = mf_input_au(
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
        mf_input_au(false, &au, &mut ps, &mut scratch, &mut out);
        let caps = (scratch.capacity(), out.capacity());
        for _ in 0..10 {
            mf_input_au(false, &au, &mut ps, &mut scratch, &mut out);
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
    fn frame_size_packing() {
        assert_eq!(pack_size(1920, 1080), 0x0000_0780_0000_0438);
        assert_eq!(unpack_size(pack_size(3840, 2160)), (3840, 2160));
    }

    #[test]
    fn visible_rect_prefers_aperture_and_clamps() {
        let tex = (1920, 1088);
        assert_eq!(
            visible_rect(Some((0, 0, 1920, 1080)), (1920, 1080), tex),
            Rect {
                x: 0,
                y: 0,
                w: 1920,
                h: 1080
            }
        );
        // No aperture: the SPS's cropped size.
        assert_eq!(
            visible_rect(None, (1920, 1080), tex),
            Rect {
                x: 0,
                y: 0,
                w: 1920,
                h: 1080
            }
        );
        // Nonsense values cannot reach outside the texture.
        assert_eq!(
            visible_rect(Some((-4, 8, 4000, 4000)), (1920, 1080), tex),
            Rect {
                x: 0,
                y: 8,
                w: 1920,
                h: 1080
            }
        );
        assert_eq!(
            visible_rect(Some((0, 0, 0, 0)), (1280, 720), (1280, 736)),
            Rect {
                x: 0,
                y: 0,
                w: 1280,
                h: 720
            }
        );
    }

    #[test]
    fn crop_keeps_padding_rows_out() {
        let (so, clamp) = crop_constants(
            Rect {
                x: 0,
                y: 0,
                w: 1920,
                h: 1080,
            },
            (1920, 1088),
        );
        assert_eq!(so[0], 1.0);
        assert!((so[1] - 1080.0 / 1088.0).abs() < 1e-6);
        assert_eq!((so[2], so[3]), (0.0, 0.0));
        // The lowest tap stays a full luma texel above row 1080.
        assert!((clamp[3] - 1079.0 / 1088.0).abs() < 1e-6);
        assert!((clamp[1] - 1.0 / 1088.0).abs() < 1e-6);
        // A degenerate rectangle clamps to its centre instead of inverting.
        let (_, c) = crop_constants(
            Rect {
                x: 10,
                y: 10,
                w: 1,
                h: 1,
            },
            (100, 100),
        );
        assert!(c[0] <= c[2] && c[1] <= c[3]);
    }

    #[test]
    fn letterbox_centres_with_bars() {
        // 16:9 into 4:3: bars top and bottom.
        assert_eq!(
            letterbox((1920, 1080), (1024, 768)),
            Viewport {
                x: 0.0,
                y: 96.0,
                w: 1024.0,
                h: 576.0
            }
        );
        // 16:9 into ultrawide: bars left and right.
        assert_eq!(
            letterbox((1920, 1080), (3440, 1440)),
            Viewport {
                x: 440.0,
                y: 0.0,
                w: 2560.0,
                h: 1440.0
            }
        );
        assert_eq!(
            letterbox((1920, 1080), (1920, 1080)),
            Viewport {
                x: 0.0,
                y: 0.0,
                w: 1920.0,
                h: 1080.0
            }
        );
        // A minimised window (0 x 0) gives an empty viewport, not NaN.
        let v = letterbox((1920, 1080), (0, 0));
        assert_eq!((v.w, v.h), (0.0, 0.0));
    }

    #[test]
    fn nominal_range() {
        assert!(full_range(Some(1)));
        assert!(!full_range(Some(2)));
        assert!(!full_range(Some(0)));
        assert!(!full_range(None));
    }

    #[test]
    fn present_arguments() {
        assert_eq!(
            present_args(PresentMode::Immediate, true),
            (0, PRESENT_ALLOW_TEARING)
        );
        assert_eq!(present_args(PresentMode::Immediate, false), (1, 0));
        assert_eq!(present_args(PresentMode::Smooth, true), (1, 0));
    }

    #[test]
    fn mailbox_keeps_newest() {
        let m = Mailbox::new();
        assert_eq!(m.put(1), None);
        assert_eq!(m.put(2), Some(1));
        assert_eq!(m.take(Duration::ZERO), Some(2));
        assert_eq!(m.take(Duration::from_millis(1)), None);
    }

    #[test]
    fn mailbox_wakes_waiter_across_threads() {
        let m = std::sync::Arc::new(Mailbox::new());
        let m2 = std::sync::Arc::clone(&m);
        let t = std::thread::spawn(move || m2.take(Duration::from_secs(10)));
        std::thread::sleep(Duration::from_millis(20));
        m.put(7);
        assert_eq!(t.join().unwrap(), Some(7));
    }

    #[test]
    fn mailbox_close_wakes_and_returns_leftover() {
        let m = std::sync::Arc::new(Mailbox::<u8>::new());
        let m2 = std::sync::Arc::clone(&m);
        let t = std::thread::spawn(move || m2.take(Duration::from_secs(10)));
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(m.close(), None);
        assert_eq!(t.join().unwrap(), None);
        assert!(m.is_closed());
        m.put(1);
        assert_eq!(
            m.take(Duration::ZERO),
            None,
            "closed mailbox yields nothing"
        );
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

    #[test]
    fn caps_codecs_and_hints() {
        let all = DecoderCaps {
            media_foundation: true,
            h264: true,
            hevc: true,
        };
        assert_eq!(all.codecs(), [Codec::H265Hdr, Codec::H265, Codec::H264]);
        assert_eq!(all.hint(), None);
        let no_hevc = DecoderCaps { hevc: false, ..all };
        assert_eq!(no_hevc.codecs(), [Codec::H264]);
        assert!(no_hevc.hint().unwrap().contains("HEVC Video Extensions"));
        let none = DecoderCaps::default();
        assert!(none.codecs().is_empty());
        assert!(none.hint().unwrap().contains("Media Feature Pack"));
    }
}
