//! [`MfSink`]: the in-box Media Foundation decoder MFT, driven synchronously, on our D3D11
//! device.
//!
//! Sequence (Microsoft Learn, "Supporting Direct3D 11 Video Decoding in Media Foundation", and
//! the H.264 / H.265 decoder MFT pages): create the MFT, check `MF_SA_D3D11_AWARE`, set
//! `MF_LOW_LATENCY` (the same GUID as `CODECAPI_AVLowLatencyMode`), hand over the device manager
//! with `MFT_MESSAGE_SET_D3D_MANAGER`, ask for shader-readable output textures with
//! `MF_SA_D3D11_BINDFLAGS`, set the input type, pick the NV12 / P010 output type, then
//! `BEGIN_STREAMING` + `START_OF_STREAM`. Each access unit is one `ProcessInput`, followed by
//! `ProcessOutput` until the MFT reports `MF_E_TRANSFORM_NEED_MORE_INPUT`; in low-latency mode
//! the frame for an access unit comes out before the next one goes in.

use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use ::windows::Win32::Foundation::HWND;
use ::windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_DECODER, D3D11_BIND_SHADER_RESOURCE, ID3D11Texture2D,
};
use ::windows::Win32::Media::MediaFoundation::{
    CLSID_MSH264DecoderMFT, IMFActivate, IMFDXGIBuffer, IMFMediaBuffer, IMFMediaType, IMFSample,
    IMFTransform, MF_E_NO_MORE_TYPES, MF_E_NOTACCEPTING, MF_E_TRANSFORM_NEED_MORE_INPUT,
    MF_E_TRANSFORM_STREAM_CHANGE, MF_LOW_LATENCY, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE,
    MF_MT_MAJOR_TYPE, MF_MT_MINIMUM_DISPLAY_APERTURE, MF_MT_MPEG2_PROFILE, MF_MT_SUBTYPE,
    MF_MT_VIDEO_NOMINAL_RANGE, MF_SA_D3D11_AWARE, MF_SA_D3D11_BINDFLAGS,
    MF_SA_MINIMUM_OUTPUT_SAMPLE_COUNT, MFCreateAlignedMemoryBuffer, MFCreateMediaType,
    MFCreateMemoryBuffer, MFCreateSample, MFMediaType_Video, MFSampleExtension_CleanPoint,
    MFT_CATEGORY_VIDEO_DECODER, MFT_ENUM_FLAG_SORTANDFILTER, MFT_ENUM_FLAG_SYNCMFT,
    MFT_INPUT_STREAM_DOES_NOT_ADDREF, MFT_INPUT_STREAM_INFO, MFT_MESSAGE_COMMAND_FLUSH,
    MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_END_STREAMING,
    MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER,
    MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFT_REGISTER_TYPE_INFO, MFVideoArea, MFVideoFormat_H264,
    MFVideoFormat_HEVC, MFVideoFormat_NV12, MFVideoFormat_P010, MFVideoInterlace_Progressive,
    eAVEncH265VProfile_Main_420_10,
};
use ::windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
use ::windows::core::{GUID, Interface};

use super::gpu::{self, Gpu, os};
use super::present::{Frame, OutFormat, PresentOptions, Presenter};
use super::{DecoderCaps, full_range, pack_size};
use crate::annexb::ParamSets;
use crate::counters::SinkCounters;
use crate::decode::{Step, annexb_input_au, fourcc, step};
use crate::{Codec, Error, PixelFormat, Result, SinkStats, VideoFormat, VideoSink};

/// `MF_SA_MINIMUM_OUTPUT_SAMPLE_COUNT`: decoded frames we may hold at once (one in the mailbox,
/// one being drawn, one kept while hidden) plus one of slack. Microsoft Learn's attribute page
/// says to set it on `IMFTransform::GetAttributes`; the D3D11 decoding page says the output
/// stream attributes. It is a hint either way, so it goes on both.
const OUTSTANDING_OUTPUT_SAMPLES: u32 = 4;

/// State the present thread shares with the sink.
pub(super) struct Shared {
    pub epoch: Instant,
    pub counters: SinkCounters,
    pub need_idr: AtomicBool,
    /// Set by whoever finds the device removed (`GetDeviceRemovedReason` fails); the next
    /// `submit` rebuilds the device.
    pub device_lost: AtomicBool,
}

