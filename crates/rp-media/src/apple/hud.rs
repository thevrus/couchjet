//! Keeps what stands still in place in a generated frame.
//!
//! A game's HUD (text, a map frame, icons) does not move while the scene behind it does. An
//! interpolator tends to drag such elements along with the background: in the generated frame
//! the text is displaced or smeared, in the real frames it is not, and the alternation shows as
//! shimmer. Where the two real frames agree at the very same position, nothing moved there, and
//! the generated frame gets the mean of the two instead of what the interpolator made.
//!
//! A fuller test would weigh "nothing moved" against the interpolator's motion field. VideoToolbox
//! does not give its field out, so the test here is only the first half: a pixel unchanged between the two
//! frames, with at least two of its eight neighbours unchanged as well. The neighbours keep
//! moving texture, where a lone pixel now and then happens to keep its value, from counting.
//! And only where the nine pixels differ among themselves: a plain ground looks unchanged
//! while a small fast thing crosses it between the two frames, and putting the ground back
//! would take that thing out of the generated one. Over a ground with detail of its own this
//! still happens, and the plain inside of a HUD panel is left to the interpolator.
//!
//! Drawn straight into the generated frame's two planes with blending: the fragment's alpha is
//! how still the spot is.
//!
//! The draw is not waited for. Its command buffer ends by signalling a shared event, and the
//! presenter's command buffer for that frame waits for the event on the GPU before it samples
//! the frame (`FrameTimes::ready`), so the thread that makes frames gets on with the next one.

use std::collections::HashMap;
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use block2::RcBlock;

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_core_video::{
    CVImageBuffer, CVPixelBufferGetHeightOfPlane, CVPixelBufferGetIOSurface,
    CVPixelBufferGetWidthOfPlane,
};
use objc2_core_foundation::CFRetained;
use objc2_foundation::NSString;
use objc2_io_surface::IOSurfaceRef;
use objc2_metal::{
    MTLBlendFactor, MTLCommandBuffer, MTLCommandBufferStatus, MTLCommandEncoder, MTLCommandQueue,
    MTLCreateSystemDefaultDevice, MTLDevice, MTLLibrary, MTLLoadAction, MTLPixelFormat,
    MTLPrimitiveType, MTLRenderCommandEncoder, MTLRenderPassDescriptor,
    MTLRenderPipelineDescriptor, MTLRenderPipelineState, MTLSharedEvent, MTLStorageMode,
    MTLStoreAction, MTLTexture, MTLTextureDescriptor, MTLTextureUsage,
};


const SHADER: &str = r#"
#include <metal_stdlib>
using namespace metal;

// How far a pixel may differ between the two frames, in 8-bit levels, and still count as
// unchanged: allows for compression noise. Fades out over RANGE levels above that.
constant float LEVEL = 3.0;
constant float RANGE = 5.0;

struct VertexOut {
    float4 position [[position]];
};

vertex VertexOut hud_vertex(uint vid [[vertex_id]]) {
    float2 p = float2((vid << 1) & 2, vid & 2);
    VertexOut out;
    out.position = float4(p * 2.0 - 1.0, 0.0, 1.0);
    return out;
}

// 0: leave the generated pixel, 1: nothing moved here.
static float still(texture2d<float> a, texture2d<float> b, int2 at) {
    int2 last = int2(a.get_width(), a.get_height()) - 1;
    float centre = 0.0;
    float around = 0.0;
    float low = 255.0;
    float high = 0.0;
    for (int dy = -1; dy <= 1; dy++) {
        for (int dx = -1; dx <= 1; dx++) {
            uint2 p = uint2(clamp(at + int2(dx, dy), int2(0), last));
            float then = a.read(p).r * 255.0;
            float same = 1.0 - saturate((abs(then - b.read(p).r * 255.0) - LEVEL) / RANGE);
            if (dx == 0 && dy == 0) {
                centre = same;
            } else {
                around += same;
            }
            low = min(low, then);
            high = max(high, then);
        }
    }
    // Only where there is something to see. A plain ground is the same in both frames
    // whatever crosses it in between, and a generated frame is where a small fast thing
    // (a spark, a star in a pan) is at that moment.
    float drawn = saturate((high - low - LEVEL) / RANGE);
    return centre * saturate(around - 1.0) * drawn;
}

