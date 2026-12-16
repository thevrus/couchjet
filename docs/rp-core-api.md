# rp-core API (contract between rp-core and rp-ffi)

Agreed 2026-11-26 between the rp-core owner (session 6d) and the rp-ffi owner (session a0). rp-core implements it as of c88ac52 and rp-ffi uses it directly; change this file first if either side needs to change them.

```rust
pub struct SessionConfig {
    pub host: std::net::IpAddr,
    pub regist_key: [u8; 16],
    pub rp_key: [u8; 16],
    pub height: Height,             // 360 | 540 | 720 | 1080 | 1440 | 2160; width at 16:9
    pub fps: u32,                   // 30 | 60
    pub codec: Codec,               // H264 | H265 | H265Hdr (PS5 only)
    pub bitrate_kbps: Option<u32>,  // None: preset by height
    pub microphone: bool,           // on start: MIC_CONNECT, then MIC_TOGGLE unmuted
}

pub struct SessionStats {
    pub rtt_ms: f32, pub fps_net: f32, pub fps_presented: f32, pub fps_generated: f32, pub mbps: f32, pub loss_pct: f32,
    pub frames_dropped: u64, pub assembly_ms: f32, pub decode_ms: f32, pub glass_ms: f32,
}

pub enum SessionEvent {
    Waking, Connecting,
    Streaming { width: u32, height: u32, codec: Codec },   // what the console actually gave
    Reconnecting,                                          // link dropped, retrying
    PasscodeNeeded { wrong: bool },                        // console wants its 4-digit login passcode
    Stats(SessionStats),                                   // ~2 Hz
    NetCheck(NetCheck),                                    // once per stream, ~6 s in: grade, fix kind, advice
    Rumble(rp_proto::feedback::Rumble),                    // DATA type 7
    Triggers(rp_proto::feedback::TriggerEffects),          // DATA type 11, raw; rp-ffi decodes
    Ended { error: Option<SessionError> },                 // always the last event
}

pub enum SessionError { Unreachable, CannotWake, Busy, RemotePlayOff, ConnectionLost, PasscodeNotEntered, Other(String) }
// PasscodeNotEntered: the console asked for the 4-digit login passcode and nobody entered one.

/// Called from one dedicated rp-core event thread (never rx/decode). Must return quickly.
pub trait EventSink: Send + Sync + 'static {
    fn on_event(&self, event: SessionEvent);
}

pub struct Session { /* ... */ }
impl Session {
    /// Non-blocking: spawns the session threads. Video never crosses the FFI: the caller builds
    /// the sink (e.g. `VtMetalSink::with_layer(layer)` via rp-ffi's raw C side channel) and
    /// rp-core owns decode and present from then on.
    pub fn start(cfg: SessionConfig, events: Arc<dyn EventSink>,
                 video: Box<dyn rp_media::VideoSink + Send>) -> Session;
    /// Never blocks; keeps the latest state; the input thread sends on change.
    pub fn set_controller(&self, state: &rp_proto::controller::ControllerState);
    /// Never blocks; bounded queue, oldest dropped. Sealed with rp_proto::mic on the Takion thread.
    pub fn push_mic_frame(&self, frame: &[u8; 40]);
    pub fn set_mic_muted(&self, muted: bool);              // MIC_TOGGLE
    pub fn rest(&self) -> Result<(), SessionError>;        // rest mode, then Ended
    pub fn submit_passcode(&self, passcode: &str) -> Result<(), PasscodeError>; // 4 digits, while asked: Malformed | NotAsking
    pub fn stop(&self);                                    // idempotent; Ended follows
    /// LAN only. Restarts the stream at a new size, quality or HDR inside this session.
    pub fn change_picture(&self, picture: Picture) -> Result<(), SessionError>;
    /// Never blocks (atomic). The decode thread calls `VideoSink::set_presenting` on change.
    pub fn set_video_visible(&self, visible: bool);
}
impl Drop for Session { fn drop(&mut self) { self.stop() } }
```

