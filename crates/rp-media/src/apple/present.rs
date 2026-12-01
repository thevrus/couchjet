//! Metal presenter: wraps the decoder's IOSurface planes as textures and draws them into a
//! `CAMetalLayer` drawable. See the parent module for the threading model.

use std::cell::Cell;
use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::{self, NonNull};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};
use std::time::{Duration, Instant};

use block2::RcBlock;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyClass, AnyObject, NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{AnyThread, DefinedClass, Message as _, define_class, msg_send};
use objc2_core_foundation::CFRetained;
use objc2_core_graphics::{CGColorSpace, kCGColorSpaceITUR_709, kCGColorSpaceITUR_2100_PQ};
use objc2_core_video::{
    CVImageBuffer, CVMetalTexture, CVMetalTextureCache, CVMetalTextureGetTexture,
    CVPixelBufferGetHeightOfPlane, CVPixelBufferGetWidthOfPlane,
};
use objc2_foundation::{NSDate, NSDefaultRunLoopMode, NSNumber, NSRunLoop, NSString, ns_string};
use objc2_metal::{
    MTLClearColor, MTLCommandBuffer, MTLCommandEncoder, MTLCommandQueue,
    MTLCreateSystemDefaultDevice, MTLDevice, MTLDrawable, MTLLibrary, MTLLoadAction,
    MTLPixelFormat, MTLPrimitiveType, MTLRenderCommandEncoder, MTLRenderPassDescriptor,
    MTLRenderPipelineDescriptor, MTLRenderPipelineState, MTLSharedEvent, MTLStorageMode,
    MTLStoreAction, MTLTexture, MTLTextureDescriptor, MTLTextureUsage, MTLViewport,
};
use objc2_metal_fx::{
    MTLFXSpatialScaler, MTLFXSpatialScalerBase, MTLFXSpatialScalerColorProcessingMode,
    MTLFXSpatialScalerDescriptor,
};
use objc2_quartz_core::{
    CACurrentMediaTime, CAEDRMetadata, CAFrameRateRange, CAMetalDisplayLink,
    CAMetalDisplayLinkDelegate, CAMetalDisplayLinkUpdate, CAMetalDrawable, CAMetalLayer,
    CATransaction,
};

use super::{Counters, Frame, FrameTimes, Shared, lock};
use crate::color::YuvToRgb;
use crate::{ColorSpace, Error, PixelFormat, Result, VideoFormat};

/// Swap-queue depth: one drawable on screen, two that may be on their way there. A presented
/// drawable stays busy until it reaches the screen, and on a composited window that takes
/// longer than a 60 fps frame interval (measured 18 to 26 ms), so with two drawables every
/// frame would have to wait for the one before it. The price of the third is that a frame can
/// queue behind another in the compositor.
const DIRECT_DRAWABLES: usize = 3;

/// Swap-queue depth under the display link, which hands out a drawable per refresh.
const LINK_DRAWABLES: usize = 2;

/// Diagnostic override for the swap-queue depth (`2` or `3`), read once per sink.
const MAX_DRAWABLES_ENV: &str = "RP_MEDIA_MAX_DRAWABLES";

/// Present mode override, read once per sink; unset, or any other value, means
/// [`default_present`]. `direct`: the decode callback draws, and a frame that finds every
/// drawable claimed waits [`DRAWABLE_WAIT`] and is then dropped. `link`: a `CAMetalDisplayLink`
/// (macOS 14 / iOS 17) hands out the drawables.
const PRESENT_ENV: &str = "RP_MEDIA_PRESENT";

/// `link` on iOS and iPadOS: measured on an iPad mini (A20 Pro, 1080p60 upscaled by
/// MetalFX), `direct` dropped 12.5% of frames for want of a drawable, in bursts and with the
/// filters off too, and `link` none, for about 15 ms more to the glass. Frame generation runs
/// only under `direct`, so a stream that starts with it asked for (the layer's `rpFrameGen`,
/// "Smoother motion") uses `direct` there too. The flag is read here once per sink, so
/// switching it mid-stream counts from the next stream. `direct` on the Mac, where it keeps up.
fn default_present(layer: &CAMetalLayer) -> &'static str {
    if cfg!(target_os = "ios") && !framegen_asked(layer) {
        "link"
    } else {
        "direct"
    }
}

/// Diagnostic: `0` / `1` forces the layer's `displaySyncEnabled` (macOS).
#[cfg(target_os = "macos")]
const DISPLAY_SYNC_ENV: &str = "RP_MEDIA_DISPLAY_SYNC";

/// Frames of latency the display link aims for between its callback and the screen
/// (`CAMetalDisplayLink.preferredFrameLatency`). Diagnostic override: `RP_MEDIA_LINK_LATENCY`.
const LINK_FRAME_LATENCY: f32 = 1.0;
const LINK_LATENCY_ENV: &str = "RP_MEDIA_LINK_LATENCY";

/// Callback rate asked of the display link as (minimum, maximum, preferred) Hz. The minimum
/// keeps an adaptive-refresh display from settling below a 60 fps stream; preferring the
/// display's top rate halves the wait for the next callback on a 120 Hz panel. The system clamps
/// to what the display can do. Diagnostic override: `RP_MEDIA_LINK_FPS=min:max:preferred`.
const LINK_FPS: (f32, f32, f32) = (60.0, 120.0, 120.0);
const LINK_FPS_ENV: &str = "RP_MEDIA_LINK_FPS";

/// How often the present thread looks up from its run loop to see whether the sink is gone.
const LINK_POLL: Duration = Duration::from_millis(50);

/// How long a decoded frame may wait for a drawable before it is dropped (default mode), and
/// how often it looks.
const DRAWABLE_WAIT: Duration = Duration::from_millis(4);
const DRAWABLE_POLL: Duration = Duration::from_micros(250);

/// A `nextDrawable` call slower than this (or one that returns nothing) marks the layer stuck;
/// a stuck layer is probed again after [`STUCK_PROBE`].
const DRAWABLE_SLOW: Duration = Duration::from_millis(20);
const STUCK_PROBE: Duration = Duration::from_millis(250);

/// `stuck_until_us` value for a layer closed by a slow call, and how often the recovery probe
/// tries it.
const STUCK_SLOW: u64 = u64::MAX;
const RECOVERY_PROBE: Duration = Duration::from_millis(500);

/// How long a callback that draws may wait for the presenter lock (only `configure` and another
/// draw ever hold it) before it gives the frame up.
const LOCK_TRIES: u32 = 20;
const LOCK_PAUSE: Duration = Duration::from_micros(100);

/// If the "drawable shown" callback has not arrived after this long, assume it never will
/// (window hidden, display asleep) and stop holding frames back on its account.
const PRESENT_STALE_US: u64 = 100_000;

/// Mastering range assumed for HDR10. The console sends none of its own: a PS5 Pro's 1080p60
/// HDR stream carried no SEI at all (NAL types 1, 20, 32, 33 and 34 only; dump of 2026-11-27).
const HDR_MIN_NITS: f32 = 0.005;
const HDR_MAX_NITS: f32 = 1000.0;

/// Strength of the luma unsharp mask: best PSNR, and near the best VMAF NEG, of 0.25...1.5 on
/// 1080p SDR stills upscaled to 3024x1701 (2026-11-26). Never applied to HDR: it was not
/// measured there, and on PQ-encoded luma the same step would not mean the same contrast.
const SHARPEN: f32 = 0.75;

/// Debanding smooths the stepped gradients a low-bitrate encode leaves in skies and dark scenes,
/// then dithers so the target's own rounding does not draw them again. On when the layer's
/// owner sets the boolean `rpDeband` on the layer (read per frame, like `rpSharpen`), or when
/// `RP_MEDIA_DEBAND=1` forces it (read once per sink). Off by default: nobody has judged the
/// picture by eye yet. The value is the largest luma difference, as a fraction of the sample
/// range, that is taken for a band and not for detail: one and a half 8-bit steps.
const DEBAND: f32 = 1.5 / 255.0;
const DEBAND_ENV: &str = "RP_MEDIA_DEBAND";

/// Catmull-Rom instead of bilinear for the half-size colour planes: crisper edges on saturated
/// text and icons. On when the layer's owner sets the boolean `rpChroma` on the layer, or when
/// `RP_MEDIA_CHROMA=cubic` forces it (read once per sink). Off by default: see `shader_cost`
/// in the tests for what its taps cost.
const CHROMA_ENV: &str = "RP_MEDIA_CHROMA";

/// MetalFX's spatial scaler enlarges an SDR picture instead of the bilinear sampler when the
/// layer's owner sets the boolean `rpUpscale` on the layer (read per frame, like `rpSharpen`),
/// or when `RP_MEDIA_UPSCALE=metalfx` forces it (read once per sink). Probed on an M5 at about
/// 1 ms of GPU time for 1080p to 4K (tools/metalfx-probe, 2026-11-27). HDR keeps the plain
/// path: the scaler's `hdr` mode is undocumented for PQ-encoded values.
const UPSCALE_ENV: &str = "RP_MEDIA_UPSCALE";

/// One full-screen triangle; the fragment stage samples the Y and CbCr planes and applies the
/// matrix in [`YuvToRgb`]. The output stays gamma- or PQ-encoded: the layer's colour space tells
/// the compositor how to read it.
const SHADER: &str = r#"
#include <metal_stdlib>
using namespace metal;

struct Uniforms {
    float4 y;
    float4 cb;
    float4 cr;
    float4 offset;
};

struct VertexOut {
    float4 position [[position]];
    float2 uv;
};

vertex VertexOut rp_vertex(uint vid [[vertex_id]]) {
    float2 p = float2((vid << 1) & 2, vid & 2);
    VertexOut out;
    out.position = float4(p * 2.0 - 1.0, 0.0, 1.0);
    out.uv = float2(p.x, 1.0 - p.y);
    return out;
}

struct Filters {
    float sharpen;  // unsharp mask strength, 0 = off
    float deband;   // largest luma difference smoothed away, 0 = off
    float grain;    // dither amplitude in output units, 0 = off
    float seed;     // moves the noise pattern from frame to frame
    float cubic;    // above 0: Catmull-Rom chroma; else bilinear
};

// Interleaved gradient noise in [0, 1) for a pixel position.
static float noise(float2 p) {
    return fract(52.9829189 * fract(dot(p, float2(0.06711056, 0.00583715))));
}

// A second noise, unrelated to the first: the dither must not follow the deband taps' angle.
static float grain_noise(float2 p) {
    return fract(sin(dot(p, float2(12.9898, 78.233))) * 43758.5453);
}

