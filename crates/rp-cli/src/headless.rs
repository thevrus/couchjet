//! A small headless Remote Play session for `rp screenshot` and `rp press`: 1080p, 30 fps, no
//! audio, no window. On macOS the decoder keeps the newest picture for a still; elsewhere the
//! frames are thrown away. A console in rest mode or not answering is never woken: that is
//! exit 3. The console's busy refusal (403 for 10 to 14 s after a disconnect) is retried by
//! the session engine itself. Never prints key material.

use crate::args::Fail;
use crate::{passcode_prompt, stream_cmd};
use rp_core::{RegistFile, Session, SessionConfig, SessionError, SessionEvent, Tuning};
use rp_media::LastFrame;
use rp_proto::controller::ControllerState;
use rp_proto::discovery::{self, HostState};
use std::net::IpAddr;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

const SILENT: &str = "the console does not answer: it is off, or still settling into rest mode";
const ASLEEP: &str = "the console is in rest mode, and this command does not wake it (`rp wake` first)";
const WENT_TO_SLEEP: &str = "the console went to sleep, or stopped answering, between the check and the session start (it is not woken)";
const AFTER: &str = "disconnected: the console answers busy for 10 to 14 s, so wait 15 s before the next session";

pub struct Headless {
    session: Session,
    rx: Receiver<SessionEvent>,
    last: Option<Arc<dyn LastFrame>>,
    /// The game or app the console reported running when the session was opened.
    pub app: Option<String>,
}

#[cfg(target_os = "macos")]
fn sink() -> (Box<dyn rp_media::VideoSink + Send>, Option<Arc<dyn LastFrame>>) {
    use rp_media::VideoSink;
    let sink = rp_media::apple::VtMetalSink::headless();
    let last = sink.last_frame();
    (Box::new(sink), last)
}

#[cfg(not(target_os = "macos"))]
fn sink() -> (Box<dyn rp_media::VideoSink + Send>, Option<Arc<dyn LastFrame>>) {
    (Box::new(crate::rest_cmd::NullSink(rp_media::SinkStats::default())), None)
}

/// Ctrl-C: the first one asks for a normal stop, so the session is left cleanly and the
/// buttons are released. A second one ends the process the usual way.
#[cfg(unix)]
mod interrupt {
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

    pub static HIT: AtomicBool = AtomicBool::new(false);

    /// Only async-signal-safe work: an atomic store and `signal`.
    extern "C" fn on_sigint(_: libc::c_int) {
        HIT.store(true, Relaxed);
        // SAFETY: `signal` with a valid signal number and the default disposition.
        unsafe { libc::signal(libc::SIGINT, libc::SIG_DFL) };
    }

    pub fn install() {
        let handler = on_sigint as extern "C" fn(libc::c_int) as libc::sighandler_t;
        // SAFETY: `on_sigint` is a valid handler for the life of the process.
        unsafe { libc::signal(libc::SIGINT, handler) };
    }

    pub fn hit() -> bool {
        HIT.load(Relaxed)
    }
}

#[cfg(not(unix))]
mod interrupt {
    pub fn install() {}
    pub fn hit() -> bool {
        false
    }
}

const INTERRUPTED: &str = "interrupted";
/// How often waits look at the interrupt flag.
const SLICE: Duration = Duration::from_millis(100);

