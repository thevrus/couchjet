//! Engine bindings for the native apps (ADR-1), generated with UniFFI 0.33 from proc macros.
//!
//! Only commands and events cross this boundary. Video never does: the app passes its
//! `CAMetalLayer` once (as an address) and rp-core decodes and presents from then on (ADR-4).
//! Trigger effects arrive from rp-core as raw DualSense bytes and are decoded here into the
//! shape `GCDualSenseAdaptiveTrigger` takes. Microphone PCM from the app is Opus-encoded here
//! (rp-mic) so rp-core only handles 40-byte frames. Contract with rp-core: `docs/rp-core-api.md`.

uniffi::setup_scaffolding!();

mod crash;
mod discovery;
mod nat;
mod orientation;
mod pairing;
mod remote;

use rp_core as core;
use rp_proto::discovery::Console;
use rp_proto::feedback::{self, RawTrigger};
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

/// What the app asks for. Keys are the 16-byte values from registration.
#[derive(Clone, uniffi::Record)]
pub struct EngineConfig {
    pub host: String,
    pub regist_key: Vec<u8>,
    pub rp_key: Vec<u8>,
    /// 540 | 720 | 1080 | 1440 (PS5 only; falls back to 1080 if refused).
    pub height: u32,
    pub fps: u32,
    pub hdr: bool,
    pub microphone: bool,
    /// More bitrate at 1080p (50 Mbps asked over 15; a PS5 sends about half of what is asked).
    pub high_quality: bool,
    /// Asked bitrate in kbps, over the preset for the size and `high_quality`. `None`: the preset.
    /// Loss step-downs still happen and scale it down with the size.
    #[uniffi(default = None)]
    pub bitrate_kbps: Option<u32>,
}

/// What the app asks for when the console is reached over the internet, through PSN. No
/// address and no keys: PSN finds the console, and the console hands out keys for the session.
#[derive(Clone, uniffi::Record)]
pub struct EngineRemoteConfig {
    /// `PsnLinkedConsole::id`, from `psn_consoles`.
    pub console_id: String,
    /// 540 | 720 | 1080.
    pub height: u32,
    pub fps: u32,
    pub hdr: bool,
    pub microphone: bool,
    pub high_quality: bool,
    /// As in `EngineConfig`.
    #[uniffi(default = None)]
    pub bitrate_kbps: Option<u32>,
}

#[derive(Debug, Clone, Default, PartialEq, uniffi::Record)]
pub struct EngineStats {
    pub rtt_ms: f32,
    pub fps_net: f32,
    pub fps_presented: f32,
    /// Of `fps_presented`, the frames made between real ones (smoother motion).
    pub fps_generated: f32,
    pub mbps: f32,
    pub loss_pct: f32,
    /// Frames not shown since the session began: the sum of the three counts below.
    pub frames_dropped: u64,
    pub assembly_ms: f32,
    pub decode_ms: f32,
    pub glass_ms: f32,
    /// Smoother motion is held back: this computer makes the extra frames too slowly.
    pub framegen_behind: bool,
    /// Of `frames_dropped`: never fully arrived, FEC could not rebuild them, or held back
    /// because they predict from one that didn't. Last with defaults, so existing callers of
    /// the generated constructors keep compiling.
    #[uniffi(default = 0)]
    pub frames_lost_network: u64,
    /// Of `frames_dropped`: decoded, then replaced by a newer frame before the display took
    /// them (frames that arrived bunched).
    #[uniffi(default = 0)]
    pub frames_late: u64,
    /// Of `frames_dropped`: dropped on this device (buffers, decoder, display pacing).
    #[uniffi(default = 0)]
    pub frames_dropped_display: u64,
}

/// How this computer reaches the network, from the platform's path monitor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum EngineLink {
    Unknown,
    Wired,
    WiFi,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum EngineGrade {
    Great,
    Ok,
    Poor,
}

/// The one change that would help most; `advice` says it in words.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum EngineFix {
    /// Great, or good on a cable: nothing to do.
    None,
    WifiBusy,
    DroppingData,
    Uneven,
    SlowOnWifi,
    SlowNetwork,
    /// Good on Wi-Fi: a cable would make it steadier.
    UseCable,
    /// The stream goes through a VPN: turn it off.
    TurnOffVpn,
}

/// The connection verdict, measured once per stream start.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct EngineNetCheck {
    pub grade: EngineGrade,
    pub fix: EngineFix,
    /// One plain sentence for the person, shown as is ("Great: wired, 2 ms").
    pub advice: String,
    /// `None` when no round trip was measured.
    pub rtt_ms: Option<f32>,
    pub mtu: u32,
    pub loss_pct: f32,
    pub jitter_ms: f32,
}

