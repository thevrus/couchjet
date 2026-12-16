//! Hand-written `prost` types for the subset of the Takion protobuf schema
//! (proto2, package `tkproto`) used by the stream-connection handshake and its control messages.
//!
//! Field numbers and labels match the .proto. `required` fields are always encoded, like nanopb
//! does (so `type = BIG(0)` is emitted as `08 00`). Fields of `TakionMessage` not listed here are
//! skipped as unknown fields when decoding.

/// `TakionMessage.PayloadType`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, prost::Enumeration)]
#[repr(i32)]
pub enum PayloadType {
    Big = 0,
    Bang = 1,
    Info = 2,
    Heartbeat = 3,
    PacketLoss = 4,
    CorruptFrame = 5,
    Cursor = 6,
    Timer = 7,
    Disconnect = 8,
    Log = 9,
    HeaderRequest = 10,
    Debug = 11,
    Senkusha = 12,
    StreamInfo = 13,
    StreamInfoAck = 14,
    XmbCommand = 15,
    ConnectionQuality = 16,
    ClientMetric = 17,
    PlayTimeLeft = 18,
    ServerMessage = 19,
    FpsChange = 20,
    ControllerConnection = 21,
    ClientInfo = 22,
    VideoCapture = 23,
    AudioCapture = 24,
    IdrRequest = 25,
    GkTrace = 26,
    PeriodicTimestamp = 27,
    ServerSettings = 28,
    DirectMessage = 29,
    MicConnection = 30,
    TakionProtocolRequest = 31,
    TakionProtocolRequestAck = 32,
}

/// `TakionMessage`, only the payloads this crate uses.
#[derive(Clone, PartialEq, prost::Message)]
pub struct TakionMessage {
    #[prost(enumeration = "PayloadType", required, tag = "1")]
    pub r#type: i32,
    #[prost(message, optional, tag = "2")]
    pub big_payload: Option<BigPayload>,
    #[prost(message, optional, tag = "3")]
    pub bang_payload: Option<BangPayload>,
    #[prost(message, optional, tag = "6")]
    pub corrupt_payload: Option<CorruptFramePayload>,
    #[prost(message, optional, tag = "10")]
    pub disconnect_payload: Option<DisconnectPayload>,
    #[prost(message, optional, tag = "14")]
    pub senkusha_payload: Option<SenkushaPayload>,
    #[prost(message, optional, tag = "15")]
    pub stream_info_payload: Option<StreamInfoPayload>,
    #[prost(message, optional, tag = "17")]
    pub connection_quality_payload: Option<ConnectionQualityPayload>,
    #[prost(message, optional, tag = "22")]
    pub controller_connection_payload: Option<ControllerConnectionPayload>,
    #[prost(message, optional, tag = "31")]
    pub takion_protocol_request: Option<TakionProtocolRequestPayload>,
    #[prost(message, optional, tag = "32")]
    pub takion_protocol_request_ack: Option<TakionProtocolRequestAckPayload>,
}