// The CbCr plane at `uv`. Chroma samples sit on the even luma columns (HEVC and H.264 default
// siting, which is what the console sends), a quarter of a chroma texel left of where a
// centre-sited texture puts them, hence the shift. `cubic` swaps the bilinear tap for
// Catmull-Rom through nine of them, clamped to the four texels around the point so the
// filter's negative lobes cannot ring past them.
static float2 chroma_at(texture2d<float> chroma, float2 uv, bool cubic) {
    constexpr sampler s(filter::linear, address::clamp_to_edge);
    float2 size = float2(chroma.get_width(), chroma.get_height());
    float2 p = uv * size + float2(0.25, 0.0);
    if (!cubic) {
        return chroma.sample(s, p / size).rg;
    }
    float2 c = floor(p - 0.5) + 0.5;
    float2 f = p - c;
    float2 w0 = f * (-0.5 + f * (1.0 - 0.5 * f));
    float2 w1 = 1.0 + f * f * (-2.5 + 1.5 * f);
    float2 w2 = f * (0.5 + f * (2.0 - 1.5 * f));
    float2 w3 = f * f * (-0.5 + 0.5 * f);
    float2 w12 = w1 + w2;
    float2 t0 = (c - 1.0) / size;
    float2 t12 = (c + w2 / w12) / size;
    float2 t3 = (c + 2.0) / size;
    float2 sum = chroma.sample(s, float2(t0.x, t0.y)).rg * (w0.x * w0.y)
               + chroma.sample(s, float2(t12.x, t0.y)).rg * (w12.x * w0.y)
               + chroma.sample(s, float2(t3.x, t0.y)).rg * (w3.x * w0.y)
               + chroma.sample(s, float2(t0.x, t12.y)).rg * (w0.x * w12.y)
               + chroma.sample(s, float2(t12.x, t12.y)).rg * (w12.x * w12.y)
               + chroma.sample(s, float2(t3.x, t12.y)).rg * (w3.x * w12.y)
               + chroma.sample(s, float2(t0.x, t3.y)).rg * (w0.x * w3.y)
               + chroma.sample(s, float2(t12.x, t3.y)).rg * (w12.x * w3.y)
               + chroma.sample(s, float2(t3.x, t3.y)).rg * (w3.x * w3.y);
    float2 corner = (c + 0.5) / size;
    float4 cb = chroma.gather(s, corner, int2(0), component::x);
    float4 cr = chroma.gather(s, corner, int2(0), component::y);
    float2 lo = float2(min(min(cb.x, cb.y), min(cb.z, cb.w)), min(min(cr.x, cr.y), min(cr.z, cr.w)));
    float2 hi = float2(max(max(cb.x, cb.y), max(cb.z, cb.w)), max(max(cr.x, cr.y), max(cr.z, cr.w)));
    return clamp(sum, lo, hi);
}

fragment float4 rp_fragment(VertexOut in [[stage_in]],
                            texture2d<float> luma [[texture(0)]],
                            texture2d<float> chroma [[texture(1)]],
                            constant Uniforms &u [[buffer(0)]],
                            constant Filters &filters [[buffer(1)]]) {
    constexpr sampler s(filter::linear, address::clamp_to_edge);
    float raw = luma.sample(s, in.uv).r;
    if (filters.sharpen + filters.deband + filters.cubic <= 0.0) {
        // Nothing asked for: two taps and the matrix, as cheap as the picture gets.
        float3 yuv = float3(raw, chroma_at(chroma, in.uv, false)) - u.offset.xyz;
        return float4(saturate(u.y.xyz * yuv.x + u.cb.xyz * yuv.y + u.cr.xyz * yuv.z), 1.0);
    }
    float2 t = 1.0 / float2(luma.get_width(), luma.get_height());
    float2 pixel = in.position.xy + filters.seed;
    float y = raw;
    bool flat = false;
    if (filters.deband > 0.0) {
        // Four taps at a random angle and distance (up to 16 source texels): where they
        // average to within a band step of this pixel it is a flat gradient, and takes the
        // average. A real edge differs by more and is left alone.
        float angle = 6.2831853 * noise(pixel);
        float2 o = (1.0 + 15.0 * noise(pixel.yx + 31.0)) * float2(cos(angle), sin(angle)) * t;
        float2 q = float2(-o.y, o.x);
        // Whole texels: a tap blended across an edge would read as nearly flat.
        constexpr sampler n(filter::nearest, address::clamp_to_edge);
        float around = 0.25 * (luma.sample(n, in.uv + o).r + luma.sample(n, in.uv - o).r
                             + luma.sample(n, in.uv + q).r + luma.sample(n, in.uv - q).r);
        flat = abs(around - raw) < filters.deband;
        if (flat) {
            y = around;
        }
    }
    // Not on a smoothed gradient: sharpening would put part of each band step back.
    if (filters.sharpen > 0.0 && !flat) {
        // Unsharp mask against the four neighbours one source texel away.
        float around = luma.sample(s, in.uv + float2(t.x, 0.0)).r
                     + luma.sample(s, in.uv - float2(t.x, 0.0)).r
                     + luma.sample(s, in.uv + float2(0.0, t.y)).r
                     + luma.sample(s, in.uv - float2(0.0, t.y)).r;
        y += filters.sharpen * (raw - 0.25 * around);
    }
    float3 yuv = float3(y, chroma_at(chroma, in.uv, filters.cubic > 0.0)) - u.offset.xyz;
    float3 rgb = u.y.xyz * yuv.x + u.cb.xyz * yuv.y + u.cr.xyz * yuv.z;
    // Dither: the smoothed gradient has steps finer than the target's, and plain rounding
    // would draw the bands again.
    rgb += (grain_noise(pixel) - 0.5) * filters.grain;
    return float4(saturate(rgb), 1.0);
}

// Draws an RGB texture as is: the last step of the MetalFX path.
fragment float4 rp_copy(VertexOut in [[stage_in]], texture2d<float> image [[texture(0)]]) {
    constexpr sampler s(filter::linear, address::clamp_to_edge);
    return float4(image.sample(s, in.uv).rgb, 1.0);
}
"#;

type PresentedBlock = RcBlock<dyn Fn(NonNull<ProtocolObject<dyn MTLDrawable>>)>;

/// What a MetalFX scaler is built for: source size, output size and pixel format.
type UpscaleKey = ((usize, usize), (usize, usize), MTLPixelFormat);

/// A MetalFX spatial scaler with the two textures it works between.
struct Upscaler {
    scaler: Retained<ProtocolObject<dyn MTLFXSpatialScaler>>,
    /// The picture at stream size, after YUV to RGB.
    source: Retained<ProtocolObject<dyn MTLTexture>>,
    /// The picture at the size it is shown.
    scaled: Retained<ProtocolObject<dyn MTLTexture>>,
}

pub(super) struct Presenter {
    layer: Retained<CAMetalLayer>,
    device: Retained<ProtocolObject<dyn MTLDevice>>,
    queue: Retained<ProtocolObject<dyn MTLCommandQueue>>,
    /// Signalled when the GPU has finished a picture that was handed over unfinished
    /// (`FrameTimes::ready`); `None` when the device has no shared events.
    ready: Option<Retained<ProtocolObject<dyn MTLSharedEvent>>>,
    library: Retained<ProtocolObject<dyn MTLLibrary>>,
    cache: CFRetained<CVMetalTextureCache>,
    pass: Retained<MTLRenderPassDescriptor>,
    /// Built by `configure` for the layer's pixel format.
    pipeline: Option<(
        MTLPixelFormat,
        Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    )>,
    /// Texture formats of the Y and CbCr planes.
    planes: (MTLPixelFormat, MTLPixelFormat),
    uniforms: YuvToRgb,
    /// [`DEBAND_ENV`] forces debanding on, whatever the layer says.
    deband_forced: bool,
    /// [`CHROMA_ENV`] forces the Catmull-Rom chroma filter on, whatever the layer says.
    chroma_forced: bool,
    governor: Governor,
    /// Frames drawn through `rp_fragment`, for its noise.
    tick: Cell<u32>,
    /// The GPU supports MetalFX's spatial scaler.
    upscale: bool,
    /// [`UPSCALE_ENV`] forces the scaler on, whatever the layer says.
    upscale_forced: bool,
    /// Draws the scaler's output into the drawable; built by `configure` when `upscale` is set.
    copy_pipeline: Option<Retained<ProtocolObject<dyn MTLRenderPipelineState>>>,
    /// The scaler for the sizes last drawn, or `None` under its key when MetalFX refused them.
    upscaler: Option<(UpscaleKey, Option<Upscaler>)>,
    /// True when a `CAMetalDisplayLink` hands out the drawables (see [`run_display_link`]).
    display_link: bool,
    flight: Arc<Flight>,
    /// One block for every drawable, so registering it allocates nothing.
    on_presented: Option<PresentedBlock>,
}

/// Tracks drawables between "presented" and "on screen".
pub(super) struct Flight {
    /// The layer, for taking drawables without the presenter lock.
    layer: Retained<CAMetalLayer>,
    /// Non-zero while the layer is not handing out drawables: no `nextDrawable` call before this
    /// time (µs since the sink's epoch). Cleared when a drawable is reported shown.
    stuck_until_us: AtomicU64,
    /// A recovery probe thread is running.
    probing: AtomicBool,
    /// The sink is gone: the probe must end.
    closed: AtomicBool,
    /// `nextDrawable` calls made by recovery probes ([`SinkStats::layer_probes`]).
    pub(super) probes: AtomicU64,
    /// Probes that got a drawable and re-opened the layer ([`SinkStats::layer_recoveries`]).
    pub(super) recoveries: AtomicU64,
    /// Drawables that may be on their way to the screen at once: all but one.
    busy: u32,
    pending: Mutex<Pending>,
    /// Decode-complete time of the frame in each recent drawable, by `drawableID % 8`.
    decoded_at: [AtomicU64; 8],
    /// When a drawable last reached the screen: the bits of an `f64`, seconds on the
    /// `CACurrentMediaTime` clock; 0 before the first.
    shown_host: AtomicU64,
}

// SAFETY: the layer is only used for `nextDrawable`, which CAMetalLayer provides for render
// threads; everything else in `Flight` is atomics and mutex-guarded data that is `Send`.
unsafe impl Send for Flight {}
// SAFETY: as above.
unsafe impl Sync for Flight {}

#[derive(Default)]
struct Pending {
    /// Drawables claimed for a frame and not yet reported shown.
    count: u32,
    /// When a drawable was last claimed or shown, µs since the sink's epoch.
    since_us: u64,
}

impl Presenter {
    /// The event to signal for a picture handed over before the GPU has finished it.
    pub(super) fn ready_event(&self) -> Option<Retained<ProtocolObject<dyn MTLSharedEvent>>> {
        self.ready.clone()
    }