/// `GCDualSenseAdaptiveTrigger` modes; every value is 0...1. Zone lists have 10 entries.
#[derive(Debug, Clone, PartialEq, uniffi::Enum)]
pub enum EngineTrigger {
    Off,
    Feedback { start: f32, strength: f32 },
    FeedbackZones { strengths: Vec<f32> },
    Weapon { start: f32, end: f32, strength: f32 },
    Vibration { start: f32, amplitude: f32, frequency: f32 },
    VibrationZones { amplitudes: Vec<f32>, frequency: f32 },
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum EngineFailure {
    Unreachable,
    CannotWake,
    Busy,
    RemotePlayOff,
    ConnectionLost,
    /// Over the internet: no PSN sign-in is kept, or Sony ended it. The person signs in again.
    SignInNeeded,
    /// Over the internet: PSN didn't answer, or answered something unexpected. `detail` names
    /// the step and what PSN said (an HTTP status, say), never an id, token or address.
    PsnUnavailable { detail: String },
    /// Over the internet: the console answered through PSN, but no direct connection to it
    /// could be made from this network.
    NoPath,
    Other { message: String },
}

#[derive(Debug, Clone, PartialEq, uniffi::Enum)]
pub enum EngineEvent {
    Waking,
    /// Over the internet, first: PSN is asked for a session with the console.
    AskingPsn,
    /// Over the internet, second: the console joined; a direct connection to it is being made.
    /// `Connecting` follows.
    FindingPath,
    /// Over the internet, third: the path the game will take. `same_network`: the console
    /// answered on its home-network address, so the game stays on this network.
    PathFound { same_network: bool },
    Connecting,
    /// `hdr`: the console streams HDR (H.265 HDR10).
    Streaming { width: u32, height: u32, hevc: bool, hdr: bool },
    Reconnecting,
    /// The console asks for its 4-digit login passcode: answer with `submit_passcode`, cancel
    /// with `stop`. `wrong`: the last one was refused. Ends with a failure 3 minutes after
    /// a request with no answer; each request (each wrong passcode) restarts the 3 minutes.
    PasscodeNeeded { wrong: bool },
    Stats { stats: EngineStats },
    /// The connection verdict, once per stream, about 6 s after its first frame. A reconnect
    /// or picture change measures again; the previous one is stale from `Reconnecting` on.
    NetCheck { check: EngineNetCheck },
    /// Motor levels 0...1: `low` is the large motor, `high` the small one.
    Rumble { low: f32, high: f32 },
    Triggers { left: EngineTrigger, right: EngineTrigger },
    /// Once a second: plain log lines (network, decoder, game audio) for the app's own log.
    Diagnostics { lines: Vec<String> },
    /// Always the last event.
    Ended { failure: Option<EngineFailure> },
}

/// Implemented by the app. Called from one engine thread; must return quickly.
#[uniffi::export(foreign)]
pub trait EngineEvents: Send + Sync {
    fn on_event(&self, event: EngineEvent);
}

/// The console's id stays out of logs.
impl std::fmt::Debug for EngineRemoteConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EngineRemoteConfig")
            .field("console_id", &"<redacted>")
            .field("height", &self.height)
            .field("fps", &self.fps)
            .field("hdr", &self.hdr)
            .field("microphone", &self.microphone)
            .field("high_quality", &self.high_quality)
            .field("bitrate_kbps", &self.bitrate_kbps)
            .finish()
    }
}

/// Keys stay out of logs.
impl std::fmt::Debug for EngineConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EngineConfig")
            .field("host", &self.host)
            .field("regist_key", &"<redacted>")
            .field("rp_key", &"<redacted>")
            .field("height", &self.height)
            .field("fps", &self.fps)
            .field("hdr", &self.hdr)
            .field("microphone", &self.microphone)
            .field("high_quality", &self.high_quality)
            .field("bitrate_kbps", &self.bitrate_kbps)
            .finish()
    }
}

/// Controller state from the app's pad (GameController). Sticks are -32768...32767 with +y
/// up, triggers 0...255, gyro in rad/s and accel in g, each `[x, y, z]` in the DualSense's own
/// frame (accel reads about `[0, 1, 0]` lying flat). `touches` lists the fingers down now.
#[derive(Debug, Clone, Default, uniffi::Record)]
pub struct EngineController {
    pub buttons: u32,
    pub left_x: i16,
    pub left_y: i16,
    pub right_x: i16,
    pub right_y: i16,
    pub l2: u8,
    pub r2: u8,
    pub gyro: Vec<f32>,
    pub accel: Vec<f32>,
    pub touches: Vec<EngineTouch>,
}

/// One finger on the touchpad: `x` and `y` are 0...1 from the top-left corner, `slot` says which
/// finger (0 or 1) so a moving finger keeps its identity.
#[derive(Debug, Clone, Copy, PartialEq, uniffi::Record)]
pub struct EngineTouch {
    pub slot: u8,
    pub x: f32,
    pub y: f32,
}

#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum FfiError {
    #[error("{message}")]
    InvalidConfig { message: String },
    #[error("{message}")]
    Refused { message: String },
}

/// The session of a stream, once there is one: at once on the LAN, after PSN and the hole punch
/// over the internet. Until then settings wait in `pending` and `stop` only raises its flag.
#[derive(Default)]
struct Slot {
    session: OnceLock<core::Session>,
    stop: AtomicBool,
    /// Settings made before the session exists, in order. Held while the session is put in
    /// place, so a setting goes to the queue or to the session, never past both.
    pending: Mutex<Vec<Setting>>,
}

type Setting = Box<dyn FnOnce(&core::Session) + Send>;

impl Slot {
    fn get(&self) -> Option<&core::Session> {
        self.session.get()
    }

    /// For calls that only make sense on a session that exists.
    fn running(&self) -> Result<&core::Session, FfiError> {
        self.get().ok_or_else(|| FfiError::Refused { message: "the session has not started yet".into() })
    }

    fn set(&self, session: core::Session) {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        let session = self.session.get_or_init(|| session);
        for setting in pending.drain(..) {
            setting(session);
        }
        drop(pending);
        // `stop` may have come while the session was being started.
        if self.stop.load(Ordering::SeqCst) {
            session.stop();
        }
    }

    /// Applies a setting now, or when the session starts.
    fn apply(&self, setting: impl FnOnce(&core::Session) + Send + 'static) {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        match self.get() {
            Some(session) => setting(session),
            None => pending.push(Box::new(setting)),
        }
    }

    fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(session) = self.get() {
            session.stop();
        }
    }
}

/// A running stream. Dropping it (Swift releasing the object) ends the session.
#[derive(uniffi::Object)]
pub struct EngineStream {
    /// Shared with the thread that reaches the console through PSN, which fills it.
    slot: Arc<Slot>,
    /// `None` when the microphone is off for this session.
    mic: Mutex<Option<rp_mic::MicEncoder>>,
    /// Touch ids and the fused pose: both live across `set_controller` calls.
    pad: Mutex<PadTrack>,
    /// The sink's newest picture; it outlives the sink, so it still answers after `Ended`.
    last_frame: Option<Arc<dyn rp_media::LastFrame>>,
}

#[uniffi::export]
impl EngineStream {
    /// Starts connecting and returns at once; progress arrives through `events`.
    /// `video_layer` is the address of the window's `CAMetalLayer` (0: decode without showing); the
    /// app keeps the layer alive for the stream's lifetime. On Android it is an `ANativeWindow`
    /// from `NativeWindow.fromSurface`, whose reference `start` takes over once it runs, also when it
    /// fails.
    #[uniffi::constructor]
    pub fn start(config: EngineConfig, events: Arc<dyn EngineEvents>, video_layer: u64) -> Result<Arc<Self>, FfiError> {
        // First, so that on Android the window reference is always taken over, even when a
        // later step fails.
        let video = video_sink(video_layer, config.fps)?;
        let cfg = core_config(&config)?;
        let mic = mic_encoder(config.microphone)?;
        let last_frame = video.last_frame();
        let slot = Arc::new(Slot::default());
        slot.set(core::Session::start_with(cfg, Arc::new(Bridge(events.clone())), video, tuning(events)));
        Ok(Arc::new(Self { slot, mic: Mutex::new(mic), pad: Mutex::default(), last_frame }))
    }

