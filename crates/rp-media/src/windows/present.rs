//! D3D11 presenter: a flip-model swap chain on the window and a present thread fed by a
//! one-slot mailbox.
//!
//! Swap chain: `FLIP_DISCARD`, 2 buffers, `FRAME_LATENCY_WAITABLE_OBJECT` with
//! `SetMaximumFrameLatency(1)`, and `ALLOW_TEARING` where the system supports it (Microsoft
//! Learn: "Reduce latency with DXGI 1.3 swap chains", "Variable refresh rate displays"). The
//! present thread always waits on the waitable object before drawing, so `Present` never blocks
//! while it holds the device lock the decoder also needs; after the wait it takes the newest
//! frame again, so a frame that arrived during the wait wins.
//!
//! Drawing: one fullscreen triangle; the pixel shader reads the decoder's texture-array slice
//! through two SRVs (luma R8/R16, chroma R8G8/R16G16), crops to the display aperture and applies
//! [`YuvToRgb`]. SRVs are cached per (texture, slice): the decoder cycles through a fixed pool.

use std::collections::HashMap;
use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use ::windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, RECT, WAIT_OBJECT_0};
use ::windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use ::windows::Win32::Graphics::Direct3D::{
    D3D_SRV_DIMENSION_TEXTURE2DARRAY, D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST, ID3DBlob,
};
use ::windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_SHADER_RESOURCE, D3D11_BUFFER_DESC,
    D3D11_COMPARISON_NEVER, D3D11_FILTER_MIN_MAG_MIP_LINEAR, D3D11_SAMPLER_DESC,
    D3D11_SHADER_RESOURCE_VIEW_DESC, D3D11_SHADER_RESOURCE_VIEW_DESC_0, D3D11_TEX2D_ARRAY_SRV,
    D3D11_TEXTURE_ADDRESS_CLAMP, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_VIEWPORT,
    ID3D11Buffer, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11PixelShader,
    ID3D11RenderTargetView, ID3D11SamplerState, ID3D11ShaderResourceView, ID3D11Texture2D,
    ID3D11VertexShader,
};
use ::windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R8_UNORM,
    DXGI_FORMAT_R8G8_UNORM, DXGI_FORMAT_R16_UNORM, DXGI_FORMAT_R16G16_UNORM, DXGI_FORMAT_UNKNOWN,
    DXGI_SAMPLE_DESC,
};
use ::windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, DXGI_FEATURE_PRESENT_ALLOW_TEARING,
    DXGI_MWA_NO_ALT_ENTER, DXGI_PRESENT, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1,
    DXGI_SWAP_CHAIN_FLAG, DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING,
    DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT, DXGI_SWAP_EFFECT_FLIP_DISCARD,
    DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIDevice, IDXGIFactory2, IDXGIFactory5, IDXGISwapChain2,
};
use ::windows::Win32::Media::MediaFoundation::IMFSample;
use ::windows::Win32::System::Threading::WaitForSingleObjectEx;
use ::windows::Win32::UI::WindowsAndMessaging::GetClientRect;
use ::windows::core::{BOOL, Interface, PCSTR, s};

use super::decode::Shared;
use super::gpu::{ContextLock, Gpu, os};
use super::{Mailbox, PresentMode, crop_constants, letterbox, present_args, visible_rect};
use crate::color::YuvToRgb;
use crate::counters::SinkCounters;
use crate::{ColorSpace, Error, PixelFormat, Result};

/// How the presenter shows frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PresentOptions {
    pub mode: PresentMode,
}

/// What the presenter needs to know about a decoded picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct OutFormat {
    pub pixel: PixelFormat,
    pub bit_depth: u8,
    pub color: ColorSpace,
    pub full_range: bool,
    /// `MF_MT_MINIMUM_DISPLAY_APERTURE` (x, y, w, h), when the decoder reported one.
    pub aperture: Option<(i16, i16, i32, i32)>,
    /// Visible size from the SPS, the fallback for the aperture.
    pub sps_size: (u32, u32),
}

/// A decoded picture on its way to the screen.
pub(super) struct Frame {
    /// Keeps the decoder from reusing the texture while the frame is queued or drawn.
    pub _sample: IMFSample,
    pub texture: ID3D11Texture2D,
    pub slice: u32,
    pub out: OutFormat,
    pub arrival_us: u64,
    pub decoded_us: u64,
    /// Changes whenever the decoder may have replaced its texture pool (new MFT, new output
    /// type), so the presenter knows when its cached views have gone stale.
    pub generation: u64,
}