    /// # Safety
    ///
    /// `layer` must be null or point to a live Objective-C object.
    pub(super) unsafe fn new(layer: *mut c_void) -> Result<Self> {
        // SAFETY: caller contract; null is handled by `as_ref`.
        let object = unsafe { layer.cast::<AnyObject>().as_ref() };
        let Some(layer) = object.and_then(|o| o.downcast_ref::<CAMetalLayer>()) else {
            return Err(Error::Unsupported("surface handle is not a CAMetalLayer"));
        };
        let layer: Retained<CAMetalLayer> = layer.retain();

        let Some(device) = layer.device().or_else(|| MTLCreateSystemDefaultDevice()) else {
            return Err(Error::Unsupported("no Metal device"));
        };
        let Some(queue) = device.newCommandQueue() else {
            return Err(Error::Unsupported("could not create a Metal command queue"));
        };
        // Compiled from source at run time: no build-time metallib to ship.
        let library = device
            .newLibraryWithSource_options_error(&NSString::from_str(SHADER), None)
            .map_err(|_| Error::Unsupported("YUV shader failed to compile"))?;

        let mut cache: *mut CVMetalTextureCache = ptr::null_mut();
        // SAFETY: valid device; `cache` receives a +1 object.
        let status = unsafe {
            CVMetalTextureCache::create(None, None, &device, None, NonNull::from(&mut cache))
        };
        let Some(cache) = NonNull::new(cache).filter(|_| status == 0) else {
            return Err(Error::Os {
                call: "CVMetalTextureCacheCreate",
                status,
            });
        };
        // SAFETY: a Create function returned it, so we own one reference.
        let cache = unsafe { CFRetained::from_raw(cache) };

        let pass = MTLRenderPassDescriptor::renderPassDescriptor();
        // SAFETY: index 0 is always a valid colour attachment slot.
        let attachment = unsafe { pass.colorAttachments().objectAtIndexedSubscript(0) };
        attachment.setLoadAction(MTLLoadAction::Clear);
        attachment.setStoreAction(MTLStoreAction::Store);
        attachment.setClearColor(MTLClearColor {
            red: 0.0,
            green: 0.0,
            blue: 0.0,
            alpha: 1.0,
        });

        // CAMetalDisplayLink.h: macOS 14 / iOS 17. Looked up by name so older systems still load.
        let env = std::env::var(PRESENT_ENV).ok();
        let forced = env.as_deref().filter(|mode| matches!(*mode, "link" | "direct"));
        if let (Some(value), None) = (env.as_deref(), forced) {
            eprintln!("rp-media: {PRESENT_ENV}={value} is not a present mode, using the default");
        }
        let mode = forced.unwrap_or_else(|| default_present(&layer));
        let display_link = mode == "link" && AnyClass::get(c"CAMetalDisplayLink").is_some();

        CATransaction::begin();
        CATransaction::setDisableActions(true);
        layer.setDevice(Some(&device));
        let max_drawables = env_parse::<usize>(MAX_DRAWABLES_ENV)
            .filter(|n| (2..=3).contains(n))
            .unwrap_or(if display_link {
                LINK_DRAWABLES
            } else {
                DIRECT_DRAWABLES
            });
        layer.setMaximumDrawableCount(max_drawables);
        layer.setFramebufferOnly(true);
        layer.setPresentsWithTransaction(false);
        // Belt and braces for the wait in `draw`: never block forever inside nextDrawable.
        layer.setAllowsNextDrawableTimeout(true);
        // The fallback presents on decode-complete instead of holding the frame for the layer's
        // own vsync slot; the display link already runs on the display's clock. macOS only: iOS
        // always syncs.
        #[cfg(target_os = "macos")]
        layer.setDisplaySyncEnabled(
            env_parse::<u8>(DISPLAY_SYNC_ENV).map_or(display_link, |v| v != 0),
        );
        CATransaction::commit();
        CATransaction::flush();

        let flight = Arc::new(Flight {
            layer: layer.clone(),
            busy: max_drawables as u32 - 1,
            pending: Mutex::new(Pending::default()),
            decoded_at: Default::default(),
            shown_host: AtomicU64::new(0),
            stuck_until_us: AtomicU64::new(0),
            probing: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            probes: AtomicU64::new(0),
            recoveries: AtomicU64::new(0),
        });
        // SAFETY: a class method that takes a valid device.
        let upscale = unsafe { MTLFXSpatialScalerDescriptor::supportsDevice(&device) };
        Ok(Self {
            layer,
            ready: device.newSharedEvent(),
            device,
            queue,
            library,
            cache,
            pass,
            pipeline: None,
            planes: (MTLPixelFormat::R8Unorm, MTLPixelFormat::RG8Unorm),
            uniforms: YuvToRgb::new(8, ColorSpace::Sdr709, false),
            deband_forced: std::env::var(DEBAND_ENV).as_deref() == Ok("1"),
            chroma_forced: std::env::var(CHROMA_ENV).as_deref() == Ok("cubic"),
            governor: Governor::new(),
            tick: Cell::new(0),
            upscale,
            upscale_forced: std::env::var(UPSCALE_ENV).as_deref() == Ok("metalfx"),
            copy_pipeline: None,
            upscaler: None,
            display_link,
            flight,
            on_presented: None,
        })
    }

    pub(super) fn flight(&self) -> Arc<Flight> {
        Arc::clone(&self.flight)
    }

    pub(super) fn uses_display_link(&self) -> bool {
        self.display_link
    }

    /// Points the layer and the pipeline at a (new) stream format.
    pub(super) fn configure(&mut self, format: &VideoFormat, full_range: bool) -> Result<()> {
        let hdr = format.color == ColorSpace::HdrPq2020;
        let (target, colorspace) = if hdr {
            // SAFETY: reading CoreGraphics' constant.
            (MTLPixelFormat::RGBA16Float, unsafe {
                kCGColorSpaceITUR_2100_PQ
            })
        } else {
            // SAFETY: reading CoreGraphics' constant.
            (MTLPixelFormat::BGRA8Unorm, unsafe { kCGColorSpaceITUR_709 })
        };
        let colorspace = CGColorSpace::with_name(Some(colorspace));

        if self.pipeline.as_ref().map(|(f, _)| *f) != Some(target) {
            let function = |name: &str| {
                self.library
                    .newFunctionWithName(&NSString::from_str(name))
                    .ok_or(Error::Unsupported("YUV shader entry point missing"))
            };
            let descriptor = MTLRenderPipelineDescriptor::new();
            descriptor.setVertexFunction(Some(&*function("rp_vertex")?));
            descriptor.setFragmentFunction(Some(&*function("rp_fragment")?));
            // SAFETY: index 0 is always a valid colour attachment slot.
            unsafe { descriptor.colorAttachments().objectAtIndexedSubscript(0) }
                .setPixelFormat(target);
            let state = self
                .device
                .newRenderPipelineStateWithDescriptor_error(&descriptor)
                .map_err(|_| Error::Unsupported("could not build the render pipeline"))?;
            self.pipeline = Some((target, state));
            self.copy_pipeline = None;
            if self.upscale {
                let descriptor = MTLRenderPipelineDescriptor::new();
                descriptor.setVertexFunction(Some(&*function("rp_vertex")?));
                descriptor.setFragmentFunction(Some(&*function("rp_copy")?));
                // SAFETY: index 0 is always a valid colour attachment slot.
                unsafe { descriptor.colorAttachments().objectAtIndexedSubscript(0) }
                    .setPixelFormat(target);
                self.copy_pipeline = self
                    .device
                    .newRenderPipelineStateWithDescriptor_error(&descriptor)
                    .ok();
            }
        }
        self.planes = match format.pixel_format() {
            PixelFormat::Nv12 => (MTLPixelFormat::R8Unorm, MTLPixelFormat::RG8Unorm),
            PixelFormat::P010 => (MTLPixelFormat::R16Unorm, MTLPixelFormat::RG16Unorm),
        };
        self.uniforms = YuvToRgb::new(format.bit_depth, format.color, full_range);

        CATransaction::begin();
        CATransaction::setDisableActions(true);
        self.layer.setPixelFormat(target);
        self.layer.setColorspace(colorspace.as_deref());
        // HDR: the drawable holds PQ-encoded BT.2020 values as they came out of the decoder; the
        // PQ colour space plus EDR lets the compositor map them to the display.
        self.layer.setWantsExtendedDynamicRangeContent(hdr);
        let metadata = hdr.then(|| {
            // PQ-encoded (normalised) content: CAEDRMetadata.h says the scale is then taken as
            // 10 000 nits.
            CAEDRMetadata::HDR10MetadataWithMinLuminance_maxLuminance_opticalOutputScale(
                HDR_MIN_NITS,
                HDR_MAX_NITS,
                10_000.0,
            )
        });
        self.layer.setEDRMetadata(metadata.as_deref());
        CATransaction::commit();
        CATransaction::flush();
        Ok(())
    }

    /// Draws `image` into `drawable` and presents it. False when nothing was presented.
    fn render(
        &mut self,
        drawable: &ProtocolObject<dyn CAMetalDrawable>,
        image: &CVImageBuffer,
        times: FrameTimes,
        shared: &Shared,
    ) -> bool {
        let counters = &shared.counters;
        let drops =
            counters.dropped_no_drawable.load(Relaxed) + counters.dropped_superseded.load(Relaxed);
        // (deband, cubic chroma): what the layer asks for, unless the governor is resting them.
        let asked = (
            self.deband_forced || layer_flag(&self.layer, ns_string!("rpDeband")),
            self.chroma_forced || layer_flag(&self.layer, ns_string!("rpChroma")),
        );
        let allowed = self.governor.allow(drops, asked.0 || asked.1);
        let extras = (allowed && asked.0, allowed && asked.1);
        let Some((format, pipeline)) = self.pipeline.clone() else {
            return false;
        };
        let target = drawable.texture();
        if target.pixelFormat() != format {
            return false; // a drawable handed out before the layer was reconfigured
        }

        // Zero-copy: each plane of the decoder's IOSurface becomes a texture.
        let Some(luma) = self.plane_texture(image, 0, self.planes.0) else {
            return false;
        };
        let Some(chroma) = self.plane_texture(image, 1, self.planes.1) else {
            return false;
        };
        let (Some(luma_tex), Some(chroma_tex)) = (
            CVMetalTextureGetTexture(&luma),
            CVMetalTextureGetTexture(&chroma),
        ) else {
            return false;
        };
        let Some(commands) = self.queue.commandBuffer() else {
            return false;
        };
        // A generated picture may still be on the GPU: nothing below runs before it is done.
        if times.ready > 0
            && let Some(ready) = &self.ready
        {
            commands.encodeWaitForEvent_value(ProtocolObject::from_ref(&**ready), times.ready);
        }
        let viewport = letterbox(
            (luma_tex.width() as f64, luma_tex.height() as f64),
            (target.width() as f64, target.height() as f64),
        );
        // The half-float target is the HDR pipeline (see `configure`).
        let hdr = format == MTLPixelFormat::RGBA16Float;
        let enlarged = viewport.width > luma_tex.width() as f64;
        let wanted = self.upscale
            && !hdr
            && enlarged
            && (self.upscale_forced || layer_flag(&self.layer, ns_string!("rpUpscale")));
        let scaled = if wanted {
            let shown = (
                viewport.width.round() as usize,
                viewport.height.round() as usize,
            );
            let planes = (&*luma_tex, &*chroma_tex);
            self.upscaled(&commands, &pipeline, format, planes, shown, extras)
        } else {
            None
        };

        // SAFETY: index 0 is always a valid colour attachment slot.
        unsafe { self.pass.colorAttachments().objectAtIndexedSubscript(0) }
            .setTexture(Some(&target));
        let Some(encoder) = commands.renderCommandEncoderWithDescriptor(&self.pass) else {
            return false;
        };
        encoder.setViewport(viewport);
        match (&scaled, &self.copy_pipeline) {
            (Some(scaled), Some(copy)) => {
                encoder.setRenderPipelineState(copy);
                // SAFETY: texture slot 0 exists in `rp_copy`, which takes nothing else.
                unsafe {
                    encoder.setFragmentTexture_atIndex(Some(scaled), 0);
                    encoder.drawPrimitives_vertexStart_vertexCount(
                        MTLPrimitiveType::Triangle,
                        0,
                        3,
                    );
                }
            }
            _ => {
                encoder.setRenderPipelineState(&pipeline);
                let sharpen = sharpen_amount(
                    sharpen_asked(&self.layer),
                    hdr,
                    luma_tex.width() as f64,
                    viewport.width,
                );
                self.draw_yuv(&encoder, &luma_tex, &chroma_tex, sharpen, extras);
            }
        }
        encoder.endEncoding();
        // SAFETY: index 0 is always a valid colour attachment slot. The reused descriptor must not
        // keep the drawable's texture alive until the next frame.
        unsafe { self.pass.colorAttachments().objectAtIndexedSubscript(0) }.setTexture(None);

        // The decoder may reuse the IOSurface as soon as the pixel buffer is released, so the
        // buffer and its texture wrappers must live until the GPU has sampled them. The block
        // owns them and Metal drops the block after the command buffer completes.
        let keep_alive = (luma, chroma, objc2_core_foundation::Type::retain(image));
        let completed = RcBlock::new(move |_: NonNull<ProtocolObject<dyn MTLCommandBuffer>>| {
            let _ = &keep_alive;
        });
        // SAFETY: a valid block with the signature Metal expects; Metal copies it.
        unsafe { commands.addCompletedHandler(RcBlock::as_ptr(&completed)) };

        let drawable: &ProtocolObject<dyn MTLDrawable> = ProtocolObject::from_ref(drawable);
        let slot = drawable.drawableID() % self.flight.decoded_at.len();
        // 0 marks a frame that is not timed (see `FrameTimes::timed`).
        let decoded_us = if times.timed { times.decoded_us } else { 0 };
        self.flight.decoded_at[slot].store(decoded_us, Relaxed);
        let on_presented = self
            .on_presented
            .get_or_insert_with(|| presented_handler(&self.flight, shared));
        // SAFETY: a valid block with the signature Metal expects; Metal copies it.
        unsafe { drawable.addPresentedHandler(RcBlock::as_ptr(on_presented)) };

        // A scheduled frame is handed over now and shown at its time; its latency counts up to
        // that time, not up to this call.
        let wait = times.present_at - CACurrentMediaTime();
        if wait > 0.0 {
            commands.presentDrawable_atTime(drawable, times.present_at);
        } else {
            commands.presentDrawable(drawable);
        }
        commands.commit();

        let presented_us = shared.us(Instant::now()) + (wait.max(0.0) * 1e6) as u64;
        counters.presented.fetch_add(1, Relaxed);
        if times.timed {
            Counters::record(
                &counters.last_present_us,
                &counters.present_us_sum,
                presented_us.saturating_sub(times.decoded_us),
            );
            Counters::record(
                &counters.last_total_us,
                &counters.total_us_sum,
                presented_us.saturating_sub(times.arrival_us),
            );
        }
        true
    }