    /// As `start`, for a console reached over the internet through PSN (experimental: see
    /// `rp_core::Session::start_remote`). Returns at once; a thread asks PSN for a session with
    /// the console (`AskingPsn`), makes a direct connection to it (`FindingPath`), then starts
    /// the session (`Connecting` and on, as on the LAN). One attempt: a session that fails or
    /// drops ends, with no `Reconnecting`; `change_picture` is refused.
    ///
    /// `stop` works throughout: before the session exists it ends the attempt, and `Ended`
    /// (no failure) follows within a second, or once PSN has answered a request that was on
    /// its way. The PSN session is always left; `psn_wait_left` waits for that at quit.
    #[uniffi::constructor]
    pub fn start_remote(
        config: EngineRemoteConfig,
        events: Arc<dyn EngineEvents>,
        video_layer: u64,
    ) -> Result<Arc<Self>, FfiError> {
        let video = video_sink(video_layer, config.fps)?;
        let picture = Picture {
            height: config.height,
            fps: config.fps,
            hdr: config.hdr,
            microphone: config.microphone,
            high_quality: config.high_quality,
            bitrate_kbps: config.bitrate_kbps,
        };
        // The address comes from the hole punch; this one only checks the rest.
        picture.config(IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED), [0; 16], [0; 16])?;
        let mic = mic_encoder(config.microphone)?;
        let last_frame = video.last_frame();
        let slot = Arc::new(Slot::default());
        let filled = slot.clone();
        std::thread::Builder::new()
            .name("rp-psn-link".into())
            .spawn(move || {
                events.on_event(EngineEvent::AskingPsn);
                let finding = events.clone();
                let found = events.clone();
                let path_found = move |same_network| found.on_event(EngineEvent::PathFound { same_network });
                match remote::link(&config.console_id, &filled.stop, &|| finding.on_event(EngineEvent::FindingPath), &path_found) {
                    // The keys are the console's to hand out in the session.
                    Ok(link) if !filled.stop.load(Ordering::SeqCst) => match picture.config(IpAddr::V4(*link.peer.ip()), [0; 16], [0; 16]) {
                        Ok(cfg) => {
                            filled.set(core::Session::start_remote(cfg, link, Arc::new(Bridge(events.clone())), video, tuning(events)));
                        }
                        // Checked before the thread started, so not expected; `Ended` is owed all the same.
                        Err(e) => events.on_event(EngineEvent::Ended { failure: Some(EngineFailure::Other { message: e.to_string() }) }),
                    },
                    // Stopped: dropping the link leaves the PSN session.
                    Ok(_) | Err(None) => events.on_event(EngineEvent::Ended { failure: None }),
                    Err(failure) => events.on_event(EngineEvent::Ended { failure }),
                }
            })
            .map_err(|e| FfiError::Refused { message: format!("spawn: {e}") })?;
        Ok(Arc::new(Self { slot, mic: Mutex::new(mic), pad: Mutex::default(), last_frame }))
    }

    /// 48 kHz mono float samples, any count. Ignored when the mic is off for this session.
    pub fn push_mic_pcm(&self, samples: Vec<f32>) {
        let Ok(mut mic) = self.mic.lock() else { return };
        if let (Some(enc), Some(session)) = (mic.as_mut(), self.slot.get()) {
            // A failed block is dropped inside the encoder; nothing useful to report per frame.
            let _ = enc.push(&samples, |frame| session.push_mic_frame(frame));
        }
    }

    pub fn set_mic_muted(&self, muted: bool) {
        if muted && let Ok(mut mic) = self.mic.lock() && let Some(enc) = mic.as_mut() {
            let _ = enc.reset();
        }
        self.slot.apply(move |s| s.set_mic_muted(muted));
    }

    /// Game sound on this computer. Never blocks.
    pub fn set_audio_muted(&self, muted: bool) {
        self.slot.apply(move |s| s.set_audio_muted(muted));
    }

    /// Game sound volume, linear 0.0..=1.0 (clamped; NaN is silent). Never blocks.
    pub fn set_audio_volume(&self, volume: f32) {
        self.slot.apply(move |s| s.set_audio_volume(volume));
    }

    /// Vibration on the DualSense's own actuators when it is plugged in by USB; on by default.
    /// Off, vibration arrives as `Rumble` events like on any other pad. Never blocks.
    pub fn set_haptics_enabled(&self, enabled: bool) {
        self.slot.apply(move |s| s.set_haptics_enabled(enabled));
    }

    /// Strength of the DualSense actuator haptics, 0.0..=1.0 (full by default). Never blocks.
    pub fn set_haptics_gain(&self, gain: f32) {
        self.slot.apply(move |s| s.set_haptics_gain(gain));
    }

    /// The window is hidden (false) or shown again (true). Hidden: decode continues, drawing
    /// stops; the picture is current again on the next frame.
    pub fn set_video_visible(&self, visible: bool) {
        self.slot.apply(move |s| s.set_video_visible(visible));
    }

    /// Only changes the verdict's advice text. Never blocks.
    pub fn set_link(&self, link: EngineLink) {
        let link = match link {
            EngineLink::Unknown => core::Link::Unknown,
            EngineLink::Wired => core::Link::Wired,
            EngineLink::WiFi => core::Link::WiFi,
        };
        self.slot.apply(move |s| s.set_link(link));
    }

    pub fn set_controller(&self, input: EngineController) {
        // No session yet (PSN is still finding the console): nothing takes input.
        let Some(session) = self.slot.get() else { return };
        let mut state = core_controller(&input);
        let mut pad = self.pad.lock().unwrap_or_else(|e| e.into_inner());
        pad.touchpad.apply(&input.touches, session.console(), &mut state);
        // Without motion from the app the pose stays idle, like gyro and accel.
        if input.gyro.len() == 3 && input.accel.len() == 3 {
            let now_us = pad.started.elapsed().as_micros() as u64;
            state.orient = pad.orientation.update(state.gyro, state.accel, now_us);
        } else {
            // Motion stopped (focus lost, input released): the next sample starts a fresh pose.
            pad.orientation = Default::default();
        }
        drop(pad);
        session.set_controller(&state);
    }

    /// Restarts the stream at a new size, quality or HDR inside this session: `Reconnecting`,
    /// then (after the console's refusal window, 10-14 s) `Streaming` at what the console gave.
    /// Audio, mic and events carry on; a passcode request is asked. `Refused` once the session
    /// has ended or for a height other than 540/720/1080/1440/2160. Never blocks.
    pub fn change_picture(&self, height: u32, high_quality: bool, hdr: bool) -> Result<(), FfiError> {
        self.slot
            .running()?
            .change_picture(core::Picture { height, high_quality, hdr })
            .map_err(|e| FfiError::Refused { message: failure_message(&e) })
    }

    /// Puts the console in rest mode; `Ended` follows on success.
    pub fn rest(&self) -> Result<(), FfiError> {
        self.slot.running()?.rest().map_err(|e| FfiError::Refused { message: failure_message(&e) })
    }

    /// Answers `PasscodeNeeded`: exactly 4 digits 0-9. `Refused` when the console is not
    /// asking or the input is not 4 digits; the message never contains the input. Never blocks.
    pub fn submit_passcode(&self, passcode: String) -> Result<(), FfiError> {
        self.slot.running()?.submit_passcode(&passcode).map_err(|e| FfiError::Refused { message: failure_message(&e) })
    }

    /// The newest decoded picture as an SDR sRGB JPEG (longest side at most 1920 px, HDR
    /// tone-mapped), or `None` before the first frame. Also answers after `Ended`: the picture
    /// is kept until this object is released. Reads and encodes on the calling thread (tens of
    /// milliseconds): never call it on the main thread.
    pub fn last_frame_jpeg(&self) -> Option<Vec<u8>> {
        self.last_frame.as_ref()?.jpeg()
    }

    /// Idempotent; `Ended` follows. Also cancels a pending passcode request.
    pub fn stop(&self) {
        self.slot.stop();
    }
}

