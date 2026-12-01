//! Ctrl connection (`GET .../sess/ctrl` then length-prefixed, rpcrypt-encrypted messages), sans-IO.
//!
//! Spec: `docs/protocol/session.md` section 4.
//!
//! Flow driven by the caller:
//! 1. New TCP connection to `console:`[`crate::session::PORT`]; write [`Ctrl::connect_request`].
//! 2. Feed every received chunk to [`Ctrl::feed`]; it yields [`CtrlEvent`]s. The first is
//!    [`CtrlEvent::Connected`] once the HTTP 200 arrives.
//! 3. After every `feed` (and every `send_*` call) write [`Ctrl::take_outgoing`] to the socket.
//!    Heartbeat replies and the post-session-id feature messages are queued automatically.
//! 4. "Ready" is [`CtrlEvent::SessionId`]. If none arrives within
//!    [`crate::session::CTRL_SESSION_ID_TIMEOUT`], call [`Ctrl::set_fallback_session_id`].
//! 5. Disconnect = close the TCP connection (no goodbye message is sent).

use crate::rpcrypt::RpCrypt;
use crate::session::{self, SessionError};
use crate::stream::Codec;
use crate::target::Target;
use base64::Engine as _;

/// Ctrl receive buffer size; `8 + payload` above this is fatal.
pub const RECV_BUF_SIZE: usize = 512;
/// Longest session id, in bytes.
pub const SESSION_ID_SIZE_MAX: usize = 80;
/// Over RUDP: how often to send an unasked heartbeat reply (4950 ms).
pub const REMOTE_HEARTBEAT_INTERVAL: std::time::Duration = std::time::Duration::from_millis(4950);
/// `RP-OSType` plaintext, NUL included.
const OS_TYPE: &[u8] = b"Win10.0.0\0";

/// Ctrl message types.
pub mod msg {
    pub const DISPLAYA: u16 = 0x0001;
    pub const LOGIN_PIN_REQ: u16 = 0x0004;
    pub const LOGIN: u16 = 0x0005;
    pub const KEYBOARD_ENABLE: u16 = 0x000d;
    pub const DUALSENSE_CONNECT: u16 = 0x0011;
    pub const ENABLE_DUALSENSE_FEATURES: u16 = 0x0013;
    pub const GO_HOME: u16 = 0x0014;
    pub const DISPLAYB: u16 = 0x0016;
    pub const KEYBOARD_ENABLE_TOGGLE: u16 = 0x0020;
    pub const KEYBOARD_OPEN: u16 = 0x0021;
    pub const KEYBOARD_CLOSE_REMOTE: u16 = 0x0022;
    pub const KEYBOARD_TEXT_CHANGE_REQ: u16 = 0x0023;
    pub const KEYBOARD_TEXT_CHANGE_RES: u16 = 0x0024;
    pub const KEYBOARD_CLOSE_REQ: u16 = 0x0025;
    pub const MIC_CONNECT: u16 = 0x0030;
    pub const SESSION_ID: u16 = 0x0033;
    pub const SWITCH_TO_STREAM_CONNECTION: u16 = 0x0034;
    pub const MIC_TOGGLE: u16 = 0x0036;
    pub const GOTO_BED: u16 = 0x0050;
    pub const HEARTBEAT_REQ: u16 = 0x00fe;
    pub const HEARTBEAT_REP: u16 = 0x01fe;
    pub const DISPLAY_DEVICES: u16 = 0x0910;
    pub const LOGIN_PIN_REP: u16 = 0x8004;