fragment float4 hud_luma(VertexOut in [[stage_in]],
                         texture2d<float> a [[texture(0)]],
                         texture2d<float> b [[texture(1)]]) {
    int2 at = int2(in.position.xy);
    float mean = 0.5 * (a.read(uint2(at)).r + b.read(uint2(at)).r);
    return float4(mean, 0.0, 0.0, still(a, b, at));
}

// One chroma sample covers four luma pixels: as still as they are on average.
fragment float4 hud_chroma(VertexOut in [[stage_in]],
                           texture2d<float> a [[texture(0)]],
                           texture2d<float> b [[texture(1)]],
                           texture2d<float> chroma_a [[texture(2)]],
                           texture2d<float> chroma_b [[texture(3)]]) {
    int2 at = int2(in.position.xy);
    int2 luma = at * 2;
    float weight = 0.25 * (still(a, b, luma) + still(a, b, luma + int2(1, 0))
                         + still(a, b, luma + int2(0, 1)) + still(a, b, luma + int2(1, 1)));
    float2 mean = 0.5 * (chroma_a.read(uint2(at)).rg + chroma_b.read(uint2(at)).rg);
    return float4(mean, 0.0, weight);
}
"#;

/// Pixel buffers whose textures are kept: the processor's ring of outputs and the decoder's
/// pool, which both come round again. Past this many the lot is dropped and made afresh.
const KEPT: usize = 32;

type Texture = Retained<ProtocolObject<dyn MTLTexture>>;
type Pipeline = Retained<ProtocolObject<dyn MTLRenderPipelineState>>;
/// The event a pass signals when the GPU has written the generated frame.
pub(super) type Done = Retained<ProtocolObject<dyn MTLSharedEvent>>;

pub(super) struct Hud {
    device: Retained<ProtocolObject<dyn MTLDevice>>,
    queue: Retained<ProtocolObject<dyn MTLCommandQueue>>,
    luma: Pipeline,
    chroma: Pipeline,
    /// Signalled by each pass with the next value up; `None` and every pass is waited for.
    done: Option<Done>,
    /// The value the last pass signals.
    value: u64,
    /// A pass failed on the GPU. Whether a failed command buffer still signals is not
    /// documented, so the event was pushed past every value and passes are waited for again.
    broken: Arc<AtomicBool>,
    /// The luma and CbCr textures of the pixel buffers seen, by the address of their
    /// IOSurface. A texture holds on to its surface, so an address stays that surface's.
    textures: HashMap<usize, (Texture, Texture)>,
}

impl Hud {
    /// `None` when switched off (`RP_MEDIA_FRAMEGEN_HUD=0`, [`crate::overrides`]) or when Metal refuses any part of it. With `done`,
    /// the presenter's event, a pass signals it instead of being waited for.
    pub(super) fn new(done: Option<Done>) -> Option<Self> {
        if crate::overrides::Overrides::read().framegen_hud_off {
            return None;
        }
        let device = MTLCreateSystemDefaultDevice()?;
        let queue = device.newCommandQueue()?;
        let library = device
            .newLibraryWithSource_options_error(&NSString::from_str(SHADER), None)
            .inspect_err(|e| eprintln!("rp-media: the still-picture shader does not compile: {e}"))
            .ok()?;
        let pipeline = |fragment: &str, format: MTLPixelFormat| {
            let function = |name: &str| library.newFunctionWithName(&NSString::from_str(name));
            let descriptor = MTLRenderPipelineDescriptor::new();
            descriptor.setVertexFunction(Some(&*function("hud_vertex")?));
            descriptor.setFragmentFunction(Some(&*function(fragment)?));
            // SAFETY: index 0 is always a valid colour attachment slot.
            let attachment = unsafe { descriptor.colorAttachments().objectAtIndexedSubscript(0) };
            attachment.setPixelFormat(format);
            attachment.setBlendingEnabled(true);
            attachment.setSourceRGBBlendFactor(MTLBlendFactor::SourceAlpha);
            attachment.setDestinationRGBBlendFactor(MTLBlendFactor::OneMinusSourceAlpha);
            device.newRenderPipelineStateWithDescriptor_error(&descriptor).ok()
        };
        let luma = pipeline("hud_luma", MTLPixelFormat::R8Unorm)?;
        let chroma = pipeline("hud_chroma", MTLPixelFormat::RG8Unorm)?;
        Some(Self {
            device,
            queue,
            luma,
            chroma,
            value: done.as_ref().map_or(0, |event| event.signaledValue()),
            done,
            broken: Arc::new(AtomicBool::new(false)),
            textures: HashMap::new(),
        })
    }