impl Drop for EngineStream {
    /// The thread reaching the console through PSN shares the slot, so releasing the object
    /// must say stop itself.
    fn drop(&mut self) {
        self.slot.stop();
    }
}

fn mic_encoder(on: bool) -> Result<Option<rp_mic::MicEncoder>, FfiError> {
    if !on {
        return Ok(None);
    }
    rp_mic::MicEncoder::new(false).map(Some).map_err(|e| FfiError::InvalidConfig { message: format!("microphone encoder: {e}") })
}

/// The 1 Hz report goes to the app as log lines.
fn tuning(events: Arc<dyn EngineEvents>) -> core::Tuning {
    core::Tuning {
        report: Some(Box::new(move |r: &core::Report| {
            events.on_event(EngineEvent::Diagnostics { lines: diagnostics(r) });
        })),
        ..core::Tuning::default()
    }
}

/// Presents into the `CAMetalLayer` at `layer`, or decodes without showing when it is 0.
#[cfg(target_vendor = "apple")]
fn video_sink(layer: u64, _fps: u32) -> Result<Box<dyn core::VideoSink + Send>, FfiError> {
    use rp_media::apple::VtMetalSink;
    if layer == 0 {
        return Ok(Box::new(VtMetalSink::headless()));
    }
    // SAFETY: the app passes the address of a live CAMetalLayer and keeps it alive for this
    // call (`start` documents it); the sink retains its own reference.
    unsafe { VtMetalSink::with_layer(layer as usize as *mut std::ffi::c_void) }
        .map(|s| Box::new(s) as Box<dyn core::VideoSink + Send>)
        .map_err(|e| FfiError::InvalidConfig { message: format!("video layer: {e}") })
}

/// Picture in Picture on iPad: from now on every stream also hands its frames to the
/// `AVSampleBufferVideoRenderer` at `renderer` (an `AVSampleBufferDisplayLayer`'s
/// `sampleBufferRenderer`, read on the main thread), which the system keeps drawing while the app
/// is in the background; 0 stops that. Process-wide, outside `EngineStream`: it outlives one
/// stream's restarts (a Picture switch) and the app shows one stream at a time. Does nothing off
/// Apple.
#[uniffi::export]
pub fn set_picture_in_picture_renderer(renderer: u64) {
    // SAFETY: the app passes 0 or the address of a live AVSampleBufferVideoRenderer for this
    // call; rp-media takes its own reference.
    #[cfg(target_vendor = "apple")]
    unsafe {
        rp_media::apple::pip::set_renderer(renderer as usize as *mut std::ffi::c_void)
    }
    #[cfg(not(target_vendor = "apple"))]
    let _ = renderer;
}

/// Presents into the `ANativeWindow` at `layer` (from `NativeWindow.fromSurface`; the sink takes
/// over that reference), or decodes without showing when it is 0. `fps` is the stream's rate,
/// which the display is asked to match.
#[cfg(target_os = "android")]
fn video_sink(layer: u64, fps: u32) -> Result<Box<dyn core::VideoSink + Send>, FfiError> {
    use rp_media::android::McSink;
    if layer == 0 {
        return Ok(Box::new(McSink::headless()));
    }
    // SAFETY: the app passes a window reference from `fromSurface` and hands it over here.
    let mut sink = unsafe { McSink::with_window(layer as usize as *mut std::ffi::c_void) }
        .map_err(|e| FfiError::InvalidConfig { message: format!("video surface: {e}") })?;
    sink.set_frame_generation(jni::SMOOTHER_MOTION.load(std::sync::atomic::Ordering::Relaxed));
    sink.set_upscale(jni::SHARPER_PICTURE.load(std::sync::atomic::Ordering::Relaxed));
    sink.set_stream_fps(fps);
    Ok(Box::new(sink))
}

#[cfg(not(any(target_vendor = "apple", target_os = "android")))]
fn video_sink(_layer: u64, _fps: u32) -> Result<Box<dyn core::VideoSink + Send>, FfiError> {
    Err(FfiError::InvalidConfig { message: "video decode is only built for Apple platforms and Android".into() })
}

/// The Android surface side channel, outside UniFFI (as the `CAMetalLayer` address is on Apple):
/// `dev.couchjet.android.NativeWindow` turns the stream view's `Surface` into the `video_layer`
/// that [`EngineStream::start`] takes.
#[cfg(target_os = "android")]
mod jni {
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