impl Shared {
    pub fn us(&self, t: Instant) -> u64 {
        t.saturating_duration_since(self.epoch).as_micros() as u64
    }
}

/// Identifies a decoder texture pool: bumped for every new MFT and every output type change,
/// so the presenter can drop views of textures that will not come back.
fn next_generation() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Relaxed)
}

/// What this machine can decode. Probed once per process (creates and drops one MFT per
/// codec); cheap afterwards.
pub fn decoder_caps() -> DecoderCaps {
    static CAPS: OnceLock<DecoderCaps> = OnceLock::new();
    *CAPS.get_or_init(|| {
        if gpu::init().is_err() {
            return DecoderCaps::default();
        }
        DecoderCaps {
            media_foundation: true,
            h264: create_mft(Codec::H264).is_ok(),
            hevc: create_mft(Codec::H265).is_ok(),
        }
    })
}

fn create_mft(codec: Codec) -> Result<IMFTransform> {
    if !codec.is_hevc() {
        // SAFETY: plain call; COM is initialised by `gpu::init`.
        return unsafe { CoCreateInstance(&CLSID_MSH264DecoderMFT, None, CLSCTX_INPROC_SERVER) }
            .map_err(os("CoCreateInstance(H.264 decoder)"));
    }
    // HEVC ships separately (HEVC Video Extensions), so it is found by enumeration. SYNCMFT
    // without HARDWARE: hardware MFTs are asynchronous; the software one uses DXVA once it has
    // our device manager.
    let input = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_HEVC,
    };
    let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count = 0u32;
    // SAFETY: valid out-pointers; the array is freed below after its entries are released.
    unsafe {
        ::windows::Win32::Media::MediaFoundation::MFTEnumEx(
            MFT_CATEGORY_VIDEO_DECODER,
            MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER,
            Some(&input),
            None,
            &mut list,
            &mut count,
        )
    }
    .map_err(os("MFTEnumEx(HEVC decoder)"))?;
    if list.is_null() {
        return Err(Error::Unsupported("no HEVC decoder installed"));
    }
    // SAFETY: MFTEnumEx returned `count` initialised entries at `list`, owned by us.
    let entries = unsafe { std::slice::from_raw_parts_mut(list, count as usize) };
    let first = entries.iter().flatten().next().cloned();
    for e in entries.iter_mut() {
        drop(e.take());
    }
    // SAFETY: the array came from CoTaskMemAlloc inside MFTEnumEx.
    unsafe { CoTaskMemFree(Some(list as *const c_void)) };
    let activate = first.ok_or(Error::Unsupported("no HEVC decoder installed"))?;
    // SAFETY: plain call on a live activation object.
    unsafe { activate.ActivateObject::<IMFTransform>() }.map_err(os("ActivateObject(HEVC decoder)"))
}

/// One decoder MFT configured for one stream format.
struct Session {
    mft: IMFTransform,
    /// The format the stream calls for; `out.pixel` is what the decoder actually gives.
    pixel: PixelFormat,
    generation: u64,
    out: OutFormat,
    /// `MFT_INPUT_STREAM_DOES_NOT_ADDREF`: the MFT lets go of each input sample before
    /// `ProcessInput` returns, so one sample can be reused for every access unit.
    reuse_input: bool,
    input: Option<(IMFSample, IMFMediaBuffer)>,
    min_input: u32,
    alignment: u32,
}