    /// Draws the Y and CbCr planes through `rp_fragment` into the encoder's target.
    fn draw_yuv(
        &self,
        encoder: &ProtocolObject<dyn MTLRenderCommandEncoder>,
        luma: &ProtocolObject<dyn MTLTexture>,
        chroma: &ProtocolObject<dyn MTLTexture>,
        sharpen: f32,
        (deband, cubic): (bool, bool),
    ) {
        // The half-float target is the HDR pipeline (see `configure`), shown on a 10-bit panel.
        let hdr = self.pipeline.as_ref().map(|(f, _)| *f) == Some(MTLPixelFormat::RGBA16Float);
        let tick = self.tick.get();
        self.tick.set(tick.wrapping_add(1));
        let filters = Filters::new(sharpen, deband, cubic, hdr, tick);
        draw_planes(encoder, &self.uniforms, &filters, luma, chroma);
    }

    /// The MetalFX path: converts the planes to RGB at stream size, has the scaler enlarge that
    /// to `shown`, and returns the enlarged texture for the caller to draw. `None` when MetalFX
    /// refuses these sizes, and the caller then draws the plain way.
    fn upscaled(
        &mut self,
        commands: &ProtocolObject<dyn MTLCommandBuffer>,
        pipeline: &ProtocolObject<dyn MTLRenderPipelineState>,
        format: MTLPixelFormat,
        (luma, chroma): (&ProtocolObject<dyn MTLTexture>, &ProtocolObject<dyn MTLTexture>),
        shown: (usize, usize),
        extras: (bool, bool),
    ) -> Option<Retained<ProtocolObject<dyn MTLTexture>>> {
        let key: UpscaleKey = ((luma.width(), luma.height()), shown, format);
        if self.upscaler.as_ref().map(|(k, _)| *k) != Some(key) {
            let built = Upscaler::new(&self.device, key);
            if self.upscaler.is_none() {
                let verdict = if built.is_some() { "on" } else { "refused" };
                eprintln!(
                    "rp-media: MetalFX upscale {verdict}, {}x{} to {}x{}",
                    key.0.0, key.0.1, key.1.0, key.1.1
                );
            }
            self.upscaler = Some((key, built));
        }
        let (_, Some(upscaler)) = self.upscaler.as_ref()? else {
            return None;
        };

        // SAFETY: index 0 is always a valid colour attachment slot.
        let attachment = unsafe { self.pass.colorAttachments().objectAtIndexedSubscript(0) };
        attachment.setTexture(Some(&upscaler.source));
        let encoder = commands.renderCommandEncoderWithDescriptor(&self.pass)?;
        encoder.setRenderPipelineState(pipeline);
        // No sharpening here: the scaler does its own.
        self.draw_yuv(&encoder, luma, chroma, 0.0, extras);
        encoder.endEncoding();

        // SAFETY: both textures were made for this scaler's sizes, format and usages.
        unsafe {
            upscaler.scaler.setColorTexture(Some(&upscaler.source));
            upscaler.scaler.setOutputTexture(Some(&upscaler.scaled));
            upscaler.scaler.encodeToCommandBuffer(commands);
        }
        Some(upscaler.scaled.clone())
    }

    fn plane_texture(
        &self,
        image: &CVImageBuffer,
        plane: usize,
        format: MTLPixelFormat,
    ) -> Option<CFRetained<CVMetalTexture>> {
        let mut texture: *mut CVMetalTexture = ptr::null_mut();
        // SAFETY: valid cache and pixel buffer; `plane` is 0 or 1 of a bi-planar buffer and the
        // size is that plane's own; `texture` receives a +1 object.
        let status = unsafe {
            CVMetalTextureCache::create_texture_from_image(
                None,
                &self.cache,
                image,
                None,
                format,
                CVPixelBufferGetWidthOfPlane(image, plane),
                CVPixelBufferGetHeightOfPlane(image, plane),
                plane,
                NonNull::from(&mut texture),
            )
        };
        let texture = NonNull::new(texture).filter(|_| status == 0)?;
        // SAFETY: a Create function returned it, so we own one reference.
        Some(unsafe { CFRetained::from_raw(texture) })
    }
}

impl Flight {
    /// The refresh rate of the display the layer is on, which its owner stores on the layer
    /// as the number `rpRefresh`; `None` when nobody did.
    pub(super) fn refresh_hz(&self) -> Option<f64> {
        // SAFETY: `valueForKey:` takes a string and returns an object or nil; CALayer answers
        // nil for a key nobody set.
        let value: Option<Retained<AnyObject>> =
            unsafe { msg_send![&*self.layer, valueForKey: ns_string!("rpRefresh")] };
        let hz = value?.downcast_ref::<NSNumber>()?.doubleValue();
        (hz.is_finite() && hz >= 1.0).then_some(hz)
    }

    /// Whether the layer's owner asks for generated frames right now.
    pub(super) fn framegen_asked(&self) -> bool {
        framegen_asked(&self.layer)
    }

    /// When a drawable last reached the screen, in seconds on the `CACurrentMediaTime` clock;
    /// 0 before the first.
    pub(super) fn last_shown(&self) -> f64 {
        f64::from_bits(self.shown_host.load(Relaxed))
    }

    /// Claims a drawable if one is free (or the "shown" callbacks are overdue). `extra` allows
    /// that many more on their way to the screen than the layer's count says are free;
    /// `nextDrawable` may then have to wait for one to come back.
    fn claim(&self, pending: &mut Pending, now_us: u64, extra: u32) -> bool {
        let limit = self.busy + extra;
        if pending.count >= limit && now_us.saturating_sub(pending.since_us) > PRESENT_STALE_US {
            pending.count = 0; // stop waiting for callbacks that are not coming
        }
        let free = pending.count < limit;
        if free {
            pending.count += 1;
            pending.since_us = now_us;
        }
        free
    }

    /// Claims a drawable, waiting up to [`DRAWABLE_WAIT`] for one to be shown.
    fn claim_soon(&self, shared: &Shared, wait: Duration, extra: u32) -> bool {
        let deadline = Instant::now() + wait;
        loop {
            let now = Instant::now();
            if self.claim(&mut lock(&self.pending), shared.us(now), extra) {
                return true;
            }
            if now >= deadline {
                return false;
            }
            std::thread::sleep(DRAWABLE_POLL);
        }
    }

    /// A drawable reached the screen (or was skipped): its claim is given back.
    fn shown(&self, now_us: u64) {
        self.stuck_until_us.store(0, Relaxed); // drawables are moving again
        let mut pending = lock(&self.pending);
        pending.since_us = now_us;
        pending.count = pending.count.saturating_sub(1);
    }

    /// Gives back the claim of a frame that was not presented after all.
    fn release(&self) {
        let mut pending = lock(&self.pending);
        pending.count = pending.count.saturating_sub(1);
    }

    /// Closes the layer after a slow `nextDrawable`: no more calls from the callbacks until a
    /// drawable is reported shown, the recovery probe gets one, or the sink is told to start
    /// over ([`Flight::unstick`]).
    fn mark_slow(&self) {
        self.stuck_until_us.store(STUCK_SLOW, Relaxed);
    }

    fn slow_stuck(&self) -> bool {
        self.stuck_until_us.load(Relaxed) == STUCK_SLOW
    }

    /// Outcome of one recovery probe. True when probing is over: the probe got a drawable (the
    /// layer is open again) or something else already re-opened it.
    fn probe_result(&self, got_drawable: bool) -> bool {
        self.probes.fetch_add(1, Relaxed);
        if got_drawable
            && self
                .stuck_until_us
                .compare_exchange(STUCK_SLOW, 0, Relaxed, Relaxed)
                .is_ok()
        {
            self.recoveries.fetch_add(1, Relaxed);
        }
        !self.slow_stuck()
    }

    /// Re-opens the layer: the sink was reconfigured or told to present again.
    pub(super) fn unstick(&self) {
        self.stuck_until_us.store(0, Relaxed);
    }

    /// Starts the recovery probe for a slow-stuck layer, unless one is running. While the layer
    /// is stuck nothing is presented, so no presented handler may ever come to re-open it; this
    /// thread asks for a drawable every [`RECOVERY_PROBE`] instead, away from the decoder's
    /// callback thread, and releases what it gets unpresented.
    fn spawn_probe(flight: Arc<Flight>) {
        if flight.probing.swap(true, Relaxed) {
            return;
        }
        let probe = Arc::clone(&flight);
        let spawned = std::thread::Builder::new()
            .name("rp-media-probe".into())
            .spawn(move || {
                loop {
                    loop {
                        std::thread::sleep(RECOVERY_PROBE);
                        if probe.closed.load(Relaxed) || !probe.slow_stuck() {
                            break;
                        }
                        let got = autoreleasepool(|_| probe.layer.nextDrawable().is_some());
                        if probe.probe_result(got) {
                            break;
                        }
                    }
                    probe.probing.store(false, Relaxed);
                    // A slow call may have re-stuck the layer between the last check and the
                    // store above, and found `probing` still set: take the probe over again.
                    // With Relaxed ordering this can still miss it; the per-frame call in
                    // `next_drawable` is what guarantees a probe. Keep both.
                    if probe.closed.load(Relaxed)
                        || !probe.slow_stuck()
                        || probe.probing.swap(true, Relaxed)
                    {
                        break;
                    }
                }
            });
        if spawned.is_err() {
            flight.probing.store(false, Relaxed);
        }
    }

    fn stuck(&self, now_us: u64) -> bool {
        now_us < self.stuck_until_us.load(Relaxed)
    }