    /// The app's "Smoother motion" setting, read when a stream starts. Here and not in
    /// `EngineConfig` because only Android's sink takes it this way (on Apple the app sets it
    /// on the video layer), and a new config field would change the Swift bindings too.
    pub static SMOOTHER_MOTION: AtomicBool = AtomicBool::new(false);

    /// `NativeWindow.smootherMotion(on: Boolean)`: whether streams started from now on show a
    /// generated frame between real ones while the game runs at 30
    /// (`rp_media::android::McSink::set_frame_generation`). Off until called.
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_dev_couchjet_android_NativeWindow_smootherMotion(
        _env: *mut c_void,
        _this: *mut c_void,
        on: u8,
    ) {
        SMOOTHER_MOTION.store(on != 0, Relaxed);
    }

    /// The app's "Sharper picture" setting, read when a stream starts, kept here for the same
    /// reason as [`SMOOTHER_MOTION`].
    pub static SHARPER_PICTURE: AtomicBool = AtomicBool::new(false);

    /// `NativeWindow.sharperPicture(on: Boolean)`: whether streams started from now on enlarge
    /// the picture with the SGSR pass (`rp_media::android::McSink::set_upscale`). Off until
    /// called.
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_dev_couchjet_android_NativeWindow_sharperPicture(
        _env: *mut c_void,
        _this: *mut c_void,
        on: u8,
    ) {
        SHARPER_PICTURE.store(on != 0, Relaxed);
    }

    /// `NativeWindow.upscaleStatus(): Long`: how the stream playing's upscale pass is doing,
    /// packed as `rp_media::android::upscale_status` says.
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_dev_couchjet_android_NativeWindow_upscaleStatus(_env: *mut c_void, _this: *mut c_void) -> i64 {
        rp_media::android::upscale_status() as i64
    }

    /// `NativeWindow.fromSurface(surface: Surface): Long`. 0 when `surface` is not valid.
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_dev_couchjet_android_NativeWindow_fromSurface(
        env: *mut c_void,
        _this: *mut c_void,
        surface: *mut c_void,
    ) -> i64 {
        // SAFETY: the JVM calls this with its own env and the Surface argument.
        unsafe { rp_media::android::window_from_surface(env, surface) as usize as i64 }
    }

    /// `NativeWindow.init(context: Context)`: hands the JVM and the application context to
    /// `ndk-context`, which cpal reads to list Android audio devices (the DualSense haptics lookup
    /// in rp-audio), and to `rustls-platform-verifier`, which checks the PSN servers' certificates
    /// through Android. Without it the haptics lookup panics and the first PSN request aborts the
    /// process. Call once, before any engine call; later calls are ignored.
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_dev_couchjet_android_NativeWindow_init(
        env: *mut jni_sys::JNIEnv,
        _this: *mut c_void,
        context: jni_sys::jobject,
    ) {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            // SAFETY: the JVM calls this with its own valid env, and `context` is a live local
            // reference in this native frame.
            unsafe {
                ::jni::EnvUnowned::from_raw(env.cast())
                    .with_env(|env| {
                        let context = ::jni::objects::JObject::from_raw(env, context.cast());
                        rustls_platform_verifier::android::init_with_env(env, context)
                    })
                    .resolve::<::jni::errors::LogErrorAndDefault>();
            }
            // SAFETY: the JVM calls this with its own valid env; `context` is a live local
            // reference. The global reference is kept for the life of the process, as
            // `ndk-context` requires.
            unsafe {
                let f = &**env;
                let (Some(get_vm), Some(new_global)) = (f.GetJavaVM, f.NewGlobalRef) else { return };
                let mut vm: *mut jni_sys::JavaVM = std::ptr::null_mut();
                if get_vm(env, &mut vm) != jni_sys::JNI_OK || vm.is_null() {
                    return;
                }
                let global = new_global(env, context);
                if global.is_null() {
                    return;
                }
                ndk_context::initialize_android_context(vm.cast(), global.cast());
            }
        });
    }

    /// `NativeWindow.release(window: Long)`, for a window that never reached `EngineStream.start`.
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_dev_couchjet_android_NativeWindow_release(
        _env: *mut c_void,
        _this: *mut c_void,
        window: i64,
    ) {
        // SAFETY: `window` came from `fromSurface` and the app releases it once.
        unsafe { rp_media::android::release_window(window as usize as *mut c_void) }
    }
}

fn net_check(c: &core::NetCheck) -> EngineNetCheck {
    EngineNetCheck {
        grade: match c.grade {
            core::Grade::Great => EngineGrade::Great,
            core::Grade::Ok => EngineGrade::Ok,
            core::Grade::Poor => EngineGrade::Poor,
        },
        fix: match c.fix {
            core::Fix::None => EngineFix::None,
            core::Fix::WifiBusy => EngineFix::WifiBusy,
            core::Fix::DroppingData => EngineFix::DroppingData,
            core::Fix::Uneven => EngineFix::Uneven,
            core::Fix::SlowOnWifi => EngineFix::SlowOnWifi,
            core::Fix::SlowNetwork => EngineFix::SlowNetwork,
            core::Fix::UseCable => EngineFix::UseCable,
            core::Fix::TurnOffVpn => EngineFix::TurnOffVpn,
        },
        advice: c.advice.clone(),
        rtt_ms: c.rtt_ms,
        mtu: c.mtu,
        loss_pct: c.loss_pct,
        jitter_ms: c.jitter_ms,
    }
}

