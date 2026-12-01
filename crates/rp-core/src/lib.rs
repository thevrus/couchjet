//! Remote Play session engine: the contract in `docs/rp-core-api.md`.
//!
//! [`Session::start`] spawns the session and returns at once. Threads per session:
//! - `rp-session`: wake if in standby, session init, ctrl login; then the Takion rx loop (frame
//!   assembly, congestion reports, heartbeats, mic packets, clean DISCONNECT).
//! - `rp-ctrl`: ctrl heartbeats and ctrl commands (mic, rest).
//! - `rp-decode`: owns the [`VideoSink`]; frames arrive through a preallocated pool.
//! - `rp-input`: controller feedback packets ([`rp_proto::controller::FeedbackSender`]).
//! - `rp-events`: the only thread that calls [`EventSink::on_event`].

mod engine;
mod events;
mod idr;
mod input;
mod mic;
mod netcheck;
mod pair;
mod passcode;
mod pipeline;
mod probe;
mod qos;
mod regist_file;
mod resilience;
pub mod rudp_channel;

use events::EventQueue;
use mic::MicState;
use std::collections::VecDeque;
use std::fmt;
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, mpsc};
use std::time::Duration;

pub use engine::remote::RemoteLink;
pub use pair::{PairError, Pairing, pair};
pub use regist_file::{RegistFile, hex};
pub use netcheck::{Fix, Grade, Link, NetCheck};
pub use rp_audio::AudioStats;
pub use rp_media::{SinkStats, VideoSink};
pub use rp_proto::controller::ControllerState;

/// Locks, keeping the data if a panicking thread poisoned the mutex.
pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Video codec preference and what the console delivered. HDR is H265 with `SessionConfig::hdr`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Codec {
    H264,
    H265,
}

/// `Debug` is hand-written so the keys never reach logs.
#[derive(Clone)]
pub struct SessionConfig {
    pub host: IpAddr,
    pub regist_key: [u8; 16],
    pub rp_key: [u8; 16],
    /// 540 | 720 | 1080 | 1440; width = height * 16 / 9.
    pub height: u32,
    /// 30 | 60.
    pub fps: u32,
    /// PS5 only; implies H265Hdr.
    pub hdr: bool,
    pub codec_pref: Codec,
    /// None: preset by height.
    pub bitrate_kbps: Option<u32>,
    /// With no `bitrate_kbps`: 50 Mbps when the stream ends up at 1080p (Couchjet's "Sharpest"),
    /// instead of the 30 Mbps preset. Other heights keep their preset.
    pub high_quality: bool,
    /// On start: MIC_CONNECT, then MIC_TOGGLE unmuted.
    pub microphone: bool,
}

impl std::fmt::Debug for SessionConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionConfig")
            .field("host", &self.host)
            .field("regist_key", &"<redacted>")
            .field("rp_key", &"<redacted>")
            .field("height", &self.height)
            .field("fps", &self.fps)
            .field("hdr", &self.hdr)
            .field("codec_pref", &self.codec_pref)
            .field("bitrate_kbps", &self.bitrate_kbps)
            .field("high_quality", &self.high_quality)
            .field("microphone", &self.microphone)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct SessionStats {
    pub rtt_ms: f32,
    pub fps_net: f32,
    pub fps_presented: f32,
    /// Of `fps_presented`, the frames made between real ones (smoother motion).
    pub fps_generated: f32,
    pub mbps: f32,
    pub loss_pct: f32,
    pub frames_dropped: u64,
    pub assembly_ms: f32,
    pub decode_ms: f32,
    pub glass_ms: f32,
    /// Smoother motion is held back because this machine makes generated frames too slowly
    /// ([`SinkStats::framegen_behind`]): set at the first slow run, cleared after about ten
    /// seconds of keeping up.
    pub framegen_behind: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SessionEvent {
    Waking,
    Connecting,
    /// What the console accepted. `hdr`: the accepted attempt was H.265 HDR, whatever was
    /// asked first. Sent again by each attempt that comes up.
    Streaming { width: u32, height: u32, codec: Codec, hdr: bool },
    /// Link dropped, retrying.
    Reconnecting,
    /// The console asks for its 4-digit login passcode before it starts the session. Answer
    /// with [`Session::submit_passcode`], or cancel with [`Session::stop`]. `wrong`: the
    /// last passcode sent was refused. Ends with an error if nothing is sent within 3 minutes of
    /// this request (each request, so each wrong passcode, restarts the 3 minutes).
    PasscodeNeeded { wrong: bool },
    /// About 2 Hz.
    Stats(SessionStats),
    /// The connection verdict, once per stream that ran long enough (about 6 s after its
    /// first frame). A reconnect or restart measures again; until then the last one is stale.
    NetCheck(NetCheck),
    /// DATA type 7.
    Rumble(rp_proto::feedback::Rumble),
    /// DATA type 11, raw.
    Triggers(rp_proto::feedback::TriggerEffects),
    /// Always the last event.
    Ended { error: Option<SessionError> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionError {
    Unreachable,
    CannotWake,
    Busy,
    RemotePlayOff,
    ConnectionLost,
    Other(String),
}

impl fmt::Display for SessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unreachable => f.write_str("console unreachable"),
            Self::CannotWake => f.write_str("console did not wake from rest mode"),
            Self::Busy => f.write_str("console busy: another Remote Play session is active"),
            Self::RemotePlayOff => f.write_str("Remote Play is off on the console"),
            Self::ConnectionLost => f.write_str("connection lost"),
            Self::Other(s) => f.write_str(s),
        }
    }
}

