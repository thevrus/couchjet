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
//! The platform-neutral logic (geometry, present arguments, mailbox, codec capabilities) is
//! compiled on every host under `cfg(test)` and unit-tested there; only the COM / D3D11 code needs Windows.

use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::Duration;

use crate::Codec;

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
