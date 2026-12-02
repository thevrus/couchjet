//! One stream attempt, from the Takion INIT to the DISCONNECT. [`Stream::step`] is the whole
//! interface: the driver feeds it ticks, datagrams and halts with the time, and it answers
//! with the next wake time or how the stream [`End`]ed. Inside: its transport half
//! ([`link::Link`]), its media half ([`media_rx::MediaRx`]), the deadlines ([`Watchdog`]), the
//! loss watch, and the one seam to the world ([`io::StreamIo`]). No IO and no clock.

pub mod io;
pub(crate) mod link;
mod loss_watch;
pub mod media_rx;
pub mod recording;
pub(crate) mod ref_gate;
#[cfg(test)]
mod fake_console;

use crate::{Codec, SessionEvent};
use io::{InputTx, NetSample, StreamIo};
use link::{Link, LinkConfig, LinkEvent};
use loss_watch::LossWatch;
use media_rx::{Ask, MediaConfig, MediaRx};
use recording::Tap;
use rp_proto::controller::StateVersion;
use rp_proto::mic::MicPacket;
use rp_proto::stream::{Codec as ProtoCodec, StreamError};
use rp_proto::takion::{TakionError, TakionState};

const SECOND_US: u64 = 1_000_000;
/// Takion connect + BIG -> BANG -> STREAMINFO must finish within this.
const HANDSHAKE_TIMEOUT_US: u64 = 10 * SECOND_US;
/// Connected but nothing received this long (video, audio and heartbeat acks all stopped): the
/// link is gone. A Wi-Fi blip leaves the ctrl TCP connection up, so this is what notices it.
const LINK_SILENT_US: u64 = 3 * SECOND_US;
/// How often the stream's network facts go out.
pub(crate) const STATS_US: u64 = SECOND_US / 2;
/// The wake when no timer is due.
const IDLE_WAKE_US: u64 = 100_000;
/// While the mic is open it is polled at least this often.
const MIC_POLL_US: u64 = 5_000;
/// Room for the mic packets of one poll (the app's queue holds a few frames).
const MIC_CAPACITY: usize = 16;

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
    /// A failure of the driver's own IO outside Takion (today: setting the read timeout).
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

/// What a stream is set up with. No IO and no randomness: keys, tag and MTU arrive here.
pub(crate) struct StreamConfig {
    pub(crate) link: LinkConfig,
    pub(crate) media: MediaConfig,
    /// How long the first frame may take once connected: `Some` above 1080p. Up to 1080p,
    /// `Streaming` is announced at connect; above, with the first frame.
    pub(crate) no_video_us: Option<u64>,
    /// A loss watch runs once connected.
    pub(crate) step_down: bool,
    /// The size asked for, announced at connect when STREAMINFO carried no profile.
    pub(crate) asked: (u32, u32),
    /// The controller thread's state layout.
    pub(crate) input_version: StateVersion,
}

/// One input to [`Stream::step`].
pub(crate) enum Input<'a> {
    /// Run whatever is due. `idle`: the wait before this Tick ended with nothing received.
    Tick { idle: bool },
    /// One datagram from the stream socket. Decrypted in place.
    Datagram(&'a mut [u8]),
    /// The world outside asks the stream to end.
    Halt(Halt),
}

/// Why the outside world ends the stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Halt {
    Stop,
    NewPicture,
    CtrlEnded,
    RecvFailed(String),
    Shell(String),
}

/// What a step left the stream as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Step {
    /// Call again with a Tick at this time, or sooner with a Datagram.
    Wake(u64),
    /// Terminal. The teardown has already run through `io`.
    Ended(Ended),
}

/// How a stream ended, after its teardown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Ended {
    pub(crate) end: End,
    /// A DISCONNECT was owed and attempted: the driver lingers before the next connect.
    pub(crate) disconnect_sent: bool,
}