    /// Name for logging.
    pub fn name(t: u16) -> &'static str {
        match t {
            DISPLAYA => "DISPLAYA",
            LOGIN_PIN_REQ => "LOGIN_PIN_REQ",
            LOGIN => "LOGIN",
            KEYBOARD_ENABLE => "KEYBOARD_ENABLE",
            DUALSENSE_CONNECT => "DUALSENSE_CONNECT",
            ENABLE_DUALSENSE_FEATURES => "ENABLE_DUALSENSE_FEATURES",
            GO_HOME => "GO_HOME",
            DISPLAYB => "DISPLAYB",
            KEYBOARD_ENABLE_TOGGLE => "KEYBOARD_ENABLE_TOGGLE",
            KEYBOARD_OPEN => "KEYBOARD_OPEN",
            KEYBOARD_CLOSE_REMOTE => "KEYBOARD_CLOSE_REMOTE",
            KEYBOARD_TEXT_CHANGE_REQ => "KEYBOARD_TEXT_CHANGE_REQ",
            KEYBOARD_TEXT_CHANGE_RES => "KEYBOARD_TEXT_CHANGE_RES",
            KEYBOARD_CLOSE_REQ => "KEYBOARD_CLOSE_REQ",
            MIC_CONNECT => "MIC_CONNECT",
            SESSION_ID => "SESSION_ID",
            SWITCH_TO_STREAM_CONNECTION => "SWITCH_TO_STREAM_CONNECTION",
            MIC_TOGGLE => "MIC_TOGGLE",
            GOTO_BED => "GOTO_BED",
            HEARTBEAT_REQ => "HEARTBEAT_REQ",
            HEARTBEAT_REP => "HEARTBEAT_REP",
            DISPLAY_DEVICES => "DISPLAY_DEVICES",
            LOGIN_PIN_REP => "LOGIN_PIN_REP",
            _ => "unknown",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CtrlError {
    /// `connect_request` was not called, or the response arrived twice.
    BadState,
    /// HTTP status other than 200.
    HttpStatus(u32),
    Http(SessionError),
    /// `8 + payload_size > 512`.
    BufferOverflow,
    /// LOGIN_PIN_REQ after the session id: the session cannot continue.
    PinRequestAfterSessionId,
    /// Over RUDP, the login PIN would be encrypted with a counter already used.
    PinKeystreamReuse,
}

impl std::fmt::Display for CtrlError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CtrlError::BadState => f.write_str("ctrl: unexpected state"),
            CtrlError::HttpStatus(c) => write!(f, "ctrl: HTTP status {c}"),
            CtrlError::Http(e) => write!(f, "ctrl: {e}"),
            CtrlError::BufferOverflow => f.write_str("ctrl: buffer overflow (message > 512 bytes)"),
            CtrlError::PinRequestAfterSessionId => f.write_str("ctrl: login PIN requested after session start"),
            CtrlError::PinKeystreamReuse => f.write_str("ctrl: the login PIN cannot be sent safely now"),
        }
    }
}

impl std::error::Error for CtrlError {}

/// Settings that shape the ctrl request and post-session-id messages.
#[derive(Clone)]
pub struct CtrlConfig {
    pub target: Target,
    /// Host string for the `Host:` header.
    pub host: String,
    /// Raw 16 regist-key bytes (`RP-Auth` plaintext).
    pub regist_key: [u8; 16],
    /// [`session::make_did`] output.
    pub did: [u8; session::DID_SIZE],
    pub codec: Codec,
    pub enable_dualsense: bool,
    pub enable_keyboard: bool,
}

impl std::fmt::Debug for CtrlConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CtrlConfig")
            .field("target", &self.target)
            .field("host", &self.host)
            .field("codec", &self.codec)
            .finish_non_exhaustive()
    }
}

/// What the console said. Payloads are already decrypted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CtrlEvent {
    /// HTTP 200 received. `server_type`: decrypted `RP-Server-Type` byte 0
    /// (0 PS4, 1 PS4 Pro, 2 PS5) if the header was valid.
    Connected { server_type: Option<u8>, prohibit: bool },
    /// Valid session id: the ctrl is ready for the stream connection.
    SessionId(String),
    /// A SESSION_ID message was malformed; call [`Ctrl::set_fallback_session_id`].
    InvalidSessionId,
    /// The console wants the login PIN; answer with [`Ctrl::send_login_pin`].
    LoginPinRequest,
    /// LOGIN result; `success == false` with a pending PIN request means "ask again".
    Login { success: bool, pin_requested_again: bool },
    /// Heartbeat request; the reply is already queued.
    HeartbeatRequest,
    /// DISPLAYA/DISPLAYB changed the "can't display" state.
    CantDisplay(bool),
    /// Any message without a dedicated event (also DISPLAYA/B that changed nothing).
    Message { msg_type: u16, payload: Vec<u8> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Idle,
    AwaitResponse,
    Messages,
}

impl CtrlEvent {
    /// For logs: the session id and message payloads are never printed.
    pub fn summary(&self) -> String {
        match self {
            CtrlEvent::SessionId(_) => "SESSION_ID (valid)".into(),
            CtrlEvent::Message { msg_type, payload } => {
                format!("{} ({msg_type:#06x}) payload {} bytes", msg::name(*msg_type), payload.len())
            }
            e => format!("{e:?}"),
        }
    }
}

