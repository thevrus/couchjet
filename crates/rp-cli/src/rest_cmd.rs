//! `rp rest <ip> <regist-file>`: put the console into rest mode. A console only takes that
//! request inside a Remote Play session, so this starts a small headless one (540p, no audio,
//! frames thrown away), asks as soon as it streams, and waits for the console to show standby.
//! A sleeping console is left asleep, and so is one that does not answer: it may be settling
//! into rest mode, and a session would try to wake it. Never prints key material.

use crate::session::{self, NullSink, Run, SILENT};
use rp_core::{RegistFile, Session, SessionError, SessionEvent};
use rp_proto::discovery::HostState;
use std::net::IpAddr;
use std::time::{Duration, Instant};

/// A console takes about 5 s from the request to answering discovery as standby.
const STANDBY_WAIT: Duration = Duration::from_secs(30);

pub fn run(ip: &str, regist_path: &str) -> Result<(), String> {
    let ip: IpAddr = ip.parse().map_err(|e| format!("bad ip: {e}"))?;
    let regist = RegistFile::load(regist_path.as_ref())?;
    let state = |timeout| session::probe(ip, timeout).map(|h| h.state);
    // Starting a session would wake it first, a silent console too.
    match state(Duration::from_secs(3)) {
        Some(HostState::Standby) => {
            eprintln!("already in rest mode");
            return Ok(());
        }
        None => return Err(SILENT.into()),
        Some(_) => {}
    }
    // The console can go to sleep, or silent, between the probe above and the session's own.
    let (cfg, tuning) = session::headless(ip, &regist, rp_core::Height::P540);
    let mut run = Run::start(|events| Session::start_with(cfg, events, Box::new(NullSink::default()), tuning));
    let mut asked = false;
    loop {
        match run.next(Duration::from_millis(50))? {
            Some(SessionEvent::Streaming { .. }) if !asked => {
                run.rest().map_err(|e| e.to_string())?;
                asked = true;
            }
            Some(SessionEvent::Ended { error: Some(_) }) if !asked && state(Duration::from_secs(2)) == Some(HostState::Standby) => {
                eprintln!("already in rest mode");
                return Ok(());
            }
            // It went silent between the probe above and the session's own.
            Some(SessionEvent::Ended { error: Some(SessionError::Unreachable) }) if !asked => return Err(SILENT.into()),
            Some(SessionEvent::Ended { error: Some(e) }) => return Err(e.to_string()),
            Some(SessionEvent::Ended { error: None }) if asked => break,
            Some(SessionEvent::Ended { error: None }) => return Err("the session ended before the console could be asked".into()),
            _ => {}
        }
    }
    let deadline = Instant::now() + STANDBY_WAIT;
    while Instant::now() < deadline {
        if state(Duration::from_secs(1)) == Some(HostState::Standby) {
            eprintln!("in rest mode");
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    Err("asked, but the console did not show rest mode within 30 s".into())
}