/// The 1 Hz report as log lines. Counts only; never key material.
fn diagnostics(r: &core::Report) -> Vec<String> {
    let n = &r.net;
    let v = &r.sink;
    vec![
        format!(
            "engine frames={} fec={} corrupt={} lost={} recv={} kbytes={} late={} pool={} gated={} idr={}{}",
            n.frames, n.fec, n.corrupt, n.lost, n.received, n.av_bytes / 1000,
            r.dropped_late, r.dropped_pool, r.dropped_gated, r.idr_requests,
            if r.last { " last" } else { "" },
        ),
        format!(
            "video dec={} shown={} dropped={} no_drawable={} superseded={} hidden={} errors={} probes={} recov={} {} claim_shown_max_us={} claim_shown_p50_us={} claim_shown_p90_us={} skip_settling={} gen_skip={} handover={} claim_shown_p10_us={} replaced={} left_out={} generated={} on_glass={} glass_unreported={}",
            v.frames_decoded, v.frames_presented, v.frames_dropped, v.dropped_no_drawable,
            v.dropped_superseded, v.skipped_hidden, v.decode_errors, v.layer_probes, v.layer_recoveries,
            v.skips.log_fields(), v.max_claim_to_shown_us, v.claim_shown_p50_us, v.claim_shown_p90_us,
            v.skips.get(rp_media::skip::Skip::Settling), v.framegen_uncounted, v.dropped_handover,
            v.claim_shown_p10_us, v.replaced_held, v.framegen_left_out, v.frames_generated,
            v.frames_on_glass, v.frames_glass_unreported,
        ),
        r.audio.to_string(),
    ]
}

/// Forwards rp-core events to the app in FFI shape.
struct Bridge(Arc<dyn EngineEvents>);

impl core::EventSink for Bridge {
    fn on_event(&self, event: core::SessionEvent) {
        self.0.on_event(convert(event));
    }
}

fn convert(event: core::SessionEvent) -> EngineEvent {
    use core::SessionEvent as E;
    match event {
        E::Waking => EngineEvent::Waking,
        E::Connecting => EngineEvent::Connecting,
        E::Streaming { width, height, codec, hdr } => {
            EngineEvent::Streaming { width, height, hevc: codec == core::Codec::H265, hdr }
        }
        E::Reconnecting => EngineEvent::Reconnecting,
        E::PasscodeNeeded { wrong } => EngineEvent::PasscodeNeeded { wrong },
        E::NetCheck(c) => EngineEvent::NetCheck { check: net_check(&c) },
        E::Stats(s) => EngineEvent::Stats {
            stats: EngineStats {
                rtt_ms: s.rtt_ms,
                fps_net: s.fps_net,
                fps_presented: s.fps_presented,
                fps_generated: s.fps_generated,
                mbps: s.mbps,
                loss_pct: s.loss_pct,
                frames_dropped: s.frames_dropped,
                assembly_ms: s.assembly_ms,
                decode_ms: s.decode_ms,
                glass_ms: s.glass_ms,
                framegen_behind: s.framegen_behind,
                frames_lost_network: s.frames_lost_network,
                frames_late: s.frames_late,
                frames_dropped_display: s.frames_dropped_display,
            },
        },
        E::Rumble(r) => {
            let (low, high) = r.levels();
            EngineEvent::Rumble { low, high }
        }
        E::Triggers(t) => EngineEvent::Triggers { left: trigger(&t.left), right: trigger(&t.right) },
        E::Ended { error } => EngineEvent::Ended { failure: error.map(failure) },
    }
}

fn trigger(raw: &RawTrigger) -> EngineTrigger {
    use feedback::TriggerEffect as T;
    match raw.decode() {
        T::Off => EngineTrigger::Off,
        T::Feedback { start, strength } => EngineTrigger::Feedback { start, strength },
        T::FeedbackZones(z) => EngineTrigger::FeedbackZones { strengths: z.to_vec() },
        T::Weapon { start, end, strength } => EngineTrigger::Weapon { start, end, strength },
        T::Vibration { start, amplitude, frequency } => EngineTrigger::Vibration { start, amplitude, frequency },
        T::VibrationZones { amplitudes, frequency } => {
            EngineTrigger::VibrationZones { amplitudes: amplitudes.to_vec(), frequency }
        }
    }
}

fn failure(e: core::SessionError) -> EngineFailure {
    use core::SessionError as S;
    match e {
        S::Unreachable => EngineFailure::Unreachable,
        S::CannotWake => EngineFailure::CannotWake,
        S::Busy => EngineFailure::Busy,
        S::RemotePlayOff => EngineFailure::RemotePlayOff,
        S::ConnectionLost => EngineFailure::ConnectionLost,
        S::Other(message) => EngineFailure::Other { message },
    }
}

fn failure_message(e: &core::SessionError) -> String {
    match e {
        core::SessionError::Other(m) => m.clone(),
        other => format!("{other:?}"),
    }
}

fn key(name: &str, v: &[u8]) -> Result<[u8; 16], FfiError> {
    v.try_into().map_err(|_| FfiError::InvalidConfig { message: format!("{name} must be 16 bytes, got {}", v.len()) })
}

fn core_config(c: &EngineConfig) -> Result<core::SessionConfig, FfiError> {
    let host: IpAddr = c
        .host
        .parse()
        .map_err(|_| FfiError::InvalidConfig { message: format!("not an IP address: {}", c.host) })?;
    let picture = Picture { height: c.height, fps: c.fps, hdr: c.hdr, microphone: c.microphone, high_quality: c.high_quality, bitrate_kbps: c.bitrate_kbps };
    picture.config(host, key("regist_key", &c.regist_key)?, key("rp_key", &c.rp_key)?)
}

/// What both ways to a console ask for alike.
#[derive(Clone, Copy)]
struct Picture {
    height: u32,
    fps: u32,
    hdr: bool,
    microphone: bool,
    high_quality: bool,
    bitrate_kbps: Option<u32>,
}

impl Picture {
    fn config(self, host: IpAddr, regist_key: [u8; 16], rp_key: [u8; 16]) -> Result<core::SessionConfig, FfiError> {
        if !matches!(self.height, 540 | 720 | 1080 | 1440) {
            return Err(FfiError::InvalidConfig { message: format!("unsupported height {}", self.height) });
        }
        Ok(core::SessionConfig {
            host,
            regist_key,
            rp_key,
            height: self.height,
            fps: self.fps,
            hdr: self.hdr,
            // H.265 looks better than H.264 at the same bitrate; the engine uses H.264 on a PS4
            // and falls back to it if a PS5 refuses.
            codec_pref: core::Codec::H265,
            bitrate_kbps: self.bitrate_kbps,
            high_quality: self.high_quality,
            microphone: self.microphone,
        })
    }
}

/// `v` as `[x, y, z]`, or `idle` unless it has exactly three values.
fn vec3(v: &[f32], idle: [f32; 3]) -> [f32; 3] {
    v.try_into().unwrap_or(idle)
}

/// The app sends +y up (GameController); the wire is +y down (SDL axes are taken as is).
fn flip(y: i16) -> i16 {
    y.saturating_neg().max(-32767)
}