impl Session {
    fn new(gpu: &Gpu, format: &VideoFormat) -> Result<Self> {
        let mft = create_mft(format.codec)?;
        // SAFETY (whole block): plain COM calls on live interfaces with valid arguments.
        unsafe {
            let attrs = mft
                .GetAttributes()
                .map_err(os("IMFTransform::GetAttributes"))?;
            if attrs.GetUINT32(&MF_SA_D3D11_AWARE).unwrap_or(0) == 0 {
                return Err(Error::Unsupported(
                    "the video decoder cannot use Direct3D 11",
                ));
            }
            attrs
                .SetUINT32(&MF_LOW_LATENCY, 1)
                .map_err(os("SetUINT32(MF_LOW_LATENCY)"))?;
            let _ = attrs.SetUINT32(
                &MF_SA_MINIMUM_OUTPUT_SAMPLE_COUNT,
                OUTSTANDING_OUTPUT_SAMPLES,
            );
            mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, gpu.manager.as_raw() as usize)
                .map_err(os("MFT_MESSAGE_SET_D3D_MANAGER"))?;
            // Hints, not requirements: a decoder that ignores them still works (the presenter
            // copies into a shader-readable texture and counts `gpu_copies`).
            if let Ok(out_attrs) = mft.GetOutputStreamAttributes(0) {
                let _ = out_attrs.SetUINT32(
                    &MF_SA_D3D11_BINDFLAGS,
                    (D3D11_BIND_DECODER.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
                );
                let _ = out_attrs.SetUINT32(
                    &MF_SA_MINIMUM_OUTPUT_SAMPLE_COUNT,
                    OUTSTANDING_OUTPUT_SAMPLES,
                );
            }

            let input = MFCreateMediaType().map_err(os("MFCreateMediaType"))?;
            input
                .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
                .map_err(os("SetGUID"))?;
            let subtype = if format.codec.is_hevc() {
                MFVideoFormat_HEVC
            } else {
                MFVideoFormat_H264
            };
            input
                .SetGUID(&MF_MT_SUBTYPE, &subtype)
                .map_err(os("SetGUID"))?;
            input
                .SetUINT64(&MF_MT_FRAME_SIZE, pack_size(format.width, format.height))
                .map_err(os("SetUINT64(MF_MT_FRAME_SIZE)"))?;
            input
                .SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
                .map_err(os("SetUINT32(MF_MT_INTERLACE_MODE)"))?;
            if format.codec.is_hevc() && format.bit_depth > 8 {
                input
                    .SetUINT32(
                        &MF_MT_MPEG2_PROFILE,
                        eAVEncH265VProfile_Main_420_10.0 as u32,
                    )
                    .map_err(os("SetUINT32(MF_MT_MPEG2_PROFILE)"))?;
            }
            mft.SetInputType(0, &input, 0)
                .map_err(os("IMFTransform::SetInputType"))?;

            let pixel = format.pixel_format();
            let out = set_output_type(&mft, pixel, format)?;

            let info = mft
                .GetOutputStreamInfo(0)
                .map_err(os("GetOutputStreamInfo"))?;
            if info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 == 0 {
                return Err(Error::Unsupported(
                    "the video decoder does not allocate its frames",
                ));
            }
            let mut in_info = MFT_INPUT_STREAM_INFO::default();
            mft.GetInputStreamInfo(0, &mut in_info)
                .map_err(os("GetInputStreamInfo"))?;

            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)
                .map_err(os("MFT_MESSAGE_NOTIFY_BEGIN_STREAMING"))?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
                .map_err(os("MFT_MESSAGE_NOTIFY_START_OF_STREAM"))?;
            Ok(Self {
                mft,
                pixel,
                generation: next_generation(),
                out,
                reuse_input: in_info.dwFlags & MFT_INPUT_STREAM_DOES_NOT_ADDREF.0 as u32 != 0,
                input: None,
                min_input: in_info.cbSize,
                alignment: in_info.cbAlignment,
            })
        }
    }

    /// An input sample holding `data`. Reuses the session's sample when the MFT promised not
    /// to keep it; otherwise allocates (and counts) a fresh one, since reusing a sample the MFT
    /// still references would corrupt a frame it has not decoded yet.
    fn input_sample(&mut self, data: &[u8], counters: &SinkCounters) -> Result<IMFSample> {
        let len =
            u32::try_from(data.len()).map_err(|_| Error::Unsupported("access unit over 4 GiB"))?;
        // SAFETY (whole block): plain COM calls; the locked pointer is valid for `max` bytes
        // until `Unlock`, and `len <= max` is checked.
        unsafe {
            let cached = self
                .input
                .as_ref()
                .filter(|(_, b)| b.GetMaxLength().is_ok_and(|max| max >= len))
                .cloned();
            let (sample, buffer) = match cached {
                Some(pair) => pair,
                None => {
                    let cap = len.max(self.min_input).max(64 * 1024).next_power_of_two();
                    let buffer = if self.alignment > 1 {
                        MFCreateAlignedMemoryBuffer(cap, self.alignment - 1)
                    } else {
                        MFCreateMemoryBuffer(cap)
                    }
                    .map_err(os("MFCreateMemoryBuffer"))?;
                    let sample = MFCreateSample().map_err(os("MFCreateSample"))?;
                    sample
                        .AddBuffer(&buffer)
                        .map_err(os("IMFSample::AddBuffer"))?;
                    SinkCounters::add(&counters.input_buffers);
                    if self.reuse_input {
                        self.input = Some((sample.clone(), buffer.clone()));
                    }
                    (sample, buffer)
                }
            };
            let mut ptr = std::ptr::null_mut();
            let mut max = 0u32;
            buffer
                .Lock(&mut ptr, Some(&mut max), None)
                .map_err(os("IMFMediaBuffer::Lock"))?;
            if ptr.is_null() || max < len {
                let _ = buffer.Unlock();
                return Err(Error::Os {
                    call: "IMFMediaBuffer::Lock",
                    status: 0,
                });
            }
            std::ptr::copy_nonoverlapping(data.as_ptr(), ptr, data.len());
            buffer.Unlock().map_err(os("IMFMediaBuffer::Unlock"))?;
            buffer
                .SetCurrentLength(len)
                .map_err(os("SetCurrentLength"))?;
            Ok(sample)
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // SAFETY: plain calls; failures are irrelevant at teardown.
        unsafe {
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
        }
    }
}