    /// Puts the mean of `earlier` and `now` into `made` wherever the two agree. All three are
    /// 8-bit NV12 of one size, IOSurface-backed. `None` when `made` was left as it was.
    /// Otherwise the value the event reaches once the GPU has written `made`, which whoever
    /// samples `made` must wait for; 0 when it is written already.
    pub(super) fn protect(
        &mut self,
        earlier: &CVImageBuffer,
        now: &CVImageBuffer,
        made: &CVImageBuffer,
    ) -> Option<u64> {
        let (a, b, target) = (self.planes(earlier)?, self.planes(now)?, self.planes(made)?);
        let commands = self.queue.commandBuffer()?;
        let drawn = self.draw(&commands, &self.luma, &target.0, &[&a.0, &b.0])
            && self.draw(&commands, &self.chroma, &target.1, &[&a.0, &b.0, &a.1, &b.1]);
        if !drawn {
            return None;
        }
        let Some(done) = self.done.as_ref().filter(|_| !self.broken.load(Relaxed)) else {
            commands.commit();
            commands.waitUntilCompleted();
            return (commands.status() == MTLCommandBufferStatus::Completed).then_some(0);
        };
        self.value += 1;
        let value = self.value;
        commands.encodeSignalEvent_value(ProtocolObject::from_ref(&**done), value);
        let (event, broken) = (done.clone(), Arc::clone(&self.broken));
        // The decoder may reuse a frame's memory as soon as its pixel buffer is released, and
        // nobody waits here any more: the three buffers live until the GPU is done with them.
        let keep_alive = (
            objc2_core_foundation::Type::retain(earlier),
            objc2_core_foundation::Type::retain(now),
            objc2_core_foundation::Type::retain(made),
        );
        let completed = RcBlock::new(move |commands: NonNull<ProtocolObject<dyn MTLCommandBuffer>>| {
            let _ = &keep_alive;
            // SAFETY: Metal passes the command buffer the handler was added to, alive for
            // the length of the call.
            let failed = unsafe { commands.as_ref() }.status() != MTLCommandBufferStatus::Completed;
            if failed {
                // Nothing may be left waiting for a signal that is not coming: a command
                // buffer that waits holds up its whole queue. On every failure, not only the
                // first: a pass committed before this one failed may have signalled since
                // and brought the value back down.
                broken.store(true, Relaxed);
                event.setSignaledValue(u64::MAX);
            }
        });
        // SAFETY: a valid block with the signature Metal expects; Metal copies it.
        unsafe { commands.addCompletedHandler(RcBlock::as_ptr(&completed)) };
        commands.commit();
        Some(value)
    }

    /// One pass over the whole of `target`, blended onto what it holds.
    fn draw(
        &self,
        commands: &ProtocolObject<dyn MTLCommandBuffer>,
        pipeline: &ProtocolObject<dyn MTLRenderPipelineState>,
        target: &ProtocolObject<dyn MTLTexture>,
        sources: &[&Texture],
    ) -> bool {
        let pass = MTLRenderPassDescriptor::renderPassDescriptor();
        // SAFETY: index 0 is always a valid colour attachment slot.
        let attachment = unsafe { pass.colorAttachments().objectAtIndexedSubscript(0) };
        attachment.setTexture(Some(target));
        attachment.setLoadAction(MTLLoadAction::Load);
        attachment.setStoreAction(MTLStoreAction::Store);
        let Some(encoder) = commands.renderCommandEncoderWithDescriptor(&pass) else {
            return false;
        };
        encoder.setRenderPipelineState(pipeline);
        for (index, texture) in sources.iter().enumerate() {
            // SAFETY: a live texture at an index the fragment function declares.
            unsafe { encoder.setFragmentTexture_atIndex(Some(&***texture), index) };
        }
        // SAFETY: three vertices, which the vertex function makes from their index alone.
        unsafe { encoder.drawPrimitives_vertexStart_vertexCount(MTLPrimitiveType::Triangle, 0, 3) };
        encoder.endEncoding();
        true
    }

    /// Drops the textures kept, and with them the hold on their pixel buffers' memory.
    pub(super) fn forget(&mut self) {
        self.textures.clear();
    }

