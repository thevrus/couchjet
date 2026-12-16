//! [`FakeConsole`]: a scripted peer for the Link and Stream tests. It answers the Takion and
//! stream handshakes, sends the console's DATA, acks and AV, and reads back what the client
//! transmitted.

use super::link::LinkConfig;
use prost::Message as _;
use rp_proto::ecdh::Ecdh;
use rp_proto::gkcrypt::{GkCrypt, INDEX_REMOTE};
use rp_proto::proto::{BangPayload, PayloadType, ResolutionPayload, StreamInfoPayload, TakionMessage};
use rp_proto::rpcrypt::RpCrypt;
use rp_proto::stream::{self as proto, Codec, LaunchSpec};
use rp_proto::packet::{packet_mac, PacketCrypto, PACKET_BASE_TYPE_MASK, PACKET_TYPE_CONGESTION, PACKET_TYPE_CONTROL};
use rp_proto::takion::{
    encode_cookie_ack, encode_data, encode_data_ack, encode_init_ack, parse_message, DataType, InitPayload, A_RWND,
    CHUNK_TYPE_COOKIE, CHUNK_TYPE_DATA, CHUNK_TYPE_DATA_ACK, CHUNK_TYPE_INIT, COOKIE_SIZE, CRYPT_BLOCK_SIZE,
    INBOUND_STREAMS, OUTBOUND_STREAMS,
};
use rp_proto::target::Target;

pub(crate) const HK: [u8; 16] = [0x83, 0xcf, 0x93, 0x1a, 0x6a, 0xa7, 0x69, 0xa6, 0xc4, 0x48, 0x5d, 0x19, 0xc1, 0x5c, 0xcc, 0x52];
pub(crate) const CLIENT_KEY: [u8; 32] = [7; 32];
pub(crate) const CONSOLE_TAG: u32 = 0x5eed_0001;
pub(crate) const MTU: usize = 1454;
/// Bytes of one audio unit in [`FakeConsole::audio`].
pub(crate) const AUDIO_UNIT: usize = 120;

pub(crate) fn config(path_mtu: usize) -> LinkConfig {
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
        takion_version: rp_proto::av::AvVersion::V12,
        path_mtu,
        verbose: false,
    }
}

/// The console's side of one stream: its Takion tag, DATA seq and key position, and once BANG
/// went out, its half of the stream keys.
pub(crate) struct FakeConsole {
    /// The client's Takion tag, learned from INIT.
    client: u32,
    seq: u32,
    key_pos: u64,
    ecdh: Ecdh,
    crypt: Option<GkCrypt>,
    /// The message being reassembled from fragments.
    frag: Option<(usize, Vec<u8>)>,
}

impl FakeConsole {
    pub(crate) fn new() -> Self {
        let ecdh = Ecdh::from_private_bytes(&[9; 32]).unwrap();
        Self { client: 0, seq: CONSOLE_TAG, key_pos: 0, ecdh, crypt: None, frag: None }
    }

    /// The client's datagrams, by name: Takion chunks, and DATA by the payload type of the
    /// message they carry. A fragmented message is named once, with its count.
    pub(crate) fn read(&mut self, sent: impl IntoIterator<Item = Vec<u8>>) -> Vec<String> {
        let mut out = vec![];
        for d in sent {
            out.extend(self.name(&d));
        }
        out
    }