pub(crate) struct Stream {
    link: Link,
    up: Upper,
    /// The next 0.5 s sample.
    next_stats: u64,
    /// Mic packets of one poll, reused.
    mic: Vec<MicPacket>,
    /// The last mic poll found it open.
    mic_open: bool,
    input_version: StateVersion,
    started: bool,
    ended: Option<Ended>,
}

/// What the link's events reach: MediaRx, the deadlines, the loss watch and the `Streaming`
/// announcement.
struct Upper {
    media: MediaRx,
    watchdog: Watchdog,
    /// Loss watch from the stream connecting.
    watch: Option<LossWatch>,
    step_down: bool,
    no_video_us: Option<u64>,
    asked: (u32, u32),
    codec: ProtoCodec,
    /// `Streaming` went out for this stream.
    streaming: bool,
    /// Size of STREAMINFO's first profile, announced at connect up to 1080p.
    first_profile: Option<(u32, u32)>,
    /// When the handshake finished, until `io.connected` is told after the datagram's work.
    connected_at: Option<u64>,
    /// The recorder, only when one was asked for: off, it costs a branch per AV packet.
    tap: Option<Tap>,
    /// For the recorder's first record.
    rec_media: recording::Media,
}

impl Stream {
    /// Fails only when Takion will not construct ([`End::Setup`]).
    pub(crate) fn new(cfg: StreamConfig) -> Result<Self, End> {
        let codec = cfg.media.codec;
        let rec_media = recording::Media::of(&cfg.media);
        Ok(Self {
            link: Link::new(cfg.link)?,
            up: Upper {
                media: MediaRx::new(cfg.media),
                watchdog: Watchdog::new(0, HANDSHAKE_TIMEOUT_US, LINK_SILENT_US),
                watch: None,
                step_down: cfg.step_down,
                no_video_us: cfg.no_video_us,
                asked: cfg.asked,
                codec,
                streaming: false,
                first_profile: None,
                connected_at: None,
                tap: None,
                rec_media,
            },
            next_stats: 0,
            mic: Vec::with_capacity(MIC_CAPACITY),
            mic_open: false,
            input_version: cfg.input_version,
            started: false,
            ended: None,
        })
    }

    /// Records this stream into `w` from [`Self::start`] to its teardown, which finishes the
    /// file. Call before `start`.
    pub(crate) fn record(&mut self, w: recording::Writer) {
        debug_assert!(!self.started, "record after start");
        self.up.tap = Some(Tap::new(w, self.up.rec_media));
    }

    /// Sends INIT; the deadlines and the sample timer start now.
    pub(crate) fn start(&mut self, now_us: u64, io: &mut impl StreamIo) {
        self.started = true;
        if let Some(tap) = &mut self.up.tap {
            tap.start(now_us);
        }
        self.link.connect(now_us, io);
        self.up.watchdog = Watchdog::new(now_us, HANDSHAKE_TIMEOUT_US, LINK_SILENT_US);
        self.next_stats = now_us + STATS_US;
    }

    /// One input at `now_us`. Every end goes through the one teardown, once; a step after the
    /// end returns the same [`Ended`] and touches nothing.
    pub(crate) fn step(&mut self, now_us: u64, input: Input<'_>, io: &mut impl StreamIo) -> Step {
        debug_assert!(self.started, "step before start");
        if let Some(e) = &self.ended {
            return Step::Ended(e.clone());
        }
        let r = match input {
            Input::Tick { idle } => self.tick(now_us, idle, io),
            Input::Datagram(buf) => self.datagram(now_us, buf, io),
            Input::Halt(h) => Err(self.halt(now_us, h)),
        };
        match r {
            Ok(wake) => Step::Wake(wake),
            Err(end) => {
                let e = self.close(now_us, end, io);
                self.ended = Some(e.clone());
                Step::Ended(e)
            }
        }
    }