/// Picks `pixel` among the MFT's output types, else the other of NV12 / P010 (a decoder may
/// only offer P010 once it has parsed a Main 10 SPS, which arrives with the first IDR and a
/// `STREAM_CHANGE`), and reads back what it describes.
///
/// # Safety
///
/// `mft` has its input type set.
unsafe fn set_output_type(
    mft: &IMFTransform,
    pixel: PixelFormat,
    format: &VideoFormat,
) -> Result<OutFormat> {
    let other = match pixel {
        PixelFormat::Nv12 => PixelFormat::P010,
        PixelFormat::P010 => PixelFormat::Nv12,
    };
    for p in [pixel, other] {
        // SAFETY: forwarded contract.
        if let Some(out) = unsafe { try_output_type(mft, p, format) }? {
            return Ok(out);
        }
    }
    Err(Error::Unsupported(
        "the video decoder offers neither NV12 nor P010 output",
    ))
}

/// # Safety
///
/// As for [`set_output_type`].
unsafe fn try_output_type(
    mft: &IMFTransform,
    pixel: PixelFormat,
    format: &VideoFormat,
) -> Result<Option<OutFormat>> {
    let want: GUID = match pixel {
        PixelFormat::Nv12 => MFVideoFormat_NV12,
        PixelFormat::P010 => MFVideoFormat_P010,
    };
    for i in 0.. {
        // SAFETY: plain calls on live interfaces.
        let t: IMFMediaType = match unsafe { mft.GetOutputAvailableType(0, i) } {
            Ok(t) => t,
            Err(e) if e.code() == MF_E_NO_MORE_TYPES => break,
            Err(e) => return Err(os("GetOutputAvailableType")(e)),
        };
        // SAFETY: as above.
        if unsafe { t.GetGUID(&MF_MT_SUBTYPE) }.is_ok_and(|g| g == want) {
            // SAFETY: as above.
            unsafe { mft.SetOutputType(0, &t, 0) }.map_err(os("IMFTransform::SetOutputType"))?;
            // SAFETY: as above.
            let current =
                unsafe { mft.GetOutputCurrentType(0) }.map_err(os("GetOutputCurrentType"))?;
            return Ok(Some(out_format(&current, pixel, format)));
        }
    }
    Ok(None)
}

