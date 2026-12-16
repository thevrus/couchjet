//! The control connection's transport, and the one round every ctrl loop runs on it: login,
//! the PSN switch and the rp-ctrl thread.

use crate::rudp_channel::RudpChannel;
use rp_proto::ctrl::{Ctrl, CtrlEvent};
use std::fmt;
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

/// The control connection's transport: TCP on the LAN, RUDP through PSN.
pub(crate) trait CtrlIo: Write + Send + 'static {
    /// Reads what the console sent, waiting up to `timeout` (not zero). Nothing in time is
    /// `WouldBlock` or `TimedOut`; `Ok(0)` means the console closed the connection.
    fn read_within(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<usize>;
    /// Nothing more will be written: let what is queued reach the console.
    fn finish_writes(&mut self);
}

impl CtrlIo for TcpStream {
    fn read_within(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<usize> {
        self.set_read_timeout(Some(timeout))?;
        self.read(buf)
    }

    fn finish_writes(&mut self) {
        let _ = self.shutdown(std::net::Shutdown::Write);
    }
}

impl CtrlIo for RudpChannel {
    fn read_within(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<usize> {
        RudpChannel::read_within(self, buf, timeout)
    }

    /// The reads that follow resend what the console has not acknowledged.
    fn finish_writes(&mut self) {}
}

/// Why a ctrl round failed.
pub(super) enum RoundError {
    Closed,
    /// The console's bytes did not decode.
    Feed(String),
    Recv(io::Error),
    Send(io::Error),
}

impl fmt::Display for RoundError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RoundError::Closed => f.write_str("ctrl: console closed the connection"),
            RoundError::Feed(e) => f.write_str(e),
            RoundError::Recv(e) => write!(f, "ctrl receive: {e}"),
            RoundError::Send(e) => write!(f, "ctrl send: {e}"),
        }
    }
}

/// Where ctrl events are logged: `[ms] ctrl ...` from `start`, when verbose.
#[derive(Clone, Copy)]
pub(super) struct CtrlLog {
    pub(super) start: Instant,
    pub(super) v: bool,
}

/// Sends what control has queued.
pub(super) fn flush(ctrl: &mut Ctrl, io: &mut dyn CtrlIo) -> Result<(), RoundError> {
    let out = ctrl.take_outgoing();
    if out.is_empty() { Ok(()) } else { io.write_all(&out).map_err(RoundError::Send) }
}

/// One round of the control connection: send what is queued, read for up to `wait`, feed it,
/// send the replies. Nothing in time is no events. Every event but a heartbeat is logged.
pub(super) fn round(ctrl: &mut Ctrl, io: &mut dyn CtrlIo, wait: Duration, log: CtrlLog) -> Result<Vec<CtrlEvent>, RoundError> {
    flush(ctrl, io)?;
    let mut chunk = [0u8; 1024];
    let events = match io.read_within(&mut chunk, wait) {
        Ok(0) => return Err(RoundError::Closed),
        Ok(n) => ctrl.feed(&chunk[..n]).map_err(|e| RoundError::Feed(e.to_string()))?,
        Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => Vec::new(),
        Err(e) => return Err(RoundError::Recv(e)),
    };
    for ev in events.iter().filter(|e| !matches!(e, CtrlEvent::HeartbeatRequest)) {
        log!(log.v, "[{:>5} ms] ctrl {}", log.start.elapsed().as_millis(), ev.summary());
    }
    flush(ctrl, io)?;
    Ok(events)
}