    /// The precedence of simultaneous exits: ctrl ended, the handshake deadline, no video
    /// while the link is not silent, stop, picture change; silence on the next idle Tick.
    fn halt(&mut self, now_us: u64, h: Halt) -> End {
        let connected = self.link.is_connected();
        match h {
            Halt::CtrlEnded => End::CtrlEnded { connected },
            Halt::Stop => self.deadlines(now_us).err().unwrap_or(End::Stopped { connected }),
            Halt::NewPicture => self.deadlines(now_us).err().unwrap_or(End::NewPicture),
            Halt::RecvFailed(msg) => End::RecvFailed { msg, connected },
            Halt::Shell(msg) => End::Shell(msg),
        }
    }

    /// The handshake and no-video deadlines. Silence beats no video: both are 3 s, and a dead
    /// link must end as lost, not as a restart at 1080p, so no video counts only while the
    /// link is not silent.
    fn deadlines(&mut self, now_us: u64) -> Result<(), End> {
        let w = &mut self.up.watchdog;
        if self.up.media.first_video().is_some() {
            w.video();
        }
        match w.check(now_us) {
            Some(Trip::NoVideo) if w.silent(now_us) => Ok(()),
            Some(trip) => Err(self.tripped(trip)),
            None => Ok(()),
        }
    }

    /// The top half of a pass: deadlines, silence, then the timers. Asks raised here go out
    /// before it returns.
    fn tick(&mut self, now_us: u64, idle: bool, io: &mut impl StreamIo) -> Result<u64, End> {
        self.deadlines(now_us)?;
        // Judged only after a wait that timed out, so a thread that was suspended with
        // datagrams queued reads them first.
        if idle && let Some(trip) = self.up.watchdog.idle(now_us) {
            return Err(self.tripped(trip));
        }
        self.link.poll(now_us, io)?;
        // The assembly deadline, and once connected an IDR at most every 250 ms while the
        // decoder side wants one.
        let needs_idr = io.needs_idr();
        if let Some(tap) = &mut self.up.tap {
            tap.needs_idr(now_us, needs_idr);
        }
        if self.up.media.poll(now_us, needs_idr, io)
            && let Some(tap) = &mut self.up.tap
        {
            tap.poll(now_us);
        }
        let media = &mut self.up.media;
        if let Some(loss) = self.link.congestion(io, |cc| media.congestion(now_us, cc))
            && self.up.watch.as_mut().is_some_and(|w| w.feed(now_us, loss.lost, loss.received))
        {
            return Err(End::StepDown);
        }
        self.link.heartbeat(now_us, io)?;
        if self.link.is_connected() {
            self.mic_open = io.mic(&mut self.mic);
            for p in self.mic.drain(..) {
                self.link.mic(p, io);
            }
        }
        if now_us >= self.next_stats {
            let s = self.sample(now_us, false);
            io.sample(&s);
            self.next_stats += STATS_US;
        }
        let tap = &mut self.up.tap;
        self.link.queue(self.up.media.asks().inspect(|&a| {
            if let Some(tap) = tap {
                tap.ask(now_us, a);
            }
        }));
        self.work(now_us, io)?;
        Ok(self.wake(now_us))
    }

    /// The bottom half: the datagram, then the work it produced (`set_crypt` can add more).
    fn datagram(&mut self, now_us: u64, buf: &mut [u8], io: &mut impl StreamIo) -> Result<u64, End> {
        self.up.watchdog.datagram(now_us);
        let up = &mut self.up;
        self.link.datagram(now_us, buf, io, &mut |ev, io, asks| up.on_link(now_us, ev, io, asks));
        self.work(now_us, io)?;
        if let Some(t) = self.up.connected_at.take() {
            io.connected(t, InputTx { feedback: self.link.feedback_tx(), version: self.input_version });
        }
        // Above 1080p: Streaming goes out with the first frame, so a silent fallback never
        // shows the refused size.
        if let Some((w, h)) = self.up.media.first_video()
            && !self.up.streaming
        {
            self.up.announce(w, h, io);
        }
        Ok(self.wake(now_us))
    }