    /// Takes the layer's next drawable for a frame that holds a claim. Called without the
    /// presenter lock, so a slow call holds up nobody else. While the layer is stuck (it
    /// returned nothing, or took longer than [`DRAWABLE_SLOW`]) it is not asked again: after a slow
    /// call only once a drawable is reported shown, after an immediate refusal once
    /// [`STUCK_PROBE`] has passed. `nextDrawable` can block for a second.
    fn next_drawable(
        &self,
        shared: &Shared,
        queued: Instant,
    ) -> Option<Retained<ProtocolObject<dyn CAMetalDrawable>>> {
        let asked = Instant::now();
        let drawable = if self.stuck(shared.us(asked)) {
            // A probe that exited just as a slow call re-stuck the layer, or one that failed to
            // start, would leave nobody to re-open it: every stuck frame makes sure one runs
            // (one atomic swap when it already does).
            if self.slow_stuck()
                && let Some(flight) = &shared.flight
            {
                Flight::spawn_probe(Arc::clone(flight));
            }
            None
        } else {
            let drawable = self.layer.nextDrawable();
            if asked.elapsed() > DRAWABLE_SLOW {
                // A call that blocked once may block for a second the next time, on a thread
                // that must not wait. Only a drawable reported shown re-opens the layer.
                self.mark_slow();
                if let Some(flight) = &shared.flight {
                    Flight::spawn_probe(Arc::clone(flight));
                }
            } else if drawable.is_none() {
                // Refused at once (no size yet, for instance): cheap to ask again later.
                let retry_at = shared.us(Instant::now() + STUCK_PROBE);
                self.stuck_until_us.store(retry_at, Relaxed);
            }
            drawable
        };
        // The whole wait of this frame: from the decode callback to here.
        shared
            .counters
            .max_drawable_wait_us
            .fetch_max(queued.elapsed().as_micros() as u64, Relaxed);
        drawable
    }

    /// Ends the recovery probe (teardown).
    pub(super) fn clear(&self) {
        self.closed.store(true, Relaxed);
    }
}

/// Decode callback, `direct` mode: present `frame` now if a drawable is free. If none is, it
/// waits a few milliseconds and then drops the frame.
pub(super) fn on_frame(shared: &Shared, frame: Frame) {
    on_frame_within(shared, frame, DRAWABLE_WAIT, 0);
}

/// [`on_frame`] for a caller that chooses how long the frame may wait for a drawable and how
/// many it may claim beyond the usual limit (see [`Flight::claim`]). False when the frame was
/// dropped for want of a drawable.
pub(super) fn on_frame_within(shared: &Shared, frame: Frame, wait: Duration, extra: u32) -> bool {
    let Some(flight) = &shared.flight else {
        return true;
    };
    if flight.claim_soon(shared, wait, extra) {
        return draw_claimed(shared, flight, &frame);
    }
    let waited = frame.queued.elapsed().as_micros() as u64;
    shared
        .counters
        .max_drawable_wait_us
        .fetch_max(waited, Relaxed);
    shared.counters.dropped_no_drawable.fetch_add(1, Relaxed);
    false
}

/// Draws a frame that holds a drawable claim, and gives the claim back if nothing was presented.
/// The drawable is taken first and the presenter lock only for the draw itself.
fn draw_claimed(shared: &Shared, flight: &Flight, frame: &Frame) -> bool {
    // Callback threads have no autorelease pool of their own, and the drawable must be released
    // promptly: CAMetalLayer only recycles a drawable once it is deallocated.
    let drawn = autoreleasepool(|_| {
        let drawable = flight.next_drawable(shared, frame.queued)?;
        let mut presenter = lock_briefly(shared.presenter.as_ref()?)?;
        presenter
            .render(&drawable, &frame.image, frame.times, shared)
            .then_some(())
    });
    if drawn.is_none() {
        flight.release();
        shared.counters.dropped_no_drawable.fetch_add(1, Relaxed);
    }
    drawn.is_some()
}

/// Locks `m` without ever waiting long: a callback that draws gives its frame up instead.
fn lock_briefly<T>(m: &Mutex<T>) -> Option<MutexGuard<'_, T>> {
    for _ in 0..LOCK_TRIES {
        match m.try_lock() {
            Ok(guard) => return Some(guard),
            Err(TryLockError::Poisoned(poisoned)) => return Some(poisoned.into_inner()),
            Err(TryLockError::WouldBlock) => std::thread::sleep(LOCK_PAUSE),
        }
    }
    None
}

/// The block Metal calls (on its own thread) when a drawable has reached the screen or has been
/// skipped. It does the glass accounting and gives the drawable's claim back.
fn presented_handler(flight: &Arc<Flight>, shared: &Shared) -> PresentedBlock {
    let flight = Arc::clone(flight);
    let counters = Arc::clone(&shared.counters);
    let epoch = shared.epoch;
    RcBlock::new(move |drawable: NonNull<ProtocolObject<dyn MTLDrawable>>| {
        // A panic must not unwind into Metal's callback thread.
        let _ = catch_unwind(AssertUnwindSafe(|| {
            // SAFETY: Metal passes the live drawable the handler was registered on.
            let drawable = unsafe { drawable.as_ref() };
            let now_us = Instant::now().saturating_duration_since(epoch).as_micros() as u64;
            // `presentedTime` is on the CACurrentMediaTime clock. MTLDrawable.h: 0 when the
            // frame "has not been presented or has been skipped"; counted apart, never as on
            // glass.
            let shown_at = drawable.presentedTime();
            if shown_at > 0.0 {
                flight.shown_host.store(shown_at.to_bits(), Relaxed);
                // Map it onto our clock through "now" on both; it may lie slightly in the future.
                let ago_us = ((CACurrentMediaTime() - shown_at) * 1e6) as i64;
                let shown_us = now_us.saturating_add_signed(-ago_us);
                let slot = drawable.drawableID() % flight.decoded_at.len();
                let decoded_us = flight.decoded_at[slot].load(Relaxed);
                counters.on_glass.fetch_add(1, Relaxed);
                if decoded_us != 0 {
                    Counters::record(
                        &counters.last_glass_us,
                        &counters.glass_us_sum,
                        shown_us.saturating_sub(decoded_us),
                    );
                }
            } else {
                counters.glass_unreported.fetch_add(1, Relaxed);
            }
            flight.shown(now_us);
        }));
    })
}

impl Upscaler {
    fn new(
        device: &ProtocolObject<dyn MTLDevice>,
        (source, shown, format): UpscaleKey,
    ) -> Option<Self> {
        // SAFETY: plain property setters on a new descriptor, then a constructor that answers
        // nil for sizes or formats it does not support.
        let scaler = unsafe {
            let descriptor = MTLFXSpatialScalerDescriptor::new();
            descriptor.setInputWidth(source.0);
            descriptor.setInputHeight(source.1);
            descriptor.setOutputWidth(shown.0);
            descriptor.setOutputHeight(shown.1);
            descriptor.setColorTextureFormat(format);
            descriptor.setOutputTextureFormat(format);
            // The picture is gamma-encoded BT.709, as the decoder produced it.
            descriptor.setColorProcessingMode(MTLFXSpatialScalerColorProcessingMode::Perceptual);
            descriptor.newSpatialScalerWithDevice(device)?
        };
        let texture = |(width, height): (usize, usize), usage: MTLTextureUsage| {
            // SAFETY: a 2D descriptor with a non-zero size and a renderable format.
            let descriptor = unsafe {
                MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
                    format, width, height, false,
                )
            };
            descriptor.setUsage(usage | MTLTextureUsage::RenderTarget | MTLTextureUsage::ShaderRead);
            descriptor.setStorageMode(MTLStorageMode::Private);
            device.newTextureWithDescriptor(&descriptor)
        };
        // SAFETY: getters on the scaler just created.
        let (source_usage, scaled_usage) =
            unsafe { (scaler.colorTextureUsage(), scaler.outputTextureUsage()) };
        Some(Self {
            source: texture(source, source_usage)?,
            scaled: texture(shown, scaled_usage)?,
            scaler,
        })
    }
}

/// Dropped frames within [`GOVERNOR_WINDOW`] drawn frames that suspend deband and the cubic
/// chroma filter: the GPU is not keeping up with them on.
const GOVERNOR_DROPS: u64 = 3;
const GOVERNOR_WINDOW: u64 = 120;
/// Drawn frames the filters stay off after a suspension: 30 s at 60 fps, doubling each time
/// they are suspended again, up to 8 min. A clean stretch of the current length resets it.
const GOVERNOR_REST: u64 = 1_800;
const GOVERNOR_REST_MAX: u64 = 28_800;

/// Turns deband and the cubic chroma filter off while frames are being dropped, and tries them
/// again after a rest. Counts drawn frames, not time. Switching both filters off clears it, so
/// off-and-on in the menu tries again at once.
#[derive(Debug)]
struct Governor {
    frame: u64,
    /// Start of the current window: frame number and the drop total then.
    window: (u64, u64),
    /// Frame at which suspended filters come back.
    resume_at: Option<u64>,
    rest: u64,
    /// Frame since which the filters have run without a suspension.
    clean_since: u64,
}

impl Governor {
    fn new() -> Self {
        Self::new_at(0, 0)
    }

    /// A fresh start at `frame`, with `drops` counted so far.
    fn new_at(frame: u64, drops: u64) -> Self {
        Self {
            frame,
            window: (frame, drops),
            resume_at: None,
            rest: GOVERNOR_REST,
            clean_since: frame,
        }
    }

    /// Called once per drawn frame with the sink's total of dropped frames and whether either
    /// filter is asked for. True when they may run in this frame.
    fn allow(&mut self, drops: u64, asked: bool) -> bool {
        self.frame += 1;
        if !asked {
            *self = Self::new_at(self.frame, drops);
            return true;
        }
        if let Some(at) = self.resume_at {
            if self.frame < at {
                return false;
            }
            self.resume_at = None;
            self.window = (self.frame, drops);
            self.clean_since = self.frame;
            eprintln!("rp-media: picture filters back on");
        }
        if drops.saturating_sub(self.window.1) >= GOVERNOR_DROPS {
            self.resume_at = Some(self.frame + self.rest);
            eprintln!(
                "rp-media: frames dropped; picture filters off for {} frames",
                self.rest
            );
            self.rest = (self.rest * 2).min(GOVERNOR_REST_MAX);
            return false;
        }
        if self.frame - self.window.0 >= GOVERNOR_WINDOW {
            self.window = (self.frame, drops);
        }
        if self.frame - self.clean_since >= self.rest {
            self.rest = GOVERNOR_REST;
            self.clean_since = self.frame;
        }
        true
    }
}

/// What `rp_fragment` does beyond the colour matrix; the shader's `Filters`, field for field.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
struct Filters {
    sharpen: f32,
    deband: f32,
    grain: f32,
    seed: f32,
    cubic: f32,
}

impl Filters {
    /// `tick` counts drawn frames, so the noise does not sit still on the picture.
    fn new(sharpen: f32, deband: bool, cubic: bool, hdr: bool, tick: u32) -> Self {
        // One step of the panel the target is shown on: 8 bits for SDR, 10 for HDR.
        let step = if hdr { 1.0 / 1023.0 } else { 1.0 / 255.0 };
        Self {
            sharpen,
            deband: if deband { DEBAND } else { 0.0 },
            grain: if deband { step } else { 0.0 },
            seed: (tick % 64) as f32 * 5.588_238,
            cubic: if cubic { 1.0 } else { 0.0 },
        }
    }
}

