//! The transport half of a stream: Takion, the stream handshake (BIG, BANG, STREAMINFO), the
//! heartbeat, congestion reports, the asks MediaRx raises, and the DISCONNECT.
//!
//! [`Link`] sends only through [`StreamIo::transmit`]. What it receives goes up as
//! [`LinkEvent`]s to a callback that gets `io` as an argument, so the layer above can hand AV to
//! MediaRx without a second mutable borrow. Takion's own sink is private to this module.

use super::io::{LinkFacts, StreamIo};
use super::media_rx::Ask;
use super::End;
use rp_proto::av::AvHeader;
use rp_proto::ecdh::Ecdh;
use rp_proto::feedback::{Rumble, TriggerEffects};
use rp_proto::gkcrypt::GkCrypt;
use rp_proto::mic::MicPacket;
use rp_proto::rpcrypt::RpCrypt;
use rp_proto::stream::{self as proto, DataMessage, HandshakeConfig, LaunchSpec, StreamError, StreamEvent, StreamHandshake, StreamInfo};
use rp_proto::takion::{
    CongestionControl, CongestionPacket, DataType, FeedbackTx, Takion, TakionConfig, TakionError, TakionEvent, TakionSink,
    TakionState,
};

/// Default for the reported packet loss cap. INFERRED.
const PACKET_LOSS_MAX: f64 = 0.05;
/// Once connected, a heartbeat goes out this often.
const HEARTBEAT_US: u64 = 1_000_000;

pub(crate) struct LinkConfig {
    pub(crate) session_id: String,
    pub(crate) launch_spec: LaunchSpec,
    pub(crate) rpcrypt: RpCrypt,
    pub(crate) handshake_key: [u8; 16],
    pub(crate) ecdh: Ecdh,
    /// Random; Takion's local tag is this with the low bit set.
    pub(crate) tag: u32,
    pub(crate) takion_version: rp_proto::av::AvVersion,
    /// min(mtu_in, mtu_out): BIG is fragmented to it.
    pub(crate) path_mtu: usize,
    pub(crate) verbose: bool,
}

/// What the link hands to the layer above.
pub(crate) enum LinkEvent<'a> {
    /// STREAMINFO, before any AV that the new keys release.
    StreamInfo(&'a StreamInfo),
    /// The stream handshake finished. Asks pushed in answer go out at once.
    Connected,
    /// MAC checked and decrypted. Borrowed from the datagram.
    Av { header: &'a AvHeader, data: &'a [u8] },
    Rumble(Rumble),
    Triggers(TriggerEffects),
    /// The console acknowledged data message `seq`. Link pairs it with its heartbeat itself
    /// (since PR 5); Stream ignores it. Link's tests read it.
    #[cfg_attr(not(test), expect(dead_code, reason = "read by Link's tests; see docs/stream-design.md section 16"))]
    Acked { seq: u32 },
    /// An ask goes out now. Link counts IDR requests itself (since PR 5); Stream ignores it.
    #[cfg_attr(not(test), expect(dead_code, reason = "read by Link's tests; see docs/stream-design.md section 16"))]
    Sending(Ask),
}

/// Packets lost and received, as one congestion report gave them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Loss {
    pub(crate) lost: u64,
    pub(crate) received: u64,
}

/// Work found during `handle_datagram` (whose events borrow the datagram) and done after it.
enum Work {
    Connected,
    Disconnected(TakionError),
    Data(Vec<u8>),
    /// What the layer above asked for, queued in the order it decided.
    Ask(Ask),
}

pub(crate) struct Link {
    takion: Takion<GkCrypt>,
    hs: StreamHandshake,
    cc: Option<CongestionControl>,
    next_hb: Option<u64>,
    path_mtu: usize,
    /// When Takion started (µs, session clock), for the "stream connected" log line.
    start_us: u64,
    /// The stream handshake finished.
    connected: bool,
    work: Vec<Work>,
    /// The batch [`Self::work`] runs, kept so its capacity is reused.
    batch: Vec<Work>,
    /// Asks the layer above pushes while it handles one event.
    asks: Vec<Ask>,
    meter: LinkMeter,
    v: bool,
}

/// DualSense mode, in the ctrl config and the stream handshake alike: the only way the PS5
/// sends rumble (as haptics audio) and adaptive-trigger effects. The two must agree.
pub(crate) const DUALSENSE: bool = true;

