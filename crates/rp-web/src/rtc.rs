//! The rtc task: one UDP socket, the current `str0m::Rtc`, and a select over socket, frame
//! queue, signalling, notices, stats tick and str0m's timeout. Every mutation of the `Rtc` is
//! followed by a full drain of `poll_output` to `Output::Timeout` (str0m's single-mutation rule).

use crate::sink::{Frame, Notice, Shared};
use crate::{clock, wire};
use std::collections::VecDeque;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};
use str0m::change::SdpOffer;
use str0m::channel::ChannelId;
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, IceConnectionState, Input, Output, Rtc};
use tokio::net::UdpSocket;
use tokio::sync::{mpsc, oneshot};

/// From the WebSocket handlers.
#[derive(Debug)]
pub enum Signal {
    Offer { peer: u64, sdp: String, reply: oneshot::Sender<Result<String, String>> },
    Candidate { peer: u64, candidate: String },
    Closed { peer: u64 },
}

/// Called with each `CONTROLLER` message.
pub type ControllerOut = Box<dyn FnMut(&wire::ControllerMsg) + Send>;

pub struct Inputs {
    pub signals: mpsc::UnboundedReceiver<Signal>,
    pub frames: mpsc::Receiver<Frame>,
    pub notices: mpsc::UnboundedReceiver<Notice>,
}

/// `--expect-frames`: the exit code goes to `exit` once a `CLIENT_STATS` qualifies.
pub struct Expect {
    pub frames: u32,
    pub exit: mpsc::UnboundedSender<i32>,
}

struct Peer {
    id: u64,
    rtc: Rtc,
    video: Option<ChannelId>,
    control: Option<ChannelId>,
    timeout: Instant,
}

pub struct RtcTask {
    socket: UdpSocket,
    port: u16,
    lan: Option<IpAddr>,
    shared: Arc<Shared>,
    peer: Option<Peer>,
    events: VecDeque<Event>,
    controller: ControllerOut,
    expect: Option<Expect>,
    msg: Vec<u8>,
}

/// Binds the WebRTC socket on all interfaces.
pub async fn bind(port: u16) -> std::io::Result<UdpSocket> {
    UdpSocket::bind((Ipv4Addr::UNSPECIFIED, port)).await
}

impl RtcTask {
    pub fn new(socket: UdpSocket, lan: Option<IpAddr>, shared: Arc<Shared>, controller: ControllerOut, expect: Option<Expect>) -> Self {
        let port = socket.local_addr().map(|a| a.port()).unwrap_or(0);
        Self { socket, port, lan, shared, peer: None, events: VecDeque::new(), controller, expect, msg: Vec::with_capacity(16384) }
    }

    /// The host candidates of 3.2.1: loopback and the LAN address, same port.
    fn local_addrs(&self) -> Vec<SocketAddr> {
        let mut v = vec![SocketAddr::new(Ipv4Addr::LOCALHOST.into(), self.port)];
        if let Some(ip) = self.lan.filter(|ip| !ip.is_loopback()) {
            v.push(SocketAddr::new(ip, self.port));
        }
        v
    }

    /// The socket is bound to the wildcard address, so the address a datagram was sent to is
    /// inferred: loopback for a loopback sender, else the LAN address.
    fn destination(&self, source: SocketAddr) -> SocketAddr {
        let ip = match (source.ip(), self.lan) {
            (IpAddr::V4(a), _) if a.is_loopback() => Ipv4Addr::LOCALHOST.into(),
            (IpAddr::V6(a), _) if a.is_loopback() => Ipv6Addr::LOCALHOST.into(),
            (_, Some(lan)) => lan,
            (_, None) => Ipv4Addr::LOCALHOST.into(),
        };
        SocketAddr::new(ip, self.port)
    }

