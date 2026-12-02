//! Link through its interface, against [`FakeConsole`]: a scripted peer that answers the Takion
//! and stream handshakes and reads back what Link transmitted.

use super::*;
use crate::stream::fake_console::{config, FakeConsole, MTU};
use crate::stream::io::{Configure, InputTx, LinkFacts, NetSample};
use crate::SessionEvent;
use rp_proto::takion::{EXPECT_TIMEOUT_US, SEND_BUFFER_SIZE};

/// Records every datagram Link transmits. Link calls nothing else on its io.
#[derive(Default)]
struct ScriptIo {
    sent: Vec<Vec<u8>>,
}

impl StreamIo for ScriptIo {
    fn transmit(&mut self, datagram: &[u8]) {
        self.sent.push(datagram.to_vec());
    }
    fn frame(&mut self, _: &rp_proto::frame::Frame<'_>) {
        unreachable!("Link hands AV up, never to io");
    }
    fn audio(&mut self, _: u16, _: &[u8]) {
        unreachable!("Link hands AV up, never to io");
    }
    fn configure(&mut self, _: Configure<'_>) {
        unreachable!("Link hands STREAMINFO up, never to io");
    }
    fn event(&mut self, _: SessionEvent) {
        unreachable!("Link hands rumble and triggers up, never to io");
    }
    fn sample(&mut self, _: &NetSample) {
        unreachable!("Link reports its facts to the layer above");
    }
    fn connected(&mut self, _: u64, _: InputTx) {
        unreachable!("the layer above announces the connect");
    }
    fn closing(&mut self) {
        unreachable!("the layer above runs the teardown");
    }
    fn mic(&mut self, _: &mut Vec<MicPacket>) -> bool {
        unreachable!("the layer above polls the mic");
    }
}

/// What reached the layer above, owned so a test can compare it. On `Connected` it asks for an
/// IDR, as MediaRx does.
#[derive(Default)]
struct Above {
    seen: Vec<String>,
}

impl Above {
    fn on(&mut self, ev: LinkEvent<'_>, asks: &mut Vec<Ask>) {
        self.seen.push(match ev {
            LinkEvent::StreamInfo(si) => format!("StreamInfo {} profiles", si.video_profiles.len()),
            LinkEvent::Connected => {
                asks.push(Ask::Idr);
                "Connected".into()
            }
            LinkEvent::Av { .. } => "Av".into(),
            LinkEvent::Rumble(r) => format!("{r:?}"),
            LinkEvent::Triggers(_) => "Triggers".into(),
            LinkEvent::Acked { seq } => format!("Acked {seq}"),
            LinkEvent::Sending(a) => format!("Sending {a:?}"),
        });
    }

    fn take(&mut self) -> Vec<String> {
        std::mem::take(&mut self.seen)
    }
}

/// A Link, the console it talks to, and what reached the layer above.
struct Peer {
    link: Link,
    console: FakeConsole,
    io: ScriptIo,
    above: Above,
}

impl Peer {
    fn new(path_mtu: usize) -> Self {
        Self { link: Link::new(config(path_mtu)).unwrap(), console: FakeConsole::new(), io: ScriptIo::default(), above: Above::default() }
    }

    /// One datagram from the console at `now_us`, then the work it produced: what the driver
    /// does after a `recv`.
    fn feed(&mut self, now_us: u64, mut d: Vec<u8>) -> Result<(), End> {
        let above = &mut self.above;
        self.link.datagram(now_us, &mut d, &mut self.io, &mut |ev, _: &mut ScriptIo, asks: &mut Vec<Ask>| above.on(ev, asks));
        self.work(now_us)
    }

    fn work(&mut self, now_us: u64) -> Result<(), End> {
        let above = &mut self.above;
        self.link.work(now_us, &mut self.io, &mut |ev, _: &mut ScriptIo, asks: &mut Vec<Ask>| above.on(ev, asks))
    }

    fn sent(&mut self) -> Vec<String> {
        self.console.read(std::mem::take(&mut self.io.sent))
    }