/// Binds the planes and constants `rp_fragment` reads and draws the full-screen triangle.
fn draw_planes(
    encoder: &ProtocolObject<dyn MTLRenderCommandEncoder>,
    uniforms: &YuvToRgb,
    filters: &Filters,
    luma: &ProtocolObject<dyn MTLTexture>,
    chroma: &ProtocolObject<dyn MTLTexture>,
) {
    // SAFETY: texture slots 0 and 1 and buffer slots 0 and 1 exist in `rp_fragment`; the bytes
    // are copied by Metal during each call, `YuvToRgb` matches the shader's `Uniforms` layout
    // (four float4) and `Filters` the shader's struct of that name (five float).
    unsafe {
        encoder.setFragmentTexture_atIndex(Some(luma), 0);
        encoder.setFragmentTexture_atIndex(Some(chroma), 1);
        encoder.setFragmentBytes_length_atIndex(
            NonNull::from(uniforms).cast(),
            size_of::<YuvToRgb>(),
            0,
        );
        encoder.setFragmentBytes_length_atIndex(
            NonNull::from(filters).cast(),
            size_of::<Filters>(),
            1,
        );
        encoder.drawPrimitives_vertexStart_vertexCount(MTLPrimitiveType::Triangle, 0, 3);
    }
}

/// The layer's owner asks for the sharpen filter by setting the boolean `rpSharpen` on the layer.
fn sharpen_asked(layer: &CAMetalLayer) -> bool {
    layer_flag(layer, ns_string!("rpSharpen"))
}

/// The layer's owner asks for generated frames by setting the boolean `rpFrameGen` on the
/// layer (see `framegen`). Read per frame by `framegen`, and once more when the sink is made,
/// by [`default_present`], to pick the present mode for the whole stream.
fn framegen_asked(layer: &CAMetalLayer) -> bool {
    layer_flag(layer, ns_string!("rpFrameGen"))
}

/// A boolean the layer's owner stored on the layer under `key` (Core Animation layers store any
/// key); false when nobody set it. Callers read it per frame, so it can change mid-stream.
fn layer_flag(layer: &CAMetalLayer, key: &NSString) -> bool {
    // SAFETY: `valueForKey:` takes a string and returns an object or nil; CALayer answers nil
    // for a key nobody set.
    let value: Option<Retained<AnyObject>> = unsafe { msg_send![layer, valueForKey: key] };
    value.is_some_and(|v| v.downcast_ref::<NSNumber>().is_some_and(|n| n.boolValue()))
}

/// Sharpening is for an SDR picture that is being enlarged; at 1:1 or smaller it only adds
/// halos, and HDR is left alone (see [`SHARPEN`]).
fn sharpen_amount(asked: bool, hdr: bool, source_width: f64, shown_width: f64) -> f32 {
    if asked && !hdr && shown_width > source_width {
        SHARPEN
    } else {
        0.0
    }
}

/// Largest viewport with the video's aspect ratio that fits the drawable, centred.
fn letterbox(video: (f64, f64), drawable: (f64, f64)) -> MTLViewport {
    let scale = (drawable.0 / video.0).min(drawable.1 / video.1);
    let (width, height) = (video.0 * scale, video.1 * scale);
    MTLViewport {
        originX: (drawable.0 - width) / 2.0,
        originY: (drawable.1 - height) / 2.0,
        width,
        height,
        znear: 0.0,
        zfar: 1.0,
    }
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements and `LinkDelegate` does not implement
    // `Drop`.
    #[unsafe(super(NSObject))]
    #[ivars = Arc<Shared>]
    struct LinkDelegate;

    // SAFETY: NSObjectProtocol asks nothing beyond what NSObject provides.
    unsafe impl NSObjectProtocol for LinkDelegate {}

    // SAFETY: the protocol's one method, with the signature from CAMetalDisplayLink.h:
    // `- (void)metalDisplayLink:(CAMetalDisplayLink *)link needsUpdate:(CAMetalDisplayLinkUpdate *)update`.
    unsafe impl CAMetalDisplayLinkDelegate for LinkDelegate {
        #[unsafe(method(metalDisplayLink:needsUpdate:))]
        fn needs_update(&self, _link: &CAMetalDisplayLink, update: &CAMetalDisplayLinkUpdate) {
            // A panic must not unwind into CoreAnimation.
            let _ = catch_unwind(AssertUnwindSafe(|| on_display_tick(self.ivars(), update)));
        }
    }
);

impl LinkDelegate {
    fn new(shared: Arc<Shared>) -> Retained<Self> {
        let this = Self::alloc().set_ivars(shared);
        // SAFETY: `init` is NSObject's designated initialiser and takes no arguments.
        unsafe { msg_send![super(this), init] }
    }
}

/// One display refresh wants a picture: draw the newest decoded frame, if a new one arrived
/// since the last refresh. Runs on the present thread; must not panic (it is called from
/// Objective-C).
fn on_display_tick(shared: &Shared, update: &CAMetalDisplayLinkUpdate) {
    let counters = &shared.counters;
    counters.display_ticks.fetch_add(1, Relaxed);
    let Some(presenter) = &shared.presenter else {
        return;
    };
    let Some(frame) = lock(&shared.mailbox).take() else {
        return; // nothing new: the previous picture stays up and the drawable is not taken
    };
    let drawable = update.drawable();
    counters
        .max_drawable_wait_us
        .fetch_max(frame.queued.elapsed().as_micros() as u64, Relaxed);
    if !lock(presenter).render(&drawable, &frame.image, frame.times, shared) {
        counters.dropped_no_drawable.fetch_add(1, Relaxed);
    }
}

/// Body of the sink's present thread: attaches a `CAMetalDisplayLink` for the layer to this
/// thread's run loop and runs it until the sink raises `present_stop`.
pub(super) fn run_display_link(shared: &Arc<Shared>) {
    let Some(presenter) = &shared.presenter else {
        return;
    };
    autoreleasepool(|_| {
        let layer = lock(presenter).layer.clone();
        let delegate = LinkDelegate::new(Arc::clone(shared));
        let link = CAMetalDisplayLink::initWithMetalLayer(CAMetalDisplayLink::alloc(), &layer);
        // The link holds its delegate weakly; `delegate` lives until this function returns.
        link.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        link.setPreferredFrameLatency(env_parse(LINK_LATENCY_ENV).unwrap_or(LINK_FRAME_LATENCY));
        let (min, max, preferred) = link_fps();
        link.setPreferredFrameRateRange(CAFrameRateRange::new(min, max, preferred));

        let run_loop = NSRunLoop::currentRunLoop();
        // SAFETY: reading Foundation's constant.
        let mode = unsafe { NSDefaultRunLoopMode };
        // SAFETY: this thread's own run loop and a valid mode; the link is removed again by
        // `invalidate` below, on the same thread.
        unsafe { link.addToRunLoop_forMode(&run_loop, mode) };
        while !shared.present_stop.load(Relaxed) {
            let paused = shared.present_paused.load(Relaxed);
            if link.isPaused() != paused {
                link.setPaused(paused); // hidden: no callbacks, no drawables
            }
            // One pool per pass, so each drawable is released as soon as its frame is drawn.
            let ran = autoreleasepool(|_| {
                let until = NSDate::dateWithTimeIntervalSinceNow(LINK_POLL.as_secs_f64());
                run_loop.runMode_beforeDate(mode, &until)
            });
            if !ran {
                std::thread::sleep(LINK_POLL); // no source attached: do not spin
            }
        }
        link.invalidate();
    });
}

/// The frame rate range for the display link; a malformed override falls back to [`LINK_FPS`]
/// (CAFrameRateRange raises on a range that is not `0 < min <= preferred <= max`).
fn link_fps() -> (f32, f32, f32) {
    let parsed = std::env::var(LINK_FPS_ENV).ok().and_then(|v| {
        let mut parts = v.split(':').map(|p| p.trim().parse::<f32>().ok());
        Some((parts.next()??, parts.next()??, parts.next()??))
    });
    parsed
        .filter(|&(min, max, preferred)| min > 0.0 && min <= preferred && preferred <= max)
        .unwrap_or(LINK_FPS)
}