// SAFETY: the COM objects in a frame are free-threaded (D3D11 resources; MF samples are
// thread-safe objects), and nothing mutates them after the decoder hands them over.
unsafe impl Send for Frame {}

/// The present thread and its mailbox.
pub(super) struct Presenter {
    mailbox: Arc<Mailbox<Frame>>,
    thread: Option<JoinHandle<()>>,
}

impl Presenter {
    pub fn new(
        gpu: &Gpu,
        hwnd: HWND,
        options: PresentOptions,
        shared: Arc<Shared>,
    ) -> Result<Self> {
        let renderer = Renderer::new(gpu, hwnd, options)?;
        let mailbox = Arc::new(Mailbox::new());
        let mb = Arc::clone(&mailbox);
        let thread = std::thread::Builder::new()
            .name("rp-media present".into())
            .spawn(move || {
                let mut renderer = renderer;
                renderer.run(&mb, &shared);
            })
            .map_err(|_| Error::Unsupported("cannot start the present thread"))?;
        Ok(Self {
            mailbox,
            thread: Some(thread),
        })
    }

    /// Queues `frame` for display. True when it replaced a frame nobody saw.
    pub fn show(&self, frame: Frame) -> bool {
        self.mailbox.put(frame).is_some()
    }
}

impl Drop for Presenter {
    fn drop(&mut self) {
        drop(self.mailbox.close());
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

const SHADER: &str = r"
cbuffer Constants : register(b0) {
    float4 m_y; float4 m_cb; float4 m_cr; float4 m_off;
    float4 scale_offset; // xy scale, zw offset: quad [0,1] -> visible part of the texture
    float4 clamp_rect;   // xy min, zw max texture coordinate
};
Texture2DArray<float>  luma   : register(t0);
Texture2DArray<float2> chroma : register(t1);
SamplerState linear_clamp : register(s0);

struct V { float4 pos : SV_Position; float2 tc : TEXCOORD0; };

V vs(uint id : SV_VertexID) {
    // One triangle that covers the viewport.
    float2 t = float2((id << 1) & 2, id & 2);
    V v;
    v.pos = float4(t * float2(2, -2) + float2(-1, 1), 0, 1);
    v.tc = t;
    return v;
}

float4 ps(V v) : SV_Target {
    float2 tc = clamp(v.tc * scale_offset.xy + scale_offset.zw, clamp_rect.xy, clamp_rect.zw);
    float3 t = float3(luma.Sample(linear_clamp, float3(tc, 0)),
                      chroma.Sample(linear_clamp, float3(tc, 0))) - m_off.xyz;
    float3 rgb = m_y.xyz * t.x + m_cb.xyz * t.y + m_cr.xyz * t.z;
    return float4(saturate(rgb), 1);
}
";

/// Constant buffer layout, matching `Constants` above.
#[repr(C, align(16))]
#[derive(Clone, Copy, PartialEq)]
struct Constants {
    matrix: YuvToRgb,
    scale_offset: [f32; 4],
    clamp: [f32; 4],
}

fn compile(entry: PCSTR, target: PCSTR) -> Result<ID3DBlob> {
    let mut code = None;
    let mut errors = None;
    // SAFETY: the source pointer and length describe `SHADER`; out-pointers are valid.
    unsafe {
        D3DCompile(
            SHADER.as_ptr() as *const c_void,
            SHADER.len(),
            s!("rp-media yuv"),
            None,
            None,
            entry,
            target,
            0,
            0,
            &mut code,
            Some(&mut errors),
        )
    }
    .map_err(os("D3DCompile"))?;
    code.ok_or(Error::Unsupported("shader compiler returned no code"))
}

/// # Safety
///
/// `blob` is alive for the returned slice's lifetime.
unsafe fn bytes(blob: &ID3DBlob) -> &[u8] {
    // SAFETY: a blob's pointer is valid for its size while it lives.
    unsafe {
        std::slice::from_raw_parts(blob.GetBufferPointer() as *const u8, blob.GetBufferSize())
    }
}

fn e_fail() -> ::windows::core::Error {
    ::windows::core::Error::from_hresult(::windows::Win32::Foundation::E_FAIL)
}

/// Everything the present thread owns.
struct Renderer {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    multithread: ID3D11Multithread,
    hwnd: isize,
    /// Released explicitly in `drop`, after the views on its buffers and before `ClearState`.
    swap: ManuallyDrop<IDXGISwapChain2>,
    waitable: HANDLE,
    /// A frame-latency slot taken from the waitable and not yet spent on a `Present`. The
    /// waitable counts like a semaphore (one slot at latency 1): a slot taken and never
    /// presented would never come back.
    have_slot: bool,
    flags: DXGI_SWAP_CHAIN_FLAG,
    tearing: bool,
    mode: PresentMode,
    size: (u32, u32),
    target: Option<ID3D11RenderTargetView>,
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    sampler: ID3D11SamplerState,
    constants: ID3D11Buffer,
    last_constants: Option<Constants>,
    /// SRVs per (texture pointer, slice). The SRVs hold their texture, so a key cannot be reused
    /// by another texture while it is cached.
    views: HashMap<(usize, u32), [ID3D11ShaderResourceView; 2]>,
    /// Decoder texture generation the cached views belong to (see `Frame::generation`).
    views_generation: u64,
    /// Shader-readable copy target for decoders that ignore the bind-flag hint.
    copy: Option<(ID3D11Texture2D, D3D11_TEXTURE2D_DESC)>,
}

// SAFETY: built on the caller's thread and then used only on the present thread. The device,
// context (multithread protected, and only used under `ContextLock`), swap chain and views are
// free-threaded D3D11/DXGI objects; the waitable is a kernel handle.
unsafe impl Send for Renderer {}

/// Most SRV pairs kept before the cache is cleared (a decoder pool is far smaller).
const MAX_VIEWS: usize = 64;

impl Renderer {
    fn new(gpu: &Gpu, hwnd: HWND, options: PresentOptions) -> Result<Self> {
        let device = gpu.device.clone();
        // SAFETY (whole block): plain D3D11/DXGI calls with valid descriptors and out-pointers.
        unsafe {
            // The factory that owns the device's adapter; swap chains must come from it.
            let dxgi: IDXGIDevice = device.cast().map_err(os("IDXGIDevice"))?;
            let adapter = dxgi.GetAdapter().map_err(os("IDXGIDevice::GetAdapter"))?;
            let factory: IDXGIFactory2 = adapter
                .GetParent()
                .or_else(|_| CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)))
                .map_err(os("CreateDXGIFactory2"))?;
            let tearing = factory.cast::<IDXGIFactory5>().is_ok_and(|f5| {
                let mut allowed = BOOL(0);
                f5.CheckFeatureSupport(
                    DXGI_FEATURE_PRESENT_ALLOW_TEARING,
                    (&mut allowed as *mut BOOL).cast(),
                    std::mem::size_of::<BOOL>() as u32,
                )
                .is_ok()
                    && allowed.as_bool()
            });
            let mut flags = DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT.0;
            if tearing {
                flags |= DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING.0;
            }
            let flags = DXGI_SWAP_CHAIN_FLAG(flags);
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: 0, // from the window
                Height: 0,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                Stereo: BOOL(0),
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                AlphaMode: DXGI_ALPHA_MODE_IGNORE,
                Flags: flags.0 as u32,
            };
            let swap1 = factory
                .CreateSwapChainForHwnd(&device, hwnd, &desc, None, None)
                .map_err(os("CreateSwapChainForHwnd"))?;
            // Alt+Enter would switch to exclusive fullscreen behind our back.
            let _ = factory.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER);
            let swap: IDXGISwapChain2 = swap1.cast().map_err(os("IDXGISwapChain2"))?;
            swap.SetMaximumFrameLatency(1)
                .map_err(os("SetMaximumFrameLatency"))?;
            let waitable = swap.GetFrameLatencyWaitableObject();
            if waitable.is_invalid() {
                return Err(Error::Unsupported(
                    "swap chain has no frame-latency waitable",
                ));
            }