impl std::error::Error for SessionError {}

/// Called from one dedicated rp-core event thread (never rx/decode). Must return quickly.
pub trait EventSink: Send + Sync + 'static {
    fn on_event(&self, event: SessionEvent);
}

/// Receives a [`Report`] on the event thread.
pub type ReportHook = Box<dyn FnMut(&Report) + Send>;

/// Extensions beyond the FFI contract, for the CLI. `Tuning::default()` is what
/// [`Session::start`] uses.
#[derive(Default)]
pub struct Tuning {
    /// Frame assembly deadline; default two frame intervals.
    pub deadline_us: Option<u64>,
    /// Overrides `height * 16 / 9`.
    pub width: Option<u32>,
    /// Control-plane log lines on stderr (never key material, never per frame).
    pub verbose: bool,
    /// Called once a second (and once at the end with `last`) from the event thread.
    pub report: Option<ReportHook>,
    /// No audio output (headless and dump runs). Default: the system's default output device.
    pub no_audio: bool,
    /// Never wake the console: one in rest mode, or not answering, ends the session with
    /// `Unreachable` (`rp rest` must not wake what it is putting to sleep).
    pub no_wake: bool,
}

/// Network counters over an interval (or in total).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Counters {
    /// Complete frames emitted by the assembler.
    pub frames: u64,
    pub fec: u64,
    pub corrupt: u64,
    /// Packets lost / received, as reported to congestion control.
    pub lost: u64,
    pub received: u64,
    pub av_bytes: u64,
    /// First unit -> frame complete, summed over `frames`.
    pub latency_sum_us: u64,
}

/// Detailed 1 Hz report for [`Tuning::report`]. Counters other than `net` are cumulative.
#[derive(Debug, Default, Clone, Copy)]
pub struct Report {
    pub interval: Duration,
    pub net: Counters,
    pub total: Counters,
    pub sink: SinkStats,
    pub audio: AudioStats,
    /// Dropped before decode: no pool buffer / gated until the next IDR. `dropped_late` is
    /// always 0: the decoder no longer drops late frames (docs/video-stall-late-gate.md). It
    /// stays so the CLI and FFI lines keep their columns.
    pub dropped_late: u64,
    pub dropped_pool: u64,
    pub dropped_gated: u64,
    pub idr_requests: u64,
    pub assembler_skipped_waiting_idr: u64,
    /// Read-timeout changes on the stream socket (each one a syscall next to the recv).
    pub timeout_sets: u64,
    /// Data messages (heartbeat, IDR request, ...) that went out but found Takion's resend
    /// buffer full, so they will not be resent. Counted; the stream goes on.
    pub send_overflows: u64,
    /// Failed sends on the stream socket (rx and input threads). They do not end the session.
    pub send_errors: u64,
    /// Raw OS error (errno) of the latest failed send; `std::io::Error::from_raw_os_error`
    /// gives its kind.
    pub last_send_errno: Option<i32>,
    /// Stats and reports from the stream loop dropped because the event thread was behind
    /// (as a full event queue drops them).
    pub event_ring_drops: u64,
    /// Rumble, trigger and state events from the stream loop that found the event ring full
    /// and waited for room, in order. Never dropped.
    pub event_ring_spills: u64,
    /// Stream connected -> first frame presented / decoded (headless sinks only decode).
    pub first_presented_ms: Option<f64>,
    pub first_decoded_ms: Option<f64>,
    /// The final report, after the decode thread has finished.
    pub last: bool,
}