    /// Takion up, BIG out, BANG in.
    fn through_bang(&mut self) {
        self.link.connect(0, &mut self.io);
        assert_eq!(self.sent(), ["INIT"]);
        let d = self.console.init_ack();
        self.feed(1_000, d).unwrap();
        assert_eq!(self.sent(), ["COOKIE"]);
        let d = self.console.cookie_ack();
        self.feed(2_000, d).unwrap();
        let d = self.console.bang(false);
        self.feed(3_000, d).unwrap();
    }

    /// Through STREAMINFO: the stream handshake has finished at 4 ms.
    fn connected(&mut self) {
        self.through_bang();
        let d = self.console.streaminfo();
        self.feed(4_000, d).unwrap();
        assert!(self.link.is_connected());
        self.sent();
        self.above.take();
    }
}

/// INIT, COOKIE, BIG; then BANG installs the keys and STREAMINFO finishes the handshake: its
/// three replies, then the IDR asked for at connect. STREAMINFO goes up before `Connected`.
#[test]
fn the_handshake_sends_its_messages_in_order_and_asks_go_out_at_connect() {
    let mut p = Peer::new(MTU);
    p.link.connect(0, &mut p.io);
    assert_eq!(p.sent(), ["INIT"]);
    let d = p.console.init_ack();
    p.feed(1_000, d).unwrap();
    assert_eq!(p.sent(), ["COOKIE"]);
    assert!(p.link.next_wake().is_some(), "COOKIE is retried on a timer");
    let d = p.console.cookie_ack();
    p.feed(2_000, d).unwrap();
    assert_eq!(p.sent(), ["Big"]);
    assert!(!p.link.is_connected());

    let d = p.console.bang(false);
    p.feed(3_000, d).unwrap();
    assert_eq!(p.sent(), ["DATA_ACK"]);
    assert_eq!(p.above.take(), Vec::<String>::new());

    let d = p.console.streaminfo();
    p.feed(4_000, d).unwrap();
    assert!(p.link.is_connected());
    assert_eq!(p.above.take(), ["StreamInfo 1 profiles", "Connected", "Sending Idr"]);
    assert_eq!(p.sent(), ["DATA_ACK", "StreamInfoAck", "ControllerConnection", "StreamInfo", "IdrRequest"]);
}

#[test]
fn big_is_fragmented_to_the_path_mtu() {
    for (mtu, pieces) in [(MTU, 1), (700, 3), (500, 4)] {
        let mut p = Peer::new(mtu);
        p.link.connect(0, &mut p.io);
        p.sent();
        let d = p.console.init_ack();
        p.feed(1_000, d).unwrap();
        let d = p.console.cookie_ack();
        p.feed(2_000, d).unwrap();
        let sent = p.io.sent.iter().skip(1).map(Vec::len).collect::<Vec<_>>();
        assert!(sent.iter().all(|&n| n <= mtu - 50), "mtu {mtu}: pieces of {sent:?} B");
        let name = if pieces == 1 { "Big".to_string() } else { format!("Big in {pieces}") };
        assert_eq!(p.sent()[1..], [name], "mtu {mtu}");
    }
}

/// A BANG whose signature is not the handshake key's ends the stream as a handshake error.
#[test]
fn a_bad_bang_is_rejected() {
    let mut p = Peer::new(MTU);
    p.link.connect(0, &mut p.io);
    p.sent();
    let d = p.console.init_ack();
    p.feed(1_000, d).unwrap();
    let d = p.console.cookie_ack();
    p.feed(2_000, d).unwrap();
    let d = p.console.bang(true);
    assert_eq!(p.feed(3_000, d), Err(End::Handshake(StreamError::BadSignature)));
    assert!(!p.link.is_connected());
}