impl Link {
    /// Fails only when Takion will not construct.
    pub(crate) fn new(cfg: LinkConfig) -> Result<Self, End> {
        let takion = Takion::new(TakionConfig::new(cfg.tag | 1, cfg.takion_version)).map_err(|e| End::Setup(format!("takion: {e}")))?;
        let hs = StreamHandshake::new(HandshakeConfig {
            session_id: cfg.session_id,
            launch_spec: cfg.launch_spec,
            handshake_key: cfg.handshake_key,
            ecdh: cfg.ecdh,
            rpcrypt: cfg.rpcrypt,
            enable_dualsense: DUALSENSE,
            verify_bang_sig: true,
        });
        Ok(Self {
            takion,
            hs,
            cc: None,
            next_hb: None,
            path_mtu: cfg.path_mtu,
            start_us: 0,
            connected: false,
            work: vec![],
            batch: vec![],
            asks: vec![],
            meter: LinkMeter::default(),
            v: cfg.verbose,
        })
    }

    /// Sends INIT.
    pub(crate) fn connect<I: StreamIo>(&mut self, now_us: u64, io: &mut I) {
        self.start_us = now_us;
        self.takion.connect(now_us, &mut Tx::new(io));
    }

    /// Takion's timers: INIT and COOKIE retries, resends. A Takion handshake that gives up
    /// ends the stream here.
    pub(crate) fn poll<I: StreamIo>(&mut self, now_us: u64, io: &mut I) -> Result<(), End> {
        if !self.takion.poll_timeout().is_some_and(|d| now_us >= d) {
            return Ok(());
        }
        let mut tx = Tx::new(io);
        self.takion.handle_timeout(now_us, &mut tx);
        match tx.gave_up {
            Some(err) => Err(self.disconnected(err)),
            None => Ok(()),
        }
    }

    /// The congestion report, when one is due: `report` builds it from the caller's loss
    /// tracking. Returns what it counted.
    pub(crate) fn congestion<I: StreamIo>(
        &mut self,
        io: &mut I,
        report: impl FnOnce(&mut CongestionControl) -> Option<CongestionPacket>,
    ) -> Option<Loss> {
        let p = report(self.cc.as_mut()?)?;
        self.takion.send_congestion(&p, &mut Tx::new(io));
        Some(Loss { lost: p.lost as u64, received: p.received as u64 })
    }

    /// The heartbeat, when one is due. Its seq, whose ack gives the round trip.
    pub(crate) fn heartbeat<I: StreamIo>(&mut self, now_us: u64, io: &mut I) -> Result<Option<u32>, End> {
        let Some(hb) = self.next_hb.filter(|&hb| now_us >= hb) else { return Ok(None) };
        let seq = self.send(now_us, &proto::heartbeat(), io)?;
        self.meter.heartbeat_sent(seq, now_us);
        self.next_hb = Some(hb + HEARTBEAT_US);
        Ok(Some(seq))
    }

    /// Seals and sends one mic packet. Before the keys exist nothing goes out.
    pub(crate) fn mic<I: StreamIo>(&mut self, p: MicPacket, io: &mut I) {
        self.takion.send_mic(p, &mut Tx::new(io));
    }

    /// Asks to send with the work of the next [`Self::work`], ahead of what a datagram adds.
    pub(crate) fn queue(&mut self, asks: impl IntoIterator<Item = Ask>) {
        self.work.extend(asks.into_iter().map(Work::Ask));
    }

    /// One datagram from the console, decrypted in place. AV, rumble, trigger effects and acks
    /// go up at once; the rest waits for [`Self::work`].
    pub(crate) fn datagram<I: StreamIo, F: FnMut(LinkEvent<'_>, &mut I, &mut Vec<Ask>)>(
        &mut self,
        now_us: u64,
        buf: &mut [u8],
        io: &mut I,
        up: &mut F,
    ) {
        let mut rx = Rx { io, up, asks: &mut self.asks, work: &mut self.work, meter: &mut self.meter, now_us };
        self.takion.handle_datagram(now_us, buf, &mut rx);
    }