    /// The luma and CbCr planes of an NV12 pixel buffer as textures on its IOSurface, made
    /// the first time the buffer is seen.
    fn planes(&mut self, image: &CVImageBuffer) -> Option<(Texture, Texture)> {
        let surface = CVPixelBufferGetIOSurface(Some(image))?;
        let key = CFRetained::as_ptr(&surface).as_ptr() as usize;
        if let Some(kept) = self.textures.get(&key) {
            return Some(kept.clone());
        }
        let made = (self.plane(image, &surface, 0)?, self.plane(image, &surface, 1)?);
        if self.textures.len() >= KEPT {
            self.textures.clear();
        }
        self.textures.insert(key, made.clone());
        Some(made)
    }

    /// Plane 0 (luma) or 1 (CbCr) of `image`, to read from or to draw into.
    fn plane(&self, image: &CVImageBuffer, surface: &IOSurfaceRef, plane: usize) -> Option<Texture> {
        let format = [MTLPixelFormat::R8Unorm, MTLPixelFormat::RG8Unorm][plane];
        // SAFETY: a 2D descriptor of the plane's own size.
        let descriptor = unsafe {
            MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
                format,
                CVPixelBufferGetWidthOfPlane(image, plane),
                CVPixelBufferGetHeightOfPlane(image, plane),
                false,
            )
        };
        descriptor.setUsage(MTLTextureUsage::ShaderRead | MTLTextureUsage::RenderTarget);
        descriptor.setStorageMode(MTLStorageMode::Shared);
        self.device
            .newTextureWithDescriptor_iosurface_plane(&descriptor, surface, plane)
    }
}

#[cfg(test)]
mod tests {
    use objc2_core_video::{
        CVImageBuffer, CVPixelBufferGetBaseAddressOfPlane, CVPixelBufferGetBytesPerRowOfPlane,
        CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags, CVPixelBufferUnlockBaseAddress,
    };

    use super::super::framegen::output_buffer;
    use super::Hud;

    const SIZE: (usize, usize) = (64, 32);

    /// Runs `each` over the bytes of every texel of `plane`: one for luma, two for CbCr.
    fn texels(image: &CVImageBuffer, plane: usize, mut each: impl FnMut(usize, usize, &mut [u8])) {
        let (width, height, bytes) = [(SIZE.0, SIZE.1, 1), (SIZE.0 / 2, SIZE.1 / 2, 2)][plane];
        // SAFETY: the buffer is locked around the access, and each row holds at least
        // `width * bytes` bytes at its stride.
        unsafe {
            assert_eq!(CVPixelBufferLockBaseAddress(image, CVPixelBufferLockFlags::empty()), 0);
            let base = CVPixelBufferGetBaseAddressOfPlane(image, plane).cast::<u8>();
            let stride = CVPixelBufferGetBytesPerRowOfPlane(image, plane);
            for y in 0..height {
                let row = std::slice::from_raw_parts_mut(base.add(y * stride), width * bytes);
                for (x, texel) in row.chunks_exact_mut(bytes).enumerate() {
                    each(x, y, texel);
                }
            }
            CVPixelBufferUnlockBaseAddress(image, CVPixelBufferLockFlags::empty());
        }
    }

    /// The left half stands still (a HUD), the right half moves: bars 8 wide, `shift` along.
    fn frame(shift: usize) -> objc2_core_foundation::CFRetained<CVImageBuffer> {
        let image = output_buffer(SIZE).expect("a pixel buffer");
        let moving = |x: usize| if (x + shift) % 16 < 8 { 40 } else { 220 };
        texels(&image, 0, |x, y, texel| {
            texel[0] = if x < 32 { 100 + (y as u8 % 2) * 80 } else { moving(x) };
        });
        texels(&image, 1, |x, _, texel| {
            let cb = if x < 16 { 90 } else { moving(x * 2) };
            texel.copy_from_slice(&[cb, 255 - cb]);
        });
        image
    }