fn env_parse<T: std::str::FromStr>(name: &str) -> Option<T> {
    std::env::var(name).ok()?.trim().parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2_metal::{MTLOrigin, MTLRegion, MTLSize};

    fn flight(drawables: u32) -> Flight {
        Flight {
            layer: CAMetalLayer::new(),
            busy: drawables - 1,
            pending: Mutex::new(Pending::default()),
            decoded_at: Default::default(),
            shown_host: AtomicU64::new(0),
            stuck_until_us: AtomicU64::new(0),
            probing: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            probes: AtomicU64::new(0),
            recoveries: AtomicU64::new(0),
        }
    }

    #[test]
    fn sharpens_only_an_enlarged_picture_when_the_layer_asks() {
        let layer = CAMetalLayer::new();
        assert!(!sharpen_asked(&layer), "unset");
        for on in [true, false] {
            let value = NSNumber::new_bool(on);
            // SAFETY: CALayer accepts a value for any key.
            let () = unsafe { msg_send![&*layer, setValue: &*value, forKey: ns_string!("rpSharpen")] };
            assert_eq!(sharpen_asked(&layer), on);
        }
        assert_eq!(sharpen_amount(true, false, 1920.0, 3024.0), SHARPEN);
        assert_eq!(sharpen_amount(true, false, 1920.0, 1920.0), 0.0);
        assert_eq!(sharpen_amount(false, false, 1920.0, 3024.0), 0.0);
        assert_eq!(sharpen_amount(true, true, 1920.0, 3024.0), 0.0, "HDR");
    }

    #[test]
    fn claims_stop_at_the_swap_queue_and_expire_when_callbacks_stop() {
        let f = flight(3);
        assert!(f.claim(&mut lock(&f.pending), 1_000, 0));
        assert!(f.claim(&mut lock(&f.pending), 1_000, 0));
        assert!(
            !f.claim(&mut lock(&f.pending), 2_000, 0),
            "both spare drawables are out"
        );
        f.shown(3_000);
        assert!(f.claim(&mut lock(&f.pending), 3_000, 0), "one came back");
        assert!(!f.claim(&mut lock(&f.pending), 3_000 + PRESENT_STALE_US, 0));
        assert!(
            f.claim(&mut lock(&f.pending), 3_001 + PRESENT_STALE_US, 0),
            "overdue callbacks"
        );
    }

    #[test]
    fn a_claim_beyond_the_limit_does_not_starve_the_callers_that_take_none() {
        let f = flight(3);
        for _ in 0..3 {
            assert!(f.claim(&mut lock(&f.pending), 1_000, 1));
        }
        assert!(!f.claim(&mut lock(&f.pending), 1_000, 1), "three are out");
        f.shown(2_000);
        assert!(
            !f.claim(&mut lock(&f.pending), 2_000, 0),
            "two out is the limit without the extra one"
        );
        f.shown(3_000);
        assert!(f.claim(&mut lock(&f.pending), 3_000, 0), "back under it");
        assert!(f.claim(&mut lock(&f.pending), 3_000, 1));
        assert!(
            f.claim(&mut lock(&f.pending), 3_001 + PRESENT_STALE_US, 0),
            "overdue callbacks free a caller that takes no extra, too"
        );
    }

    #[test]
    fn a_slow_stuck_layer_reopens_through_the_probe_without_any_handler() {
        let f = flight(3);
        f.mark_slow();
        assert!(
            f.stuck(0) && f.stuck(u64::MAX - 1),
            "no timed re-open after a slow call"
        );
        assert!(
            !f.probe_result(false),
            "probe got nothing: still stuck, probe again"
        );
        assert!(f.stuck(1_000_000));
        assert!(f.probe_result(true), "probe got a drawable");
        assert!(!f.stuck(1_000_001));
        assert_eq!((f.probes.load(Relaxed), f.recoveries.load(Relaxed)), (2, 1));
        // A probe that finishes after something else re-opened the layer changes nothing.
        f.mark_slow();
        f.unstick();
        assert!(f.probe_result(false));
        assert!(!f.stuck(0));
        assert!(f.probe_result(true), "a late success after another re-open");
        assert_eq!(
            f.recoveries.load(Relaxed),
            1,
            "is not counted as a recovery"
        );
    }

    #[test]
    fn the_probe_keeps_trying_while_stuck_and_exits_once_the_layer_reopens() {
        // A layer with no device hands out nothing, so the probe never succeeds on its own.
        let f = Arc::new(flight(3));
        f.mark_slow();
        Flight::spawn_probe(Arc::clone(&f));
        std::thread::sleep(RECOVERY_PROBE * 3 / 2);
        assert!(
            f.probing.load(Relaxed),
            "still stuck: the probe keeps running"
        );
        assert!(f.slow_stuck());
        f.unstick();
        std::thread::sleep(RECOVERY_PROBE * 3 / 2);
        assert!(!f.probing.load(Relaxed), "re-opened: the probe has exited");
        assert_eq!(Arc::strong_count(&f), 1, "and released the flight");
    }

    #[test]
    fn a_stuck_layer_is_left_alone_until_a_drawable_shows_or_the_probe_is_due() {
        let f = flight(3);
        assert!(!f.stuck(10));
        f.stuck_until_us.store(250_000, Relaxed);
        assert!(f.stuck(10) && f.stuck(249_999));
        assert!(!f.stuck(250_000), "time for one probe");
        f.stuck_until_us.store(900_000, Relaxed);
        f.shown(300_000);
        assert!(!f.stuck(300_001), "a shown drawable clears it");
    }

    #[test]
    fn dropped_frames_suspend_the_filters_and_a_rest_brings_them_back() {
        let mut g = Governor::new();
        let mut drops = 0;
        for _ in 0..600 {
            assert!(g.allow(drops, true), "no drops: filters run");
        }
        // Two drops in a window are tolerated; a third suspends.
        drops += 2;
        assert!(g.allow(drops, true));
        drops += 1;
        assert!(!g.allow(drops, true));
        for _ in 0..GOVERNOR_REST - 1 {
            assert!(!g.allow(drops, true), "resting");
        }
        assert!(g.allow(drops, true), "back after the rest");

        // Dropping again straight away rests twice as long.
        drops += 3;
        assert!(!g.allow(drops, true));
        for _ in 0..2 * GOVERNOR_REST - 1 {
            assert!(!g.allow(drops, true));
        }
        assert!(g.allow(drops, true));

        // Drops spread thinner than the window never add up.
        for _ in 0..20 {
            drops += 2;
            for _ in 0..GOVERNOR_WINDOW {
                assert!(g.allow(drops, true));
            }
        }

        // Off and on in the menu tries again at once, from the short rest.
        drops += 3;
        assert!(!g.allow(drops, true));
        assert!(g.allow(drops, false), "nothing asked: nothing to hold back");
        assert!(g.allow(drops, true));
        assert_eq!(g.rest, GOVERNOR_REST);
        // Drops while the filters are off are not held against them.
        drops += 50;
        assert!(g.allow(drops, false));
        assert!(g.allow(drops, true));
    }

    /// The real shader on the real GPU, drawing into a texture the test can read back.
    struct Rig {
        device: Retained<ProtocolObject<dyn MTLDevice>>,
        queue: Retained<ProtocolObject<dyn MTLCommandQueue>>,
        pipeline: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    }

    const FILTERS_OFF: Filters = Filters {
        sharpen: 0.0,
        deband: 0.0,
        grain: 0.0,
        seed: 0.0,
        cubic: 0.0,
    };
    const CUBIC: Filters = Filters {
        cubic: 1.0,
        ..FILTERS_OFF
    };

    impl Rig {
        /// `fragment` is an entry point of `source`, which also holds `rp_vertex`.
        fn new(source: &str, fragment: &str) -> Self {
            let device = MTLCreateSystemDefaultDevice().expect("a Metal device");
            let queue = device.newCommandQueue().expect("a command queue");
            let library = device
                .newLibraryWithSource_options_error(&NSString::from_str(source), None)
                .unwrap_or_else(|e| panic!("shader does not compile: {e}"));
            let function = |name: &str| library.newFunctionWithName(&NSString::from_str(name));
            let descriptor = MTLRenderPipelineDescriptor::new();
            descriptor.setVertexFunction(function("rp_vertex").as_deref());
            descriptor.setFragmentFunction(function(fragment).as_deref());
            // SAFETY: index 0 is always a valid colour attachment slot.
            unsafe { descriptor.colorAttachments().objectAtIndexedSubscript(0) }
                .setPixelFormat(MTLPixelFormat::BGRA8Unorm);
            let pipeline = device
                .newRenderPipelineStateWithDescriptor_error(&descriptor)
                .expect("a render pipeline");
            Self {
                device,
                queue,
                pipeline,
            }
        }

        fn texture(
            &self,
            format: MTLPixelFormat,
            (width, height): (usize, usize),
        ) -> Retained<ProtocolObject<dyn MTLTexture>> {
            // SAFETY: a 2D descriptor with a non-zero size.
            let descriptor = unsafe {
                MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
                    format, width, height, false,
                )
            };
            descriptor.setUsage(MTLTextureUsage::RenderTarget | MTLTextureUsage::ShaderRead);
            descriptor.setStorageMode(MTLStorageMode::Shared);
            self.device
                .newTextureWithDescriptor(&descriptor)
                .expect("a texture")
        }

        /// A plane of `channels` bytes per texel, filled from `texel(x, y)`.
        fn plane<const N: usize>(
            &self,
            format: MTLPixelFormat,
            size: (usize, usize),
            texel: impl Fn(usize, usize) -> [u8; N],
        ) -> Retained<ProtocolObject<dyn MTLTexture>> {
            let texture = self.texture(format, size);
            let bytes: Vec<u8> = (0..size.1)
                .flat_map(|y| (0..size.0).map(move |x| (x, y)))
                .flat_map(|(x, y)| texel(x, y))
                .collect();
            // SAFETY: `bytes` holds `size.1` rows of `size.0 * N` bytes, the region's size.
            unsafe {
                texture.replaceRegion_mipmapLevel_withBytes_bytesPerRow(
                    region(size),
                    0,
                    NonNull::from(&bytes[0]).cast(),
                    size.0 * N,
                );
            }
            texture
        }

        /// Draws the planes at `size`; returns BGRA rows and the GPU's time for the pass.
        fn draw(
            &self,
            luma: &ProtocolObject<dyn MTLTexture>,
            chroma: &ProtocolObject<dyn MTLTexture>,
            size: (usize, usize),
            filters: &Filters,
        ) -> (Vec<u8>, f64) {
            let target = self.texture(MTLPixelFormat::BGRA8Unorm, size);
            let pass = MTLRenderPassDescriptor::renderPassDescriptor();
            // SAFETY: index 0 is always a valid colour attachment slot.
            let attachment = unsafe { pass.colorAttachments().objectAtIndexedSubscript(0) };
            attachment.setTexture(Some(&target));
            attachment.setLoadAction(MTLLoadAction::Clear);
            attachment.setStoreAction(MTLStoreAction::Store);
            let commands = self.queue.commandBuffer().expect("a command buffer");
            let encoder = commands
                .renderCommandEncoderWithDescriptor(&pass)
                .expect("an encoder");
            encoder.setRenderPipelineState(&self.pipeline);
            let uniforms = YuvToRgb::new(8, ColorSpace::Sdr709, false);
            draw_planes(&encoder, &uniforms, filters, luma, chroma);
            encoder.endEncoding();
            commands.commit();
            commands.waitUntilCompleted();
            let mut out = vec![0u8; size.0 * size.1 * 4];
            // SAFETY: `out` holds `size.1` rows of `size.0 * 4` bytes, the region's size.
            unsafe {
                target.getBytes_bytesPerRow_fromRegion_mipmapLevel(
                    NonNull::from(&mut out[0]).cast(),
                    size.0 * 4,
                    region(size),
                    0,
                );
            }
            (out, commands.GPUEndTime() - commands.GPUStartTime())
        }
    }

    fn region((width, height): (usize, usize)) -> MTLRegion {
        MTLRegion {
            origin: MTLOrigin { x: 0, y: 0, z: 0 },
            size: MTLSize {
                width,
                height,
                depth: 1,
            },
        }
    }

    /// What the colour matrix makes of one limited-range BT.709 sample, as B, G, R bytes.
    fn bgr(y: u8, cb: u8, cr: u8) -> [f32; 3] {
        let m = YuvToRgb::new(8, ColorSpace::Sdr709, false);
        let v = [y, cb, cr].map(|c| f32::from(c) / 255.0);
        let rgb: [f32; 3] = std::array::from_fn(|i| {
            let sum = m.y[i] * (v[0] - m.offset[0])
                + m.cb[i] * (v[1] - m.offset[1])
                + m.cr[i] * (v[2] - m.offset[2]);
            sum.clamp(0.0, 1.0) * 255.0
        });
        [rgb[2], rgb[1], rgb[0]]
    }

    /// Mean of channel `c` down column `x`: averages the dither away.
    fn column(out: &[u8], (width, height): (usize, usize), x: usize, c: usize) -> f32 {
        let sum: u32 = (0..height)
            .map(|y| u32::from(out[(y * width + x) * 4 + c]))
            .sum();
        sum as f32 / height as f32
    }

    #[test]
    fn chroma_lands_on_the_even_luma_columns() {
        let rig = Rig::new(SHADER, "rp_fragment");
        let size = (64, 32);
        // Every chroma sample its own colour, so a half-pixel slip shows.
        let cb = |x: usize| (60 + (x * 37) % 140) as u8;
        let cr = |x: usize| (200 - (x * 53) % 130) as u8;
        let luma = rig.plane(MTLPixelFormat::R8Unorm, size, |_, _| [128]);
        let chroma = rig.plane(MTLPixelFormat::RG8Unorm, (32, 16), |x, _| [cb(x), cr(x)]);
        for filters in [FILTERS_OFF, CUBIC] {
            let (out, _) = rig.draw(&luma, &chroma, size, &filters);
            for i in 0..32 {
                let want = bgr(128, cb(i), cr(i));
                for (c, want) in want.into_iter().enumerate() {
                    let got = column(&out, size, 2 * i, c);
                    assert!(
                        (got - want).abs() <= 1.0,
                        "luma column {} channel {c}: {got} for {want} ({filters:?})",
                        2 * i
                    );
                }
            }
        }
    }

    #[test]
    fn cubic_chroma_draws_a_straight_ramp_straight() {
        let rig = Rig::new(SHADER, "rp_fragment");
        // Catmull-Rom reproduces a linear ramp exactly, wherever between texels it is read:
        // wrong weights, a nearest-texel answer or a slipped clamp would all bend it.
        let (source, shown) = ((64, 64), (192, 192));
        let luma = rig.plane(MTLPixelFormat::R8Unorm, source, |_, _| [128]);
        let chroma = rig.plane(MTLPixelFormat::RG8Unorm, (32, 32), |x, y| {
            [(60 + 3 * x) as u8, (200 - 3 * y) as u8]
        });
        let (out, _) = rig.draw(&luma, &chroma, shown, &CUBIC);
        // Three chroma texels in from each side, clear of the clamped border.
        for py in 18..174 {
            for px in 18..174 {
                // Where the shader reads the plane, in texel indices (centres at whole numbers).
                let cx = (px as f32 + 0.5) / 6.0 + 0.25 - 0.5;
                let cy = (py as f32 + 0.5) / 6.0 - 0.5;
                let m = YuvToRgb::new(8, ColorSpace::Sdr709, false);
                let v = [128.0, 60.0 + 3.0 * cx, 200.0 - 3.0 * cy].map(|c| c / 255.0);
                for c in 0..3 {
                    let i = 2 - c; // BGRA bytes against the matrix's RGB rows
                    let want = (m.y[i] * (v[0] - m.offset[0])
                        + m.cb[i] * (v[1] - m.offset[1])
                        + m.cr[i] * (v[2] - m.offset[2]))
                        .clamp(0.0, 1.0)
                        * 255.0;
                    let got = f32::from(out[(py * shown.0 + px) * 4 + c]);
                    assert!(
                        (got - want).abs() <= 1.5,
                        "pixel {px},{py} channel {c}: {got} for {want}"
                    );
                }
            }
        }
    }

    #[test]
    fn chroma_between_two_colours_never_rings_past_them() {
        let rig = Rig::new(SHADER, "rp_fragment");
        // A hard colour edge, enlarged three times: Catmull-Rom alone would overshoot it.
        let (source, shown) = ((64, 32), (192, 96));
        let luma = rig.plane(MTLPixelFormat::R8Unorm, source, |_, _| [128]);
        let chroma = rig.plane(MTLPixelFormat::RG8Unorm, (32, 16), |x, _| {
            if x < 16 { [90, 240] } else { [128, 128] }
        });
        let (out, _) = rig.draw(&luma, &chroma, shown, &CUBIC);
        let (red, grey) = (bgr(128, 90, 240), bgr(128, 128, 128));
        for x in 0..shown.0 {
            for c in 0..3 {
                let got = column(&out, shown, x, c);
                let (lo, hi) = (red[c].min(grey[c]), red[c].max(grey[c]));
                assert!(
                    got >= lo - 1.0 && got <= hi + 1.0,
                    "column {x} channel {c}: {got} outside {lo}..{hi}"
                );
            }
        }
    }

    #[test]
    fn deband_smooths_a_staircase_and_keeps_an_edge() {
        let rig = Rig::new(SHADER, "rp_fragment");
        let size = (512, 128);
        let grey = |_: usize, _: usize| [128u8, 128];
        let chroma = rig.plane(MTLPixelFormat::RG8Unorm, (256, 64), grey);
        let on = Filters::new(0.0, true, false, false, 3);

        // A ramp of one code every 64 texels, as a coarse encode leaves a sky.
        let stairs = |x: usize| 100 + (x / 64) as u8;
        let luma = rig.plane(MTLPixelFormat::R8Unorm, size, |x, _| [stairs(x)]);
        let ramp = |x: usize| bgr(100, 128, 128)[1] + (x as f32 - 31.5) / 64.0 * 255.0 / 219.0;
        let error = |out: &[u8]| {
            let sum: f32 = (64..448)
                .map(|x| (column(out, size, x, 1) - ramp(x)).powi(2))
                .sum();
            (sum / 384.0).sqrt()
        };
        let (plain, _) = rig.draw(&luma, &chroma, size, &FILTERS_OFF);
        let (smooth, _) = rig.draw(&luma, &chroma, size, &on);
        let (before, after) = (error(&plain), error(&smooth));
        assert!(
            after < before * 0.6,
            "distance from a true ramp: {before} plain, {after} debanded"
        );

        // A real edge is far over the threshold: nothing but dither may touch it.
        let luma = rig.plane(MTLPixelFormat::R8Unorm, size, |x, _| {
            [if x < 256 { 60 } else { 200 }]
        });
        let (plain, _) = rig.draw(&luma, &chroma, size, &FILTERS_OFF);
        let (edge, _) = rig.draw(&luma, &chroma, size, &on);
        for (i, (a, b)) in plain.iter().zip(&edge).enumerate() {
            assert!(a.abs_diff(*b) <= 1, "byte {i}: {a} became {b}");
        }
    }

    /// On a weak link the stream steps down to 720p and 540p (rp-core's ladder) and the picture
    /// is enlarged further: the filters must hold there too.
    #[test]
    fn filters_hold_on_a_small_picture_enlarged_four_times() {
        let rig = Rig::new(SHADER, "rp_fragment");
        let (source, shown) = ((240, 64), (960, 256));
        let on = Filters::new(0.0, true, true, false, 5);
        let ramp_chroma = rig.plane(MTLPixelFormat::RG8Unorm, (120, 32), |_, _| [128, 128]);

        // One code every 30 texels: on screen the bands are four times as wide.
        let luma = rig.plane(MTLPixelFormat::R8Unorm, source, |x, _| [100 + (x / 30) as u8]);
        let ramp = |x: usize| {
            bgr(100, 128, 128)[1] + (x as f32 / 4.0 - 14.5) / 30.0 * 255.0 / 219.0
        };
        let error = |out: &[u8]| {
            let sum: f32 = (120..840)
                .map(|x| (column(out, shown, x, 1) - ramp(x)).powi(2))
                .sum();
            (sum / 720.0).sqrt()
        };
        let (plain, _) = rig.draw(&luma, &ramp_chroma, shown, &FILTERS_OFF);
        let (smooth, _) = rig.draw(&luma, &ramp_chroma, shown, &on);
        let (before, after) = (error(&plain), error(&smooth));
        assert!(
            after < before * 0.6,
            "distance from a true ramp: {before} plain, {after} debanded"
        );

        // A hard luma edge: debanding may not bleed across it, beyond the dither.
        let luma = rig.plane(MTLPixelFormat::R8Unorm, source, |x, _| {
            [if x < 120 { 60 } else { 200 }]
        });
        let (plain, _) = rig.draw(&luma, &ramp_chroma, shown, &FILTERS_OFF);
        let (edge, _) = rig.draw(&luma, &ramp_chroma, shown, &on);
        for (i, (a, b)) in plain.iter().zip(&edge).enumerate() {
            assert!(a.abs_diff(*b) <= 1, "byte {i}: {a} became {b}");
        }

        // A hard colour edge: the chroma filter may not ring past the two colours.
        let luma = rig.plane(MTLPixelFormat::R8Unorm, source, |_, _| [128]);
        let chroma = rig.plane(MTLPixelFormat::RG8Unorm, (120, 32), |x, _| {
            if x < 60 { [90, 240] } else { [128, 128] }
        });
        let (out, _) = rig.draw(&luma, &chroma, shown, &on);
        let (left, right) = (bgr(128, 90, 240), bgr(128, 128, 128));
        for x in 0..shown.0 {
            for c in 0..3 {
                let got = column(&out, shown, x, c);
                let (lo, hi) = (left[c].min(right[c]), left[c].max(right[c]));
                assert!(
                    got >= lo - 1.5 && got <= hi + 1.5,
                    "column {x} channel {c}: {got} outside {lo}..{hi}"
                );
            }
        }
    }

    #[test]
    fn filters_off_changes_nothing_and_frames_get_their_own_noise() {
        // Against the shader as it was: with flat colour the siting shift moves nothing, so
        // every byte must match.
        let size = (256, 64);
        let source = format!("{SHADER}{PLAIN_FRAGMENT}");
        let (old, new) = (Rig::new(&source, "rp_plain"), Rig::new(SHADER, "rp_fragment"));
        let draw = |rig: &Rig, filters: &Filters| {
            let luma = rig.plane(MTLPixelFormat::R8Unorm, size, |x, y| {
                [((x * 7 + y * 13) % 200 + 20) as u8]
            });
            let chroma = rig.plane(MTLPixelFormat::RG8Unorm, (128, 32), |_, _| [110, 150]);
            rig.draw(&luma, &chroma, (512, 128), filters).0
        };
        assert!(draw(&old, &FILTERS_OFF) == draw(&new, &FILTERS_OFF), "off is the old picture");
        let frame = |tick| draw(&new, &Filters::new(0.0, true, false, false, tick));
        assert!(frame(1) != frame(2), "the noise moves between frames");

        assert_eq!(
            Filters::new(0.75, false, false, false, 9),
            Filters {
                sharpen: 0.75,
                seed: Filters::new(0.0, false, false, false, 9).seed,
                ..FILTERS_OFF
            }
        );
        assert_eq!(Filters::new(0.0, false, true, false, 0), CUBIC);
        let (sdr, hdr) = (
            Filters::new(0.0, true, false, false, 0),
            Filters::new(0.0, true, false, true, 0),
        );
        assert_eq!(sdr.deband, DEBAND);
        assert!(sdr.grain > hdr.grain && hdr.grain > 0.0, "one panel step");
        assert_ne!(
            Filters::new(0.0, true, false, false, 1).seed,
            Filters::new(0.0, true, false, false, 2).seed
        );
    }

    /// `rp_fragment` as it was before the filters and the chroma siting shift, to price them against.
    const PLAIN_FRAGMENT: &str = r#"