fn out_format(t: &IMFMediaType, pixel: PixelFormat, format: &VideoFormat) -> OutFormat {
    let mut area = MFVideoArea::default();
    // SAFETY: `area` is plain data of exactly the blob's documented size.
    let aperture = unsafe {
        let bytes = std::slice::from_raw_parts_mut(
            (&mut area as *mut MFVideoArea).cast::<u8>(),
            std::mem::size_of::<MFVideoArea>(),
        );
        t.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, bytes, None)
    }
    .ok()
    .map(|()| {
        (
            area.OffsetX.value,
            area.OffsetY.value,
            area.Area.cx,
            area.Area.cy,
        )
    });
    // SAFETY: plain call.
    let nominal = unsafe { t.GetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE) }.ok();
    OutFormat {
        pixel,
        // What the texture holds, which is what the shader must decode: a decoder that hands a
        // 10-bit stream out as NV12 has already reduced it to 8 bits.
        bit_depth: match pixel {
            PixelFormat::Nv12 => 8,
            PixelFormat::P010 => 10,
        },
        color: format.color,
        full_range: full_range(nominal),
        aperture,
        sps_size: (format.width, format.height),
    }
}

/// Media Foundation decoder + (optionally) D3D11 presenter. See the [module docs](super).
pub struct MfSink {
    /// `None` only while device-lost recovery replaces it.
    gpu: Option<Gpu>,
    shared: Arc<Shared>,
    /// The window, as a raw handle value (an `HWND` is not `Send`).
    hwnd: Option<isize>,
    options: PresentOptions,
    presenter: Option<Presenter>,
    stream: Option<VideoFormat>,
    params: ParamSets,
    session: Option<Session>,
    waiting_idr: bool,
    scratch: Vec<u8>,
    input: Vec<u8>,
    presenting: bool,
    /// Newest frame decoded while not presenting, shown when presenting resumes.
    hidden: Option<Frame>,
}

// SAFETY: the sink is used from one thread at a time (`&mut self`). Its COM objects are free-
// threaded: the D3D11 device and DXGI device manager are, the immediate context is guarded by
// multithread protection (`Gpu::new`) and `ContextLock`, and Media Foundation's decoder MFTs are
// registered with the "Both" threading model and live in the multithreaded apartment that
// `gpu::init` keeps alive for the process.
unsafe impl Send for MfSink {}

impl MfSink {
    /// Decodes without presenting, on the default hardware adapter. Frames count as decoded and
    /// are released at once.
    pub fn headless() -> Result<Self> {
        Self::build(None, PresentOptions::default())
    }

    /// Decodes and presents into `hwnd`'s client area, on the adapter that drives the window's
    /// monitor.
    ///
    /// # Safety
    ///
    /// `hwnd` is a valid window that outlives the sink. The sink does not own it and does not
    /// pump its messages.
    pub unsafe fn with_hwnd(hwnd: HWND, options: PresentOptions) -> Result<Self> {
        Self::build(Some(hwnd.0 as isize), options)
    }

    fn build(hwnd: Option<isize>, options: PresentOptions) -> Result<Self> {
        gpu::init()?;
        let shared = Arc::new(Shared {
            epoch: Instant::now(),
            counters: SinkCounters::default(),
            need_idr: AtomicBool::new(false),
            device_lost: AtomicBool::new(false),
        });
        let (gpu, presenter) = Self::devices(hwnd, options, &shared)?;
        Ok(Self {
            gpu: Some(gpu),
            shared,
            hwnd,
            options,
            presenter,
            stream: None,
            params: ParamSets::default(),
            session: None,
            waiting_idr: true,
            scratch: Vec::new(),
            input: Vec::new(),
            presenting: true,
            hidden: None,
        })
    }

    fn devices(
        hwnd: Option<isize>,
        options: PresentOptions,
        shared: &Arc<Shared>,
    ) -> Result<(Gpu, Option<Presenter>)> {
        let Some(h) = hwnd else {
            return Ok((Gpu::new(None)?, None));
        };
        let hwnd = HWND(h as *mut c_void);
        let adapter = gpu::adapter_for_window(hwnd);
        let gpu = Gpu::new(adapter.as_ref())?;
        let presenter = Presenter::new(&gpu, hwnd, options, Arc::clone(shared))?;
        Ok((gpu, Some(presenter)))
    }

    /// The stream format from the last successful `configure`, updated by in-band changes.
    pub fn format(&self) -> Option<VideoFormat> {
        self.stream
    }