/// What [`Session::change_picture`] asks for: the same fields as in [`SessionConfig`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Picture {
    /// 540 | 720 | 1080 | 1440 | 2160.
    pub height: u32,
    /// See [`SessionConfig::high_quality`].
    pub high_quality: bool,
    /// PS5 only; implies H265Hdr.
    pub hdr: bool,
}

/// Heights [`Session::change_picture`] takes.
const PICTURE_HEIGHTS: [u32; 5] = [540, 720, 1080, 1440, 2160];

/// Commands for the ctrl connection, queued from any thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CtrlCmd {
    Mic(mic::MicCmd),
    GotoBed,
}

/// Mic frames buffered for the rx thread; oldest dropped beyond this.
const MIC_QUEUE: usize = 8;

pub(crate) struct Inner {
    pub stop: AtomicBool,
    pub ended: AtomicBool,
    pub events: Arc<EventQueue>,
    pub cmd_tx: Mutex<mpsc::Sender<CtrlCmd>>,
    pub mic: Mutex<MicState>,
    /// `mic.accepts()`, readable without the lock.
    pub mic_open: AtomicBool,
    pub mic_q: Mutex<VecDeque<[u8; 40]>>,
    /// Controller states not yet read by the input thread; `input_cv` wakes it.
    pub controller: Mutex<input::InputQueue>,
    pub input_cv: Condvar,
    /// UI visibility. While false the sink keeps decoding (references stay current) but skips
    /// present; no IDR is needed on return. Read by the decode thread, which owns the sink.
    pub video_visible: AtomicBool,
    /// Mute/volume for the audio sink, which the rx thread owns.
    pub audio: rp_audio::AudioControl,
    /// [`Link`] as u8, set by the shell for the verdict text.
    pub link: AtomicU8,
    /// Set once discovery says the console is a PS4; see [`Session::console`].
    pub ps4: AtomicBool,
    /// The console's login passcode request and the person's answer.
    pub passcode: Mutex<passcode::Slot>,
    /// The latest [`Session::change_picture`] not yet applied; `picture_pending` mirrors
    /// `is_some()` for the stream loop, which checks it without the lock.
    pub picture: Mutex<Option<Picture>>,
    pub picture_pending: AtomicBool,
}

impl Inner {
    pub(crate) fn new(
        events: Arc<EventQueue>,
        cmd_tx: mpsc::Sender<CtrlCmd>,
        mic: MicState,
        audio: rp_audio::AudioControl,
    ) -> Self {
        Inner {
            stop: AtomicBool::new(false),
            ended: AtomicBool::new(false),
            events,
            cmd_tx: Mutex::new(cmd_tx),
            mic_open: AtomicBool::new(mic.accepts()),
            mic: Mutex::new(mic),
            mic_q: Mutex::new(VecDeque::with_capacity(MIC_QUEUE)),
            controller: Mutex::new(input::InputQueue::new()),
            input_cv: Condvar::new(),
            video_visible: AtomicBool::new(true),
            audio,
            link: AtomicU8::new(Link::Unknown as u8),
            passcode: Mutex::new(passcode::Slot::Idle),
            ps4: AtomicBool::new(false),
            picture: Mutex::new(None),
            picture_pending: AtomicBool::new(false),
        }
    }

    /// A later request replaces one not yet applied.
    pub(crate) fn request_picture(&self, p: Picture) {
        let mut slot = lock(&self.picture);
        *slot = Some(p);
        self.picture_pending.store(true, Ordering::SeqCst);
    }

    pub(crate) fn take_picture(&self) -> Option<Picture> {
        let mut slot = lock(&self.picture);
        self.picture_pending.store(false, Ordering::SeqCst);
        slot.take()
    }