    /// One client datagram by name; None for a fragment that does not end a message.
    pub(crate) fn name(&mut self, d: &[u8]) -> Option<String> {
        match d[0] & PACKET_BASE_TYPE_MASK {
            PACKET_TYPE_CONGESTION => Some("CONGESTION".into()),
            PACKET_TYPE_CONTROL => {
                let m = parse_message(d).unwrap();
                match m.chunk_type {
                    CHUNK_TYPE_INIT => {
                        self.client = u32::from_be_bytes(m.payload[..4].try_into().unwrap());
                        Some("INIT".into())
                    }
                    CHUNK_TYPE_COOKIE => Some("COOKIE".into()),
                    CHUNK_TYPE_DATA_ACK => Some("DATA_ACK".into()),
                    CHUNK_TYPE_DATA => self.piece(m.chunk_flags, m.payload),
                    t => Some(format!("chunk {t}")),
                }
            }
            t => Some(format!("packet {t}")),
        }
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

    pub(crate) fn init_ack(&self) -> Vec<u8> {
        let init = InitPayload {
            tag: CONSOLE_TAG,
            a_rwnd: A_RWND,
            outbound_streams: INBOUND_STREAMS,
            inbound_streams: OUTBOUND_STREAMS,
            initial_seq_num: CONSOLE_TAG,
        };
        encode_init_ack(self.client, &init, &[0x42; COOKIE_SIZE]).to_vec()
    }

    pub(crate) fn cookie_ack(&self) -> Vec<u8> {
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
    pub(crate) fn bang(&mut self, bad_sig: bool) -> Vec<u8> {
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

    /// STREAMINFO with one profile of `width` x `height`.
    pub(crate) fn streaminfo_of(&mut self, width: u32, height: u32) -> Vec<u8> {
        self.message(TakionMessage {
            r#type: PayloadType::StreamInfo as i32,
            stream_info_payload: Some(StreamInfoPayload {
                resolution: vec![ResolutionPayload { width, height, video_header: vec![0, 0, 0, 1, 0x40] }],
                audio_header: vec![3; 14],
                ..Default::default()
            }),
            ..Default::default()
        })
    }

    pub(crate) fn streaminfo(&mut self) -> Vec<u8> {
        self.streaminfo_of(1920, 1080)
    }

    pub(crate) fn disconnect(&mut self) -> Vec<u8> {
        self.data(DataType::Protobuf, &proto::disconnect().payload)
    }

    /// Acknowledges every DATA message up to `seq`.
    pub(crate) fn ack(&mut self, seq: u32) -> Vec<u8> {
        let k = self.advance();
        let mut b = encode_data_ack(self.client, k, seq, A_RWND);
        packet_mac(self.crypt.as_mut(), &mut b, k).unwrap();
        b.to_vec()
    }

    /// One audio packet (Takion v12) of a single [`AUDIO_UNIT`]-byte unit, encrypted and MAC'd
    /// with the console's keys. Call after [`Self::bang`]: the client checks it once it has
    /// its own keys, even when it arrived before them.
    pub(crate) fn audio(&mut self, frame_index: u16) -> Vec<u8> {
        let k = self.advance();
        let crypt = self.crypt.as_mut().expect("the console's keys: after bang()");
        let mut b = vec![0u8; 0x14 + AUDIO_UNIT];
        b[0] = rp_proto::packet::PACKET_TYPE_AUDIO;
        b[1..3].copy_from_slice(&frame_index.to_be_bytes());
        b[3..5].copy_from_slice(&frame_index.to_be_bytes());
        // Unit 0 of 1; the unit size, no FEC, one source unit.
        b[5..9].copy_from_slice(&(((AUDIO_UNIT as u32) << 8) | 1).to_be_bytes());
        b[9] = rp_proto::packet::AUDIO_CODEC;
        b[0xe..0x12].copy_from_slice(&(k as u32).to_be_bytes());
        crypt.decrypt(k + CRYPT_BLOCK_SIZE as u64, &mut b[0x14..]);
        packet_mac(Some(crypt), &mut b, k).unwrap();
        b
    }

    /// A one-unit video frame (Takion v12, no FEC) whose decrypted unit is `unit` (its 2-byte
    /// padding word first), encrypted and MAC'd with the console's keys. Call after [`Self::bang`].
    pub(crate) fn video(&mut self, frame_index: u16, unit: &[u8]) -> Vec<u8> {
        self.video_unit(frame_index, frame_index, (0, 1), unit)
    }

    /// Unit `index.0` of a frame of `index.1` units, no FEC, as packet `packet`.
    pub(crate) fn video_unit(&mut self, packet: u16, frame_index: u16, index: (u16, u16), unit: &[u8]) -> Vec<u8> {
        const DATA: usize = 0x15;
        let k = self.advance();
        let crypt = self.crypt.as_mut().expect("the console's keys: after bang()");
        let mut b = vec![0u8; DATA];
        b[0] = rp_proto::packet::PACKET_TYPE_VIDEO;
        b[1..3].copy_from_slice(&packet.to_be_bytes());
        b[3..5].copy_from_slice(&frame_index.to_be_bytes());
        let (i, n) = (index.0 as u32, index.1 as u32);
        b[5..9].copy_from_slice(&(i << 0x15 | (n - 1) << 0xa).to_be_bytes());
        b[0xe..0x12].copy_from_slice(&(k as u32).to_be_bytes());
        b.extend_from_slice(unit);
        crypt.encrypt(k + CRYPT_BLOCK_SIZE as u64, &mut b[DATA..]);
        packet_mac(Some(crypt), &mut b, k).unwrap();
        b
    }
}
