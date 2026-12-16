//! A small headless Remote Play session for `rp screenshot` and `rp press`: 1080p, 30 fps, no
//! audio, no window. On macOS the decoder keeps the newest picture for a still; elsewhere the
//! frames are thrown away. A console in rest mode or not answering is never woken: that is
//! exit 3. The console's busy refusal (403 for 10 to 14 s after a disconnect) is retried by
//! the session engine itself. Never prints key material.

use crate::args::Fail;
use crate::session::{self, Run, SILENT, interrupt};
use rp_core::{RegistFile, Session, SessionError, SessionEvent};
use rp_media::LastFrame;
use rp_proto::controller::ControllerState;
use rp_proto::discovery::HostState;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

const ASLEEP: &str = "the console is in rest mode, and this command does not wake it (`rp wake` first)";
const WENT_TO_SLEEP: &str = "the console went to sleep, or stopped answering, between the check and the session start (it is not woken)";
const AFTER: &str = "disconnected: the console answers busy for 10 to 14 s, so wait 15 s before the next session";

pub struct Headless {
    run: Run,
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
    (Box::new(session::NullSink::default()), None)
}

const NO_STILLS: &str = "screenshot needs macOS";

/// Stills come from the macOS decoder. Elsewhere a command that wants one is refused before
/// it starts a session.
pub fn check_stills() -> Result<(), Fail> {
    if cfg!(target_os = "macos") { Ok(()) } else { Err(NO_STILLS.to_string().into()) }
}

const INTERRUPTED: &str = "interrupted";
/// How often waits look at the interrupt flag.
const SLICE: Duration = Duration::from_millis(100);

/// Opens the session and waits until the console streams.
pub fn open(ip: IpAddr, regist_path: &str) -> Result<Headless, Fail> {
    let regist = RegistFile::load(regist_path.as_ref())?;
    interrupt::install();
    let app = match session::probe(ip, Duration::from_secs(3)) {
        None => return Err(Fail::not_found(SILENT)),
        Some(h) if h.state == HostState::Standby => return Err(Fail::not_found(ASLEEP)),
        Some(h) => h.running_app_name,
    };
    // It can go to sleep between the probe above and the session's own.
    let (cfg, tuning) = session::headless(ip, &regist, rp_core::Height::P1080);
    let (sink, last) = sink();
    // Ctrl-C before this point starts nothing, so there is nothing for the console to free.
    if interrupt::hit() {
        return Err(Fail::from(INTERRUPTED.to_string()));
    }
    let mut run = Run::start(|events| Session::start_with(cfg, events, sink, tuning));
    loop {
        match run.next(Duration::from_millis(50))? {
            Some(SessionEvent::Streaming { .. }) => break,
            Some(SessionEvent::Ended { error: Some(SessionError::Unreachable) }) => return Err(Fail::not_found(WENT_TO_SLEEP)),
            Some(SessionEvent::Ended { error: Some(e) }) => return Err(Fail::from(e.to_string())),
            Some(SessionEvent::Ended { error: None }) => return Err("the session ended before it streamed".to_string().into()),
            _ => {}
        }
        if interrupt::hit() {
            run.stop_and_drain();
            return Err(Fail::from(INTERRUPTED.to_string()));
        }
    }
    Ok(Headless { run, last, app })
}

impl Headless {
    pub fn set_controller(&self, state: &ControllerState) {
        self.run.set_controller(state);
    }

    /// Waits `d` in slices of at most 100 ms, watching for the session to end and for Ctrl-C.
    pub fn pump(&mut self, d: Duration) -> Result<(), Fail> {
        let end = Instant::now() + d;
        loop {
            if interrupt::hit() {
                return Err(Fail::from(INTERRUPTED.to_string()));
            }
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(());
            }
            if let Some(SessionEvent::Ended { error }) = self.run.next(left.min(SLICE))? {
                return Err(Fail::from(error.map_or("the session ended".to_string(), |e| e.to_string())));
            }
        }
    }

    /// The newest decoded picture as a JPEG, waiting up to `wait` for the first one.
    pub fn still(&mut self, wait: Duration) -> Result<Vec<u8>, Fail> {
        let Some(last) = self.last.clone() else { return Err(NO_STILLS.to_string().into()) };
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
        self.run.stop_and_drain();
        eprintln!("{AFTER}");
    }
}
