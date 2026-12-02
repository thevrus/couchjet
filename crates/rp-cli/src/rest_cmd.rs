//! `rp rest <ip> <regist-file>`: put the console into rest mode. A console only takes that
//! request inside a Remote Play session, so this starts a small headless one (540p, no audio,
//! frames thrown away), asks as soon as it streams, and waits for the console to show standby.
//! A sleeping console is left asleep, and so is one that does not answer: it may be settling
//! into rest mode, and a session would try to wake it. Never prints key material.

use crate::{passcode_prompt, stream_cmd};
use rp_core::{RegistFile, Session, SessionConfig, SessionError, SessionEvent, Tuning};
use rp_media::{SinkStats, VideoFormat, VideoSink};
use rp_proto::discovery::{self, HostState};
use std::net::IpAddr;
use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, Instant};

/// A console takes about 5 s from the request to answering discovery as standby.
const STANDBY_WAIT: Duration = Duration::from_secs(30);

const SILENT: &str = "the console does not answer: it is off, or still settling into rest mode";

/// Counts frames and drops them.
pub(crate) struct NullSink(pub SinkStats);

impl VideoSink for NullSink {
    fn configure(&mut self, codec: rp_media::Codec, _header: &[u8]) -> rp_media::Result<VideoFormat> {
        Ok(VideoFormat { codec, width: 0, height: 0, bit_depth: 8, color: codec.color() })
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

pub fn run(ip: &str, regist_path: &str) -> Result<(), String> {
    let ip: IpAddr = ip.parse().map_err(|e| format!("bad ip: {e}"))?;
    let regist = RegistFile::load(regist_path.as_ref())?;
    let state = |timeout| discovery::probe(ip, timeout).ok().flatten().map(|h| h.state);
    // Starting a session would wake it first, a silent console too.
    match state(Duration::from_secs(3)) {
        Some(HostState::Standby) => {
            eprintln!("already in rest mode");
            return Ok(());
        }
        None => return Err(SILENT.into()),
        Some(_) => {}
    }
    let cfg = SessionConfig {
        host: ip,
        regist_key: regist.regist_key,
        rp_key: regist.rp_key,
        height: 540,
        fps: 30,
        hdr: false,
        codec_pref: rp_core::Codec::H265,
        bitrate_kbps: None,
        high_quality: false,
        microphone: false,
    };
    let (events, rx) = stream_cmd::events();
    // The console can go to sleep, or silent, between the probe above and the session's own.
    let tuning = Tuning { no_audio: true, no_wake: true, ..Tuning::default() };
    let session = Session::start_with(cfg, events, Box::new(NullSink(SinkStats::default())), tuning);
    let mut asked = false;
    // Dropped on every return: gives the terminal its echo back.
    let mut passcode = passcode_prompt::Prompt::default();
    loop {
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(SessionEvent::Streaming { .. }) if !asked => {
                session.rest().map_err(|e| e.to_string())?;
                asked = true;
            }
            Ok(SessionEvent::Ended { error: Some(_) }) if !asked && state(Duration::from_secs(2)) == Some(HostState::Standby) => {
                eprintln!("already in rest mode");
                return Ok(());
            }
            // It went silent between the probe above and the session's own.
            Ok(SessionEvent::Ended { error: Some(SessionError::Unreachable) }) if !asked => return Err(SILENT.into()),
            Ok(SessionEvent::Ended { error: Some(e) }) => return Err(e.to_string()),
            Ok(SessionEvent::Ended { error: None }) if asked => break,
            Ok(SessionEvent::Ended { error: None }) => return Err("the session ended before the console could be asked".into()),
            Ok(SessionEvent::PasscodeNeeded { wrong }) => passcode.ask(wrong),
            Ok(_) | Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Err("session engine went away".into()),
        }
        passcode.poll(|p| session.submit_passcode(p));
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
