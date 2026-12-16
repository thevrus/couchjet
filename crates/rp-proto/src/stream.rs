//! Stream-connection handshake over Takion DATA messages (BIG -> BANG -> STREAMINFO), sans-IO.
//!
//! Spec:
//! `docs/protocol/session.md` section 5. Takion framing/fragmentation is the caller's job: every
//! outgoing [`DataMessage`] is one protobuf `TakionMessage` to send as a Takion DATA chunk.

use crate::ecdh::{Ecdh, EcdhError};
use crate::gkcrypt::{GkCrypt, INDEX_LOCAL, INDEX_REMOTE};
use crate::proto::*;
use crate::rpcrypt::RpCrypt;
use crate::takion::{CHUNK_FLAGS_DATA, channel};
use crate::target::Target;
use base64::Engine as _;
use prost::Message as _;

/// Audio header size, in bytes.
pub const AUDIO_HEADER_SIZE: usize = 14;
/// Most video profiles in the launch spec.
pub const VIDEO_PROFILES_MAX: usize = 8;
/// Launch-spec JSON buffer.
const LAUNCH_SPEC_JSON_BUF_SIZE: usize = 1024;

/// The stream codec, the one definition every crate shares (the console offers these three).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Codec {
    H264,
    H265,
    /// HEVC Main 10 with BT.2020 primaries and the PQ transfer function (HDR10).
    H265Hdr,
}

impl Codec {
    pub fn is_hevc(self) -> bool {
        matches!(self, Codec::H265 | Codec::H265Hdr)
    }
    pub fn is_hdr(self) -> bool {
        self == Codec::H265Hdr
    }
    /// `RP-StreamingType` value.
    pub fn streaming_type(self) -> u32 {
        match self {
            Codec::H264 => 1,
            Codec::H265 => 2,
            Codec::H265Hdr => 3,
        }
    }
}

/// Takion protocol version / BIG `client_version`.
pub fn takion_version(target: Target) -> u32 {
    if target.is_ps5() { 12 } else { 9 }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LaunchSpec {
    pub target: Target,
    pub width: u32,
    pub height: u32,
    pub max_fps: u32,
    pub codec: Codec,
    pub bw_kbps_sent: u32,
    /// `mtu_in` (1454 without Senkusha).
    pub mtu: u32,
    /// `rtt_us / 1000` (1 without Senkusha).
    pub rtt_ms: u32,
}

/// Launch spec JSON.
pub fn launch_spec_json(ls: &LaunchSpec, handshake_key: &[u8; 16]) -> String {
    let (e0, e1, e2) = if ls.target.is_ps5() {
        (
            ",\"adaptiveStreamMode\": \"resize\"",
            if ls.codec.is_hevc() { "\"videoCodec\":\"hevc\"," } else { "\"videoCodec\":\"avc\"," },
            if ls.codec.is_hdr() { "\"dynamicRange\":\"HDR\"," } else { "\"dynamicRange\":\"SDR\"," },
        )
    } else {
        ("", "", "")
    };
    let hk = base64::engine::general_purpose::STANDARD.encode(handshake_key);
    format!(
        "{{\"sessionId\":\"sessionId4321\",\"streamResolutions\":[{{\"resolution\":{{\"width\":{},\"height\":{}}},\"maxFps\":{},\"score\":10}}],\
\"network\":{{\"bwKbpsSent\":{},\"bwLoss\":0.001000,\"mtu\":{},\"rtt\":{},\"ports\":[53,2053]}},\"slotId\":1,\
\"appSpecification\":{{\"minFps\":30,\"minBandwidth\":0,\"extTitleId\":\"ps3\",\"version\":1,\"timeLimit\":1,\"startTimeout\":100,\"afkTimeout\":100,\"afkTimeoutDisconnect\":100}},\
\"konan\":{{\"ps3AccessToken\":\"accessToken\",\"ps3RefreshToken\":\"refreshToken\"}},\"requestGameSpecification\":{{\"model\":\"bravia_tv\",\"platform\":\"android\",\
\"audioChannels\":\"5.1\",\"language\":\"sp\",\"acceptButton\":\"X\",\"connectedControllers\":[\"xinput\",\"ds3\",\"ds4\"],\"yuvCoefficient\":\"bt601\",\
\"videoEncoderProfile\":\"hw4.1\",\"audioEncoderProfile\":\"audio1\"{e0}}},\"userProfile\":{{\"onlineId\":\"psnId\",\"npId\":\"npId\",\"region\":\"US\",\
\"languagesUsed\":[\"en\",\"jp\"]}},{e1}{e2}\"handshakeKey\":\"{hk}\"}}",
        ls.width, ls.height, ls.max_fps, ls.bw_kbps_sent, ls.mtu, ls.rtt_ms
    )
}

/// Launch spec as sent in BIG: `JSON || NUL` XORed with the
/// rpcrypt CFB key stream of zeros at counter 0, then base64. Not a plain CFB encryption.
pub fn encrypt_launch_spec(rpcrypt: &RpCrypt, json: &str) -> Option<String> {
    let mut plain = json.as_bytes().to_vec();
    plain.push(0);
    if plain.len() > LAUNCH_SPEC_JSON_BUF_SIZE {
        return None;
    }
    let mut ks = vec![0u8; plain.len()];
    rpcrypt.encrypt(0, &mut ks);
    for (k, p) in ks.iter_mut().zip(&plain) {
        *k ^= p;
    }
    Some(base64::engine::general_purpose::STANDARD.encode(ks))
}

/// One protobuf message to send as a Takion DATA chunk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataMessage {
    pub chunk_flags: u8,
    pub channel: u16,
    pub payload: Vec<u8>,
}

