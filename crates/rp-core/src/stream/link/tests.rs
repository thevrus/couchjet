//! Link through its interface, against [`FakeConsole`]: a scripted peer that answers the Takion
//! and stream handshakes and reads back what Link transmitted.

use super::*;
use crate::stream::io::Configure;
use crate::SessionEvent;
use prost::Message as _;
use rp_proto::gkcrypt::INDEX_REMOTE;
use rp_proto::proto::{BangPayload, PayloadType, ResolutionPayload, StreamInfoPayload, TakionMessage};
use rp_proto::stream::Codec;
use rp_proto::takion::{
    encode_cookie_ack, encode_data, encode_data_ack, encode_init_ack, packet_mac, parse_message, InitPayload, A_RWND,
    CHUNK_TYPE_COOKIE, CHUNK_TYPE_DATA, CHUNK_TYPE_DATA_ACK, CHUNK_TYPE_INIT, COOKIE_SIZE, EXPECT_TIMEOUT_US,
    INBOUND_STREAMS, OUTBOUND_STREAMS, PACKET_BASE_TYPE_MASK, PACKET_TYPE_CONGESTION, PACKET_TYPE_CONTROL,
    SEND_BUFFER_SIZE,
};
use rp_proto::target::Target;

const HK: [u8; 16] = [0x83, 0xcf, 0x93, 0x1a, 0x6a, 0xa7, 0x69, 0xa6, 0xc4, 0x48, 0x5d, 0x19, 0xc1, 0x5c, 0xcc, 0x52];
const CLIENT_KEY: [u8; 32] = [7; 32];
const CONSOLE_TAG: u32 = 0x5eed_0001;
const MTU: usize = 1454;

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

fn config(path_mtu: usize) -> LinkConfig {
    LinkConfig {
        session_id: "ABCDEFGHIJKLMNOPQRSTUVWXYZ".into(),
        launch_spec: LaunchSpec {
            target: Target::Ps5_1,
            width: 1920,
            height: 1080,
            max_fps: 60,
            codec: Codec::H265,
            bw_kbps_sent: 15000,
            mtu: 1454,
            rtt_ms: 1,
        },
        rpcrypt: RpCrypt::init_auth(Target::Ps5_1, &[1; 16], &[2; 16]).unwrap(),
        handshake_key: HK,
        ecdh: Ecdh::from_private_bytes(&CLIENT_KEY).unwrap(),
        tag: 0x1234_5678,
        takion_version: 12,
        path_mtu,
        verbose: false,
    }
}

/// The console's side of one stream: its Takion tag, DATA seq and key position, and once BANG
/// went out, its half of the stream keys.
struct FakeConsole {
    /// Link's Takion tag, learned from INIT.
    client: u32,
    seq: u32,
    key_pos: u64,
    ecdh: Ecdh,
    crypt: Option<GkCrypt>,
    /// The message being reassembled from fragments.
    frag: Option<(usize, Vec<u8>)>,
}

impl FakeConsole {
    fn new() -> Self {
        let ecdh = Ecdh::from_private_bytes(&[9; 32]).unwrap();
        Self { client: 0, seq: CONSOLE_TAG, key_pos: 0, ecdh, crypt: None, frag: None }
    }

    /// Link's datagrams since the last call, by name: Takion chunks, and DATA by the payload
    /// type of the message they carry. A fragmented message is named once, with its count.
    fn read(&mut self, io: &mut ScriptIo) -> Vec<String> {
        let mut out = vec![];
        for d in std::mem::take(&mut io.sent) {
            match d[0] & PACKET_BASE_TYPE_MASK {
                PACKET_TYPE_CONGESTION => out.push("CONGESTION".into()),
                PACKET_TYPE_CONTROL => {
                    let m = parse_message(&d).unwrap();
                    match m.chunk_type {
                        CHUNK_TYPE_INIT => {
                            self.client = u32::from_be_bytes(m.payload[..4].try_into().unwrap());
                            out.push("INIT".into());
                        }
                        CHUNK_TYPE_COOKIE => out.push("COOKIE".into()),
                        CHUNK_TYPE_DATA_ACK => out.push("DATA_ACK".into()),
                        CHUNK_TYPE_DATA => out.extend(self.piece(m.chunk_flags, m.payload)),
                        t => out.push(format!("chunk {t}")),
                    }
                }
                t => out.push(format!("packet {t}")),
            }
        }
        out
    }