/// Section 13, change 4: a Takion handshake that gives up in its timer ends the stream from
/// `poll`, in the top half of that pass. It used to be queued and seen only after the `recv`.
#[test]
fn a_takion_handshake_that_gives_up_ends_the_stream_in_poll() {
    let mut p = Peer::new(MTU);
    p.link.connect(0, &mut p.io);
    assert_eq!(p.sent(), ["INIT"]);
    for i in 1..3 {
        let t = i * EXPECT_TIMEOUT_US;
        assert_eq!(p.link.next_wake(), Some(t));
        assert_eq!(p.link.poll(t - 1, &mut p.io), Ok(()));
        assert_eq!(p.link.poll(t, &mut p.io), Ok(()));
        assert_eq!(p.sent(), ["INIT"], "try {}", i + 1);
    }
    let t = 3 * EXPECT_TIMEOUT_US;
    assert_eq!(p.link.poll(t, &mut p.io), Err(End::TakionClosed { err: TakionError::HandshakeTimeout, connected: false }));
    assert_eq!(p.sent(), Vec::<String>::new());
    assert_eq!(p.work(t), Ok(()), "nothing was left for the bottom half");
    assert_eq!(p.link.state(), TakionState::Closed);
}

/// No heartbeat before connect; then one a second, and the ack of its seq goes up.
#[test]
fn heartbeat_once_a_second_from_connect_and_its_ack_goes_up() {
    let mut p = Peer::new(MTU);
    p.through_bang();
    assert_eq!(p.link.heartbeat(10_000_000, &mut p.io), Ok(None), "not connected");
    let d = p.console.streaminfo();
    p.feed(4_000, d).unwrap();
    p.sent();
    p.above.take();
    let hb_at = 4_000 + 1_000_000;
    assert!(p.link.next_wake().is_some_and(|w| w <= hb_at));
    assert_eq!(p.link.heartbeat(hb_at - 1, &mut p.io), Ok(None));
    let seq = p.link.heartbeat(hb_at, &mut p.io).unwrap().expect("due");
    assert_eq!(p.sent(), ["Heartbeat"]);
    assert_eq!(p.link.heartbeat(hb_at + 999_999, &mut p.io), Ok(None));
    assert!(p.link.heartbeat(hb_at + 1_000_000, &mut p.io).unwrap().is_some_and(|s| s == seq + 1));
    p.sent();

    let d = p.console.ack(seq);
    p.feed(hb_at + 1_200_000, d).unwrap();
    let acked = p.above.take();
    assert_eq!(acked.last().map(String::as_str), Some(format!("Acked {seq}").as_str()), "{acked:?}");
    assert!(!acked.contains(&format!("Acked {}", seq + 1)), "{acked:?}");
}

/// Queued asks go out with the next work, in the order they were queued, each announced first.
#[test]
fn queued_asks_go_out_in_order_with_the_next_work() {
    let mut p = Peer::new(MTU);
    p.connected();
    p.link.queue([Ask::Corrupt { from: 2, to: 3 }, Ask::Idr]);
    assert_eq!(p.sent(), Vec::<String>::new(), "nothing until the work runs");
    p.work(5_000).unwrap();
    assert_eq!(p.above.take(), ["Sending Corrupt { from: 2, to: 3 }", "Sending Idr"]);
    assert_eq!(p.sent(), ["CorruptFrame", "IdrRequest"]);
}

/// Congestion reports start with BIG; `report` builds them and Link counts what they said.
#[test]
fn congestion_reports_start_once_takion_connected() {
    let mut p = Peer::new(MTU);
    p.link.connect(0, &mut p.io);
    let none = p.link.congestion(&mut p.io, |_| panic!("no congestion control before Takion connects"));
    assert_eq!(none, None);
    p.answer_through_bang();
    let packet = CongestionPacket { word_0: 0, received: 90, lost: 2 };
    p.sent();
    assert_eq!(p.link.congestion(&mut p.io, |_| None), None, "not due");
    assert_eq!(p.sent(), Vec::<String>::new());
    assert_eq!(p.link.congestion(&mut p.io, |_| Some(packet)), Some(Loss { lost: 2, received: 90 }));
    assert_eq!(p.sent(), ["CONGESTION"]);
}

impl Peer {
    /// `through_bang` after `connect` already ran.
    fn answer_through_bang(&mut self) {
        self.sent();
        let d = self.console.init_ack();
        self.feed(1_000, d).unwrap();
        let d = self.console.cookie_ack();
        self.feed(2_000, d).unwrap();
        let d = self.console.bang(false);
        self.feed(3_000, d).unwrap();
    }
}