    /// Returns once every submitted frame has left the decoder. Decoding is synchronous, so it
    /// always has: this exists for parity with the Apple sink. Frames already handed to the
    /// present thread may still be on their way to the screen.
    pub fn flush(&mut self) {}

    /// The codecs and hints for this machine; see [`decoder_caps`].
    pub fn caps() -> DecoderCaps {
        decoder_caps()
    }

    fn gpu(&self) -> Result<&Gpu> {
        self.gpu
            .as_ref()
            .ok_or(Error::Unsupported("the Direct3D device is being rebuilt"))
    }

    /// Flags device loss after a failed call. A removed device surfaces as many different
    /// codes (hung, reset, removed, driver error, or an MF error), so ask the device.
    fn check_device(&self) {
        let removed = self
            .gpu
            .as_ref()
            // SAFETY: plain call.
            .is_some_and(|g| unsafe { g.device.GetDeviceRemovedReason() }.is_err());
        if removed {
            self.shared.device_lost.store(true, Relaxed);
        }
    }

    fn need_idr(&mut self) {
        self.waiting_idr = true;
        self.shared.need_idr.store(true, Relaxed);
    }

    /// Rebuilds device, presenter and decoder after the GPU was removed or reset (driver update,
    /// TDR, adapter unplugged). The window may now be on another adapter; the new device follows
    /// it.
    fn recover(&mut self) -> Result<()> {
        self.hidden = None;
        self.session = None;
        self.presenter = None; // joins the present thread and releases the swap chain first
        // The old device too: it holds the old swap chain's last references until released.
        self.gpu = None;
        let (gpu, presenter) = Self::devices(self.hwnd, self.options, &self.shared)?;
        self.gpu = Some(gpu);
        self.presenter = presenter;
        Ok(())
    }

    fn feed(&mut self, au: &[u8], arrival: Instant, entered: Instant) -> Result<bool> {
        let Some(mut format) = self.stream else {
            return Err(Error::NotConfigured);
        };
        let shared = Arc::clone(&self.shared);
        let counters = &shared.counters;
        if shared.device_lost.swap(false, Relaxed) {
            self.need_idr();
            if let Err(e) = self.recover() {
                shared.device_lost.store(true, Relaxed); // try again next time
                // This access unit is lost: count it so the submit timing stays per frame.
                SinkCounters::add(&counters.submitted);
                SinkCounters::add(&counters.decode_errors);
                return Err(e);
            }
        }
        let info = annexb_input_au(
            format.codec.is_hevc(),
            au,
            &mut self.params,
            &mut self.scratch,
            &mut self.input,
        );
        if info.params_changed {
            match VideoFormat::from_param_sets(format.codec, &self.params) {
                Ok(new) => {
                    // The MFT follows size changes in-band (`STREAM_CHANGE`); a bit-depth change
                    // needs a new input profile and output format, hence a new MFT.
                    if new.pixel_format() != format.pixel_format() {
                        self.session = None;
                    }
                    format = new;
                    self.stream = Some(new);
                }
                Err(e) => {
                    SinkCounters::add(&counters.submitted);
                    SinkCounters::add(&counters.decode_errors);
                    self.need_idr();
                    return Err(e);
                }
            }
            if !info.irap {
                self.need_idr();
            }
        }
        match step(self.waiting_idr, &info) {
            Step::Skip => return Ok(false),
            Step::DropWaitingIdr => {
                SinkCounters::add(&counters.submitted);
                SinkCounters::add(&counters.dropped_waiting_idr);
                return Ok(true);
            }
            Step::Decode => SinkCounters::add(&counters.submitted),
        }
        if self.session.is_none() {
            match self.gpu().and_then(|g| Session::new(g, &format)) {
                Ok(s) => {
                    SinkCounters::add(&counters.sessions);
                    self.session = Some(s);
                }
                Err(e) => {
                    SinkCounters::add(&counters.decode_errors);
                    self.check_device();
                    self.need_idr();
                    return Err(e);
                }
            }
        }
        self.waiting_idr = false;
        match self.decode(info.irap, arrival, entered) {
            Ok(()) => {
                if info.irap {
                    self.shared.need_idr.store(false, Relaxed);
                }
                Ok(true)
            }
            Err(e) => {
                SinkCounters::add(&counters.decode_errors);
                self.check_device();
                // The MFT's reference chain is unknown now: start over at the next IDR.
                self.session = None;
                self.need_idr();
                Err(e)
            }
        }
    }