    pub async fn run(mut self, mut inputs: Inputs) {
        let mut rbuf = vec![0u8; 2048];
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            let deadline = self.peer.as_ref().map(|p| p.timeout).unwrap_or_else(|| Instant::now() + Duration::from_secs(3600));
            // Biased: a `CONFIG` notice goes out before the key frame queued right after it.
            tokio::select! {
                biased;
                r = self.socket.recv_from(&mut rbuf) => match r {
                    Ok((n, source)) => self.on_datagram(&rbuf[..n], source),
                    Err(e) => eprintln!("rp-web: udp receive: {e}"),
                },
                _ = tokio::time::sleep_until(deadline.into()) => {
                    if let Some(p) = &mut self.peer
                        && let Err(e) = p.rtc.handle_input(Input::Timeout(Instant::now()))
                    {
                        eprintln!("rp-web: rtc timeout: {e}");
                    }
                    self.pump();
                }
                Some(s) = inputs.signals.recv() => self.on_signal(s),
                Some(n) = inputs.notices.recv() => self.on_notice(n),
                Some(f) = inputs.frames.recv() => self.send_frame(f),
                _ = tick.tick() => self.send_agent_stats(),
            }
        }
    }

    fn on_datagram(&mut self, data: &[u8], source: SocketAddr) {
        let destination = self.destination(source);
        let Some(p) = &mut self.peer else { return };
        let Ok(contents) = data.try_into() else { return };
        let input = Input::Receive(Instant::now(), Receive { proto: Protocol::Udp, source, destination, contents });
        if !p.rtc.accepts(&input) {
            return;
        }
        if let Err(e) = p.rtc.handle_input(input) {
            eprintln!("rp-web: rtc input: {e}");
        }
        self.pump();
    }

    /// Drains `poll_output` to `Timeout`: datagrams go out, events are queued for `pump`.
    fn drain(&mut self) {
        let Some(p) = &mut self.peer else { return };
        loop {
            match p.rtc.poll_output() {
                Ok(Output::Timeout(t)) => {
                    p.timeout = t;
                    return;
                }
                Ok(Output::Transmit(t)) => {
                    // UDP sends do not block in practice. A full socket buffer loses the
                    // datagram, which SCTP and ICE recover from.
                    let _ = self.socket.try_send_to(&t.contents, t.destination);
                }
                Ok(Output::Event(e)) => self.events.push_back(e),
                Err(e) => {
                    eprintln!("rp-web: rtc: {e}");
                    return self.drop_peer("rtc error");
                }
            }
        }
    }

    /// Drains, then handles every queued event. Handlers that mutate drain again themselves.
    fn pump(&mut self) {
        self.drain();
        while let Some(e) = self.events.pop_front() {
            self.on_event(e);
        }
    }

    fn drop_peer(&mut self, why: &str) {
        self.events.clear();
        if let Some(p) = self.peer.take() {
            eprintln!("rp-web: browser {} gone ({why})", p.id);
            self.shared.lock().gate.peer_gone();
            // Release whatever the browser held: a stick or button must not stay pressed.
            (self.controller)(&wire::ControllerMsg::default());
        }
    }

    fn on_signal(&mut self, s: Signal) {
        match s {
            Signal::Offer { peer, sdp, reply } => {
                let r = self.accept_offer(peer, &sdp);
                if let Err(e) = &r {
                    eprintln!("rp-web: offer from browser {peer}: {e}");
                }
                let _ = reply.send(r);
            }
            Signal::Candidate { peer, candidate } => {
                let Some(p) = self.peer.as_mut().filter(|p| p.id == peer) else { return };
                // Chrome's mDNS `.local` names do not parse: skipped, the browser's checks
                // reach our host candidates and str0m learns a peer-reflexive address.
                if let Ok(c) = Candidate::from_sdp_string(&candidate) {
                    p.rtc.add_remote_candidate(c);
                    self.pump();
                }
            }
            Signal::Closed { peer } => {
                if self.peer.as_ref().is_some_and(|p| p.id == peer) {
                    self.drop_peer("signalling closed");
                }
            }
        }
    }

    fn accept_offer(&mut self, id: u64, sdp: &str) -> Result<String, String> {
        self.drop_peer("replaced by a new offer");
        let offer = SdpOffer::from_sdp_string(sdp).map_err(|e| format!("bad offer: {e}"))?;
        let mut rtc = Rtc::builder().set_sctp_max_buffered_amount(1 << 20).build(Instant::now());
        for addr in self.local_addrs() {
            match Candidate::host(addr, "udp") {
                Ok(c) => {
                    rtc.add_local_candidate(c);
                }
                Err(e) => eprintln!("rp-web: candidate {addr}: {e}"),
            }
        }
        let answer = rtc.sdp_api().accept_offer(offer).map_err(|e| format!("cannot answer: {e}"));
        self.peer = Some(Peer { id, rtc, video: None, control: None, timeout: Instant::now() });
        self.pump();
        let answer = answer?;
        eprintln!("rp-web: browser {id} offered, answered");
        Ok(answer.to_sdp_string())
    }

    fn on_event(&mut self, e: Event) {
        match e {
            Event::ChannelOpen(cid, label) => {
                let Some(p) = &mut self.peer else { return };
                match label.as_str() {
                    "video" => p.video = Some(cid),
                    "control" => {
                        p.control = Some(cid);
                        self.on_control_open();
                    }
                    other => eprintln!("rp-web: ignoring channel {other:?}"),
                }
            }
            Event::ChannelData(d) => {
                if self.peer.as_ref().and_then(|p| p.control) != Some(d.id) {
                    return;
                }
                let received = clock::now_us();
                if let Some(m) = wire::decode_control(&d.data) {
                    self.on_control(m, received);
                }
            }
            Event::ChannelClose(cid) => {
                if self.peer.as_ref().is_some_and(|p| p.control == Some(cid) || p.video == Some(cid)) {
                    self.drop_peer("channel closed");
                }
            }
            Event::IceConnectionStateChange(IceConnectionState::Disconnected) => self.drop_peer("ice disconnected"),
            Event::IceConnectionStateChange(s) => eprintln!("rp-web: ice {s:?}"),
            Event::Connected => eprintln!("rp-web: browser connected (dtls up)"),
            _ => {}
        }
    }

    /// 3.4: send `CONFIG` if configured, then `need_idr`, gate closed. Also `STATE`.
    fn on_control_open(&mut self) {
        eprintln!("rp-web: control channel open");
        self.send_config();
        self.send_state();
        let mut s = self.shared.lock();
        let next = s.next_seq;
        s.gate.peer_open(next);
    }

    fn on_control(&mut self, m: wire::Control, received_us: u64) {
        match m {
            wire::Control::Ping { t0 } => {
                let t2 = clock::now_us();
                self.write_control(&wire::encode_pong(t0, received_us, t2));
            }
            wire::Control::IdrRequest { .. } => {
                let mut s = self.shared.lock();
                s.counters.idr_requests += 1;
                let next = s.next_seq;
                s.gate.raise(next);
            }
            wire::Control::DecodedOk { config_id, frame_seq } => {
                let mut s = self.shared.lock();
                if s.config.as_ref().is_some_and(|c| c.id == config_id) {
                    s.gate.decoded_ok(frame_seq);
                }
            }
            wire::Control::ClientStats(c) => self.on_client_stats(&c),
            wire::Control::Controller(c) => (self.controller)(&c),
        }
    }

    fn on_client_stats(&mut self, c: &wire::ClientStats) {
        let stages: String = ["agent", "net", "decode", "draw", "total"]
            .iter()
            .zip(c.stages)
            .map(|(name, [p50, p95])| format!(" {name} {:.1}/{:.1}", f64::from(p50) / 1000.0, f64::from(p95) / 1000.0))
            .collect();
        eprintln!(
            "client: drawn {} received {} decoded {} dropped {} errors {} | {} {} {} | offset {:.1} ms rtt {:.1} ms | p50/p95 ms{stages}",
            c.frames_drawn,
            c.frames_received,
            c.frames_decoded,
            c.frames_dropped,
            c.decode_errors,
            if c.worker() { "worker" } else { "main" },
            if c.hardware() { "hardware" } else { "any" },
            if c.synced() { "synced" } else { "syncing" },
            c.clock_offset_us as f64 / 1000.0,
            f64::from(c.rtt_us) / 1000.0,
        );
        if let Some(x) = &self.expect
            && c.frames_drawn >= x.frames
            && c.synced()
            && c.total_p50() > 0
        {
            let _ = x.exit.send(0);
        }
    }

    fn on_notice(&mut self, n: Notice) {
        match n {
            Notice::Config => {
                self.send_config();
                // `configure()` already raised the gate under the lock (3.4 table).
            }
            Notice::State => self.send_state(),
        }
    }

    fn send_config(&mut self) {
        let msg = {
            let s = self.shared.lock();
            let Some(c) = &s.config else { return };
            wire::encode_config(c.id, c.codec, s.fps, c.width, c.height, &c.codec_string, &c.header)
        };
        self.write_control(&msg);
    }

    fn send_state(&mut self) {
        let msg = {
            let s = self.shared.lock();
            wire::encode_state(s.stream_state.0, &s.stream_state.1)
        };
        self.write_control(&msg);
    }

    fn send_agent_stats(&mut self) {
        let Some(p) = &mut self.peer else { return };
        let buffered = match p.video.and_then(|v| p.rtc.channel(v)) {
            Some(mut ch) => ch.buffered_amount(),
            None => 0,
        };
        let stats = {
            let s = self.shared.lock();
            let c = &s.counters;
            wire::AgentStats {
                frames_submitted: c.frames_submitted as u32,
                frames_sent: c.frames_sent as u32,
                frames_dropped: c.frames_dropped as u32,
                idr_requests: c.idr_requests as u32,
                buffered_amount: u32::try_from(buffered).unwrap_or(u32::MAX),
            }
        };
        self.write_control(&stats.encode());
    }

    /// One write on the control channel, then a drain. Reliable: a refused write is logged.
    fn write_control(&mut self, msg: &[u8]) {
        let Some(p) = &mut self.peer else { return };
        let Some(cid) = p.control else { return };
        let Some(mut ch) = p.rtc.channel(cid) else { return };
        match ch.write(true, msg) {
            Ok(true) => {}
            Ok(false) => eprintln!("rp-web: control message 0x{:02x} refused (buffer full)", msg[0]),
            Err(e) => eprintln!("rp-web: control write: {e}"),
        }
        self.pump();
    }

    /// Fragments one AU onto the video channel (3.4 send rules). A refused write abandons the
    /// rest of the AU, counts a drop and raises `need_idr`.
    fn send_frame(&mut self, f: Frame) {
        let video = self.peer.as_ref().filter(|p| p.control.is_some()).and_then(|p| p.video);
        let Some(video) = video else {
            self.shared.drop_and_raise();
            return;
        };
        let count = wire::frag_count(f.au.len());
        let mut h = wire::FragHeader {
            key: f.key,
            config_id: f.config_id,
            frame_seq: f.frame_seq,
            arrival_us: f.arrival_us,
            agent_delay_us: 0,
            au_len: 0,
            frag_index: 0,
            frag_count: 0,
            frame_index: f.frame_index,
        };
        let mut msg = std::mem::take(&mut self.msg);
        let mut sent = true;
        for i in 0..count {
            h.agent_delay_us = u32::try_from(clock::now_us().saturating_sub(f.arrival_us)).unwrap_or(u32::MAX);
            wire::write_fragment(&mut msg, &h, &f.au, i);
            let ok = match self.peer.as_mut().filter(|p| p.video == Some(video)).and_then(|p| p.rtc.channel(video)) {
                Some(mut ch) => matches!(ch.write(true, &msg), Ok(true)),
                None => false,
            };
            self.pump();
            if !ok {
                sent = false;
                break;
            }
        }
        self.msg = msg;
        if sent {
            self.shared.lock().counters.frames_sent += 1;
        } else {
            self.shared.drop_and_raise();
        }
    }
}