    /// One DATA chunk: the first piece carries the data-type byte, continuations do not.
    fn piece(&mut self, flags: u8, payload: &[u8]) -> Option<String> {
        let (n, mut msg) = match self.frag.take() {
            Some((n, mut buf)) => {
                buf.extend_from_slice(&payload[8..]);
                (n + 1, buf)
            }
            None => (1, payload[9..].to_vec()),
        };
        if flags == 0 {
            self.frag = Some((n, std::mem::take(&mut msg)));
            return None;
        }
        let m = TakionMessage::decode(&msg[..]).unwrap();
        let name = format!("{:?}", PayloadType::try_from(m.r#type).unwrap());
        Some(if n > 1 { format!("{name} in {n}") } else { name })
    }

    fn init_ack(&self) -> Vec<u8> {
        let init = InitPayload {
            tag: CONSOLE_TAG,
            a_rwnd: A_RWND,
            outbound_streams: INBOUND_STREAMS,
            inbound_streams: OUTBOUND_STREAMS,
            initial_seq_num: CONSOLE_TAG,
        };
        encode_init_ack(self.client, &init, &[0x42; COOKIE_SIZE]).to_vec()
    }

    fn cookie_ack(&self) -> Vec<u8> {
        encode_cookie_ack(self.client).to_vec()
    }

    fn advance(&mut self) -> u64 {
        let k = self.key_pos;
        self.key_pos += 64;
        k
    }

    /// One DATA message, MAC'd once the console has its keys.
    fn data(&mut self, data_type: DataType, payload: &[u8]) -> Vec<u8> {
        let k = self.advance();
        let mut b = vec![0u8; 1 + 0x10 + 9 + payload.len()];
        let n = encode_data(&mut b, self.client, k, 1, self.seq, 1, Some(data_type as u8), payload).unwrap();
        b.truncate(n);
        self.seq += 1;
        packet_mac(self.crypt.as_mut(), &mut b, k).unwrap();
        b
    }

    fn message(&mut self, m: TakionMessage) -> Vec<u8> {
        self.data(DataType::Protobuf, &m.encode_to_vec())
    }

    /// BANG, signed with the handshake key unless `bad_sig`. The console's keys are ready after it.
    fn bang(&mut self, bad_sig: bool) -> Vec<u8> {
        let sig = if bad_sig { vec![0; 32] } else { self.ecdh.public_key_sig(&HK).to_vec() };
        let m = TakionMessage {
            r#type: PayloadType::Bang as i32,
            bang_payload: Some(BangPayload {
                server_version: 12,
                token: 0,
                encrypted_key_accepted: true,
                version_accepted: true,
                session_key: String::new(),
                ecdh_pub_key: Some(self.ecdh.public_key().to_vec()),
                ecdh_sig: Some(sig),
                ..Default::default()
            }),
            ..Default::default()
        };
        let d = self.message(m);
        let client_pub = Ecdh::from_private_bytes(&CLIENT_KEY).unwrap().public_key().to_vec();
        let secret = self.ecdh.derive_secret(&client_pub).unwrap();
        self.crypt = Some(GkCrypt::new(INDEX_REMOTE, &HK, &secret));
        d
    }

    fn streaminfo(&mut self) -> Vec<u8> {
        self.message(TakionMessage {
            r#type: PayloadType::StreamInfo as i32,
            stream_info_payload: Some(StreamInfoPayload {
                resolution: vec![ResolutionPayload { width: 1920, height: 1080, video_header: vec![0, 0, 0, 1, 0x40] }],
                audio_header: vec![3; 14],
                ..Default::default()
            }),
            ..Default::default()
        })
    }

    fn disconnect(&mut self) -> Vec<u8> {
        self.data(DataType::Protobuf, &proto::disconnect().payload)
    }

    /// Acknowledges every DATA message up to `seq`.
    fn ack(&mut self, seq: u32) -> Vec<u8> {
        let k = self.advance();
        let mut b = encode_data_ack(self.client, k, seq, A_RWND);
        packet_mac(self.crypt.as_mut(), &mut b, k).unwrap();
        b.to_vec()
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
        self.console.read(&mut self.io)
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