fn data(channel: u16, m: TakionMessage) -> DataMessage {
    DataMessage { chunk_flags: CHUNK_FLAGS_DATA, channel, payload: m.encode_to_vec() }
}

pub fn heartbeat() -> DataMessage {
    data(channel::CONTROL, TakionMessage::of_type(PayloadType::Heartbeat))
}

pub fn idr_request() -> DataMessage {
    data(channel::VIDEO_FEEDBACK, TakionMessage::of_type(PayloadType::IdrRequest))
}

pub fn corrupt_frame(start: u32, end: u32) -> DataMessage {
    data(channel::VIDEO_FEEDBACK, TakionMessage {
        r#type: PayloadType::CorruptFrame as i32,
        corrupt_payload: Some(CorruptFramePayload { start, end }),
        ..Default::default()
    })
}

pub fn disconnect() -> DataMessage {
    data(channel::CONTROL, TakionMessage {
        r#type: PayloadType::Disconnect as i32,
        disconnect_payload: Some(DisconnectPayload { reason: "Client Disconnecting".into(), extended_info: None }),
        ..Default::default()
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoProfile {
    pub width: u32,
    pub height: u32,
    /// Codec header (SPS/PPS etc.) prepended to the first frame, raw bytes.
    pub header: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamInfo {
    pub video_profiles: Vec<VideoProfile>,
    pub audio_header: [u8; AUDIO_HEADER_SIZE],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamError {
    Decode,
    VersionNotAccepted,
    EncryptedKeyNotAccepted,
    MissingEcdh,
    BadSignature,
    Ecdh(EcdhError),
    LaunchSpecTooLong,
    BadAudioHeader,
    RemoteDisconnect(String),
}

impl std::fmt::Display for StreamError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "stream: {self:?}")
    }
}

impl std::error::Error for StreamError {}

#[derive(Debug, Clone, PartialEq)]
pub enum StreamEvent {
    Send(DataMessage),
    /// BANG accepted: install these on the Takion layer (MAC + AV decrypt) now.
    CryptReady { local: Box<GkCrypt>, remote: Box<GkCrypt> },
    StreamInfo(StreamInfo),
    /// Handshake done; send [`heartbeat`] every second from now on.
    Connected,
    /// Message received after `Connected` (DISCONNECT is reported as an error instead).
    Other(Box<TakionMessage>),
}

impl PartialEq for GkCrypt {
    fn eq(&self, o: &Self) -> bool {
        self.index() == o.index() && self.key_base() == o.key_base() && self.iv() == o.iv()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HsState {
    Init,
    ExpectBang,
    ExpectStreamInfo,
    Connected,
    Failed,
}

/// Everything the handshake needs, gathered from session init + ctrl.
pub struct HandshakeConfig {
    pub session_id: String,
    pub launch_spec: LaunchSpec,
    pub handshake_key: [u8; 16],
    pub ecdh: Ecdh,
    pub rpcrypt: RpCrypt,
    pub enable_dualsense: bool,
    /// Reject a BANG whose signature is not `HMAC(handshake_key, pub)`.
    pub verify_bang_sig: bool,
}

pub struct StreamHandshake {
    cfg: HandshakeConfig,
    state: HsState,
    early_streaminfo: Option<Vec<u8>>,
}

impl StreamHandshake {
    pub fn new(cfg: HandshakeConfig) -> Self {
        Self { cfg, state: HsState::Init, early_streaminfo: None }
    }

    /// BIG message (`stream_connection_send_big`); call once Takion is connected.
    pub fn start(&mut self) -> Result<DataMessage, StreamError> {
        let c = &self.cfg;
        let json = launch_spec_json(&c.launch_spec, &c.handshake_key);
        let launch_spec = encrypt_launch_spec(&c.rpcrypt, &json).ok_or(StreamError::LaunchSpecTooLong)?;
        let m = TakionMessage {
            r#type: PayloadType::Big as i32,
            big_payload: Some(BigPayload {
                client_version: takion_version(c.launch_spec.target),
                session_key: c.session_id.clone(),
                launch_spec,
                encrypted_key: vec![0; 4],
                ecdh_pub_key: Some(c.ecdh.public_key().to_vec()),
                ecdh_sig: Some(c.ecdh.public_key_sig(&c.handshake_key).to_vec()),
            }),
            ..Default::default()
        };
        self.state = HsState::ExpectBang;
        Ok(data(channel::CONTROL, m))
    }

    /// Feed one reassembled Takion DATA payload (a `TakionMessage`).
    pub fn handle_data(&mut self, buf: &[u8]) -> Result<Vec<StreamEvent>, StreamError> {
        let r = self.handle_inner(buf);
        if r.is_err() {
            self.state = HsState::Failed;
        }
        r
    }

    fn handle_inner(&mut self, buf: &[u8]) -> Result<Vec<StreamEvent>, StreamError> {
        // Undecodable messages are dropped, as in C.
        let Ok(msg) = TakionMessage::decode(buf) else {
            return Ok(vec![]);
        };
        if msg.r#type == PayloadType::Disconnect as i32 {
            let reason = msg.disconnect_payload.map(|d| d.reason).unwrap_or_default();
            return Err(StreamError::RemoteDisconnect(reason));
        }
        match self.state {
            HsState::Init | HsState::Failed => Ok(vec![]),
            HsState::ExpectBang => {
                let Some(bang) = msg.bang_payload.filter(|_| msg.r#type == PayloadType::Bang as i32) else {
                    if msg.r#type == PayloadType::StreamInfo as i32 && self.early_streaminfo.is_none() {
                        self.early_streaminfo = Some(buf.to_vec());
                    }
                    return Ok(vec![]);
                };
                let mut ev = vec![self.on_bang(&bang)?];
                if let Some(early) = self.early_streaminfo.take() {
                    ev.extend(self.handle_inner(&early)?);
                }
                Ok(ev)
            }
            HsState::ExpectStreamInfo => match msg.stream_info_payload {
                Some(si) if msg.r#type == PayloadType::StreamInfo as i32 => self.on_stream_info(si),
                _ => Ok(vec![]),
            },
            HsState::Connected => Ok(vec![StreamEvent::Other(Box::new(msg))]),
        }
    }

    fn on_bang(&mut self, b: &BangPayload) -> Result<StreamEvent, StreamError> {
        if !b.version_accepted {
            return Err(StreamError::VersionNotAccepted);
        }
        if !b.encrypted_key_accepted {
            return Err(StreamError::EncryptedKeyNotAccepted);
        }
        let (Some(pubk), Some(sig)) = (b.ecdh_pub_key.as_deref(), b.ecdh_sig.as_deref()) else {
            return Err(StreamError::MissingEcdh);
        };
        if pubk.is_empty() || sig.is_empty() || pubk.len() > 128 || sig.len() > 32 {
            return Err(StreamError::MissingEcdh);
        }
        let hk = self.cfg.handshake_key;
        if self.cfg.verify_bang_sig && !crate::ecdh::verify_pub_key_sig(&hk, pubk, sig) {
            return Err(StreamError::BadSignature);
        }
        let secret = self.cfg.ecdh.derive_secret(pubk).map_err(StreamError::Ecdh)?;
        self.state = HsState::ExpectStreamInfo;
        Ok(StreamEvent::CryptReady {
            local: Box::new(GkCrypt::new(INDEX_LOCAL, &hk, &secret)),
            remote: Box::new(GkCrypt::new(INDEX_REMOTE, &hk, &secret)),
        })
    }

    fn on_stream_info(&mut self, si: StreamInfoPayload) -> Result<Vec<StreamEvent>, StreamError> {
        let audio_header: [u8; AUDIO_HEADER_SIZE] =
            si.audio_header.as_slice().try_into().map_err(|_| StreamError::BadAudioHeader)?;
        let video_profiles = si
            .resolution
            .into_iter()
            .filter(|r| !r.video_header.is_empty())
            .take(VIDEO_PROFILES_MAX)
            .map(|r| VideoProfile { width: r.width, height: r.height, header: r.video_header })
            .collect();
        let ctype = if self.cfg.enable_dualsense { ControllerType::DualSense } else { ControllerType::DualShock4 };
        self.state = HsState::Connected;
        Ok(vec![
            StreamEvent::StreamInfo(StreamInfo { video_profiles, audio_header }),
            StreamEvent::Send(data(channel::STREAM_INFO_ACK, TakionMessage::of_type(PayloadType::StreamInfoAck))),
            StreamEvent::Send(data(channel::CONTROL, TakionMessage {
                r#type: PayloadType::ControllerConnection as i32,
                controller_connection_payload: Some(ControllerConnectionPayload {
                    controller_id: None,
                    connected: Some(true),
                    controller_type: Some(ctype as i32),
                }),
                ..Default::default()
            })),
            StreamEvent::Send(data(channel::CONTROL, TakionMessage {
                r#type: PayloadType::StreamInfo as i32,
                stream_info_payload: Some(StreamInfoPayload {
                    audio_header: crate::mic::STREAM_INFO_HEADER.to_vec(),
                    ..Default::default()
                }),
                ..Default::default()
            })),
            StreamEvent::Connected,
        ])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PS5_JSON: &str = r#"{"sessionId":"sessionId4321","streamResolutions":[{"resolution":{"width":1920,"height":1080},"maxFps":60,"score":10}],"network":{"bwKbpsSent":15000,"bwLoss":0.001000,"mtu":1454,"rtt":1,"ports":[53,2053]},"slotId":1,"appSpecification":{"minFps":30,"minBandwidth":0,"extTitleId":"ps3","version":1,"timeLimit":1,"startTimeout":100,"afkTimeout":100,"afkTimeoutDisconnect":100},"konan":{"ps3AccessToken":"accessToken","ps3RefreshToken":"refreshToken"},"requestGameSpecification":{"model":"bravia_tv","platform":"android","audioChannels":"5.1","language":"sp","acceptButton":"X","connectedControllers":["xinput","ds3","ds4"],"yuvCoefficient":"bt601","videoEncoderProfile":"hw4.1","audioEncoderProfile":"audio1","adaptiveStreamMode": "resize"},"userProfile":{"onlineId":"psnId","npId":"npId","region":"US","languagesUsed":["en","jp"]},"videoCodec":"avc","dynamicRange":"SDR","handshakeKey":"g8+TGmqnaabESF0ZwVzMUg=="}"#;
    const PS4_JSON: &str = r#"{"sessionId":"sessionId4321","streamResolutions":[{"resolution":{"width":1920,"height":1080},"maxFps":60,"score":10}],"network":{"bwKbpsSent":15000,"bwLoss":0.001000,"mtu":1454,"rtt":1,"ports":[53,2053]},"slotId":1,"appSpecification":{"minFps":30,"minBandwidth":0,"extTitleId":"ps3","version":1,"timeLimit":1,"startTimeout":100,"afkTimeout":100,"afkTimeoutDisconnect":100},"konan":{"ps3AccessToken":"accessToken","ps3RefreshToken":"refreshToken"},"requestGameSpecification":{"model":"bravia_tv","platform":"android","audioChannels":"5.1","language":"sp","acceptButton":"X","connectedControllers":["xinput","ds3","ds4"],"yuvCoefficient":"bt601","videoEncoderProfile":"hw4.1","audioEncoderProfile":"audio1"},"userProfile":{"onlineId":"psnId","npId":"npId","region":"US","languagesUsed":["en","jp"]},"handshakeKey":"g8+TGmqnaabESF0ZwVzMUg=="}"#;
    const HK: [u8; 16] = [0x83, 0xcf, 0x93, 0x1a, 0x6a, 0xa7, 0x69, 0xa6, 0xc4, 0x48, 0x5d, 0x19, 0xc1, 0x5c, 0xcc, 0x52];

    fn ls(target: Target, codec: Codec) -> LaunchSpec {
        LaunchSpec { target, width: 1920, height: 1080, max_fps: 60, codec, bw_kbps_sent: 15000, mtu: 1454, rtt_ms: 1 }
    }

    #[test]
    fn launch_spec_json_matches_spec_examples() {
        assert_eq!(launch_spec_json(&ls(Target::Ps5_1, Codec::H264), &HK), PS5_JSON);
        assert_eq!(launch_spec_json(&ls(Target::Ps4_10, Codec::H264), &HK), PS4_JSON);
        let hdr = launch_spec_json(&ls(Target::Ps5_1, Codec::H265Hdr), &HK);
        assert!(hdr.contains(r#""videoCodec":"hevc","dynamicRange":"HDR","#));
    }

    #[test]
    fn launch_spec_is_xor_with_zero_keystream() {
        let rp = RpCrypt::init_auth(Target::Ps5_1, &[1; 16], &[2; 16]).unwrap();
        let enc = base64::engine::general_purpose::STANDARD
            .decode(encrypt_launch_spec(&rp, PS5_JSON).unwrap())
            .unwrap();
        assert_eq!(enc.len(), PS5_JSON.len() + 1);
        let mut ks = vec![0u8; enc.len()];
        rp.encrypt(0, &mut ks);
        let plain: Vec<u8> = enc.iter().zip(&ks).map(|(a, b)| a ^ b).collect();
        assert_eq!(&plain[..PS5_JSON.len()], PS5_JSON.as_bytes());
        assert_eq!(plain[PS5_JSON.len()], 0);
        // Differs from a real CFB encryption of the JSON beyond the first block.
        let mut cfb = plain.clone();
        rp.encrypt(0, &mut cfb);
        assert_eq!(cfb[..16], enc[..16]);
        assert_ne!(cfb[16..], enc[16..]);
    }

    fn hs(console: &Ecdh) -> (StreamHandshake, RpCrypt) {
        let rp = RpCrypt::init_auth(Target::Ps5_1, &[1; 16], &[2; 16]).unwrap();
        let _ = console;
        let cfg = HandshakeConfig {
            session_id: "ABCDEFGHIJKLMNOPQRSTUVWXYZ".into(),
            launch_spec: ls(Target::Ps5_1, Codec::H265),
            handshake_key: HK,
            ecdh: Ecdh::from_private_bytes(&[7; 32]).unwrap(),
            rpcrypt: rp.clone(),
            enable_dualsense: true,
            verify_bang_sig: true,
        };
        (StreamHandshake::new(cfg), rp)
    }

    fn bang(console: &Ecdh) -> Vec<u8> {
        TakionMessage {
            r#type: PayloadType::Bang as i32,
            bang_payload: Some(BangPayload {
                server_version: 12,
                token: 0,
                encrypted_key_accepted: true,
                version_accepted: true,
                session_key: String::new(),
                ecdh_pub_key: Some(console.public_key().to_vec()),
                ecdh_sig: Some(console.public_key_sig(&HK).to_vec()),
                ..Default::default()
            }),
            ..Default::default()
        }
        .encode_to_vec()
    }

    fn streaminfo() -> Vec<u8> {
        TakionMessage {
            r#type: PayloadType::StreamInfo as i32,
            stream_info_payload: Some(StreamInfoPayload {
                resolution: vec![
                    ResolutionPayload { width: 1920, height: 1080, video_header: vec![0, 0, 0, 1, 0x40] },
                    ResolutionPayload { width: 1, height: 1, video_header: vec![] },
                ],
                audio_header: vec![3; 14],
                ..Default::default()
            }),
            ..Default::default()
        }
        .encode_to_vec()
    }

    #[test]
    fn handshake_with_early_streaminfo() {
        let console = Ecdh::from_private_bytes(&[9; 32]).unwrap();
        let (mut h, _) = hs(&console);
        let big = h.start().unwrap();
        assert_eq!((big.chunk_flags, big.channel), (1, 1));
        let m = TakionMessage::decode(&big.payload[..]).unwrap();
        let bp = m.big_payload.unwrap();
        assert_eq!(bp.client_version, 12);
        assert_eq!(bp.encrypted_key, [0; 4]);
        assert_eq!(bp.ecdh_pub_key.as_ref().unwrap().len(), 65);
        assert!(crate::ecdh::verify_pub_key_sig(&HK, bp.ecdh_pub_key.as_ref().unwrap(), bp.ecdh_sig.as_ref().unwrap()));

        assert!(h.handle_data(&streaminfo()).unwrap().is_empty());
        let ev = h.handle_data(&bang(&console)).unwrap();
        let StreamEvent::CryptReady { local, remote } = &ev[0] else { panic!() };
        // Console derives the same secret from our public key.
        let secret = console.derive_secret(bp.ecdh_pub_key.as_ref().unwrap()).unwrap();
        assert_eq!(**local, GkCrypt::new(2, &HK, &secret));
        assert_eq!(**remote, GkCrypt::new(3, &HK, &secret));
        let StreamEvent::StreamInfo(si) = &ev[1] else { panic!() };
        assert_eq!(si.video_profiles.len(), 1);
        assert_eq!(si.video_profiles[0].header, [0, 0, 0, 1, 0x40]);
        let sends: Vec<_> = ev.iter().filter_map(|e| if let StreamEvent::Send(d) = e { Some(d) } else { None }).collect();
        assert_eq!(sends[0].payload, [0x08, 0x0e]);
        assert_eq!(sends[0].channel, 9);
        let cc = TakionMessage::decode(&sends[1].payload[..]).unwrap().controller_connection_payload.unwrap();
        assert_eq!(cc.controller_type, Some(ControllerType::DualSense as i32));
        let mic = TakionMessage::decode(&sends[2].payload[..]).unwrap().stream_info_payload.unwrap();
        assert_eq!(mic.audio_header, crate::mic::STREAM_INFO_HEADER);
        assert_eq!(*ev.last().unwrap(), StreamEvent::Connected);
        assert_eq!(heartbeat().payload, [0x08, 0x03]);
    }

    #[test]
    fn bang_rejections() {
        let console = Ecdh::from_private_bytes(&[9; 32]).unwrap();
        let (mut h, _) = hs(&console);
        h.start().unwrap();
        let mut m = TakionMessage::decode(&bang(&console)[..]).unwrap();
        m.bang_payload.as_mut().unwrap().ecdh_sig = Some(vec![0; 32]);
        assert_eq!(h.handle_data(&m.encode_to_vec()), Err(StreamError::BadSignature));
        let (mut h, _) = hs(&console);
        h.start().unwrap();
        m.bang_payload.as_mut().unwrap().version_accepted = false;
        assert_eq!(h.handle_data(&m.encode_to_vec()), Err(StreamError::VersionNotAccepted));
        let (mut h, _) = hs(&console);
        h.start().unwrap();
        assert_eq!(
            h.handle_data(&disconnect().payload),
            Err(StreamError::RemoteDisconnect("Client Disconnecting".into()))
        );
    }
}