    pub(crate) fn submit_passcode(&self, passcode: &str) -> Result<(), SessionError> {
        lock(&self.passcode).submit(passcode)
    }

    pub(crate) fn send_cmds(&self, cmds: impl IntoIterator<Item = CtrlCmd>) {
        let tx = lock(&self.cmd_tx);
        for c in cmds {
            let _ = tx.send(c);
        }
    }
}

pub struct Session {
    inner: Arc<Inner>,
    /// Reached through PSN: one attempt, no restarts.
    remote: bool,
}

impl Session {
    /// Non-blocking: spawns the session threads. rp-core owns decode and present from here on.
    pub fn start(cfg: SessionConfig, events: Arc<dyn EventSink>, video: Box<dyn VideoSink + Send>) -> Session {
        Self::start_with(cfg, events, video, Tuning::default())
    }

    /// [`Session::start`] with CLI extensions.
    pub fn start_with(
        cfg: SessionConfig,
        events: Arc<dyn EventSink>,
        video: Box<dyn VideoSink + Send>,
        tuning: Tuning,
    ) -> Session {
        Self::start_on(cfg, None, events, video, tuning)
    }

    /// Like [`Session::start_with`], for a console reached through PSN. `link` is the
    /// hole-punched connection; `cfg.host`, `cfg.regist_key` and `cfg.rp_key` are not used
    /// (the console hands out keys for this one session). A session that fails or drops ends:
    /// a new one needs a new PSN session and hole punch.
    pub fn start_remote(
        cfg: SessionConfig,
        link: RemoteLink,
        events: Arc<dyn EventSink>,
        video: Box<dyn VideoSink + Send>,
        tuning: Tuning,
    ) -> Session {
        Self::start_on(cfg, Some(link), events, video, tuning)
    }

    fn start_on(
        cfg: SessionConfig,
        link: Option<RemoteLink>,
        events: Arc<dyn EventSink>,
        video: Box<dyn VideoSink + Send>,
        mut tuning: Tuning,
    ) -> Session {
        let remote = link.is_some();
        let queue = events::spawn(events, tuning.report.take());
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let (mic, mic_cmds) = MicState::new(cfg.microphone);
        // Created here so its control handle exists before the session thread does.
        let audio: Box<dyn rp_audio::AudioSink> =
            if tuning.no_audio { Box::new(rp_audio::NullAudioSink::new()) } else { rp_audio::open_default() };
        let inner = Arc::new(Inner::new(queue, cmd_tx, mic, audio.control()));
        // Queued until ctrl has its session id (after the two MIC_TOGGLEs).
        inner.send_cmds(mic_cmds.into_iter().map(CtrlCmd::Mic));
        let i = inner.clone();
        let spawned = std::thread::Builder::new()
            .name("rp-session".into())
            .spawn(move || {
                qos::set_current(qos::Qos::UserInteractive);
                engine::run(cfg, video, audio, tuning, i, cmd_rx, link)
            });
        if let Err(e) = spawned {
            inner.ended.store(true, Ordering::SeqCst);
            inner.events.push(SessionEvent::Ended { error: Some(SessionError::Other(format!("spawn: {e}"))) });
        }
        Session { inner, remote }
    }

    /// How this device reaches the network (from NWPathMonitor etc.); only changes the
    /// connection verdict's advice text. Never blocks; any thread.
    pub fn set_link(&self, link: Link) {
        self.inner.link.store(link as u8, Ordering::Relaxed);
    }

    /// The console this session streams from: PS5 until discovery says otherwise (before any
    /// input reaches it). Never blocks; any thread.
    pub fn console(&self) -> rp_proto::discovery::Console {
        if self.inner.ps4.load(Ordering::Relaxed) {
            rp_proto::discovery::Console::Ps4
        } else {
            rp_proto::discovery::Console::Ps5
        }
    }

    /// Game audio mute. Never blocks; any thread.
    pub fn set_audio_muted(&self, muted: bool) {
        self.inner.audio.set_muted(muted);
    }

    /// Game audio volume, linear 0.0..=1.0 (clamped; NaN is 0). Never blocks; any thread.
    pub fn set_audio_volume(&self, gain: f32) {
        self.inner.audio.set_volume(gain);
    }