/// Ctrl connection state (TCP path).
pub struct Ctrl {
    cfg: CtrlConfig,
    rpcrypt: RpCrypt,
    counter_local: u64,
    counter_remote: u64,
    state: State,
    recv: Vec<u8>,
    out: Vec<u8>,
    session_id: Option<String>,
    login_pin_requested: bool,
    cant_display_a: bool,
    cant_display_b: bool,
    /// Set when the channel runs over RUDP through PSN; None on the LAN.
    remote_port: Option<u16>,
    /// The highest counter anything was encrypted with.
    last_encrypted: Option<u64>,
}

impl std::fmt::Debug for Ctrl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ctrl")
            .field("cfg", &self.cfg)
            .field("state", &self.state)
            .field("counter_local", &self.counter_local)
            .field("counter_remote", &self.counter_remote)
            .finish_non_exhaustive()
    }
}

/// Ctrl request path.
pub fn ctrl_path(target: Target) -> &'static str {
    match target {
        Target::Ps4_8 | Target::Ps4_9 => "/sce/rp/session/ctrl",
        t if t.is_ps5() => "/sie/ps5/rp/sess/ctrl",
        _ => "/sie/ps4/rp/sess/ctrl",
    }
}

/// Encrypted ctrl message frame: `u32 BE size, u16 BE type, u16 0, payload`.
/// A non-empty payload is encrypted with `counter` and the counter advanced.
pub fn encode_message(rpcrypt: &RpCrypt, counter: &mut u64, msg_type: u16, payload: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(8 + payload.len());
    v.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    v.extend_from_slice(&msg_type.to_be_bytes());
    v.extend_from_slice(&[0, 0]);
    if !payload.is_empty() {
        let start = v.len();
        v.extend_from_slice(payload);
        rpcrypt.encrypt(*counter, &mut v[start..]);
        *counter += 1;
    }
    v
}

/// Fallback session id: decimal monotonic seconds then base64 of 48 random
/// bytes. Clock and randomness come from the caller.
pub fn fallback_session_id(monotonic_secs: i64, random: &[u8; 48]) -> String {
    let mut s = monotonic_secs.to_string();
    s.truncate(15); // snprintf(buf, 16, ...)
    s.push_str(&base64::engine::general_purpose::STANDARD.encode(random));
    s
}

/// Validate a SESSION_ID payload. `None` = invalid, use the fallback.
pub fn parse_session_id(payload: &[u8]) -> Option<String> {
    if payload.len() < 2 {
        return None;
    }
    // Byte 0 is expected to be 0x4a (a different value is tolerated) and is skipped.
    let id = &payload[1..];
    if id.len() >= SESSION_ID_SIZE_MAX - 1 || id.len() < 24 || !id.iter().all(u8::is_ascii_alphanumeric) {
        return None;
    }
    Some(String::from_utf8(id.to_vec()).expect("ASCII"))
}

impl Ctrl {
    pub fn new(cfg: CtrlConfig, rpcrypt: RpCrypt) -> Self {
        Self::with_remote_port(cfg, rpcrypt, None)
    }

    /// The console is reached through PSN: the request names `port` (the one the hole was
    /// punched to) and the counters follow the RUDP rules. The caller carries the bytes over
    /// RUDP: the [`Ctrl::connect_request`] as a session message, then each message of
    /// [`Ctrl::take_outgoing`] as its own frame.
    pub fn new_remote(cfg: CtrlConfig, rpcrypt: RpCrypt, port: u16) -> Self {
        Self::with_remote_port(cfg, rpcrypt, Some(port))
    }

    fn with_remote_port(cfg: CtrlConfig, rpcrypt: RpCrypt, remote_port: Option<u16>) -> Self {
        Self {
            cfg,
            rpcrypt,
            counter_local: 0,
            counter_remote: 0,
            state: State::Idle,
            recv: Vec::new(),
            out: Vec::new(),
            session_id: None,
            login_pin_requested: false,
            cant_display_a: false,
            cant_display_b: false,
            remote_port,
            last_encrypted: None,
        }
    }

    pub fn config(&self) -> &CtrlConfig {
        &self.cfg
    }

    pub fn session_id(&self) -> Option<&str> {
        self.session_id.as_deref()
    }

    fn b64_enc(&mut self, plain: &[u8]) -> String {
        let mut b = plain.to_vec();
        self.rpcrypt.encrypt(self.counter_local, &mut b);
        self.last_encrypted = Some(self.counter_local);
        self.counter_local += 1;
        base64::engine::general_purpose::STANDARD.encode(b)
    }