    /// The queued work, in order: BIG once Takion connected, the stream handshake, the asks.
    /// Installing the keys can release postponed AV, which adds more. The queue and the batch
    /// being run swap and keep their capacity, so a datagram's work allocates no queue.
    pub(crate) fn work<I: StreamIo, F: FnMut(LinkEvent<'_>, &mut I, &mut Vec<Ask>)>(
        &mut self,
        now_us: u64,
        io: &mut I,
        up: &mut F,
    ) -> Result<(), End> {
        let mut batch = std::mem::take(&mut self.batch);
        let r = self.work_batches(now_us, &mut batch, io, up);
        batch.clear();
        self.batch = batch;
        r
    }

    fn work_batches<I: StreamIo, F: FnMut(LinkEvent<'_>, &mut I, &mut Vec<Ask>)>(
        &mut self,
        now_us: u64,
        batch: &mut Vec<Work>,
        io: &mut I,
        up: &mut F,
    ) -> Result<(), End> {
        while !self.work.is_empty() {
            std::mem::swap(&mut self.work, batch);
            for w in batch.drain(..) {
                match w {
                    Work::Connected => self.send_big(now_us, io)?,
                    Work::Disconnected(err) => return Err(self.disconnected(err)),
                    Work::Ask(ask) => self.ask(now_us, ask, io, up)?,
                    Work::Data(d) => self.on_data(now_us, &d, io, up)?,
                }
            }
        }
        Ok(())
    }

    /// The earliest of Takion's timer, the congestion report and the heartbeat.
    pub(crate) fn next_wake(&self) -> Option<u64> {
        [self.takion.poll_timeout(), self.cc.as_ref().map(|c| c.next_timeout()), self.next_hb].into_iter().flatten().min()
    }

    /// A best-effort DISCONNECT when `end` owes one (even after a drop, so the console does not
    /// hold a stale session of ours and answer the reconnect with "in use"). True if owed.
    pub(crate) fn disconnect<I: StreamIo>(&mut self, now_us: u64, end: &End, io: &mut I) -> bool {
        if !end.owes_disconnect(self.connected) {
            return false;
        }
        let _ = self.send(now_us, &proto::disconnect(), io);
        true
    }

    /// Ends Takion locally: later sends fail.
    pub(crate) fn close(&mut self) {
        self.takion.close();
    }

    /// The stream handshake has finished.
    pub(crate) fn is_connected(&self) -> bool {
        self.connected
    }

    /// Takion's handshake state, for the handshake timeout's message.
    pub(crate) fn state(&self) -> TakionState {
        self.takion.state()
    }

    /// Data messages sent but not filed for resend (see `Takion::untracked`).
    pub(crate) fn untracked(&self) -> u64 {
        self.takion.untracked()
    }

    /// What the link adds to a sample: the heartbeat round trip, IDR requests sent, untracked
    /// sends.
    pub(crate) fn facts(&self) -> LinkFacts {
        self.meter.facts(self.untracked())
    }

    /// The controller thread's send handle: shares only the local crypto.
    pub(crate) fn feedback_tx(&self) -> FeedbackTx<GkCrypt> {
        self.takion.feedback_tx()
    }

    fn disconnected(&self, err: TakionError) -> End {
        log!(self.v, "takion disconnected: {err}");
        End::TakionClosed { err, connected: self.connected }
    }

    /// One data message; its seq.
    ///
    /// A full resend buffer is not an error: Takion sends the message once without filing it
    /// for resend and counts it in [`Self::untracked`]. A link that really is dead ends through
    /// silence or the loss watch.
    fn send<I: StreamIo>(&mut self, now_us: u64, m: &DataMessage, io: &mut I) -> Result<u32, End> {
        self.takion
            .send_data(now_us, m.chunk_flags, m.channel, &m.payload, &mut Tx::new(io))
            .map_err(|err| End::Send { what: "takion send", err })
    }

    fn send_big<I: StreamIo>(&mut self, now_us: u64, io: &mut I) -> Result<(), End> {
        log!(self.v, "takion connected; sending BIG");
        let big = self.hs.start().map_err(End::BigBuild)?;
        self.takion
            .send_data_fragmented(now_us, self.path_mtu, big.channel, &big.payload, &mut Tx::new(io))
            .map_err(|err| End::Send { what: "send BIG", err })?;
        self.cc = Some(CongestionControl::new(now_us, PACKET_LOSS_MAX));
        Ok(())
    }