    /// DualSense haptics on the pad's own actuators (USB only); on by default. Off, the
    /// haptics stream arrives as `Rumble` events instead. Never blocks; any thread.
    pub fn set_haptics_enabled(&self, on: bool) {
        self.inner.audio.set_haptics_enabled(on);
    }

    /// Never blocks. Queues the state for the input thread: stick and motion changes coalesce,
    /// button, trigger and touch edges are kept in order (bounded, oldest dropped when full).
    pub fn set_controller(&self, state: &ControllerState) {
        let mut c = lock(&self.inner.controller);
        c.push(state);
        self.inner.input_cv.notify_one();
    }

    /// Never blocks; bounded queue, oldest dropped. Dropped silently before MIC_CONNECT or
    /// while muted.
    pub fn push_mic_frame(&self, frame: &[u8; 40]) {
        if !self.inner.mic_open.load(Ordering::Relaxed) {
            return;
        }
        let mut q = lock(&self.inner.mic_q);
        // Again under the lock: a mute that landed since the check above has cleared the queue,
        // and this frame must not outlive it (the stream loop keeps a closed mic's queue as is,
        // so it would go out after the next unmute). `set_mic_muted` stores `mic_open` before
        // it takes this lock, so the store is visible here once it has cleared.
        if !self.inner.mic_open.load(Ordering::Relaxed) {
            return;
        }
        if q.len() >= MIC_QUEUE {
            q.pop_front();
        }
        q.push_back(*frame);
    }

    /// MIC_TOGGLE (and MIC_CONNECT on the first unmute).
    /// Never blocks. Hidden: decode continues, present is skipped (see `docs/rp-core-api.md`).
    pub fn set_video_visible(&self, visible: bool) {
        self.inner.video_visible.store(visible, Ordering::Release);
    }

    pub fn set_mic_muted(&self, muted: bool) {
        let mut m = lock(&self.inner.mic);
        let cmds = m.set_muted(muted);
        self.inner.mic_open.store(m.accepts(), Ordering::Relaxed);
        drop(m);
        if muted {
            lock(&self.inner.mic_q).clear();
        }
        self.inner.send_cmds(cmds.into_iter().map(CtrlCmd::Mic));
    }

    /// Puts the console into rest mode, then the session ends.
    pub fn rest(&self) -> Result<(), SessionError> {
        if self.inner.ended.load(Ordering::SeqCst) || self.inner.stop.load(Ordering::SeqCst) {
            return Err(SessionError::Other("the session has ended".into()));
        }
        self.inner.send_cmds([CtrlCmd::GotoBed]);
        self.stop();
        Ok(())
    }

    /// Restarts the stream with a new size, quality or HDR, keeping the session: audio, mic,
    /// controller and events carry on. The running stream ends cleanly, `Reconnecting` follows,
    /// then (after the console's refusal window, 10-14 s) `Streaming` at what the console gave. The
    /// restart has its own reconnect budget and retries busy; a passcode request is asked, as
    /// the person is there. Requested while a restart is already waiting, it replaces that
    /// one's picture. LAN sessions only: refused for a PSN session (it cannot restart) and once
    /// the session has ended. Never blocks; any thread.
    pub fn change_picture(&self, picture: Picture) -> Result<(), SessionError> {
        if !PICTURE_HEIGHTS.contains(&picture.height) {
            return Err(SessionError::Other(format!("no {}p stream", picture.height)));
        }
        if self.remote {
            return Err(SessionError::Other("a session over the internet cannot change its picture".into()));
        }
        if self.inner.ended.load(Ordering::SeqCst) || self.inner.stop.load(Ordering::SeqCst) {
            return Err(SessionError::Other("the session has ended".into()));
        }
        self.inner.request_picture(picture);
        Ok(())
    }

    /// Answers [`SessionEvent::PasscodeNeeded`]: exactly 4 ASCII digits. Refused when the
    /// console is not asking or the input is not 4 digits; the error never contains the input.
    /// Never blocks; any thread. The passcode is sent once and not kept.
    pub fn submit_passcode(&self, passcode: &str) -> Result<(), SessionError> {
        self.inner.submit_passcode(passcode)
    }