    /// Build the ctrl HTTP request. Resets both counters; consumes local
    /// counters 0..=2 (+3 if target >= PS4_10, +4 on PS5) in header order. On a response timeout
    /// reconnect and resend these same bytes once.
    pub fn connect_request(&mut self) -> Result<Vec<u8>, CtrlError> {
        let target = self.cfg.target;
        let rp_version = target
            .rp_version()
            .ok_or(CtrlError::Http(SessionError::UnknownTarget))?;
        self.counter_local = 0;
        self.counter_remote = 0;
        self.recv.clear();
        self.out.clear();

        let regist_key = self.cfg.regist_key;
        let did = self.cfg.did;
        let auth = self.b64_enc(&regist_key);
        let did = self.b64_enc(&did);
        let os_type = self.b64_enc(OS_TYPE);
        let bitrate = (target >= Target::Ps4_10).then(|| self.b64_enc(&[0; 4]));
        let streaming_type = target
            .is_ps5()
            .then(|| self.b64_enc(&self.cfg.codec.streaming_type().to_le_bytes()));

        let mut req = format!(
            "GET {} HTTP/1.1\r\n\
             Host: {}:{}\r\n\
             User-Agent: remoteplay Windows\r\n\
             Connection: keep-alive\r\n\
             Content-Length: 0\r\n\
             RP-Auth: {auth}\r\n\
             RP-Version: {rp_version}\r\n\
             RP-Did: {did}\r\n\
             RP-ControllerType: 3\r\n\
             RP-ClientType: 11\r\n\
             RP-OSType: {os_type}\r\n\
             RP-ConPath: 1\r\n",
            ctrl_path(target),
            self.cfg.host,
            self.remote_port.unwrap_or(session::PORT),
        );
        if target.is_ps5() {
            req.push_str("RP-PadProcNo: 3\r\n");
        }
        if let Some(b) = bitrate {
            req.push_str(&format!("RP-StartBitrate: {b}\r\n"));
        }
        if let Some(s) = streaming_type {
            req.push_str(&format!("RP-StreamingType: {s}\r\n"));
        }
        req.push_str("\r\n");
        if req.len() >= session::HTTP_BUF_SIZE {
            return Err(CtrlError::Http(SessionError::RequestTooLong));
        }
        if self.remote_port.is_some() && target.is_ps5() {
            // Over RUDP a PS5 expects one counter skipped after the request.
            self.counter_local += 1;
        }
        self.state = State::AwaitResponse;
        Ok(req.into_bytes())
    }

    /// An unasked heartbeat reply. Over RUDP send one every
    /// [`REMOTE_HEARTBEAT_INTERVAL`] once the console's first heartbeat has been answered.
    pub fn send_heartbeat(&mut self) {
        self.send_message(msg::HEARTBEAT_REP, &[]);
    }

