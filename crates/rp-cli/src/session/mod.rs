//! The one driver for an rp-core session that every CLI command runs: start it, read its
//! events, answer the console's passcode request, stop it and wait for the console to hear.
//! Also the headless preset `rp rest`, `rp screenshot` and `rp press` share, and Ctrl-C.

#[cfg(target_os = "macos")]
pub mod app_window;
pub mod headless;
pub mod live;
mod passcode_prompt;

use rp_core::{RegistFile, Session, SessionConfig, SessionError, SessionEvent, Tuning};
use rp_proto::controller::ControllerState;
use rp_media::{SinkStats, VideoFormat, VideoSink};
use rp_proto::discovery::Host;
use std::net::IpAddr;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const SILENT: &str = "the console does not answer: it is off, or still settling into rest mode";

/// The console as discovery sees it now, `None` when it does not answer within `timeout`.
/// Headless commands look first: a session would wake a sleeping console, and a silent one.
pub fn probe(ip: IpAddr, timeout: Duration) -> Option<Host> {
    rp_net::discovery::probe(ip, timeout).ok().flatten()
}

/// The headless preset: H.265 SDR at 30 fps, no microphone, no audio, and a console that has
/// gone to sleep since the probe is left asleep.
pub fn headless(ip: IpAddr, regist: &RegistFile, height: u32) -> (SessionConfig, Tuning) {
    let cfg = SessionConfig {
        host: ip,
        regist_key: regist.regist_key,
        rp_key: regist.rp_key,
        height,
        fps: 30,
        hdr: false,
        codec_pref: rp_core::Codec::H265,
        bitrate_kbps: None,
        high_quality: false,
        microphone: false,
    };
    (cfg, Tuning { no_audio: true, no_wake: true, ..Tuning::default() })
}

/// A video sink that counts frames and drops them.
#[derive(Default)]
pub struct NullSink(SinkStats);

impl VideoSink for NullSink {
    fn configure(&mut self, codec: rp_media::Codec, _header: &[u8]) -> rp_media::Result<VideoFormat> {
        Ok(VideoFormat { codec, width: 0, height: 0, bit_depth: 8, color: rp_media::ColorSpace::of(codec) })
    }

    fn submit(&mut self, _au: &[u8], _frame_index: u16, _is_idr: Option<bool>, _arrival: Instant) -> rp_media::Result<()> {
        self.0.frames_submitted += 1;
        Ok(())
    }

    fn request_idr(&self) -> bool {
        false
    }

    fn stats(&self) -> SinkStats {
        self.0
    }
}

/// Hands state events to the command's loop. Stats are printed from the report hook, and
/// rumble and trigger effects have nowhere to go in a terminal.
pub struct CliEvents(Mutex<Sender<SessionEvent>>);

impl rp_core::EventSink for CliEvents {
    fn on_event(&self, ev: SessionEvent) {
        if !matches!(ev, SessionEvent::Stats(_) | SessionEvent::Rumble(_) | SessionEvent::Triggers(_)) {
            // Fails only once the `Run` is gone, and then nobody is left to tell.
            let _ = self.0.lock().unwrap_or_else(|e| e.into_inner()).send(ev);
        }
    }
}

/// A running session and its events. Dropping it gives the terminal its echo back, should a
/// passcode read still be waiting.
pub struct Run {
    session: Session,
    rx: Receiver<SessionEvent>,
    passcode: passcode_prompt::Prompt,
}

impl Run {
    /// `start` starts the session with the event sink it is given.
    pub fn start(start: impl FnOnce(Arc<CliEvents>) -> Session) -> Run {
        let (tx, rx) = mpsc::channel();
        let session = start(Arc::new(CliEvents(Mutex::new(tx))));
        Run { session, rx, passcode: passcode_prompt::Prompt::default() }
    }

    /// Asks the console to go into rest mode.
    pub fn rest(&self) -> Result<(), SessionError> {
        self.session.rest()
    }

    pub fn set_controller(&self, state: &ControllerState) {
        self.session.set_controller(state);
    }

    /// Asks the session to end. `Ended` follows.
    pub fn stop(&self) {
        self.session.stop();
    }

    /// The next event, or `None` after `wait` without one. A passcode request is answered
    /// here (the person types it) and not returned. Errors when the engine has gone.
    pub fn next(&mut self, wait: Duration) -> Result<Option<SessionEvent>, String> {
        let ev = match self.rx.recv_timeout(wait) {
            Ok(SessionEvent::PasscodeNeeded { wrong }) => {
                self.passcode.ask(wrong);
                None
            }
            Ok(ev) => Some(ev),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return Err("session engine went away".into()),
        };
        let session = &self.session;
        self.passcode.poll(|p| session.submit_passcode(p));
        Ok(ev)
    }

    /// Stops the session, then reads events until it reports `Ended` or 5 s pass, so the
    /// engine has sent DISCONNECT and the console has heard it before the process exits.
    /// Otherwise the console holds its slot for a while.
    pub fn stop_and_drain(&self) {
        self.session.stop();
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end {
            match self.rx.recv_timeout(Duration::from_millis(100)) {
                Ok(SessionEvent::Ended { .. }) | Err(RecvTimeoutError::Disconnected) => break,
                _ => {}
            }
        }
    }
}

/// Ctrl-C. Killed outright, the process would leave the console's slot taken (and a PSN
/// session open on Sony's side). Once installed, the first Ctrl-C only sets a flag the
/// command's loop reads, so it can stop normally and release any held button. A second
/// one ends the process the usual way. Elsewhere than unix Ctrl-C ends the process at once.
pub mod interrupt {
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

    pub static HIT: AtomicBool = AtomicBool::new(false);

    /// Only async-signal-safe work: an atomic store and `signal`.
    #[cfg(unix)]
    extern "C" fn on_sigint(_: libc::c_int) {
        HIT.store(true, Relaxed);
        // SAFETY: `signal` with a valid signal number and the default disposition.
        unsafe { libc::signal(libc::SIGINT, libc::SIG_DFL) };
    }

    #[cfg(unix)]
    pub fn install() {
        let handler = on_sigint as extern "C" fn(libc::c_int) as libc::sighandler_t;
        // SAFETY: `on_sigint` is a valid handler for the life of the process.
        unsafe { libc::signal(libc::SIGINT, handler) };
    }

    #[cfg(not(unix))]
    pub fn install() {}

    pub fn hit() -> bool {
        HIT.load(Relaxed)
    }
}