    fn decode(&mut self, irap: bool, arrival: Instant, entered: Instant) -> Result<()> {
        let shared = Arc::clone(&self.shared);
        let Some(session) = self.session.as_mut() else {
            return Err(Error::NotConfigured);
        };
        let sample = session.input_sample(&self.input, &shared.counters)?;
        // SAFETY (whole block): plain COM calls on live interfaces.
        unsafe {
            // 100 ns units. Only used to pair outputs with inputs; low-latency mode does not
            // reorder.
            let _ = sample.SetSampleTime(shared.us(arrival) as i64 * 10);
            // The sample may be reused: always write the flag.
            let _ = sample.SetUINT32(&MFSampleExtension_CleanPoint, u32::from(irap));
            match session.mft.ProcessInput(0, &sample, 0) {
                Ok(()) => {}
                Err(e) if e.code() == MF_E_NOTACCEPTING => {
                    // Output is pending from an earlier input: take it, then retry once.
                    self.drain(arrival, entered)?;
                    let Some(session) = self.session.as_mut() else {
                        return Err(Error::NotConfigured);
                    };
                    session
                        .mft
                        .ProcessInput(0, &sample, 0)
                        .map_err(os("IMFTransform::ProcessInput"))?;
                }
                Err(e) => return Err(os("IMFTransform::ProcessInput")(e)),
            }
        }
        self.drain(arrival, entered)
    }

    /// Takes every frame the MFT has ready.
    fn drain(&mut self, arrival: Instant, entered: Instant) -> Result<()> {
        loop {
            let Some(session) = self.session.as_mut() else {
                return Err(Error::NotConfigured);
            };
            let mut out = [MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: ManuallyDrop::new(None),
                dwStatus: 0,
                pEvents: ManuallyDrop::new(None),
            }];
            let mut status = 0u32;
            // SAFETY: `out` is a valid one-element array; the MFT provides the sample.
            let result = unsafe { session.mft.ProcessOutput(0, &mut out, &mut status) };
            // SAFETY: each field is taken exactly once; the MFT handed us these references.
            let (sample, events) = unsafe {
                (
                    ManuallyDrop::take(&mut out[0].pSample),
                    ManuallyDrop::take(&mut out[0].pEvents),
                )
            };
            drop(events);
            match result {
                Ok(()) => {
                    if let Some(sample) = sample {
                        self.on_output(sample, arrival, entered)?;
                    }
                }
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(()),
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    // New size (in-band SPS change): pick the output type again.
                    let Some(format) = self.stream else {
                        return Err(Error::NotConfigured);
                    };
                    let pixel = session.pixel;
                    // SAFETY: the input type is set.
                    session.out = unsafe { set_output_type(&session.mft, pixel, &format) }?;
                    session.generation = next_generation();
                }
                Err(e) => return Err(os("IMFTransform::ProcessOutput")(e)),
            }
        }
    }

    fn on_output(&mut self, sample: IMFSample, arrival: Instant, entered: Instant) -> Result<()> {
        let now = Instant::now();
        let shared = &self.shared;
        let c = &shared.counters;
        SinkCounters::add(&c.decoded);
        SinkCounters::record(
            &c.last_decode_us,
            &c.decode_us_sum,
            (now - entered).as_micros() as u64,
        );
        let Some(session) = self.session.as_ref() else {
            return Err(Error::NotConfigured);
        };
        let (out, generation) = (session.out, session.generation);
        c.width.store(u64::from(out.sps_size.0), Relaxed);
        c.height.store(u64::from(out.sps_size.1), Relaxed);
        c.pixel_format.store(u64::from(fourcc(out.pixel)), Relaxed);

        // SAFETY (whole block): plain COM calls; `GetResource` returns an AddRef'd texture.
        let gpu_frame = unsafe {
            let buffer = sample.GetBufferByIndex(0).map_err(os("GetBufferByIndex"))?;
            match buffer.cast::<IMFDXGIBuffer>() {
                Ok(dxgi) => {
                    let mut raw = std::ptr::null_mut();
                    dxgi.GetResource(&ID3D11Texture2D::IID, &mut raw)
                        .map_err(os("IMFDXGIBuffer::GetResource"))?;
                    let texture = ID3D11Texture2D::from_raw(raw);
                    let slice = dxgi
                        .GetSubresourceIndex()
                        .map_err(os("GetSubresourceIndex"))?;
                    Some((texture, slice))
                }
                Err(_) => None,
            }
        };
        let Some((texture, slice)) = gpu_frame else {
            // The MFT fell back to software decode: the frame is in system memory. Counted, not
            // shown (uploading it would be a CPU copy per frame; see the design doc).
            SinkCounters::add(&c.software_decode_samples);
            return Ok(());
        };
        if !self.presenting {
            // Decoding goes on (the stream stays decodable); nothing is drawn.
            SinkCounters::add(&c.skipped_hidden);
        }
        let Some(presenter) = &self.presenter else {
            if self.presenting {
                SinkCounters::record(
                    &c.last_total_us,
                    &c.total_us_sum,
                    (now - arrival).as_micros() as u64,
                );
            }
            return Ok(());
        };
        let frame = Frame {
            _sample: sample,
            texture,
            slice,
            out,
            arrival_us: shared.us(arrival),
            decoded_us: shared.us(now),
            generation,
        };
        if !self.presenting {
            self.hidden = Some(frame);
            return Ok(());
        }
        if presenter.show(frame) {
            SinkCounters::add(&c.dropped_superseded);
        }
        Ok(())
    }
}