/// The far corner of the console's touchpad grid, which touch positions are scaled to:
/// DualShock 4 on a PS4, DualSense on a PS5 (picked by the console's target).
fn touch_max(console: Console) -> (f32, f32) {
    match console {
        Console::Ps4 => (1920.0, 942.0),
        Console::Ps5 => (1919.0, 1079.0),
    }
}

/// Per-stream controller state the app doesn't send: touch ids and the fused pose.
struct PadTrack {
    touchpad: Touchpad,
    orientation: orientation::Orientation,
    started: std::time::Instant,
}

impl Default for PadTrack {
    fn default() -> Self {
        Self { touchpad: Touchpad::default(), orientation: Default::default(), started: std::time::Instant::now() }
    }
}

/// Gives each finger a touch id for as long as it stays down; the app only sends positions.
#[derive(Default)]
struct Touchpad {
    state: core::ControllerState,
    ids: [Option<u8>; rp_proto::controller::TOUCHES_MAX],
}

impl Touchpad {
    fn apply(&mut self, touches: &[EngineTouch], console: Console, out: &mut core::ControllerState) {
        let (max_x, max_y) = touch_max(console);
        for (slot, id) in self.ids.iter_mut().enumerate() {
            let now = touches.iter().find(|t| usize::from(t.slot) == slot).map(|t| {
                // NaN becomes 0 in the casts.
                ((t.x.clamp(0.0, 1.0) * max_x).round() as u16, (t.y.clamp(0.0, 1.0) * max_y).round() as u16)
            });
            match (*id, now) {
                (None, Some((x, y))) => *id = self.state.start_touch(x, y),
                (Some(i), Some((x, y))) => self.state.set_touch_pos(i, x, y),
                (Some(i), None) => {
                    self.state.stop_touch(i);
                    *id = None;
                }
                (None, None) => {}
            }
        }
        out.touches = self.state.touches;
        out.touch_id_next = self.state.touch_id_next;
    }
}

