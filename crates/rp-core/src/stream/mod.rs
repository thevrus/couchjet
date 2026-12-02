//! One stream attempt, from the Takion INIT to the DISCONNECT: why it ends ([`End`]), the
//! deadlines that end it ([`Watchdog`]), its media half ([`media_rx::MediaRx`]) and the seam
//! that half reaches the world through ([`io::StreamIo`]). The loop that drives it is still
//! `engine::stream`.

pub(crate) mod io;
pub(crate) mod media_rx;

use rp_proto::stream::StreamError;
use rp_proto::takion::{TakionError, TakionState};

/// Why a stream ended, typed. `engine` maps it to its `Fail` in one place (`End::into_result`).
/// `connected`: the stream handshake had finished.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum End {
    Stopped { connected: bool },
    NewPicture,
    StepDown,
    NoVideo,
    HandshakeTimeout(TakionState),
    CtrlEnded { connected: bool },
    LinkSilent { quiet_us: u64 },
    TakionClosed { err: TakionError, connected: bool },
    ConsoleClosed { reason: String, connected: bool },
    Handshake(StreamError),
    /// `hs.start()` could not build BIG from the session's fixed inputs.
    BigBuild(StreamError),
    Send { what: &'static str, err: TakionError },
    RecvFailed { msg: String, connected: bool },
    /// A failure of the loop's own IO outside Takion (today: setting the read timeout).
    Shell(String),
    /// Takion would not construct.
    Setup(String),
}

impl End {
    /// Whether the teardown sends a DISCONNECT: the stream handshake finished (`connected`), the
    /// console did not end the stream itself, and the socket still works.
    pub(crate) fn owes_disconnect(&self, connected: bool) -> bool {
        connected && !matches!(self, End::ConsoleClosed { .. } | End::RecvFailed { .. })
    }
}

/// What tripped the [`Watchdog`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Trip {
    HandshakeTimeout,
    NoVideo,
    LinkSilent { quiet_us: u64 },
}

/// The stream's three deadlines: the handshake must finish, video must arrive (above 1080p),
/// and a connected link must not go silent. Times are µs on the session clock.
pub(crate) struct Watchdog {
    handshake_deadline: u64,
    video_deadline: Option<u64>,
    /// Pushed back by every datagram.
    silent_deadline: u64,
    silent_us: u64,
    connected: bool,
}

impl Watchdog {
    pub(crate) fn new(now_us: u64, handshake_us: u64, silent_us: u64) -> Self {
        Self {
            handshake_deadline: now_us + handshake_us,
            video_deadline: None,
            silent_deadline: now_us + silent_us,
            silent_us,
            connected: false,
        }
    }

    /// A datagram arrived.
    pub(crate) fn datagram(&mut self, now_us: u64) {
        self.silent_deadline = now_us + self.silent_us;
    }

    /// The stream handshake finished. `no_video_us`: how long the first frame may take.
    pub(crate) fn connected(&mut self, now_us: u64, no_video_us: Option<u64>) {
        self.connected = true;
        self.video_deadline = no_video_us.map(|d| now_us + d);
    }

    /// The stream handshake has finished.
    pub(crate) fn is_connected(&self) -> bool {
        self.connected
    }

    /// Video arrived: the no-video deadline is off.
    pub(crate) fn video(&mut self) {
        self.video_deadline = None;
    }

    /// The handshake and no-video deadlines.
    pub(crate) fn check(&self, now_us: u64) -> Option<Trip> {
        if !self.connected && now_us >= self.handshake_deadline {
            return Some(Trip::HandshakeTimeout);
        }
        if self.video_deadline.is_some_and(|d| now_us >= d) {
            return Some(Trip::NoVideo);
        }
        None
    }

    /// Silence. Only after a wait for a datagram timed out, so a thread that was suspended
    /// with datagrams queued gets to read them first.
    pub(crate) fn idle(&self, now_us: u64) -> Option<Trip> {
        let quiet_us = (now_us + self.silent_us).saturating_sub(self.silent_deadline);
        (self.connected && now_us > self.silent_deadline).then_some(Trip::LinkSilent { quiet_us })
    }

    /// The earliest deadline `check` judges. Silence is judged on a timed-out wait instead.
    pub(crate) fn next_deadline(&self) -> Option<u64> {
        let handshake = (!self.connected).then_some(self.handshake_deadline);
        [handshake, self.video_deadline].into_iter().flatten().min()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HS: u64 = 10_000_000;
    const SILENT: u64 = 3_000_000;
    const NO_VIDEO: u64 = 3_000_000;

    #[test]
    fn handshake_deadline_trips_only_before_connect() {
        let mut w = Watchdog::new(100, HS, SILENT);
        assert_eq!(w.next_deadline(), Some(100 + HS));
        assert_eq!(w.check(100 + HS - 1), None);
        assert_eq!(w.check(100 + HS), Some(Trip::HandshakeTimeout));
        w.connected(200, None);
        assert_eq!(w.check(100 + HS), None);
        assert_eq!(w.next_deadline(), None);
    }

    #[test]
    fn no_video_trips_at_its_deadline_unless_video_came() {
        let mut w = Watchdog::new(0, HS, SILENT);
        w.connected(1_000, Some(NO_VIDEO));
        assert_eq!(w.next_deadline(), Some(1_000 + NO_VIDEO));
        assert_eq!(w.check(1_000 + NO_VIDEO - 1), None);
        assert_eq!(w.check(1_000 + NO_VIDEO), Some(Trip::NoVideo));
        w.video();
        assert_eq!(w.check(1_000 + NO_VIDEO), None);
        assert_eq!(w.next_deadline(), None);
    }

    #[test]
    fn up_to_1080p_there_is_no_video_deadline() {
        let mut w = Watchdog::new(0, HS, SILENT);
        w.connected(1_000, None);
        assert_eq!(w.check(u64::MAX), None);
    }

    #[test]
    fn silence_trips_only_when_connected_and_strictly_past_the_limit() {
        let mut w = Watchdog::new(0, HS, SILENT);
        assert_eq!(w.idle(SILENT + 1), None, "not connected yet");
        w.datagram(500);
        w.connected(500, None);
        assert_eq!(w.idle(500 + SILENT), None);
        assert_eq!(w.idle(500 + SILENT + 1), Some(Trip::LinkSilent { quiet_us: SILENT + 1 }));
        w.datagram(500 + SILENT);
        assert_eq!(w.idle(500 + SILENT + 1), None);
    }

    /// A thread suspended past the limit with datagrams queued: `check` never judges silence,
    /// and the datagram read after the wake comes before any `idle` call.
    #[test]
    fn a_long_gap_is_not_silence_until_a_wait_times_out() {
        let mut w = Watchdog::new(0, HS, SILENT);
        w.datagram(10);
        w.connected(10, None);
        let woke = 60_000_000;
        assert_eq!(w.check(woke), None);
        w.datagram(woke);
        assert_eq!(w.idle(woke + 1_000), None);
    }

    /// The handshake deadline comes before no video, and silence is judged apart from both.
    #[test]
    fn precedence_handshake_before_no_video_and_silence_is_separate() {
        let mut w = Watchdog::new(0, HS, SILENT);
        assert_eq!(w.check(HS), Some(Trip::HandshakeTimeout));
        w.datagram(0);
        w.connected(0, Some(NO_VIDEO));
        // Quiet since connect and no frame: `check` reports no video, `idle` reports silence.
        let t = NO_VIDEO + 1;
        assert_eq!(w.check(t), Some(Trip::NoVideo));
        assert_eq!(w.idle(t), Some(Trip::LinkSilent { quiet_us: t }));
    }
}