    fn work(&mut self, now_us: u64, io: &mut impl StreamIo) -> Result<(), End> {
        let up = &mut self.up;
        self.link.work(now_us, io, &mut |ev, io, asks| up.on_link(now_us, ev, io, asks))
    }

    /// The earliest timer; at most [`MIC_POLL_US`] away while the mic is open.
    fn wake(&self, now_us: u64) -> u64 {
        let wake = [self.link.next_wake(), self.up.media.next_deadline(), self.up.watchdog.next_deadline(), Some(self.next_stats)]
            .into_iter()
            .flatten()
            .min()
            .unwrap_or(now_us + IDLE_WAKE_US);
        if self.link.is_connected() && self.mic_open { wake.min(now_us + MIC_POLL_US) } else { wake }
    }

    fn sample(&mut self, now_us: u64, stream_end: bool) -> NetSample {
        let s = self.up.media.sample(now_us, stream_end, self.link.facts());
        if let Some(tap) = &mut self.up.tap {
            tap.sampled(&s);
        }
        s
    }

    fn tripped(&self, trip: Trip) -> End {
        match trip {
            Trip::HandshakeTimeout => End::HandshakeTimeout(self.link.state()),
            Trip::NoVideo => End::NoVideo,
            Trip::LinkSilent { quiet_us } => End::LinkSilent { quiet_us },
        }
    }

    /// The teardown, on every end: stop input, a best-effort DISCONNECT when one is owed, close
    /// Takion, the stream's last counts. The linger after a DISCONNECT is the driver's.
    fn close(&mut self, now_us: u64, end: End, io: &mut impl StreamIo) -> Ended {
        io.closing();
        let disconnect_sent = self.link.disconnect(now_us, &end, io);
        self.link.close();
        let s = self.sample(now_us, true);
        io.sample(&s);
        if let Some(tap) = self.up.tap.take() {
            // Asked for by the person running the stream, so said whatever the verbose flag.
            match tap.finish(now_us) {
                Ok(t) if t.recorder_dropped > 0 => eprintln!("recording: {} records dropped (ring full)", t.recorder_dropped),
                Ok(_) => {}
                Err(e) => eprintln!("recording: {e}"),
            }
        }
        Ended { end, disconnect_sent }
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        debug_assert!(self.ended.is_some() || !self.started || std::thread::panicking(), "a started stream dropped without its teardown");
    }
}

impl Upper {
    /// One of the link's events at `t`. The asks it raises go in `asks`, for the link to send.
    fn on_link(&mut self, t: u64, ev: LinkEvent<'_>, io: &mut impl StreamIo, asks: &mut Vec<Ask>) {
        match ev {
            LinkEvent::StreamInfo(si) => {
                if let Some(tap) = &mut self.tap {
                    tap.info(t, si);
                }
                self.first_profile = si.video_profiles.first().map(|p| (p.width, p.height));
                self.media.configure(si, io);
            }
            LinkEvent::Connected => self.connected(t, io, asks),
            LinkEvent::Av { header, data } => {
                if let Some(tap) = &mut self.tap {
                    tap.av(t, header, data);
                }
                self.media.av(t, header, data, io);
                self.asks(t, asks);
            }
            LinkEvent::Rumble(r) => io.event(SessionEvent::Rumble(r)),
            LinkEvent::Triggers(e) => io.event(SessionEvent::Triggers(e)),
            // The link pairs acks with heartbeats and counts asks itself.
            LinkEvent::Acked { .. } | LinkEvent::Sending(_) => {}
        }
    }