    /// One ask, sent as its stream DATA message.
    fn ask<I: StreamIo, F: FnMut(LinkEvent<'_>, &mut I, &mut Vec<Ask>)>(
        &mut self,
        now_us: u64,
        ask: Ask,
        io: &mut I,
        up: &mut F,
    ) -> Result<(), End> {
        up(LinkEvent::Sending(ask), io, &mut self.asks);
        // Counted as it goes out, whether or not the send succeeds.
        if ask == Ask::Idr {
            self.meter.idr_requested();
        }
        let m = match ask {
            Ask::Corrupt { from, to } => proto::corrupt_frame(from as u32, to as u32),
            Ask::Idr => proto::idr_request(),
        };
        self.send(now_us, &m, io)?;
        Ok(())
    }

    /// One protobuf message from the console: the stream handshake's input.
    fn on_data<I: StreamIo, F: FnMut(LinkEvent<'_>, &mut I, &mut Vec<Ask>)>(
        &mut self,
        now_us: u64,
        d: &[u8],
        io: &mut I,
        up: &mut F,
    ) -> Result<(), End> {
        let evs = match self.hs.handle_data(d) {
            Ok(evs) => evs,
            Err(StreamError::RemoteDisconnect(reason)) => {
                log!(self.v, "console disconnected the stream: {reason}");
                return Err(End::ConsoleClosed { reason, connected: self.connected });
            }
            Err(e) => return Err(End::Handshake(e)),
        };
        // Profiles first, so AV released by set_crypt can be assembled.
        for ev in &evs {
            if let StreamEvent::StreamInfo(si) = ev {
                up(LinkEvent::StreamInfo(si), io, &mut self.asks);
            }
        }
        for ev in evs {
            match ev {
                StreamEvent::Send(m) => {
                    self.send(now_us, &m, io)?;
                }
                StreamEvent::CryptReady { local, remote } => {
                    log!(self.v, "BANG accepted; crypto installed");
                    let mut rx = Rx {
                        io: &mut *io,
                        up: &mut *up,
                        asks: &mut self.asks,
                        work: &mut self.work,
                        meter: &mut self.meter,
                        now_us,
                    };
                    self.takion.set_crypt(*local, *remote, &mut rx);
                }
                StreamEvent::StreamInfo(_) => {}
                StreamEvent::Connected => self.on_connected(now_us, io, up)?,
                // Heartbeats (3) are routine; log the rest.
                StreamEvent::Other(m) if m.r#type == 3 => {}
                // FpsChange, and types this build does not know: the raw bytes, to learn the layout.
                StreamEvent::Other(m) if odd_type(m.r#type) => {
                    log!(self.v, "stream message type {} ({} B): {}", m.r#type, d.len(), hex_prefix(d, 256))
                }
                StreamEvent::Other(m) => log!(self.v, "stream message type {}", m.r#type),
            }
        }
        Ok(())
    }

    /// The stream handshake finished: the heartbeat starts, and what the layer above asks for
    /// in answer goes out at once, ahead of the rest of this datagram's work.
    fn on_connected<I: StreamIo, F: FnMut(LinkEvent<'_>, &mut I, &mut Vec<Ask>)>(
        &mut self,
        now_us: u64,
        io: &mut I,
        up: &mut F,
    ) -> Result<(), End> {
        log!(self.v, "stream connected at {} ms after takion start", now_us.saturating_sub(self.start_us) / 1000);
        self.connected = true;
        self.next_hb = Some(now_us + HEARTBEAT_US);
        up(LinkEvent::Connected, io, &mut self.asks);
        let asks = std::mem::take(&mut self.asks);
        for &ask in &asks {
            self.ask(now_us, ask, io, up)?;
        }
        Ok(())
    }
}

/// FpsChange, or a payload type this build does not know.
fn odd_type(t: i32) -> bool {
    use rp_proto::proto::PayloadType;
    t == PayloadType::FpsChange as i32 || PayloadType::try_from(t).is_err()
}

/// At most `max` bytes of `d` in hex. Verbose-only, so it may allocate.
fn hex_prefix(d: &[u8], max: usize) -> String {
    d.iter().take(max).map(|b| format!("{b:02x}")).collect()
}

/// Takion's sink for sends and timers: transmits, and notes a handshake that gave up.
struct Tx<'s, I> {
    io: &'s mut I,
    gave_up: Option<TakionError>,
}

impl<'s, I> Tx<'s, I> {
    fn new(io: &'s mut I) -> Self {
        Self { io, gave_up: None }
    }
}

impl<I: StreamIo> TakionSink for Tx<'_, I> {
    fn transmit(&mut self, datagram: &[u8]) {
        self.io.transmit(datagram);
    }