/// A DISCONNECT is owed once the handshake finished, unless the console ended the stream or
/// the socket failed. Before connect, nothing is sent.
#[test]
fn disconnect_is_sent_only_when_owed() {
    let mut p = Peer::new(MTU);
    p.through_bang();
    p.sent();
    assert!(!p.link.disconnect(5_000, &End::Stopped { connected: false }, &mut p.io));
    assert_eq!(p.sent(), Vec::<String>::new());

    let mut p = Peer::new(MTU);
    p.connected();
    assert!(!p.link.disconnect(5_000, &End::RecvFailed { msg: "refused".into(), connected: true }, &mut p.io));
    assert_eq!(p.sent(), Vec::<String>::new());
    assert!(p.link.disconnect(5_000, &End::Stopped { connected: true }, &mut p.io));
    assert_eq!(p.sent(), ["Disconnect"]);
    p.link.close();
    assert!(p.link.disconnect(6_000, &End::Stopped { connected: true }, &mut p.io), "owed, though Takion refuses it now");
    assert_eq!(p.sent(), Vec::<String>::new());

    let mut p = Peer::new(MTU);
    p.connected();
    let d = p.console.disconnect();
    let end = p.feed(5_000, d).unwrap_err();
    assert_eq!(end, End::ConsoleClosed { reason: "Client Disconnecting".into(), connected: true });
    p.sent();
    assert!(!p.link.disconnect(5_000, &end, &mut p.io));
    assert_eq!(p.sent(), Vec::<String>::new());
}

/// A console that stops acking: sends past the resend buffer's capacity go out once and are
/// counted as untracked, never an error.
#[test]
fn sends_past_a_full_resend_buffer_are_untracked_not_errors() {
    let mut p = Peer::new(MTU);
    p.connected();
    assert_eq!(p.link.untracked(), 0);
    let n = SEND_BUFFER_SIZE + 10;
    p.link.queue(std::iter::repeat_n(Ask::Idr, n));
    assert_eq!(p.work(5_000), Ok(()));
    assert_eq!(p.sent().len(), n);
    assert!(p.link.untracked() > 10, "untracked {}", p.link.untracked());
}

/// Since PR 5 the link measures what it sends: the round trip from a heartbeat to its ack (an
/// ack of anything else does not count), and each IDR request as it goes out.
#[test]
fn the_link_measures_the_heartbeat_round_trip_and_counts_idr_requests() {
    let mut p = Peer::new(MTU);
    p.connected();
    assert_eq!(p.link.facts(), LinkFacts { rtt_us: None, idr_requests: 1, untracked: 0 }, "the connect-time IDR");
    let hb_at = 4_000 + 1_000_000;
    let seq = p.link.heartbeat(hb_at, &mut p.io).unwrap().expect("due");
    let d = p.console.ack(seq - 1);
    p.feed(hb_at + 10_000, d).unwrap();
    assert_eq!(p.link.facts().rtt_us, None, "an earlier message's ack");
    let d = p.console.ack(seq);
    p.feed(hb_at + 23_000, d).unwrap();
    assert_eq!(p.link.facts().rtt_us, Some(23_000));
    p.link.queue([Ask::Corrupt { from: 1, to: 2 }, Ask::Idr, Ask::Idr]);
    p.work(hb_at + 30_000).unwrap();
    assert_eq!(p.link.facts(), LinkFacts { rtt_us: Some(23_000), idr_requests: 3, untracked: 0 });
}

#[test]
fn fps_change_and_unknown_types_are_odd_the_rest_are_not() {
    use rp_proto::proto::PayloadType;
    assert!(super::odd_type(PayloadType::FpsChange as i32));
    assert!(super::odd_type(77));
    assert!(!super::odd_type(PayloadType::Heartbeat as i32));
    assert_eq!(super::hex_prefix(&[0x0a, 0xff, 1], 2), "0aff");
}