impl VideoSink for MfSink {
    fn configure(&mut self, codec: Codec, header: &[u8]) -> Result<VideoFormat> {
        gpu::init()?;
        let mut params = ParamSets::default();
        params.update_from_stream(codec.is_hevc(), header);
        let format = VideoFormat::from_param_sets(codec, &params)?;
        // A fresh MFT per stream (its input type carries the size and profile), built before
        // anything is replaced: a configure that fails leaves the current stream as it was.
        let session = match self.gpu().and_then(|g| Session::new(g, &format)) {
            Ok(s) => s,
            Err(e) => {
                self.check_device();
                return Err(e);
            }
        };
        SinkCounters::add(&self.shared.counters.sessions);
        self.hidden = None;
        self.session = Some(session);
        self.params = params;
        self.stream = Some(format);
        self.need_idr();
        Ok(format)
    }

    fn submit(
        &mut self,
        au: &[u8],
        _frame_index: u16,
        _is_idr: Option<bool>,
        arrival: Instant,
    ) -> Result<()> {
        gpu::init()?;
        let entered = Instant::now();
        let result = self.feed(au, arrival, entered);
        if !matches!(result, Ok(false) | Err(Error::NotConfigured)) {
            let c = &self.shared.counters;
            let took = entered.elapsed().as_micros() as u64;
            SinkCounters::record(&c.last_submit_us, &c.submit_us_sum, took);
            c.max_submit_us.fetch_max(took, Relaxed);
        }
        result.map(|_| ())
    }

    fn request_idr(&self) -> bool {
        self.shared.need_idr.load(Relaxed)
    }

    fn stats(&self) -> SinkStats {
        self.shared.counters.snapshot()
    }

    fn set_presenting(&mut self, on: bool) {
        self.presenting = on;
        if !on {
            return;
        }
        if let (Some(mut frame), Some(presenter)) = (self.hidden.take(), &self.presenter) {
            // Its timings restart now: the hidden stretch does not belong in the latency sums.
            let now = self.shared.us(Instant::now());
            frame.arrival_us = now;
            frame.decoded_us = now;
            if presenter.show(frame) {
                SinkCounters::add(&self.shared.counters.dropped_superseded);
            }
        }
    }
}

impl Drop for MfSink {
    fn drop(&mut self) {
        // Frames hold decoder textures: release them, and the present thread, before the MFT.
        self.hidden = None;
        self.presenter = None;
        self.session = None;
    }
}