    fn event(&mut self, event: TakionEvent<'_>) {
        if let TakionEvent::Disconnected(e) = event {
            self.gave_up = Some(e);
        }
    }
}

/// Takion's sink for received datagrams: what borrows the datagram goes up now, the rest is
/// queued as [`Work`].
struct Rx<'s, I, F> {
    io: &'s mut I,
    up: &'s mut F,
    asks: &'s mut Vec<Ask>,
    work: &'s mut Vec<Work>,
    meter: &'s mut LinkMeter,
    now_us: u64,
}

impl<I: StreamIo, F: FnMut(LinkEvent<'_>, &mut I, &mut Vec<Ask>)> Rx<'_, I, F> {
    /// Hands `ev` up and queues the asks it raised behind the work already found, so they keep
    /// their place among the Takion events of the same datagram.
    fn up(&mut self, ev: LinkEvent<'_>) {
        (self.up)(ev, self.io, self.asks);
        self.work.extend(self.asks.drain(..).map(Work::Ask));
    }
}

impl<I: StreamIo, F: FnMut(LinkEvent<'_>, &mut I, &mut Vec<Ask>)> TakionSink for Rx<'_, I, F> {
    fn transmit(&mut self, datagram: &[u8]) {
        self.io.transmit(datagram);
    }

    fn event(&mut self, event: TakionEvent<'_>) {
        match event {
            TakionEvent::Connected => self.work.push(Work::Connected),
            TakionEvent::Disconnected(e) => self.work.push(Work::Disconnected(e)),
            TakionEvent::Data { data_type: DataType::Protobuf, data, .. } => self.work.push(Work::Data(data.to_vec())),
            TakionEvent::Data { data_type: DataType::Rumble, data, .. } => {
                if let Some(r) = Rumble::parse(data) {
                    self.up(LinkEvent::Rumble(r));
                }
            }
            TakionEvent::Data { data_type: DataType::TriggerEffects, data, .. } => {
                if let Some(t) = TriggerEffects::parse(data) {
                    self.up(LinkEvent::Triggers(t));
                }
            }
            TakionEvent::Data { .. } => {}
            TakionEvent::DataAck { seq_num } => {
                self.meter.acked(seq_num, self.now_us);
                self.up(LinkEvent::Acked { seq: seq_num });
            }
            TakionEvent::Av { header, data } => self.up(LinkEvent::Av { header: &header, data }),
        }
    }
}

/// The link's own counts for a sample: the heartbeat round trip and the IDR requests sent.
#[derive(Default)]
pub(crate) struct LinkMeter {
    idr_requests: u64,
    rtt_us: Option<u64>,
    /// The heartbeat waiting for its ack: seq, and when it went out (µs, session clock).
    hb_sent: Option<(u32, u64)>,
}

impl LinkMeter {
    pub(crate) fn idr_requested(&mut self) {
        self.idr_requests += 1;
    }

    /// A heartbeat went out as `seq` at `now_us`; its ack gives the round trip.
    pub(crate) fn heartbeat_sent(&mut self, seq: u32, now_us: u64) {
        self.hb_sent = Some((seq, now_us));
    }

    /// The console acknowledged data message `seq` at `now_us`.
    pub(crate) fn acked(&mut self, seq: u32, now_us: u64) {
        if let Some((hb, sent)) = self.hb_sent
            && hb == seq
        {
            self.rtt_us = Some(now_us.saturating_sub(sent));
            self.hb_sent = None;
        }
    }

    /// The counts, with Takion's `untracked` sends.
    pub(crate) fn facts(&self, untracked: u64) -> LinkFacts {
        LinkFacts { rtt_us: self.rtt_us, idr_requests: self.idr_requests, untracked }
    }
}

#[cfg(test)]
mod tests;