            let vs_code = compile(s!("vs"), s!("vs_5_0"))?;
            let ps_code = compile(s!("ps"), s!("ps_5_0"))?;
            let mut vs = None;
            device
                .CreateVertexShader(bytes(&vs_code), None, Some(&mut vs))
                .map_err(os("CreateVertexShader"))?;
            let mut ps = None;
            device
                .CreatePixelShader(bytes(&ps_code), None, Some(&mut ps))
                .map_err(os("CreatePixelShader"))?;
            let sampler_desc = D3D11_SAMPLER_DESC {
                Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
                AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                MipLODBias: 0.0,
                MaxAnisotropy: 1,
                ComparisonFunc: D3D11_COMPARISON_NEVER,
                BorderColor: [0.0; 4],
                MinLOD: 0.0,
                MaxLOD: f32::MAX,
            };
            let mut sampler = None;
            device
                .CreateSamplerState(&sampler_desc, Some(&mut sampler))
                .map_err(os("CreateSamplerState"))?;
            let cb_desc = D3D11_BUFFER_DESC {
                ByteWidth: std::mem::size_of::<Constants>() as u32,
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                ..Default::default()
            };
            let mut constants = None;
            device
                .CreateBuffer(&cb_desc, None, Some(&mut constants))
                .map_err(os("CreateBuffer"))?;
            let missing = || Error::Unsupported("Direct3D returned no object");
            Ok(Self {
                device,
                context: gpu.context.clone(),
                multithread: gpu.multithread.clone(),
                hwnd: hwnd.0 as isize,
                swap: ManuallyDrop::new(swap),
                waitable,
                have_slot: false,
                flags,
                tearing,
                mode: options.mode,
                size: (0, 0),
                target: None,
                vs: vs.ok_or_else(missing)?,
                ps: ps.ok_or_else(missing)?,
                sampler: sampler.ok_or_else(missing)?,
                constants: constants.ok_or_else(missing)?,
                last_constants: None,
                views: HashMap::new(),
                views_generation: 0,
                copy: None,
            })
        }
    }

    fn run(&mut self, mailbox: &Mailbox<Frame>, shared: &Shared) {
        while !mailbox.is_closed() {
            let Some(frame) = mailbox.take(Duration::from_millis(100)) else {
                continue;
            };
            if self.present(frame, mailbox, shared).is_err() {
                // Already counted. A removed device (TDR, driver update, unplug) can surface as
                // many different codes, so ask the device itself.
                // SAFETY: plain call.
                if unsafe { self.device.GetDeviceRemovedReason() }.is_err() {
                    shared.device_lost.store(true, Relaxed);
                    return; // the sink rebuilds device and presenter
                }
            }
        }
    }

    fn present(
        &mut self,
        mut frame: Frame,
        mailbox: &Mailbox<Frame>,
        shared: &Shared,
    ) -> ::windows::core::Result<()> {
        let c = &shared.counters;
        // Size first: nothing below may take a latency slot it then does not present.
        let mut rect = RECT::default();
        // SAFETY: `hwnd` is valid for the sink's life (`MfSink::with_hwnd` contract).
        if let Err(e) = unsafe { GetClientRect(HWND(self.hwnd as *mut c_void), &mut rect) } {
            SinkCounters::add(&c.dropped_no_drawable);
            return Err(e);
        }
        let size = (
            (rect.right - rect.left).max(0) as u32,
            (rect.bottom - rect.top).max(0) as u32,
        );
        if size.0 == 0 || size.1 == 0 {
            SinkCounters::add(&c.skipped_hidden); // minimised
            return Ok(());
        }

        // Wait until the swap chain can take a frame without blocking `Present`.
        if !self.have_slot {
            let wait_start = Instant::now();
            // SAFETY: the handle is the swap chain's waitable and lives as long as `self`.
            let waited = unsafe { WaitForSingleObjectEx(self.waitable, 500, false) };
            c.max_drawable_wait_us
                .fetch_max(wait_start.elapsed().as_micros() as u64, Relaxed);
            if waited != WAIT_OBJECT_0 {
                SinkCounters::add(&c.dropped_no_drawable);
                return Ok(());
            }
            self.have_slot = true;
        }
        // A newer frame may have come in while we waited: it wins.
        if let Some(newer) = mailbox.take(Duration::ZERO) {
            SinkCounters::add(&c.dropped_superseded);
            frame = newer;
        }

        let _lock = ContextLock::new(&self.multithread);
        if (size != self.size || self.target.is_none())
            && let Err(e) = self.resize(size)
        {
            SinkCounters::add(&c.dropped_no_drawable);
            return Err(e);
        }
        if let Err(e) = self.draw(&frame, c) {
            SinkCounters::add(&c.dropped_no_drawable);
            return Err(e);
        }
        let (sync, flags) = present_args(self.mode, self.tearing);
        // SAFETY: plain call; the back buffer was drawn above.
        let hr = unsafe { self.swap.Present(sync, DXGI_PRESENT(flags)) };
        if hr.is_ok() {
            // The slot is spent; the waitable signals again when this frame retires. After a
            // failed Present nothing was queued, so the slot is kept for the next frame.
            self.have_slot = false;
        } else {
            SinkCounters::add(&c.dropped_no_drawable);
            return hr.ok();
        }
        let now = shared.us(Instant::now());
        SinkCounters::add(&c.presented);
        SinkCounters::record(
            &c.last_present_us,
            &c.present_us_sum,
            now.saturating_sub(frame.decoded_us),
        );
        SinkCounters::record(
            &c.last_total_us,
            &c.total_us_sum,
            now.saturating_sub(frame.arrival_us),
        );
        Ok(())
    }

    /// Resizes the back buffers to the client area. Caller holds the context lock.
    fn resize(&mut self, size: (u32, u32)) -> ::windows::core::Result<()> {
        // Every reference to a back buffer must be gone before `ResizeBuffers`.
        self.target = None;
        // SAFETY (whole block): plain calls; `OMSetRenderTargets(None)` unbinds the old view.
        unsafe {
            self.context.OMSetRenderTargets(None, None);
            self.context.Flush();
            self.swap
                .ResizeBuffers(0, size.0, size.1, DXGI_FORMAT_UNKNOWN, self.flags)?;
            let back: ID3D11Texture2D = self.swap.GetBuffer(0)?;
            let mut rtv = None;
            self.device
                .CreateRenderTargetView(&back, None, Some(&mut rtv))?;
            self.target = rtv;
        }
        self.size = size;
        Ok(())
    }

    /// The (texture, slice) the shader reads: the decoder's own, or a copy when the decoder did
    /// not create its textures shader-readable.
    fn source(
        &mut self,
        frame: &Frame,
        c: &SinkCounters,
    ) -> ::windows::core::Result<(ID3D11Texture2D, u32)> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: plain call into a valid out-struct.
        unsafe { frame.texture.GetDesc(&mut desc) };
        if desc.BindFlags & D3D11_BIND_SHADER_RESOURCE.0 as u32 != 0 {
            return Ok((frame.texture.clone(), frame.slice));
        }
        let want = D3D11_TEXTURE2D_DESC {
            ArraySize: 1,
            MipLevels: 1,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            Usage: D3D11_USAGE_DEFAULT,
            CPUAccessFlags: 0,
            MiscFlags: 0,
            ..desc
        };
        let reuse = self.copy.as_ref().is_some_and(|(_, d)| {
            (d.Width, d.Height, d.Format) == (want.Width, want.Height, want.Format)
        });
        if !reuse {
            let mut tex = None;
            // SAFETY: valid descriptor and out-pointer.
            unsafe { self.device.CreateTexture2D(&want, None, Some(&mut tex)) }?;
            let tex = tex.ok_or_else(e_fail)?;
            self.copy = Some((tex, want));
        }
        let Some((dst, _)) = &self.copy else {
            return Err(::windows::core::Error::from_hresult(
                ::windows::Win32::Foundation::E_FAIL,
            ));
        };
        // SAFETY: same size and format; subresource `slice` exists in the decoder's array.
        unsafe {
            self.context
                .CopySubresourceRegion(dst, 0, 0, 0, 0, &frame.texture, frame.slice, None);
        }
        SinkCounters::add(&c.gpu_copies);
        Ok((dst.clone(), 0))
    }

    fn views(
        &mut self,
        texture: &ID3D11Texture2D,
        slice: u32,
        pixel: PixelFormat,
        generation: u64,
    ) -> ::windows::core::Result<[ID3D11ShaderResourceView; 2]> {
        if generation != self.views_generation {
            // A new decoder or a new output type: the old pool's textures are gone for good.
            // Cached views would keep them (a 4K P010 pool is hundreds of MB) alive.
            self.views.clear();
            self.views_generation = generation;
        }
        let key = (texture.as_raw() as usize, slice);
        if let Some(v) = self.views.get(&key) {
            return Ok(v.clone());
        }
        if self.views.len() >= MAX_VIEWS {
            self.views.clear();
        }
        let (luma, chroma): (DXGI_FORMAT, DXGI_FORMAT) = match pixel {
            PixelFormat::Nv12 => (DXGI_FORMAT_R8_UNORM, DXGI_FORMAT_R8G8_UNORM),
            PixelFormat::P010 => (DXGI_FORMAT_R16_UNORM, DXGI_FORMAT_R16G16_UNORM),
        };
        let view = |format: DXGI_FORMAT| -> ::windows::core::Result<ID3D11ShaderResourceView> {
            let desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
                Format: format,
                ViewDimension: D3D_SRV_DIMENSION_TEXTURE2DARRAY,
                Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2DArray: D3D11_TEX2D_ARRAY_SRV {
                        MostDetailedMip: 0,
                        MipLevels: 1,
                        FirstArraySlice: slice,
                        ArraySize: 1,
                    },
                },
            };
            let mut srv = None;
            // SAFETY: valid descriptor for a planar texture's plane format; valid out-pointer.
            unsafe {
                self.device
                    .CreateShaderResourceView(texture, Some(&desc), Some(&mut srv))
            }?;
            srv.ok_or_else(e_fail)
        };
        let pair = [view(luma)?, view(chroma)?];
        self.views.insert(key, pair.clone());
        Ok(pair)
    }

    /// Draws `frame` letterboxed into the back buffer. Caller holds the context lock.
    fn draw(&mut self, frame: &Frame, c: &SinkCounters) -> ::windows::core::Result<()> {
        let (texture, slice) = self.source(frame, c)?;
        let [y, uv] = self.views(&texture, slice, frame.out.pixel, frame.generation)?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: plain call into a valid out-struct.
        unsafe { texture.GetDesc(&mut desc) };
        let tex_size = (desc.Width, desc.Height);
        let visible = visible_rect(frame.out.aperture, frame.out.sps_size, tex_size);
        let (scale_offset, clamp) = crop_constants(visible, tex_size);
        let constants = Constants {
            matrix: YuvToRgb::new(frame.out.bit_depth, frame.out.color, frame.out.full_range),
            scale_offset,
            clamp,
        };
        let vp = letterbox((visible.w, visible.h), self.size);
        let viewport = D3D11_VIEWPORT {
            TopLeftX: vp.x,
            TopLeftY: vp.y,
            Width: vp.w,
            Height: vp.h,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        let ctx = &self.context;
        // SAFETY (whole block): plain immediate-context calls with live objects, under the
        // context lock the caller holds.
        unsafe {
            if self.last_constants != Some(constants) {
                ctx.UpdateSubresource(
                    &self.constants,
                    0,
                    None,
                    (&constants as *const Constants).cast(),
                    0,
                    0,
                );
                self.last_constants = Some(constants);
            }
            let Some(target) = &self.target else {
                return Err(e_fail()); // `present` resizes first, so this cannot happen
            };
            ctx.ClearRenderTargetView(target, &[0.0, 0.0, 0.0, 1.0]);
            ctx.OMSetRenderTargets(Some(&[Some(target.clone())]), None);
            ctx.RSSetViewports(Some(&[viewport]));
            ctx.IASetInputLayout(None);
            ctx.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            ctx.VSSetShader(&self.vs, None);
            ctx.PSSetShader(&self.ps, None);
            ctx.PSSetConstantBuffers(0, Some(&[Some(self.constants.clone())]));
            ctx.PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
            ctx.PSSetShaderResources(0, Some(&[Some(y), Some(uv)]));
            ctx.Draw(3, 0);
            // Unbind the decoder's texture so the decoder may write it again.
            ctx.PSSetShaderResources(0, Some(&[None, None]));
        }
        Ok(())
    }
}

impl Drop for Renderer {
    fn drop(&mut self) {
        // A flip-model swap chain is destroyed only once nothing references its buffers and the
        // context has let go of them ("Deferred Destruction Issues with Flip Presentation Swap
        // Chains", Microsoft Learn). Until then the HWND cannot take a new swap chain, which is
        // exactly what device-lost recovery needs to create.
        let _lock = ContextLock::new(&self.multithread);
        self.target = None;
        self.views.clear();
        self.copy = None;
        // SAFETY (whole block): the waitable is ours to close (GetFrameLatencyWaitableObject
        // docs); `swap` is dropped exactly once, here, and never used afterwards.
        unsafe {
            self.context.OMSetRenderTargets(None, None);
            let _ = CloseHandle(self.waitable);
            ManuallyDrop::drop(&mut self.swap);
            self.context.ClearState();
            self.context.Flush();
        }
    }
}