impl TakionMessage {
    /// A message with only the required `type` field (HEARTBEAT, IDRREQUEST, STREAMINFOACK).
    pub fn of_type(t: PayloadType) -> Self {
        Self {
            r#type: t as i32,
            ..Default::default()
        }
    }
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct EventCode {
    #[prost(string, required, tag = "1")]
    pub event_code: String,
    #[prost(string, optional, tag = "2")]
    pub name: Option<String>,
    #[prost(string, optional, tag = "3")]
    pub description: Option<String>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct BigPayload {
    #[prost(uint32, required, tag = "1")]
    pub client_version: u32,
    #[prost(string, required, tag = "2")]
    pub session_key: String,
    #[prost(string, required, tag = "3")]
    pub launch_spec: String,
    #[prost(bytes = "vec", required, tag = "4")]
    pub encrypted_key: Vec<u8>,
    #[prost(bytes = "vec", optional, tag = "5")]
    pub ecdh_pub_key: Option<Vec<u8>>,
    #[prost(bytes = "vec", optional, tag = "6")]
    pub ecdh_sig: Option<Vec<u8>>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct BangPayload {
    #[prost(uint32, required, tag = "1")]
    pub server_version: u32,
    #[prost(uint32, required, tag = "2")]
    pub token: u32,
    #[prost(bool, required, tag = "3")]
    pub encrypted_key_accepted: bool,
    #[prost(bool, required, tag = "4")]
    pub version_accepted: bool,
    #[prost(string, required, tag = "5")]
    pub session_key: String,
    #[prost(message, optional, tag = "6")]
    pub extended_info: Option<EventCode>,
    #[prost(string, optional, tag = "7")]
    pub server_version_string: Option<String>,
    #[prost(bytes = "vec", optional, tag = "8")]
    pub ecdh_pub_key: Option<Vec<u8>>,
    #[prost(bytes = "vec", optional, tag = "9")]
    pub ecdh_sig: Option<Vec<u8>>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct CorruptFramePayload {
    #[prost(uint32, required, tag = "1")]
    pub start: u32,
    #[prost(uint32, required, tag = "2")]
    pub end: u32,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct DisconnectPayload {
    #[prost(string, required, tag = "1")]
    pub reason: String,
    #[prost(message, optional, tag = "2")]
    pub extended_info: Option<EventCode>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct ResolutionPayload {
    #[prost(uint32, required, tag = "1")]
    pub width: u32,
    #[prost(uint32, required, tag = "2")]
    pub height: u32,
    #[prost(bytes = "vec", required, tag = "3")]
    pub video_header: Vec<u8>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct AudioChannelPayload {
    #[prost(uint32, required, tag = "1")]
    pub audio_channel_type: u32,
    #[prost(bytes = "vec", required, tag = "2")]
    pub audio_header: Vec<u8>,
    #[prost(bool, optional, tag = "3")]
    pub is_raw_pcm: Option<bool>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct StreamInfoPayload {
    #[prost(message, repeated, tag = "1")]
    pub resolution: Vec<ResolutionPayload>,
    #[prost(bytes = "vec", required, tag = "2")]
    pub audio_header: Vec<u8>,
    #[prost(uint32, optional, tag = "3")]
    pub start_timeout: Option<u32>,
    #[prost(uint32, optional, tag = "4")]
    pub afk_timeout: Option<u32>,
    #[prost(uint32, optional, tag = "5")]
    pub afk_timeout_disconnect: Option<u32>,
    #[prost(uint32, optional, tag = "6")]
    pub congestion_control_interval: Option<u32>,
    #[prost(message, repeated, tag = "7")]
    pub audio_channel: Vec<AudioChannelPayload>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct ConnectionQualityPayload {
    #[prost(uint32, optional, tag = "1")]
    pub target_bitrate: Option<u32>,
    #[prost(uint32, optional, tag = "2")]
    pub upstream_bitrate: Option<u32>,
    #[prost(float, optional, tag = "3")]
    pub upstream_loss: Option<f32>,
    #[prost(bool, optional, tag = "4")]
    pub disable_upstream_audio: Option<bool>,
    #[prost(double, optional, tag = "5")]
    pub rtt: Option<f64>,
    #[prost(uint64, optional, tag = "6")]
    pub loss: Option<u64>,
}

/// `ControllerConnectionPayload.ControllerType`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, prost::Enumeration)]
#[repr(i32)]
pub enum ControllerType {
    NotSet = 0,
    DualShock3 = 1,
    DualShock4 = 2,
    Vita = 3,
    XInput = 4,
    Mobile = 5,
    DualSense = 6,
    Vr2Sense = 7,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct ControllerConnectionPayload {
    #[prost(int32, optional, tag = "1")]
    pub controller_id: Option<i32>,
    #[prost(bool, optional, tag = "2")]
    pub connected: Option<bool>,
    #[prost(enumeration = "ControllerType", optional, tag = "3")]
    pub controller_type: Option<i32>,
}

/// `TakionProtocolRequestPayload`. nanopb encodes the list unpacked.
#[derive(Clone, PartialEq, prost::Message)]
pub struct TakionProtocolRequestPayload {
    #[prost(uint32, repeated, packed = "false", tag = "1")]
    pub supported_takion_versions: Vec<u32>,
}

/// `TakionProtocolRequestAckPayload`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct TakionProtocolRequestAckPayload {
    #[prost(uint32, optional, tag = "1")]
    pub takion_protocol_version: Option<u32>,
}

/// `SenkushaPayload.Command`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, prost::Enumeration)]
#[repr(i32)]
pub enum SenkushaCommand {
    EchoCommand = 0,
    MtuCommand = 1,
    BandwidthCommand = 3,
    ClientMtuCommand = 4,
}

/// `SenkushaPayload`; `bandwidth_command` (tag 4) is not modelled.
#[derive(Clone, PartialEq, prost::Message)]
pub struct SenkushaPayload {
    #[prost(enumeration = "SenkushaCommand", required, tag = "1")]
    pub command: i32,
    #[prost(message, optional, tag = "2")]
    pub echo_command: Option<SenkushaEchoCommand>,
    #[prost(message, optional, tag = "3")]
    pub mtu_command: Option<SenkushaMtuCommand>,
    #[prost(message, optional, tag = "5")]
    pub client_mtu_command: Option<SenkushaClientMtuCommand>,
}

/// `SenkushaEchoCommand`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct SenkushaEchoCommand {
    #[prost(bool, required, tag = "1")]
    pub state: bool,
}

/// `SenkushaMtuCommand`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct SenkushaMtuCommand {
    #[prost(uint32, required, tag = "1")]
    pub id: u32,
    #[prost(uint32, required, tag = "2")]
    pub mtu_req: u32,
    #[prost(uint32, optional, tag = "3")]
    pub mtu_sent: Option<u32>,
    #[prost(uint32, optional, tag = "4")]
    pub num: Option<u32>,
    #[prost(uint32, optional, tag = "5")]
    pub send_delay: Option<u32>,
    #[prost(uint32, optional, tag = "6")]
    pub delta: Option<u32>,
}

/// `SenkushaClientMtuCommand`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct SenkushaClientMtuCommand {
    #[prost(uint32, required, tag = "1")]
    pub id: u32,
    #[prost(uint32, required, tag = "2")]
    pub mtu_req: u32,
    #[prost(bool, required, tag = "3")]
    pub state: bool,
    #[prost(uint32, optional, tag = "4")]
    pub mtu_down: Option<u32>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use prost::Message;

    #[test]
    fn type_only_messages_match_nanopb() {
        assert_eq!(TakionMessage::of_type(PayloadType::Heartbeat).encode_to_vec(), [0x08, 0x03]);
        assert_eq!(TakionMessage::of_type(PayloadType::StreamInfoAck).encode_to_vec(), [0x08, 0x0e]);
        assert_eq!(TakionMessage::of_type(PayloadType::IdrRequest).encode_to_vec(), [0x08, 0x19]);
        // Required zero is still emitted.
        assert_eq!(TakionMessage::of_type(PayloadType::Big).encode_to_vec(), [0x08, 0x00]);
    }

    #[test]
    fn big_wire_layout() {
        let m = TakionMessage {
            r#type: PayloadType::Big as i32,
            big_payload: Some(BigPayload {
                client_version: 12,
                session_key: "ab".into(),
                launch_spec: "c".into(),
                encrypted_key: vec![0; 4],
                ecdh_pub_key: Some(vec![4]),
                ecdh_sig: Some(vec![5, 6]),
            }),
            ..Default::default()
        };
        let b = m.encode_to_vec();
        let expected = [
            0x08, 0x00, 0x12, 0x16, // type, big_payload len 22
            0x08, 0x0c, // client_version
            0x12, 0x02, b'a', b'b', // session_key
            0x1a, 0x01, b'c', // launch_spec
            0x22, 0x04, 0, 0, 0, 0, // encrypted_key
            0x2a, 0x01, 4, // ecdh_pub_key
            0x32, 0x02, 5, 6, // ecdh_sig
        ];
        assert_eq!(b, expected);
        assert_eq!(TakionMessage::decode(&b[..]).unwrap(), m);
    }

    #[test]
    fn roundtrip_and_unknown_fields() {
        let m = TakionMessage {
            r#type: PayloadType::StreamInfo as i32,
            stream_info_payload: Some(StreamInfoPayload {
                resolution: vec![ResolutionPayload {
                    width: 1920,
                    height: 1080,
                    video_header: vec![0, 0, 0, 1, 0x67],
                }],
                audio_header: vec![1; 14],
                ..Default::default()
            }),
            ..Default::default()
        };
        let mut b = m.encode_to_vec();
        // Append an unknown field (InfoPayload, tag 4, empty) that this subset does not model.
        b.extend_from_slice(&[0x22, 0x00]);
        assert_eq!(TakionMessage::decode(&b[..]).unwrap(), m);

        let d = TakionMessage {
            r#type: PayloadType::Disconnect as i32,
            disconnect_payload: Some(DisconnectPayload {
                reason: "Client Disconnecting".into(),
                extended_info: None,
            }),
            ..Default::default()
        };
        let b = d.encode_to_vec();
        assert_eq!(&b[..4], [0x08, 0x08, 0x52, 22]);
        assert_eq!(TakionMessage::decode(&b[..]).unwrap(), d);
    }
}