    /// Idempotent; `Ended` follows. Also cancels a pending passcode request.
    pub fn stop(&self) {
        self.inner.stop.store(true, Ordering::SeqCst);
        self.inner.input_cv.notify_all();
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.stop()
    }
}

#[cfg(test)]
mod picture_tests {
    use super::*;
    use rp_audio::AudioSink;

    struct NoEvents;
    impl EventSink for NoEvents {
        fn on_event(&self, _: SessionEvent) {}
    }

    fn session(remote: bool) -> Session {
        let (cmd_tx, _) = mpsc::channel();
        let (mic, _) = MicState::new(false);
        let audio = rp_audio::NullAudioSink::new();
        let inner = Arc::new(Inner::new(events::spawn(Arc::new(NoEvents), None), cmd_tx, mic, audio.control()));
        Session { inner, remote }
    }

    const P720: Picture = Picture { height: 720, high_quality: false, hdr: false };
    const P1080: Picture = Picture { height: 1080, high_quality: true, hdr: true };

    #[test]
    fn the_latest_request_wins_and_taking_clears_it() {
        let s = session(false);
        assert_eq!(s.inner.take_picture(), None);
        s.change_picture(P720).unwrap();
        s.change_picture(P1080).unwrap();
        assert!(s.inner.picture_pending.load(Ordering::SeqCst));
        assert_eq!(s.inner.take_picture(), Some(P1080));
        assert!(!s.inner.picture_pending.load(Ordering::SeqCst));
        assert_eq!(s.inner.take_picture(), None);
    }

    #[test]
    fn refused_over_psn_after_the_end_and_for_odd_heights() {
        assert!(session(true).change_picture(P720).is_err());
        assert!(session(false).change_picture(Picture { height: 1000, ..P720 }).is_err());
        let s = session(false);
        s.stop();
        assert!(s.change_picture(P720).is_err());
        let s = session(false);
        s.inner.ended.store(true, Ordering::SeqCst);
        assert!(s.change_picture(P720).is_err());
        assert!(!s.inner.picture_pending.load(Ordering::SeqCst));
    }

    fn mic_session() -> Session {
        let (cmd_tx, _) = mpsc::channel();
        let (mic, _) = MicState::new(true);
        let audio = rp_audio::NullAudioSink::new();
        let inner = Arc::new(Inner::new(events::spawn(Arc::new(NoEvents), None), cmd_tx, mic, audio.control()));
        Session { inner, remote: false }
    }

    /// A mute between `push_mic_frame`'s first check and its lock: the queue was already
    /// cleared, so the frame must not land in it, or it would go out after the next unmute.
    #[test]
    fn a_frame_racing_a_mute_never_survives_it() {
        let s = mic_session();
        assert!(s.inner.mic_open.load(Ordering::SeqCst));
        std::thread::scope(|sc| {
            let held = lock(&s.inner.mic_q);
            // Passes the open check, then waits for the lock.
            let pusher = sc.spawn(|| s.push_mic_frame(&[7; 40]));
            std::thread::sleep(std::time::Duration::from_millis(50));
            // The mute: closes, then clears (here, an empty queue, under the lock it waits for).
            s.inner.mic_open.store(false, Ordering::Relaxed);
            drop(held);
            pusher.join().unwrap();
        });
        assert!(lock(&s.inner.mic_q).is_empty());
        // Open, frames still queue.
        s.set_mic_muted(false);
        s.push_mic_frame(&[1; 40]);
        assert_eq!(lock(&s.inner.mic_q).len(), 1);
        s.set_mic_muted(true);
        assert!(lock(&s.inner.mic_q).is_empty());
    }
}

#[cfg(test)]
mod debug_redaction_tests {
    use super::*;

    #[test]
    fn session_config_debug_hides_keys() {
        let cfg = SessionConfig {
            host: "10.0.0.2".parse().unwrap(),
            regist_key: [0xAB; 16],
            rp_key: [0xCD; 16],
            height: 1080,
            fps: 60,
            hdr: false,
            codec_pref: Codec::H265,
            bitrate_kbps: None,
            high_quality: false,
            microphone: false,
        };
        let s = format!("{cfg:?}");
        assert!(s.contains("<redacted>"));
        assert!(!s.contains("171") && !s.contains("205") && !s.to_lowercase().contains("ab, ") && !s.contains("0xab"));
    }
}
