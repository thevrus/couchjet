//! Video decode + present for the Remote Play engine (`docs/architecture.md`, ADR-4 and ADR-7).
//!
//! A [`VideoSink`] is decoder and presenter in one object: complete Annex-B access units go in,
//! pixels come out on a native surface, and the decoded frame never leaves the sink (no copy of
//! pixel data, by construction; a [`LastFrame`] still reads the newest frame only when asked).
//! There is no async runtime anywhere (ADR-3): `submit` is called
//! from the engine's decode thread, and presentation happens on the decoder's output callback.
//!
//! Platform-neutral parts live here: the trait, the stream/format types, counters, Annex-B
//! handling ([`annexb`]) and the SPS fields the sink needs ([`sps`]). Backends:
//!
//! | Platform | Module | Path |
//! |---|---|---|
//! | macOS, iOS, iPadOS | [`apple`] | VideoToolbox → `CVPixelBuffer` (IOSurface) → Metal → `CAMetalLayer` |
//! | Windows | [`windows`] | Media Foundation decoder MFT → D3D11 texture → D3D11 flip-model swap chain |
//! | Android | [`android`] | `AMediaCodec` → the app's `Surface` (`ANativeWindow`), rendered by the codec; with generated frames asked for, through an `AImageReader` and OpenGL ES instead |
//!
//! This crate deliberately does not depend on `rp-proto`; the caller maps its codec enum onto
//! [`Codec`] variant for variant.

use std::fmt;
use std::sync::Arc;
use std::time::Instant;

pub mod annexb;
pub mod color;
pub mod dedup;
pub mod latency;
pub mod motion;
pub mod pace;
pub mod skip;
pub mod sps;
pub mod upscale;

#[cfg(target_vendor = "apple")]
pub mod apple;

// The codec-neutral decoder pieces (access-unit rewrite, IDR gate, counters), shared by the
// Windows and Android back ends.
#[cfg(any(target_os = "windows", target_os = "android", test))]
mod decode;

// `test`: the GPU-independent logic in `windows` (geometry, present arguments, mailbox,
// capabilities) is unit-tested on every host; its COM and D3D items are gated to Windows inside
// the module.
#[cfg(any(target_os = "windows", test))]
pub mod windows;

#[cfg(target_os = "android")]
pub mod android;

/// Stream codec, variant for variant the same as `rp_proto::stream::Codec`
/// (`H264` / `H265` / `H265_HDR`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Codec {
    H264,
    H265,
    /// HEVC Main 10 with BT.2020 primaries and the PQ transfer function (HDR10).
    H265Hdr,
}

impl Codec {
    pub fn is_hevc(self) -> bool {
        !matches!(self, Codec::H264)
    }

    /// The colour description that goes with the codec. The console does not change it mid-stream.
    pub fn color(self) -> ColorSpace {
        match self {
            Codec::H264 | Codec::H265 => ColorSpace::Sdr709,
            Codec::H265Hdr => ColorSpace::HdrPq2020,
        }
    }
}

/// How decoded samples are to be interpreted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ColorSpace {
    /// BT.709 primaries, matrix and transfer.
    Sdr709,
    /// BT.2020 primaries, non-constant-luminance matrix, SMPTE ST 2084 (PQ) transfer.
    HdrPq2020,
}

/// Layout of the decoded frame handed from decoder to presenter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PixelFormat {
    /// 8-bit 4:2:0, a Y plane and an interleaved CbCr plane.
    Nv12,
    /// 10-bit 4:2:0 in the high bits of 16-bit samples, same two planes.
    P010,
}

/// What a configured sink decodes. Everything except `codec` is read from the SPS.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoFormat {
    pub codec: Codec,
    pub width: u32,
    pub height: u32,
    /// 8 or 10.
    pub bit_depth: u8,
    pub color: ColorSpace,
}

impl VideoFormat {
    pub fn pixel_format(&self) -> PixelFormat {
        if self.bit_depth > 8 {
            PixelFormat::P010
        } else {
            PixelFormat::Nv12
        }
    }