/// Opens the session and waits until the console streams.
pub fn open(ip: IpAddr, regist_path: &str) -> Result<Headless, Fail> {
    let regist = RegistFile::load(regist_path.as_ref())?;
    interrupt::install();
    // A session would wake a sleeping console, and a silent one.
    let host = discovery::probe(ip, Duration::from_secs(3)).ok().flatten();
    let app = match &host {
        None => return Err(Fail::not_found(SILENT)),
        Some(h) if h.state == HostState::Standby => return Err(Fail::not_found(ASLEEP)),
        Some(h) => h.running_app_name.clone(),
    };
    let cfg = SessionConfig {
        host: ip,
        regist_key: regist.regist_key,
        rp_key: regist.rp_key,
        height: 1080,
        fps: 30,
        hdr: false,
        codec_pref: rp_core::Codec::H265,
        bitrate_kbps: None,
        high_quality: false,
        microphone: false,
    };
    let (events, rx) = stream_cmd::events();
    let (sink, last) = sink();
    // It can go to sleep between the probe above and the session's own.
    let tuning = Tuning { no_audio: true, no_wake: true, ..Tuning::default() };
    // Ctrl-C before this point starts nothing, so there is nothing for the console to free.
    if interrupt::hit() {
        return Err(Fail::from(INTERRUPTED.to_string()));
    }
    let session = Session::start_with(cfg, events, sink, tuning);
    // Dropped on every return: gives the terminal its echo back.
    let mut passcode = passcode_prompt::Prompt::default();
    loop {
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(SessionEvent::Streaming { .. }) => break,
            Ok(SessionEvent::Ended { error: Some(SessionError::Unreachable) }) => return Err(Fail::not_found(WENT_TO_SLEEP)),
            Ok(SessionEvent::Ended { error: Some(e) }) => return Err(Fail::from(e.to_string())),
            Ok(SessionEvent::Ended { error: None }) => return Err("the session ended before it streamed".to_string().into()),
            Ok(SessionEvent::PasscodeNeeded { wrong }) => passcode.ask(wrong),
            Ok(_) | Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Err("session engine went away".to_string().into()),
        }
        passcode.poll(|p| session.submit_passcode(p));
        if interrupt::hit() {
            // The engine must send DISCONNECT, or the console holds its slot for a while.
            stop_and_drain(&session, &rx);
            return Err(Fail::from(INTERRUPTED.to_string()));
        }
    }
    Ok(Headless { session, rx, last, app })
}

impl Headless {
    pub fn set_controller(&self, state: &ControllerState) {
        self.session.set_controller(state);
    }

    /// Waits `d` in slices of at most 100 ms, watching for the session to end and for Ctrl-C.
    pub fn pump(&self, d: Duration) -> Result<(), Fail> {
        let end = Instant::now() + d;
        loop {
            if interrupt::hit() {
                return Err(Fail::from(INTERRUPTED.to_string()));
            }
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(());
            }
            match self.rx.recv_timeout(left.min(SLICE)) {
                Ok(SessionEvent::Ended { error }) => {
                    return Err(Fail::from(error.map_or("the session ended".to_string(), |e| e.to_string())));
                }
                Ok(_) => {}
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Err("session engine went away".to_string().into()),
            }
        }
    }

    /// The newest decoded picture as a JPEG, waiting up to `wait` for the first one.
    pub fn still(&self, wait: Duration) -> Result<Vec<u8>, Fail> {
        let Some(last) = &self.last else { return Err("screenshot needs macOS".to_string().into()) };
        let deadline = Instant::now() + wait;
        loop {
            if let Some(jpeg) = last.jpeg() {
                return Ok(jpeg);
            }
            if Instant::now() >= deadline {
                return Err(format!("no picture decoded within {} ms", wait.as_millis()).into());
            }
            self.pump(Duration::from_millis(150))?;
        }
    }

    /// Ends the session and waits (briefly) for the console to hear it.
    pub fn close(self) {
        stop_and_drain(&self.session, &self.rx);
        eprintln!("{AFTER}");
    }
}

/// Stops the session, then reads events until it reports `Ended` or 5 s pass, so the engine
/// has sent DISCONNECT and the console has heard it before the process exits.
fn stop_and_drain(session: &Session, rx: &Receiver<SessionEvent>) {
    session.stop();
    let end = Instant::now() + Duration::from_secs(5);
    while Instant::now() < end {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(SessionEvent::Ended { .. }) | Err(RecvTimeoutError::Disconnected) => break,
            _ => {}
        }
    }
}