fragment float4 rp_plain(VertexOut in [[stage_in]],
                         texture2d<float> luma [[texture(0)]],
                         texture2d<float> chroma [[texture(1)]],
                         constant Uniforms &u [[buffer(0)]]) {
    constexpr sampler s(filter::linear, address::clamp_to_edge);
    float3 yuv = float3(luma.sample(s, in.uv).r, chroma.sample(s, in.uv).rg) - u.offset.xyz;
    float3 rgb = u.y.xyz * yuv.x + u.cb.xyz * yuv.y + u.cr.xyz * yuv.z;
    return float4(saturate(rgb), 1.0);
}
"#;

    /// Prints GPU time per frame for a 1080p picture at three shown sizes. Not a pass/fail
    /// test: `cargo test -p rp-media --release shader_cost -- --ignored --nocapture`.
    #[test]
    #[ignore = "a benchmark: run it by name on an idle machine"]
    fn shader_cost() {
        let source = format!("{SHADER}{PLAIN_FRAGMENT}");
        let rigs = [
            ("before", Rig::new(&source, "rp_plain"), FILTERS_OFF),
            ("default", Rig::new(SHADER, "rp_fragment"), FILTERS_OFF),
            ("cubic chroma", Rig::new(SHADER, "rp_fragment"), CUBIC),
            (
                "deband",
                Rig::new(SHADER, "rp_fragment"),
                Filters::new(0.0, true, false, false, 0),
            ),
            (
                "cubic chroma + deband",
                Rig::new(SHADER, "rp_fragment"),
                Filters::new(0.0, true, true, false, 0),
            ),
        ];
        for shown in [(1920, 1080), (3024, 1701), (3840, 2160)] {
            for (name, rig, filters) in &rigs {
                let noise = |x: usize, y: usize| ((x * 7 + y * 13) % 200 + 20) as u8;
                let luma = rig.plane(MTLPixelFormat::R8Unorm, (1920, 1080), |x, y| [noise(x, y)]);
                let chroma = rig.plane(MTLPixelFormat::RG8Unorm, (960, 540), |x, y| {
                    [noise(x, y), noise(y, x)]
                });
                let mut times: Vec<f64> = (0..130)
                    .map(|_| rig.draw(&luma, &chroma, shown, filters).1 * 1e3)
                    .skip(10)
                    .collect();
                times.sort_by(f64::total_cmp);
                println!(
                    "{}x{} {name}: median {:.2} ms, p95 {:.2} ms",
                    shown.0, shown.1, times[60], times[114]
                );
            }
        }
    }
}