    /// Reads the format out of a complete set of parameter sets.
    pub fn from_param_sets(codec: Codec, params: &annexb::ParamSets) -> Result<Self> {
        if !params.is_complete(codec.is_hevc()) {
            return Err(Error::MissingParameterSets);
        }
        let sps = if codec.is_hevc() {
            sps::parse_hevc_sps(&params.sps)?
        } else {
            sps::parse_h264_sps(&params.sps)?
        };
        if sps.chroma_format_idc != 1 {
            return Err(Error::Unsupported("only 4:2:0 video is supported"));
        }
        if !matches!(sps.bit_depth, 8 | 10) {
            return Err(Error::Unsupported(
                "only 8-bit and 10-bit video is supported",
            ));
        }
        Ok(Self {
            codec,
            width: sps.width,
            height: sps.height,
            bit_depth: sps.bit_depth,
            color: codec.color(),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// `submit` before a successful `configure`.
    NotConfigured,
    /// The header lacks an SPS or PPS (or a VPS for HEVC).
    MissingParameterSets,
    InvalidSps(&'static str),
    /// The stream or surface is valid but this backend cannot handle it (for example no hardware
    /// decoder for the format).
    Unsupported(&'static str),
    /// A platform call failed. `status` is its raw code (an `OSStatus` / `CVReturn` on Apple).
    Os {
        call: &'static str,
        status: i32,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::NotConfigured => f.write_str("video sink is not configured"),
            Error::MissingParameterSets => {
                f.write_str("stream header has no complete parameter sets")
            }
            Error::InvalidSps(why) => write!(f, "invalid SPS: {why}"),
            Error::Unsupported(why) => write!(f, "unsupported: {why}"),
            Error::Os { call, status } => write!(f, "{call} failed with status {status}"),
        }
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

/// Decoder and presenter in one object.
///
/// Threading: one thread (the engine's decode thread) owns the sink and calls `configure` and
/// `submit`. `request_idr` and `stats` take `&self`, read atomics only, and may be called from
/// any thread when the implementation is `Sync`.
pub trait VideoSink {
    /// (Re)configures the sink for a stream. `header` is the STREAMINFO video header: the
    /// parameter sets as Annex-B with start codes (SPS + PPS for H.264; VPS + SPS + PPS for
    /// HEVC). Width, height and bit depth are read from the SPS.
    ///
    /// After a successful call the sink is waiting for an IDR: [`VideoSink::request_idr`] is true.
    fn configure(&mut self, codec: Codec, header: &[u8]) -> Result<VideoFormat>;

    /// Submits one complete Annex-B access unit. `au` is borrowed for the call only; the sink
    /// copies it into its own reusable input buffer. `arrival` is when the frame's first packet
    /// arrived and anchors the latency counters. `frame_index` is the protocol's frame counter.
    ///
    /// `is_idr` is the assembler's verdict and is advisory: the sink scans the NAL units while
    /// converting them and trusts what it finds.
    ///
    /// `Ok` means the frame was accepted or deliberately dropped (see [`SinkStats`]); `Err` means
    /// the decoder refused it, in which case `request_idr` turns true.
    fn submit(
        &mut self,
        au: &[u8],
        frame_index: u16,
        is_idr: Option<bool>,
        arrival: Instant,
    ) -> Result<()>;

    /// True from `configure`, and again after any decode error, until an IDR has decoded cleanly.
    /// While it is true the session should (re)send an IDR request; non-IDR frames submitted in
    /// the meantime are dropped and counted.
    fn request_idr(&self) -> bool;

    fn stats(&self) -> SinkStats;

    /// Tells the sink whether its picture can be seen (window on screen, app in front). While
    /// off, a sink keeps decoding, so the stream stays decodable, but takes no drawable and
    /// presents nothing; those frames count as [`SinkStats::skipped_hidden`], not as dropped.
    /// Turning it back on shows the newest decoded frame at once. Sinks without a notion of
    /// visibility ignore it.
    fn set_presenting(&mut self, _on: bool) {}

    /// A handle on the newest decoded picture, to take a still of the stream from another
    /// thread. Take it before handing the sink to its decode thread. `None`: this sink keeps no
    /// picture.
    fn last_frame(&self) -> Option<Arc<dyn LastFrame>> {
        None
    }
}

/// The newest picture a sink decoded. Still answers after the sink is gone, so a session's last
/// picture can be saved once it has ended.
pub trait LastFrame: Send + Sync {
    /// The picture as an SDR sRGB JPEG, longest side at most 1920 px; `None` before the first
    /// frame. Reads, converts and encodes on the calling thread: keep it off the UI thread.
    fn jpeg(&self) -> Option<Vec<u8>>;
}

/// Counters and timings of a sink. Counters are deterministic for a given input (ADR-6);
/// microsecond fields are wall-clock measurements.
///
/// Per-frame timeline: `arrival` → `submit` → decoded (decoder output callback entered) →
/// presented (drawable handed to the compositor) → on glass (the compositor's own timestamp).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SinkStats {
    /// Access units passed to `submit` while configured.
    pub frames_submitted: u64,
    /// Frames the decoder returned.
    pub frames_decoded: u64,
    /// Frames handed to the compositor. Always 0 for a headless sink.
    pub frames_presented: u64,
    /// `dropped_waiting_idr + dropped_by_decoder + dropped_no_drawable + dropped_superseded`.
    pub frames_dropped: u64,
    /// Non-IDR frames dropped while the sink needed an IDR.
    pub dropped_waiting_idr: u64,
    /// Frames the decoder skipped without reporting an error.
    pub dropped_by_decoder: u64,
    /// Decoded frames not shown because no drawable was free in time (or the presenter was busy).
    /// On Apple this is `skips.real_drops()`: every reason but `GeneratedLate`.
    pub dropped_no_drawable: u64,
    /// Decoded frames replaced by a newer one before the display asked for a picture. Expected
    /// whenever the stream outruns the display, or the window is hidden.
    pub dropped_superseded: u64,
    /// The part of `dropped_superseded` frame generation forgets when it hands presenting back
    /// (Apple; 0 elsewhere).
    pub dropped_handover: u64,
    /// Frames on their way through frame generation that were left out and counted nowhere
    /// else: generated frames turned away or not shown while hidden, frames of an earlier
    /// queue, frames in the queue when the sink stopped (Apple; 0 elsewhere). Not part of
    /// `frames_dropped`.
    pub framegen_uncounted: u64,
    /// Repeats of the picture before (a 30 fps game sends each picture twice) that frame
    /// generation left out on purpose, to give their slot to a generated frame (Apple; 0
    /// elsewhere). Decoded and never presented, but no picture is lost: the repeat shows what
    /// the frame before it showed. Not part of `frames_dropped`. Where no generated frame took
    /// the slot (a still picture or a cut, see `pace`), `frames_presented` falls short of
    /// `frames_decoded` by this much.
    pub framegen_left_out: u64,
    /// Decoded frames held for a drawable and replaced there by a newer one (Apple; 0
    /// elsewhere). Already part of `frames_dropped`, under `skip_pool_full`, or under
    /// `skip_settling` while the window settles: this is the same loss told apart by path.
    pub replaced_held: u64,
    /// Frames decoded but not drawn while [`VideoSink::set_presenting`] was off. Not part of
    /// `frames_dropped`: nobody could have seen them.
    pub skipped_hidden: u64,
    /// Frames the decoder rejected, at submit or in its output callback.
    pub decode_errors: u64,
    /// CPU copies of decoded pixel data. 0 by construction: planes reach the GPU as
    /// IOSurface-backed textures.
    pub frame_copies: u64,
    /// Decoded frames that came back in system memory instead of a GPU texture: the decoder fell
    /// back to software. Counted and not displayed. 0 on Apple.
    pub software_decode_samples: u64,
    /// GPU-to-GPU copies of decoded frames (the decoder ignored the bind-flag hint). 0 on Apple.
    pub gpu_copies: u64,
    /// Decoder sessions created (1 + the number of format changes and recoveries).
    pub sessions_created: u64,
    /// Input buffers allocated for compressed data. Stays small and stops growing once warm:
    /// buffers are recycled, not allocated per frame.
    pub input_buffers: u64,

    /// Time the caller spent inside `submit`: last call, sum over `frames_submitted`, and the
    /// longest call.
    pub last_submit_us: u64,
    pub submit_us_sum: u64,
    pub max_submit_us: u64,
    /// `submit` entered → decoded, last frame and sum over `frames_decoded`.
    pub last_decode_us: u64,
    pub decode_us_sum: u64,
    /// decoded → presented, last frame and sum over `frames_presented`.
    pub last_present_us: u64,
    pub present_us_sum: u64,
    /// `arrival` → presented (headless: `arrival` → decoded), last frame and sum.
    pub last_total_us: u64,
    pub total_us_sum: u64,
    /// decoded → on glass, for the frames the compositor reported a display time for.
    pub frames_on_glass: u64,
    /// Presented frames for which the system reported no display time: handed over, but not
    /// confirmed on screen (on macOS this is what a fully covered window produces).
    /// `frames_presented - frames_on_glass - frames_glass_unreported` got no report at all.
    pub frames_glass_unreported: u64,
    pub last_glass_us: u64,
    pub glass_us_sum: u64,
    /// Longest wait for a drawable so far.
    pub max_drawable_wait_us: u64,
    /// Frames not drawn, by reason (Apple; all 0 elsewhere). See [`skip::Skip`].
    pub skips: skip::SkipCounts,
    /// Longest time so far from a drawable being claimed for a frame to the compositor
    /// reporting it shown, in microseconds (Apple; 0 elsewhere). A running maximum like
    /// `max_drawable_wait_us`: `since` keeps the current value.
    pub max_claim_to_shown_us: u64,
    /// 10th percentile, median and 90th percentile of the same time over the frames shown in
    /// the last whole second on the sink's clock (or in the current second while no whole one
    /// has any), in microseconds, to about 1 ms (Apple; 0 elsewhere). Windowed, not
    /// cumulative: a bad stretch shows in the next report and leaves a second later. The
    /// window is not aligned with the report's own interval. `since` keeps the current values.
    pub claim_shown_p10_us: u64,
    pub claim_shown_p50_us: u64,
    pub claim_shown_p90_us: u64,
    /// Tries by the stuck-layer recovery probe to get a drawable. After a `nextDrawable` call
    /// slower than 20 ms the layer is closed and a probe asks again every 500 ms; non-zero means
    /// the layer stalled at least once (zero does not rule out a stall that cleared within 500 ms).
    /// Apple only; 0 elsewhere.
    pub layer_probes: u64,
    /// Times the probe got a drawable and re-opened the layer. A stall cleared some other way
    /// (a frame reported shown, the window becoming visible, a new stream) is not counted.
    pub layer_recoveries: u64,
    /// Frames made between two decoded ones that were presented; they are part of
    /// `frames_presented` too. Apple and Android; 0 elsewhere.
    pub frames_generated: u64,
    /// Generated frames are held back because this machine makes them too slowly: set when the
    /// processor is first found too slow, cleared once it has kept up for about ten seconds,
    /// the game stops running at 30, or generated frames are switched off. Apple and Android;
    /// false elsewhere.
    pub framegen_behind: bool,
    /// Display refresh callbacks seen so far, for sinks that present on the display's clock;
    /// 0 for sinks that present as soon as a frame is decoded, and for headless ones.
    pub display_ticks: u64,

    /// Size and pixel format (as a FourCC, e.g. `'420v'`) of the last decoded frame; 0 before
    /// the first one.
    pub width: u32,
    pub height: u32,
    pub pixel_format: u32,
}

impl SinkStats {
    /// Average time a `submit` call kept its caller.
    pub fn avg_submit_us(&self) -> u64 {
        self.submit_us_sum
            .checked_div(self.frames_submitted)
            .unwrap_or(0)
    }

    pub fn avg_decode_us(&self) -> u64 {
        self.decode_us_sum
            .checked_div(self.frames_decoded)
            .unwrap_or(0)
    }

    /// Average decoded → presented.
    pub fn avg_present_us(&self) -> u64 {
        self.present_us_sum
            .checked_div(self.frames_presented)
            .unwrap_or(0)
    }

    /// Average `arrival` → presented (headless: → decoded).
    pub fn avg_total_us(&self) -> u64 {
        let n = if self.frames_presented > 0 {
            self.frames_presented
        } else {
            self.frames_decoded
        };
        self.total_us_sum.checked_div(n).unwrap_or(0)
    }

    /// Average decoded → on glass.
    pub fn avg_glass_us(&self) -> u64 {
        self.glass_us_sum
            .checked_div(self.frames_on_glass)
            .unwrap_or(0)
    }

    /// The decoded pixel format as text, e.g. `"420v"`.
    pub fn pixel_format_fourcc(&self) -> [char; 4] {
        self.pixel_format
            .to_be_bytes()
            .map(|b| if b.is_ascii_graphic() { b as char } else { '?' })
    }

    /// Counters and sums accumulated since `earlier` (for per-interval reporting). `last_*`,
    /// `max_*`, the `claim_shown_p*` percentiles and the format fields keep their current
    /// values.
    pub fn since(&self, earlier: &SinkStats) -> SinkStats {
        SinkStats {
            frames_submitted: self
                .frames_submitted
                .saturating_sub(earlier.frames_submitted),
            frames_decoded: self.frames_decoded.saturating_sub(earlier.frames_decoded),
            frames_presented: self
                .frames_presented
                .saturating_sub(earlier.frames_presented),
            frames_dropped: self.frames_dropped.saturating_sub(earlier.frames_dropped),
            dropped_waiting_idr: self
                .dropped_waiting_idr
                .saturating_sub(earlier.dropped_waiting_idr),
            dropped_by_decoder: self
                .dropped_by_decoder
                .saturating_sub(earlier.dropped_by_decoder),
            dropped_no_drawable: self
                .dropped_no_drawable
                .saturating_sub(earlier.dropped_no_drawable),
            dropped_superseded: self
                .dropped_superseded
                .saturating_sub(earlier.dropped_superseded),
            dropped_handover: self
                .dropped_handover
                .saturating_sub(earlier.dropped_handover),
            framegen_uncounted: self
                .framegen_uncounted
                .saturating_sub(earlier.framegen_uncounted),
            framegen_left_out: self
                .framegen_left_out
                .saturating_sub(earlier.framegen_left_out),
            replaced_held: self.replaced_held.saturating_sub(earlier.replaced_held),
            skips: self.skips.since(&earlier.skips),
            skipped_hidden: self.skipped_hidden.saturating_sub(earlier.skipped_hidden),
            display_ticks: self.display_ticks.saturating_sub(earlier.display_ticks),
            frames_generated: self
                .frames_generated
                .saturating_sub(earlier.frames_generated),
            decode_errors: self.decode_errors.saturating_sub(earlier.decode_errors),
            frame_copies: self.frame_copies.saturating_sub(earlier.frame_copies),
            software_decode_samples: self
                .software_decode_samples
                .saturating_sub(earlier.software_decode_samples),
            gpu_copies: self.gpu_copies.saturating_sub(earlier.gpu_copies),
            layer_probes: self.layer_probes.saturating_sub(earlier.layer_probes),
            layer_recoveries: self
                .layer_recoveries
                .saturating_sub(earlier.layer_recoveries),
            sessions_created: self
                .sessions_created
                .saturating_sub(earlier.sessions_created),
            input_buffers: self.input_buffers.saturating_sub(earlier.input_buffers),
            submit_us_sum: self.submit_us_sum.saturating_sub(earlier.submit_us_sum),
            decode_us_sum: self.decode_us_sum.saturating_sub(earlier.decode_us_sum),
            present_us_sum: self.present_us_sum.saturating_sub(earlier.present_us_sum),
            total_us_sum: self.total_us_sum.saturating_sub(earlier.total_us_sum),
            frames_on_glass: self.frames_on_glass.saturating_sub(earlier.frames_on_glass),
            frames_glass_unreported: self
                .frames_glass_unreported
                .saturating_sub(earlier.frames_glass_unreported),
            glass_us_sum: self.glass_us_sum.saturating_sub(earlier.glass_us_sum),
            ..*self
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codec_maps_to_colour_and_pixel_format() {
        assert!(!Codec::H264.is_hevc());
        assert!(Codec::H265.is_hevc() && Codec::H265Hdr.is_hevc());
        assert_eq!(Codec::H265.color(), ColorSpace::Sdr709);
        assert_eq!(Codec::H265Hdr.color(), ColorSpace::HdrPq2020);
        let mut f = VideoFormat {
            codec: Codec::H265,
            width: 1920,
            height: 1080,
            bit_depth: 8,
            color: ColorSpace::Sdr709,
        };
        assert_eq!(f.pixel_format(), PixelFormat::Nv12);
        f.bit_depth = 10;
        assert_eq!(f.pixel_format(), PixelFormat::P010);
    }

    #[test]
    fn format_needs_complete_parameter_sets() {
        let mut p = annexb::ParamSets::default();
        assert_eq!(
            VideoFormat::from_param_sets(Codec::H264, &p),
            Err(Error::MissingParameterSets)
        );
        p.sps = vec![0x67, 0x42];
        p.pps = vec![0x68];
        assert!(matches!(
            VideoFormat::from_param_sets(Codec::H264, &p),
            Err(Error::InvalidSps(_))
        ));
    }

    #[test]
    fn stats_averages_and_windows() {
        let a = SinkStats {
            frames_decoded: 10,
            decode_us_sum: 10_000,
            frames_on_glass: 8,
            frames_glass_unreported: 1,
            ..Default::default()
        };
        let b = SinkStats {
            frames_decoded: 30,
            decode_us_sum: 50_000,
            gpu_copies: 5,
            frames_on_glass: 28,
            frames_glass_unreported: 2,
            pixel_format: u32::from_be_bytes(*b"420v"),
            ..Default::default()
        };
        assert_eq!(a.avg_decode_us(), 1000);
        assert_eq!(b.since(&a).gpu_copies, 5);
        assert_eq!(b.since(&a).avg_decode_us(), 2000);
        assert_eq!(b.since(&a).frames_on_glass, 20);
        assert_eq!(b.since(&a).frames_glass_unreported, 1);
        assert_eq!(SinkStats::default().avg_decode_us(), 0);
        assert_eq!(b.pixel_format_fourcc(), ['4', '2', '0', 'v']);
    }
}