    /// Bytes queued for the socket (heartbeat replies, feature messages, explicit sends).
    pub fn take_outgoing(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.out)
    }

    /// Queue an encrypted message (`ctrl_message_send`).
    pub fn send_message(&mut self, msg_type: u16, payload: &[u8]) {
        if !payload.is_empty() {
            self.last_encrypted = Some(self.counter_local);
        }
        let frame = encode_message(&self.rpcrypt, &mut self.counter_local, msg_type, payload);
        self.out.extend_from_slice(&frame);
    }

    /// LOGIN_PIN_REP with the PIN bytes as typed. Always `Ok` on the LAN.
    ///
    /// Over RUDP the PIN is encrypted with the previous counter, and the counter still
    /// advances. That counter is free right after the request (a PS5 skips
    /// one there) and after an earlier PIN. Had anything else been
    /// encrypted since, the PIN would reuse that message's keystream and anyone who saw both
    /// could work it out: then nothing is sent and this is an error.
    pub fn send_login_pin(&mut self, pin: &[u8]) -> Result<(), CtrlError> {
        if self.remote_port.is_some() && !pin.is_empty() {
            let Some(mut counter) = self.counter_local.checked_sub(1).filter(|c| self.last_encrypted < Some(*c)) else {
                return Err(CtrlError::PinKeystreamReuse);
            };
            self.last_encrypted = Some(counter);
            let frame = encode_message(&self.rpcrypt, &mut counter, msg::LOGIN_PIN_REP, pin);
            self.counter_local += 1;
            self.out.extend_from_slice(&frame);
            return Ok(());
        }
        self.send_message(msg::LOGIN_PIN_REP, pin);
        Ok(())
    }

    /// Put the console into rest mode.
    pub fn send_goto_bed(&mut self) {
        self.send_message(msg::GOTO_BED, &[]);
    }

    pub fn send_mic_connect(&mut self) {
        self.send_message(msg::MIC_CONNECT, &[0, 0]);
    }

    /// `ctrl_message_toggle_microphone`.
    pub fn send_mic_toggle(&mut self, muted: bool) {
        self.send_message(msg::MIC_TOGGLE, &[0, 1, u8::from(!muted), 89]);
    }

    /// `ctrl_enable_features`, run on every SESSION_ID and on fallback.
    fn enable_features(&mut self) {
        if self.cfg.enable_dualsense {
            self.send_message(msg::ENABLE_DUALSENSE_FEATURES, &[0x00, 0x40, 0x00]);
            self.send_message(
                msg::DUALSENSE_CONNECT,
                &[0xa0, 0xab, 0x51, 0xbd, 0xd1, 0x7e, 0, 0, 0xff, 0xff, 0xff, 0xff, 0xff, 0, 0, 0],
            );
        }
        if self.cfg.enable_keyboard {
            self.send_message(
                msg::KEYBOARD_ENABLE,
                &[0, 0, 0, 1, 0, 0, 0x05, 0xae, 0, 0, 0, 0, 0, 0, 0, 0],
            );
            self.send_message(msg::KEYBOARD_ENABLE_TOGGLE, &[1]);
        }
        self.send_mic_toggle(false);
        self.send_mic_toggle(false);
        self.send_message(msg::DISPLAY_DEVICES, &[0, 0, 0, 0]);
    }

    /// Use a fallback id ([`fallback_session_id`]) when none (or an invalid one) arrived, and send
    /// the feature messages. No effect if a valid id is already set.
    pub fn set_fallback_session_id(&mut self, id: String) {
        if self.session_id.is_none() {
            self.session_id = Some(id);
            self.enable_features();
        }
    }

    /// Feed received TCP bytes.
    pub fn feed(&mut self, data: &[u8]) -> Result<Vec<CtrlEvent>, CtrlError> {
        self.recv.extend_from_slice(data);
        let mut events = Vec::new();
        if self.state == State::AwaitResponse {
            let Some(ev) = self.handle_response()? else {
                return Ok(events);
            };
            events.push(ev);
        }
        if self.state != State::Messages {
            return Err(CtrlError::BadState);
        }
        let mut off = 0;
        while self.recv.len() - off >= 8 {
            let b = &self.recv[off..];
            let size = u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize;
            if b.len() < 8 + size {
                if 8 + size > RECV_BUF_SIZE {
                    return Err(CtrlError::BufferOverflow);
                }
                break;
            }
            let msg_type = u16::from_be_bytes([b[4], b[5]]);
            let mut payload = b[8..8 + size].to_vec();
            off += 8 + size;
            if !payload.is_empty() {
                self.rpcrypt.decrypt(self.counter_remote, &mut payload);
                self.counter_remote += 1;
            }
            if let Some(ev) = self.handle_message(msg_type, payload)? {
                events.push(ev);
            }
        }
        self.recv.drain(..off);
        Ok(events)
    }

    fn handle_response(&mut self) -> Result<Option<CtrlEvent>, CtrlError> {
        let parsed = session::parse_http_header(&self.recv, session::HTTP_BUF_SIZE).map_err(CtrlError::Http)?;
        let Some(resp) = parsed else {
            return Ok(None);
        };
        if resp.code != 200 {
            return Err(CtrlError::HttpStatus(resp.code));
        }
        let header_len = resp.header_len;
        let mut server_type_raw = None;
        let mut prohibit = false;
        for (k, v) in resp.headers.iter().rev() {
            // Walk in reverse and keep the last assignment: first on the wire wins.
            match *k {
                "RP-Server-Type" => {
                    let d = base64::engine::general_purpose::STANDARD
                        .decode(v.trim_end())
                        .map_err(|_| CtrlError::Http(SessionError::BadResponse("RP-Server-Type base64")))?;
                    server_type_raw = Some(d);
                }
                "RP-Prohibit" => prohibit = v.trim() == "1",
                _ => {}
            }
        }
        let server_type = match server_type_raw {
            Some(mut st) if st.len() == 16 => {
                self.rpcrypt.decrypt(self.counter_remote, &mut st);
                self.counter_remote += 1;
                Some(st[0])
            }
            _ => None,
        };
        self.recv.drain(..header_len);
        self.state = State::Messages;
        Ok(Some(CtrlEvent::Connected { server_type, prohibit }))
    }

    fn handle_message(&mut self, msg_type: u16, payload: Vec<u8>) -> Result<Option<CtrlEvent>, CtrlError> {
        Ok(Some(match msg_type {
            msg::SESSION_ID => {
                let ev = if self.session_id.is_some() {
                    // A second SESSION_ID is ignored, but the features are still re-sent.
                    CtrlEvent::Message { msg_type, payload }
                } else {
                    match parse_session_id(&payload) {
                        Some(id) => {
                            self.session_id = Some(id.clone());
                            CtrlEvent::SessionId(id)
                        }
                        None => CtrlEvent::InvalidSessionId,
                    }
                };
                self.enable_features();
                ev
            }
            msg::HEARTBEAT_REQ => {
                self.send_message(msg::HEARTBEAT_REP, &[]);
                CtrlEvent::HeartbeatRequest
            }
            msg::LOGIN_PIN_REQ => {
                self.login_pin_requested = true;
                if self.session_id.is_some() {
                    return Err(CtrlError::PinRequestAfterSessionId);
                }
                CtrlEvent::LoginPinRequest
            }
            msg::LOGIN => match payload.first() {
                Some(0) => {
                    self.login_pin_requested = false;
                    CtrlEvent::Login { success: true, pin_requested_again: false }
                }
                Some(1) => CtrlEvent::Login { success: false, pin_requested_again: self.login_pin_requested },
                _ => CtrlEvent::Message { msg_type, payload },
            },
            msg::DISPLAYA => match payload.first() {
                Some(1) => {
                    self.cant_display_a = true;
                    CtrlEvent::Message { msg_type, payload }
                }
                Some(0) if !self.cant_display_b => {
                    self.cant_display_a = false;
                    CtrlEvent::CantDisplay(false)
                }
                _ => CtrlEvent::Message { msg_type, payload },
            },
            msg::DISPLAYB => {
                let clear = payload.first() == Some(&0x01) && payload.get(1) == Some(&0xff);
                let mut ev = CtrlEvent::Message { msg_type, payload };
                if self.cant_display_a && !clear && !self.cant_display_b {
                    self.cant_display_b = true;
                    ev = CtrlEvent::CantDisplay(true);
                }
                if self.cant_display_b && clear {
                    self.cant_display_b = false;
                }
                ev
            }
            _ => CtrlEvent::Message { msg_type, payload },
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn crypt() -> RpCrypt {
        RpCrypt::init_auth(Target::Ps5_1, &[3; 16], &[5; 16]).unwrap()
    }

    fn cfg(target: Target) -> CtrlConfig {
        CtrlConfig {
            target,
            host: "10.0.0.2".into(),
            regist_key: *b"12345678\0\0\0\0\0\0\0\0",
            did: session::make_did(&[9; 16]),
            codec: Codec::H265,
            enable_dualsense: true,
            enable_keyboard: false,
        }
    }

    /// Console side of the framing: decrypt with its own counter.
    fn decode_all(rp: &RpCrypt, counter: &mut u64, mut b: &[u8]) -> Vec<(u16, Vec<u8>)> {
        let mut v = Vec::new();
        while !b.is_empty() {
            let size = u32::from_be_bytes(b[..4].try_into().unwrap()) as usize;
            let t = u16::from_be_bytes([b[4], b[5]]);
            assert_eq!(&b[6..8], [0, 0]);
            let mut p = b[8..8 + size].to_vec();
            if size > 0 {
                rp.decrypt(*counter, &mut p);
                *counter += 1;
            }
            v.push((t, p));
            b = &b[8 + size..];
        }
        v
    }

    fn header_value<'a>(req: &'a str, key: &str) -> &'a str {
        req.split("\r\n")
            .find_map(|l| l.strip_prefix(key).and_then(|r| r.strip_prefix(": ")))
            .unwrap()
    }

    #[test]
    fn ps5_request_headers_and_counters() {
        let rp = crypt();
        let mut c = Ctrl::new(cfg(Target::Ps5_1), rp.clone());
        let req = String::from_utf8(c.connect_request().unwrap()).unwrap();
        assert!(req.starts_with("GET /sie/ps5/rp/sess/ctrl HTTP/1.1\r\nHost: 10.0.0.2:9295\r\n"));
        let names: Vec<&str> = req.split("\r\n").skip(1).filter_map(|l| l.split_once(':').map(|x| x.0)).collect();
        assert_eq!(
            names,
            [
                "Host", "User-Agent", "Connection", "Content-Length", "RP-Auth", "RP-Version", "RP-Did",
                "RP-ControllerType", "RP-ClientType", "RP-OSType", "RP-ConPath", "RP-PadProcNo",
                "RP-StartBitrate", "RP-StreamingType"
            ]
        );
        assert!(req.ends_with("RP-StreamingType: ".to_owned().as_str()) || req.ends_with("\r\n\r\n"));
        let dec = |key: &str, counter: u64| {
            let mut b = base64::engine::general_purpose::STANDARD.decode(header_value(&req, key)).unwrap();
            rp.decrypt(counter, &mut b);
            b
        };
        assert_eq!(dec("RP-Auth", 0), b"12345678\0\0\0\0\0\0\0\0");
        assert_eq!(dec("RP-Did", 1), session::make_did(&[9; 16]));
        assert_eq!(dec("RP-OSType", 2), b"Win10.0.0\0");
        assert_eq!(dec("RP-StartBitrate", 3), [0; 4]);
        assert_eq!(dec("RP-StreamingType", 4), [2, 0, 0, 0]);
        assert_eq!(header_value(&req, "RP-Version"), "1.0");
        assert_eq!(c.counter_local, 5);
    }

    #[test]
    fn remote_request_names_the_punched_port_and_follows_the_rudp_counter_rules() {
        let rp = crypt();
        let mut lan = Ctrl::new(cfg(Target::Ps5_1), rp.clone());
        let lan_req = String::from_utf8(lan.connect_request().unwrap()).unwrap();
        let mut c = Ctrl::new_remote(cfg(Target::Ps5_1), rp.clone(), 50123);
        let req = String::from_utf8(c.connect_request().unwrap()).unwrap();
        assert_eq!(req, lan_req.replace("Host: 10.0.0.2:9295", "Host: 10.0.0.2:50123"));
        assert_eq!(c.counter_local, 6, "a PS5 skips one counter after the request");

        // The PIN is encrypted with the previous counter, and the counter still advances.
        c.send_login_pin(b"12345678").unwrap();
        let out = c.take_outgoing();
        assert_eq!(decode_all(&rp, &mut 5, &out), [(msg::LOGIN_PIN_REP, b"12345678".to_vec())]);
        assert_eq!(c.counter_local, 7);
        // A second try (the first PIN was wrong) uses the next counter, never used before.
        c.send_login_pin(b"87654321").unwrap();
        assert_eq!(decode_all(&rp, &mut 6, &c.take_outgoing()), [(msg::LOGIN_PIN_REP, b"87654321".to_vec())]);
        // Other messages use the counter as it stands.
        c.send_mic_connect();
        assert_eq!(decode_all(&rp, &mut 8, &c.take_outgoing()), [(msg::MIC_CONNECT, vec![0, 0])]);
        c.send_heartbeat();
        assert_eq!(c.take_outgoing(), [0, 0, 0, 0, 0x01, 0xfe, 0, 0]);
        assert_eq!(c.counter_local, 9, "an empty message uses no counter");

        // After another encrypted message the previous counter is taken: the PIN is refused
        // rather than sent under a keystream already used.
        assert_eq!(c.send_login_pin(b"12345678"), Err(CtrlError::PinKeystreamReuse));
        assert!(c.take_outgoing().is_empty());

        // On the LAN the PIN uses the current counter, as before.
        lan.send_login_pin(b"12345678").unwrap();
        assert_eq!(decode_all(&rp, &mut 5, &lan.take_outgoing()), [(msg::LOGIN_PIN_REP, b"12345678".to_vec())]);
        assert_eq!(lan.counter_local, 6);
    }

    #[test]
    fn ps4_pre10_request_has_no_bitrate() {
        let rp = RpCrypt::init_auth(Target::Ps4_9, &[3; 16], &[5; 16]).unwrap();
        let mut c = Ctrl::new(cfg(Target::Ps4_9), rp);
        let req = String::from_utf8(c.connect_request().unwrap()).unwrap();
        assert!(req.starts_with("GET /sce/rp/session/ctrl HTTP/1.1\r\n"));
        assert!(!req.contains("RP-StartBitrate") && !req.contains("RP-PadProcNo"));
        assert_eq!(c.counter_local, 3);
    }

    #[test]
    fn framing_roundtrip_and_counters() {
        let rp = crypt();
        let mut ctr = 7;
        let mut b = encode_message(&rp, &mut ctr, msg::MIC_TOGGLE, &[0, 1, 1, 89]);
        b.extend(encode_message(&rp, &mut ctr, msg::HEARTBEAT_REP, &[]));
        b.extend(encode_message(&rp, &mut ctr, msg::DISPLAY_DEVICES, &[0; 4]));
        assert_eq!(ctr, 9, "empty payloads consume no counter");
        assert_eq!(&b[..8], [0, 0, 0, 4, 0, 0x36, 0, 0]);
        assert_ne!(&b[8..12], [0, 1, 1, 89]);
        let mut rc = 7;
        assert_eq!(
            decode_all(&rp, &mut rc, &b),
            [(msg::MIC_TOGGLE, vec![0, 1, 1, 89]), (msg::HEARTBEAT_REP, vec![]), (msg::DISPLAY_DEVICES, vec![0; 4])]
        );
    }

    #[test]
    fn full_exchange() {
        let rp = crypt();
        let mut c = Ctrl::new(cfg(Target::Ps5_1), rp.clone());
        c.connect_request().unwrap();

        // Console: RP-Server-Type encrypted with remote counter 0, then messages from counter 1.
        let mut st = [0u8; 16];
        st[0] = 2;
        rp.encrypt(0, &mut st);
        let mut wire = format!(
            "HTTP/1.1 200 OK\r\nRP-Server-Type: {}\r\nContent-Length: 0\r\n\r\n",
            base64::engine::general_purpose::STANDARD.encode(st)
        )
        .into_bytes();
        let mut console_ctr = 1;
        let mut sid = vec![0x4a];
        sid.extend_from_slice(b"ABCDEFGHIJKLMNOPQRSTUVWXYZ0123");
        wire.extend(encode_message(&rp, &mut console_ctr, msg::SESSION_ID, &sid));
        wire.extend(encode_message(&rp, &mut console_ctr, msg::HEARTBEAT_REQ, &[]));
        wire.extend(encode_message(&rp, &mut console_ctr, 0x777, &[1, 2, 3]));

        // Split delivery across arbitrary chunk boundaries.
        let mut events = Vec::new();
        for chunk in wire.chunks(5) {
            events.extend(c.feed(chunk).unwrap());
        }
        assert_eq!(
            events,
            [
                CtrlEvent::Connected { server_type: Some(2), prohibit: false },
                CtrlEvent::SessionId("ABCDEFGHIJKLMNOPQRSTUVWXYZ0123".into()),
                CtrlEvent::HeartbeatRequest,
                CtrlEvent::Message { msg_type: 0x777, payload: vec![1, 2, 3] },
            ]
        );
        assert_eq!(c.session_id(), Some("ABCDEFGHIJKLMNOPQRSTUVWXYZ0123"));

        let mut console_rx = 5; // after the 5 request headers
        let sent = decode_all(&rp, &mut console_rx, &c.take_outgoing());
        let types: Vec<u16> = sent.iter().map(|x| x.0).collect();
        assert_eq!(
            types,
            [
                msg::ENABLE_DUALSENSE_FEATURES,
                msg::DUALSENSE_CONNECT,
                msg::MIC_TOGGLE,
                msg::MIC_TOGGLE,
                msg::DISPLAY_DEVICES,
                msg::HEARTBEAT_REP
            ]
        );
        assert_eq!(sent[2].1, [0, 1, 1, 89]);
        assert_eq!(sent[1].1.len(), 16);
    }

    #[test]
    fn errors_and_session_id_rules() {
        let rp = crypt();
        let mut c = Ctrl::new(cfg(Target::Ps5_1), rp.clone());
        c.connect_request().unwrap();
        assert_eq!(c.feed(b"HTTP/1.1 403 Forbidden\r\n\r\n"), Err(CtrlError::HttpStatus(403)));

        let mut c = Ctrl::new(cfg(Target::Ps5_1), rp.clone());
        c.connect_request().unwrap();
        c.feed(b"HTTP/1.1 200 OK\r\n\r\n").unwrap();
        assert_eq!(c.feed(&[0, 0, 2, 0, 0, 1, 0, 0]), Err(CtrlError::BufferOverflow));

        assert_eq!(parse_session_id(b"\x4aABC"), None);
        assert_eq!(parse_session_id(&[b"\x4a".as_slice(), &[b'a'; 79]].concat()), None);
        assert_eq!(parse_session_id(&[b"\x4a".as_slice(), &[b'a'; 78]].concat()).unwrap().len(), 78);
        assert_eq!(parse_session_id(b"\x4aABCDEFGHIJKLMNOPQRSTUVW-"), None);
        let f = fallback_session_id(1234, &[0; 48]);
        assert_eq!(f, format!("1234{}", "A".repeat(64)));
    }
}