fn core_controller(i: &EngineController) -> core::ControllerState {
    let idle = core::ControllerState::idle();
    core::ControllerState {
        buttons: i.buttons,
        left_x: i.left_x,
        left_y: flip(i.left_y),
        right_x: i.right_x,
        right_y: flip(i.right_y),
        l2: i.l2,
        r2: i.r2,
        gyro: vec3(&i.gyro, idle.gyro),
        accel: vec3(&i.accel, idle.accel),
        ..idle
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Recorder(Mutex<Vec<EngineEvent>>);
    impl EngineEvents for Recorder {
        fn on_event(&self, event: EngineEvent) {
            self.0.lock().unwrap().push(event);
        }
    }

    fn config() -> EngineConfig {
        EngineConfig {
            host: "192.0.2.1".into(),
            regist_key: vec![0; 16],
            rp_key: vec![0; 16],
            height: 1080,
            fps: 60,
            hdr: false,
            microphone: true,
            high_quality: false,
            bitrate_kbps: None,
        }
    }

    #[test]
    fn rejects_bad_config() {
        let rec = Arc::new(Recorder::default());
        for bad in [
            EngineConfig { host: "nope".into(), ..config() },
            EngineConfig { rp_key: vec![0; 15], ..config() },
            EngineConfig { height: 900, ..config() },
        ] {
            assert!(matches!(EngineStream::start(bad, rec.clone(), 0), Err(FfiError::InvalidConfig { .. })));
        }
    }

    /// 192.0.2.1 is TEST-NET-1: never answers, so the session can only end by `stop`.
    #[cfg(target_vendor = "apple")]
    #[test]
    fn stop_ends_the_session() {
        let rec = Arc::new(Recorder::default());
        let s = EngineStream::start(config(), rec.clone(), 0).unwrap();
        s.push_mic_pcm(vec![0.0; 4800]);
        s.set_mic_muted(true);
        s.set_controller(EngineController::default());
        s.stop();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        while std::time::Instant::now() < deadline {
            if matches!(rec.0.lock().unwrap().last(), Some(EngineEvent::Ended { .. })) {
                // Still callable once the decoder is gone; no frame was ever decoded.
                assert!(s.last_frame_jpeg().is_none());
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        panic!("no Ended after stop: {:?}", rec.0.lock().unwrap());
    }

    /// Over the internet the app sets sound, link and visibility, and may stop, while PSN is
    /// still finding the console. The settings must reach the session that then starts, in
    /// order, and a stop made meanwhile must end it.
    #[cfg(target_vendor = "apple")]
    #[test]
    fn settings_and_stop_made_before_the_session_reach_it_once_it_starts() {
        let slot = Slot::default();
        let seen = Arc::new(Mutex::new(Vec::new()));
        for n in [1, 2] {
            let seen = seen.clone();
            slot.apply(move |_| seen.lock().unwrap().push(n));
        }
        assert!(seen.lock().unwrap().is_empty());
        assert!(matches!(slot.running(), Err(FfiError::Refused { .. })));
        slot.stop();

        let rec = Arc::new(Recorder::default());
        let cfg = core_config(&config()).unwrap();
        slot.set(core::Session::start(cfg, Arc::new(Bridge(rec.clone())), video_sink(0, 60).unwrap()));

        assert_eq!(*seen.lock().unwrap(), [1, 2]);
        // 192.0.2.1 never answers: only the stop can have ended it.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        while !matches!(rec.0.lock().unwrap().last(), Some(EngineEvent::Ended { .. })) {
            assert!(std::time::Instant::now() < deadline, "no Ended: {:?}", rec.0.lock().unwrap());
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    #[test]
    fn converts_the_verdict_with_its_fix() {
        let c = core::NetCheck {
            grade: core::Grade::Poor,
            fix: core::Fix::WifiBusy,
            advice: "Wi-Fi is busy".into(),
            rtt_ms: Some(4.0),
            mtu: 1454,
            loss_pct: 3.5,
            jitter_ms: 2.0,
            link: core::Link::WiFi,
        };
        let EngineEvent::NetCheck { check } = convert(core::SessionEvent::NetCheck(c)) else { panic!("not a verdict") };
        assert_eq!((check.grade, check.fix, check.advice.as_str()), (EngineGrade::Poor, EngineFix::WifiBusy, "Wi-Fi is busy"));
    }

    #[test]
    fn converts_the_dropped_frame_split() {
        let s = core::SessionStats { frames_dropped: 7, frames_lost_network: 1, frames_late: 2, frames_dropped_display: 4, ..Default::default() };
        let EngineEvent::Stats { stats } = convert(core::SessionEvent::Stats(s)) else { panic!("not stats") };
        assert_eq!(
            (stats.frames_dropped, stats.frames_lost_network, stats.frames_late, stats.frames_dropped_display),
            (7, 1, 2, 4)
        );
    }

    #[test]
    fn converts_feedback() {
        let r = convert(core::SessionEvent::Rumble(feedback::Rumble { left: 255, right: 0 }));
        assert_eq!(r, EngineEvent::Rumble { low: 1.0, high: 0.0 });

        let mut payload = [0u8; 25];
        payload[1] = 0x25; // weapon, zones 2..6, strength 8
        payload[5..7].copy_from_slice(&((1u16 << 2) | (1 << 6)).to_le_bytes());
        payload[7] = 7;
        payload[2] = 0x05; // off
        let t = feedback::TriggerEffects::parse(&payload).unwrap();
        assert_eq!(
            convert(core::SessionEvent::Triggers(t)),
            EngineEvent::Triggers {
                left: EngineTrigger::Weapon { start: 2.0 / 9.0, end: 6.0 / 9.0, strength: 1.0 },
                right: EngineTrigger::Off,
            }
        );
    }

    #[test]
    fn streaming_carries_hdr() {
        let e = convert(core::SessionEvent::Streaming { width: 3840, height: 2160, codec: core::Codec::H265, hdr: true });
        assert_eq!(e, EngineEvent::Streaming { width: 3840, height: 2160, hevc: true, hdr: true });
    }

    #[test]
    fn zones_become_ten_entry_lists() {
        let raw = RawTrigger { mode: 0x21, params: [0x24, 0, 0x07, 0x0e, 0, 0, 0, 0, 0, 0] };
        let EngineTrigger::FeedbackZones { strengths } = trigger(&raw) else { panic!("expected zones") };
        assert_eq!(strengths.len(), 10);
    }

    #[test]
    fn diagnostics_has_engine_video_and_audio_lines() {
        let mut r = core::Report::default();
        r.net.frames = 60;
        r.audio.frames_decoded = 100;
        let lines = diagnostics(&r);
        assert!(lines[0].starts_with("engine frames=60 "), "{}", lines[0]);
        assert!(lines[1].starts_with("video dec=0 "), "{}", lines[1]);
        assert!(
            lines[1].ends_with(
                " skip_commands=0 claim_shown_max_us=0 claim_shown_p50_us=0 claim_shown_p90_us=0 \
                 skip_settling=0 gen_skip=0 handover=0 claim_shown_p10_us=0 replaced=0 \
                 left_out=0 generated=0 on_glass=0 glass_unreported=0"
            ),
            "{}",
            lines[1]
        );
        assert!(lines[2].contains(" dec=100 "), "{}", lines[2]);
    }

    #[test]
    fn debug_hides_keys() {
        let text = format!("{:?}", config());
        assert!(text.contains("<redacted>"));
        assert!(!text.contains(&format!("{:?}", config().rp_key)));
    }

    #[test]
    fn debug_hides_the_console_id() {
        let cfg = EngineRemoteConfig { console_id: "00aa11bb".into(), height: 1080, fps: 60, hdr: false, microphone: false, high_quality: false, bitrate_kbps: None };
        let text = format!("{cfg:?}");
        assert!(text.contains("<redacted>") && !text.contains("00aa11bb"), "{text}");
    }

    #[test]
    fn controller_keeps_idle_motion_when_missing() {
        let state = core_controller(&EngineController { buttons: 1, left_y: 32767, right_y: -32768, ..Default::default() });
        assert_eq!(state.buttons, 1);
        assert_eq!((state.left_y, state.right_y), (-32767, 32767));
        assert_eq!(state.accel, [0.0, 1.0, 0.0]);
        assert_eq!(state.orient, [0.0, 0.0, 0.0, 1.0]);
    }

    fn touch(slot: u8, x: f32, y: f32) -> EngineTouch {
        EngineTouch { slot, x, y }
    }

    #[test]
    fn a_finger_keeps_its_touch_id_until_it_lifts() {
        let mut pad = Touchpad::default();
        let mut out = core::ControllerState::idle();
        pad.apply(&[touch(0, 0.5, 0.0)], Console::Ps4, &mut out);
        let first = out.touches[0];
        assert!(first.active);
        assert_eq!((first.x, first.y), (960, 0));

        pad.apply(&[touch(0, 1.0, 1.0), touch(1, 0.0, 0.5)], Console::Ps4, &mut out);
        assert_eq!(out.touches[0].id, first.id);
        assert_eq!((out.touches[0].x, out.touches[0].y), (1920, 942));
        assert!(out.touches[1].active);
        assert_ne!(out.touches[1].id, first.id);

        pad.apply(&[touch(1, 0.0, 0.5)], Console::Ps4, &mut out);
        assert!(!out.touches[0].active);
        assert!(out.touches[1].active);

        // A new touch is a new finger to the console.
        pad.apply(&[touch(0, 0.2, 0.2), touch(1, 0.0, 0.5)], Console::Ps4, &mut out);
        assert!(out.touches[0].active);
        assert_ne!(out.touches[0].id, first.id);
    }

    #[test]
    fn out_of_range_touch_positions_clamp_to_the_pad() {
        let mut pad = Touchpad::default();
        let mut out = core::ControllerState::idle();
        pad.apply(&[touch(0, -3.0, f32::NAN), touch(7, 0.5, 0.5)], Console::Ps5, &mut out);
        assert_eq!((out.touches[0].x, out.touches[0].y), (0, 0));
        assert!(!out.touches[1].active, "slots past the second finger are ignored");
    }

    #[test]
    fn touch_reaches_each_consoles_far_corner() {
        let corner = |console| {
            let mut out = core::ControllerState::idle();
            Touchpad::default().apply(&[touch(0, 1.0, 1.0)], console, &mut out);
            (out.touches[0].x, out.touches[0].y)
        };
        assert_eq!(corner(Console::Ps5), (1919, 1079));
        assert_eq!(corner(Console::Ps4), (1920, 942));
    }
}