    /// The stream handshake finished.
    fn connected(&mut self, t: u64, io: &mut impl StreamIo, asks: &mut Vec<Ask>) {
        self.watchdog.connected(t, self.no_video_us);
        if self.step_down {
            self.watch = Some(LossWatch::new(t));
        }
        self.connected_at = Some(t);
        // MediaRx asks for an IDR now instead of waiting ~1.5 s for the first.
        if let Some(tap) = &mut self.tap {
            tap.connected(t);
        }
        self.media.connected(t);
        self.asks(t, asks);
        if self.no_video_us.is_none() && !self.streaming {
            let (w, h) = self.first_profile.unwrap_or(self.asked);
            self.announce(w, h, io);
        }
    }

    /// MediaRx's asks into `asks`, through the recorder when there is one.
    fn asks(&mut self, t: u64, asks: &mut Vec<Ask>) {
        match &mut self.tap {
            None => asks.extend(self.media.asks()),
            Some(tap) => asks.extend(self.media.asks().inspect(|&a| tap.ask(t, a))),
        }
    }

    /// `Streaming`, once per stream. The live adapter stamps when it went out.
    fn announce(&mut self, width: u32, height: u32, io: &mut impl StreamIo) {
        self.streaming = true;
        let codec = match self.codec {
            ProtoCodec::H264 => Codec::H264,
            ProtoCodec::H265 | ProtoCodec::H265Hdr => Codec::H265,
        };
        io.event(SessionEvent::Streaming { width, height, codec, hdr: self.codec == ProtoCodec::H265Hdr });
    }
}

/// What tripped the [`Watchdog`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Trip {
    HandshakeTimeout,
    NoVideo,
    LinkSilent { quiet_us: u64 },
}

/// The stream's three deadlines: the handshake must finish, video must arrive (above 1080p),
/// and a connected link must not go silent. Times are µs on the session clock.
struct Watchdog {
    handshake_deadline: u64,
    video_deadline: Option<u64>,
    /// Pushed back by every datagram.
    silent_deadline: u64,
    silent_us: u64,
    connected: bool,
}

impl Watchdog {
    fn new(now_us: u64, handshake_us: u64, silent_us: u64) -> Self {
        Self {
            handshake_deadline: now_us + handshake_us,
            video_deadline: None,
            silent_deadline: now_us + silent_us,
            silent_us,
            connected: false,
        }
    }

    /// A datagram arrived.
    fn datagram(&mut self, now_us: u64) {
        self.silent_deadline = now_us + self.silent_us;
    }

    /// The stream handshake finished. `no_video_us`: how long the first frame may take.
    fn connected(&mut self, now_us: u64, no_video_us: Option<u64>) {
        self.connected = true;
        self.video_deadline = no_video_us.map(|d| now_us + d);
    }

    /// Video arrived: the no-video deadline is off.
    fn video(&mut self) {
        self.video_deadline = None;
    }

    /// The handshake and no-video deadlines.
    fn check(&self, now_us: u64) -> Option<Trip> {
        if !self.connected && now_us >= self.handshake_deadline {
            return Some(Trip::HandshakeTimeout);
        }
        if self.video_deadline.is_some_and(|d| now_us >= d) {
            return Some(Trip::NoVideo);
        }
        None
    }

    /// Connected and nothing received for longer than the limit.
    fn silent(&self, now_us: u64) -> bool {
        self.connected && now_us > self.silent_deadline
    }

    /// Silence. Only after a wait for a datagram timed out, so a thread that was suspended
    /// with datagrams queued gets to read them first.
    fn idle(&self, now_us: u64) -> Option<Trip> {
        let quiet_us = (now_us + self.silent_us).saturating_sub(self.silent_deadline);
        self.silent(now_us).then_some(Trip::LinkSilent { quiet_us })
    }

    /// The earliest deadline `check` judges. Silence is judged on a timed-out wait instead.
    fn next_deadline(&self) -> Option<u64> {
        let handshake = (!self.connected).then_some(self.handshake_deadline);
        [handshake, self.video_deadline].into_iter().flatten().min()
    }
}

#[cfg(test)]
mod tests;