    /// `cargo test -p rp-media --release hud -- --ignored --nocapture` prints what a 1080p
    /// pass costs the thread that asks for it: with the wait for the GPU, and with the event.
    #[test]
    #[ignore = "a timing, not a check"]
    fn times_a_1080p_pass() {
        let buffer = || output_buffer((1920, 1080)).expect("a pixel buffer");
        let (earlier, now, made) = (buffer(), buffer(), buffer());
        let runs = 200u32;
        for (name, done) in [("waited for", None), ("signalled", Some(event()))] {
            let mut hud = Hud::new(done.clone()).expect("Metal");
            let mut spent = std::time::Duration::ZERO;
            for _ in 0..runs {
                let started = std::time::Instant::now();
                assert!(hud.protect(&earlier, &now, &made).is_some());
                spent += started.elapsed();
                // As in a stream: the next pass is asked for some milliseconds later.
                std::thread::sleep(std::time::Duration::from_millis(4));
            }
            eprintln!("{:.2} ms a pass, {name}", spent.as_secs_f64() * 1e3 / f64::from(runs));
            if let Some(done) = done {
                reaches(&done, runs.into());
            }
        }
    }

    fn event() -> super::Done {
        objc2_metal::MTLCreateSystemDefaultDevice()
            .and_then(|device| objc2_metal::MTLDevice::newSharedEvent(&*device))
            .expect("a shared event")
    }

    /// Waits until `done` has reached `value`.
    fn reaches(done: &super::Done, value: u64) {
        let started = std::time::Instant::now();
        while objc2_metal::MTLSharedEvent::signaledValue(&**done) < value {
            assert!(started.elapsed().as_secs() < 5, "the event never reached {value}");
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    #[test]
    fn a_pass_that_is_not_waited_for_signals_the_event_once_the_frame_is_written() {
        let done = event();
        let mut hud = Hud::new(Some(done.clone())).expect("Metal");
        let (earlier, now) = (frame(0), frame(8));
        for value in 1..=3 {
            let made = output_buffer(SIZE).expect("a pixel buffer");
            texels(&made, 0, |_, _, texel| texel[0] = 7);
            assert_eq!(hud.protect(&earlier, &now, &made), Some(value));
            reaches(&done, value);
            texels(&made, 0, |x, y, texel| {
                if x < 31 {
                    assert_eq!(texel[0], 100 + (y as u8 % 2) * 80, "luma at {x},{y}");
                }
            });
        }
        assert_eq!(objc2_metal::MTLSharedEvent::signaledValue(&*done), 3);
    }

    #[test]
    fn a_small_thing_crossing_a_plain_ground_stays_in_the_generated_frame() {
        let mut hud = Hud::new(None).expect("Metal");
        let with_dot = |at: Option<usize>| {
            let image = output_buffer(SIZE).expect("a pixel buffer");
            texels(&image, 0, |x, y, texel| {
                let dot = at.is_some_and(|at| (at..at + 2).contains(&x) && (10..12).contains(&y));
                texel[0] = if dot { 230 } else { 50 };
            });
            texels(&image, 1, |_, _, texel| texel.copy_from_slice(&[128, 128]));
            image
        };
        let (earlier, now, made) = (with_dot(Some(8)), with_dot(Some(24)), with_dot(Some(16)));

        assert_eq!(hud.protect(&earlier, &now, &made), Some(0));

        texels(&made, 0, |x, y, texel| {
            if (16..18).contains(&x) && (10..12).contains(&y) {
                assert_eq!(texel[0], 230, "the dot at {x},{y}");
            }
        });
    }

    #[test]
    fn what_stands_still_is_taken_from_the_real_frames_and_the_rest_left_alone() {
        let mut hud = Hud::new(None).expect("Metal");
        let (earlier, now) = (frame(0), frame(8));
        // What an interpolator would never make: the same wrong value everywhere.
        let made = output_buffer(SIZE).expect("a pixel buffer");
        texels(&made, 0, |_, _, texel| texel[0] = 7);
        texels(&made, 1, |_, _, texel| texel.copy_from_slice(&[7, 7]));

        assert_eq!(hud.protect(&earlier, &now, &made), Some(0));

        texels(&made, 0, |x, y, texel| {
            let want = if x < 32 { 100 + (y as u8 % 2) * 80 } else { 7 };
            // The column next to the border has still and moving neighbours.
            if x != 31 {
                assert_eq!(texel[0], want, "luma at {x},{y}");
            }
        });
        texels(&made, 1, |x, y, texel| {
            let want = if x < 16 { [90, 165] } else { [7, 7] };
            if x != 15 {
                assert_eq!(texel, want, "chroma at {x},{y}");
            }
        });
    }
}