- `ControllerState` (rp-proto, 6d): buttons bitmask, two i16 sticks, two u8 triggers, touch points, gyro and accel f32.
- 1440p: if the console refuses it, rp-core falls back to 1080p silently; `Streaming` reports the real size.
- Busy = 403 reason `0x80108b10` ("in use").
- Later: `audio: Option<Box<dyn AudioOut + Send>>` parameter on `start` (not in v1).
- Opus encoding (rp-mic) stays in rp-ffi; rp-core only sees 40-byte frames.
- Mic flow: MIC_CONNECT once per session: at start if `cfg.microphone`, otherwise on the first `set_mic_muted(false)`; then MIC_TOGGLE. Later toggles send only MIC_TOGGLE. Send two MIC_TOGGLE(unmuted) messages right after the session id.
- `push_mic_frame` before MIC_CONNECT or while muted: drop silently. One `rp_proto::mic::MicPacketizer` per session, created with the console type (PS5 adds a zero byte at offset 19), so `frame_index` stays continuous across mutes.
- Mute polarity is easy to invert: `toggle[2] = 0` when muted, as `rp_proto::ctrl::send_mic_toggle` does. Check this first if the console ignores the mic.

## As built (c88ac52)

- `Streaming { codec }` is the codec of the accepted attempt (`H265Hdr` when it was H.265 HDR). Each attempt that comes up (retry, step-down, reconnect) sends `Streaming` again.
- `Reconnecting` is emitted when a connected stream receives nothing for 3 s (link lost) and before each quality step-down restart. The engine waits 6 s before each try, at most 4 tries within 30 s of the drop; the budget resets after a stream stays up 15 s. A passcode request on a reconnect ends the session with a plain error; sessions that needed a passcode get no automatic step-down (afbfcb2..3a86301).
- `PasscodeNeeded`: the ctrl connection stays serviced (heartbeats) and the 10 s session-id
  timeout is paused while the person types; `stop()` cancels; 3 minutes after a request with no
  passcode the session ends with a plain error. The 3 minutes are per request: each wrong
  passcode asks again and restarts them. The passcode is never logged or kept.
- Additions for the CLI, not used by rp-ffi: `Session::start_with(cfg, events, video, Tuning)`, `Tuning`, `Report`, `ReportHook`, `Counters`. `Session::start` is as above.
- Errors: ctrl closing mid-stream is `ConnectionLost`; a console DISCONNECT is `Other(reason)`. Busy is retried up to 7 times, 2 s apart, on every attempt (the first too) before `Ended { Busy }`: the console answers busy for 10-14 s after any client leaves. No discovery answer at the start: wake-ups go out for 25 s (`Waking`) before `Ended { Unreachable }`, but only to an address on one of this device's own subnets (not across a VPN; not on Windows yet, where the subnets are not read and no blind wake-up is sent), and not with `Tuning.no_wake`, since a console settling into rest mode is silent for a while.
- `rest()` queues GOTO_BED, then stops.
- `change_picture(Picture { height, high_quality, codec })` (not yet tried live): the running stream ends with a clean DISCONNECT, then `Reconnecting`, the wait for the console's refusal window (10-14 s), and `Streaming` at what the console gave. Audio, mic, controller and the event queue carry on. The restart gets its own reconnect budget and retries busy. A passcode request is put to the person (they just chose the change), unlike on a reconnect. It starts again from what was asked: a step-down or H.264 fallback does not carry over, and a refused new picture falls back (above 1080p to 1080p, then H.264) as at the start. A later request replaces one still waiting; one made during login restarts before streaming, so `Reconnecting` can come before the first `Streaming`, and a passcode console asks again. Heights: any `Height`. Refused for a PSN session and after the session has ended. A codec or HDR change on a pipeline that has already decoded frames has not been tried live. rp-ffi exposes it as `changePicture(picture:)` and both apps use it for mid-game picture changes.
- Video: rp-ffi passes `rp_media::apple::VtMetalSink::with_layer(layer)`, or `VtMetalSink::headless()` when the app gives no layer.
- Hidden window (agreed 6d/c7/a0, after c88ac52): `Session::set_video_visible(false)` keeps receive and decode running and stops presenting. rp-media adds `VideoSink::set_presenting(&mut self, on: bool) {}` (default method) and `SinkStats::skipped_hidden`, counted apart from `frames_dropped`. No IDR on unhide: the reference chain stays current, so the next frame presents. An IDR is requested only if `request_idr()` says so (e.g. a decode error while hidden). The app drives it from NSWindow occlusion, miniaturize and scenePhase.
- Not yet tried live: mic, rumble and trigger events, controller feedback packets.
