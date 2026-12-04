//! Registration (PIN pairing), sans-IO.
//!
//! Spec: `docs/protocol/regist.md`.
//!
//! Flow driven by the caller:
//! 1. UDP: send [`search_request`] to `console:`[`PORT`], wait up to [`SEARCH_TIMEOUT`] for a
//!    datagram accepted by [`is_search_response`]; its source address is the TCP peer.
//! 2. Sleep [`SEARCH_SLEEP`], TCP connect (timeout [`CONNECT_TIMEOUT`]).
//! 3. Send [`Request::header`] then [`Request::payload`].
//! 4. Feed everything received so far to [`Request::parse_response`] until it returns
//!    [`ResponseStatus::Done`] (header deadline [`RESPONSE_TIMEOUT`], then a fresh
//!    [`RESPONSE_TIMEOUT`] for the body).
//!
//! No sockets, clocks or randomness here: the 16-byte `ambassador` nonce is a parameter.

use crate::rpcrypt::{Key, RpCrypt, RpCryptError};
use crate::session::reason_string;
use crate::target::Target;
use base64::Engine as _;
use std::time::Duration;

pub const PORT: u16 = 9295;
pub const SEARCH_TIMEOUT: Duration = Duration::from_millis(3000);
pub const SEARCH_SLEEP: Duration = Duration::from_millis(100);
pub const CONNECT_TIMEOUT: Duration = Duration::from_millis(3000);
pub const SEND_TIMEOUT: Duration = Duration::from_millis(3000);
pub const RESPONSE_TIMEOUT: Duration = Duration::from_millis(3000);
/// Placeholder local address used in the `HOST:` header when none is known.
pub const DEFAULT_LOCAL_ADDR: &str = "10.0.2.15";
/// Response header + body must fit this buffer.
pub const RESPONSE_BUF_SIZE: usize = 1500;
pub const PSN_ACCOUNT_ID_SIZE: usize = 8;

const INNER_HEADER_OFF: usize = 0x1e0;
/// Payload buffer size, 0x400 bytes.
const PAYLOAD_BUF_SIZE: usize = 0x400;
/// Request header buffer size, 0x100 bytes.
const HEADER_BUF_SIZE: usize = 0x100;
const CLIENT_TYPE: &str = "dabfa2ec873de5839bee8d3f4c0239c4282c07c25c6077a2931afcf0adc0d34f";
const CLIENT_TYPE_PS4_PRE10: &str = "Windows";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegistError {
    /// Bad input or response framing.
    InvalidData(&'static str),
    /// A buffer limit was exceeded.
    BufTooSmall(&'static str),
    /// `Ps5Unknown` has no `RP-Version` string.
    UnsupportedTarget(Target),
    /// HTTP status other than 200.
    HttpStatus { code: i64, reason: Option<u32> },
    /// Missing Content-Length or missing/invalid RegistKey, RP-Key or Mac.
    InvalidResponse(&'static str),
}

impl From<RpCryptError> for RegistError {
    fn from(_: RpCryptError) -> Self {
        RegistError::InvalidData("rpcrypt: invalid target or key offset")
    }
}

impl std::fmt::Display for RegistError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RegistError::InvalidData(s) => write!(f, "invalid data: {s}"),
            RegistError::BufTooSmall(s) => write!(f, "buffer too small: {s}"),
            RegistError::UnsupportedTarget(t) => write!(f, "unsupported target {t:?}"),
            RegistError::HttpStatus {
                code,
                reason: Some(r),
            } => {
                write!(
                    f,
                    "console replied HTTP {code}, reason {r:#x} ({})",
                    reason_string(*r)
                )
            }
            RegistError::HttpStatus { code, reason: None } => {
                write!(f, "console replied HTTP {code}")
            }
            RegistError::InvalidResponse(s) => write!(f, "invalid response: {s}"),
        }
    }
}

impl std::error::Error for RegistError {}

/// UDP search probe including its NUL terminator: `SRC3\0` (PS5) or `SRC2\0` (PS4).
pub fn search_request(target: Target) -> &'static [u8] {
    if target.is_ps5() {
        b"SRC3\0"
    } else {
        b"SRC2\0"
    }
}

/// Whether a datagram is the console's search reply (`RES3` / `RES2` prefix; the rest is ignored).
pub fn is_search_response(target: Target, datagram: &[u8]) -> bool {
    let res: &[u8] = if target.is_ps5() { b"RES3" } else { b"RES2" };
    datagram.starts_with(res)
}

/// Identity sent in the encrypted inner header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PsnId<'a> {
    /// Only accepted for targets before `Ps4_10`.
    OnlineId(&'a str),
    AccountId([u8; PSN_ACCOUNT_ID_SIZE]),
}

/// Decode a base64 PSN account id (standard alphabet, padded) into its 8 raw bytes.
pub fn parse_psn_account_id(b64: &str) -> Result<[u8; PSN_ACCOUNT_ID_SIZE], RegistError> {
    let raw = base64::engine::general_purpose::STANDARD
        .decode(b64.trim())
        .map_err(|_| RegistError::InvalidData("PSN account id is not valid base64"))?;
    raw.try_into()
        .map_err(|_| RegistError::InvalidData("PSN account id must decode to 8 bytes"))
}

fn request_path(target: Target) -> &'static str {
    match target {
        Target::Ps5Unknown | Target::Ps5_1 => "/sie/ps5/rp/sess/rgst",
        Target::Ps4_8 | Target::Ps4_9 => "/sce/rp/regist",
        _ => "/sie/ps4/rp/sess/rgst",
    }
}

/// HTTP request header.
pub fn request_header(
    target: Target,
    payload_len: usize,
    local_addr: &str,
) -> Result<Vec<u8>, RegistError> {
    let mut s = format!(
        "POST {} HTTP/1.1\r\n HTTP/1.1\r\nHOST: {local_addr}\r\nUser-Agent: remoteplay Windows\r\n\
         Connection: close\r\nContent-Length: {payload_len}\r\n",
        request_path(target)
    );
    if target >= Target::Ps4_9 {
        let ver = target
            .rp_version()
            .ok_or(RegistError::UnsupportedTarget(target))?;
        s.push_str("RP-Version: ");
        s.push_str(ver);
        s.push_str("\r\n");
    }
    s.push_str("\r\n");
    if s.len() >= HEADER_BUF_SIZE {
        return Err(RegistError::BufTooSmall("request header"));
    }
    Ok(s.into_bytes())
}

/// Request body (non-PSN).
/// Returns the payload and the crypt context needed to decrypt the response.
pub fn request_payload(
    target: Target,
    ambassador: &Key,
    pin: u32,
    psn_id: PsnId<'_>,
) -> Result<(Vec<u8>, RpCrypt), RegistError> {
    payload_with(target, ambassador, pin, psn_id, None)
}

/// What stands in for the PIN when registering through PSN.
#[derive(Clone, Copy)]
pub struct PsnSecret {
    /// 16 bytes the console published to the PSN session once it accepted the start command.
    pub custom_data1: Key,
    /// The two random values this client sent with the start command.
    pub data1: Key,
    pub data2: Key,
}

fn payload_with(
    target: Target,
    ambassador: &Key,
    pin: u32,
    psn_id: PsnId<'_>,
    psn: Option<&PsnSecret>,
) -> Result<(Vec<u8>, RpCrypt), RegistError> {
    let mut buf = vec![b'A'; INNER_HEADER_OFF];
    let mut online_id = match psn_id {
        PsnId::OnlineId(id) => Some(id),
        PsnId::AccountId(_) => None,
    };
    let crypt = if target < Target::Ps4_10 {
        let crypt = RpCrypt::init_regist_ps4_pre10(ambassador, pin);
        buf[0x11c..0x12c].copy_from_slice(&crypt.aeropause_ps4_pre10());
        crypt
    } else {
        let key_0_off = usize::from(buf[0x18d] & 0x1f);
        let key_1_off = usize::from(buf[0] >> 3);
        let (crypt, aero) = match psn {
            Some(s) => {
                let crypt =
                    RpCrypt::init_regist_psn(target, ambassador, key_0_off, &s.custom_data1, &s.data1, &s.data2)?;
                let aero = crypt.aeropause_psn(key_1_off)?;
                (crypt, aero)
            }
            None => {
                let crypt = RpCrypt::init_regist(target, ambassador, key_0_off, pin)?;
                let aero = crypt.aeropause(key_1_off)?;
                (crypt, aero)
            }
        };
        buf[0xc7..0xcf].copy_from_slice(&aero[8..]);
        buf[0x191..0x199].copy_from_slice(&aero[..8]);
        online_id = None;
        crypt
    };

    let inner = match (online_id, psn_id) {
        (Some(id), _) => format!("Client-Type: Windows\r\nNp-Online-Id: {id}\r\n"),
        (None, PsnId::AccountId(account_id)) => {
            let client_type = if target < Target::Ps4_10 {
                CLIENT_TYPE_PS4_PRE10
            } else {
                CLIENT_TYPE
            };
            let b64 = base64::engine::general_purpose::STANDARD.encode(account_id);
            format!("Client-Type: {client_type}\r\nNp-AccountId: {b64}\r\n")
        }
        (None, PsnId::OnlineId(_)) => {
            return Err(RegistError::InvalidData(
                "targets >= Ps4_10 need a PSN account id",
            ));
        }
    };
    if inner.len() >= PAYLOAD_BUF_SIZE - INNER_HEADER_OFF {
        return Err(RegistError::BufTooSmall("inner header"));
    }
    let start = buf.len();
    buf.extend_from_slice(inner.as_bytes());
    crypt.encrypt(0, &mut buf[start..]);
    Ok((buf, crypt))
}

/// A formatted registration request plus the state needed to read its response.
/// `Debug` shows the target and sizes only: the payload is keyed with the PIN or PSN secret.
#[derive(Clone)]
pub struct Request {
    pub target: Target,
    pub header: Vec<u8>,
    pub payload: Vec<u8>,
    crypt: RpCrypt,
}

/// Values the console returns, minus `console_pin`. `Debug` shows only the target, `ap_name`,
/// the nickname and the key type: never the keys, the MAC or the access point's SSID and BSSID.
#[derive(Clone, PartialEq, Eq)]
pub struct RegistResult {
    pub target: Target,
    pub ap_ssid: String,
    pub ap_bssid: String,
    pub ap_key: String,
    pub ap_name: String,
    pub server_mac: [u8; 6],
    pub server_nickname: String,
    /// Raw bytes of the hex `PSx-RegistKey` value, zero padded to 16.
    pub rp_regist_key: [u8; 16],
    pub rp_key_type: u32,
    pub rp_key: [u8; 16],
}

impl std::fmt::Debug for Request {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Request")
            .field("target", &self.target)
            .field("header_len", &self.header.len())
            .field("payload_len", &self.payload.len())
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for RegistResult {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RegistResult")
            .field("target", &self.target)
            .field("ap_ssid", &"<redacted>")
            .field("ap_bssid", &"<redacted>")
            .field("ap_key", &"<redacted>")
            .field("ap_name", &self.ap_name)
            .field("server_mac", &"<redacted>")
            .field("server_nickname", &self.server_nickname)
            .field("rp_regist_key", &"<redacted>")
            .field("rp_key_type", &self.rp_key_type)
            .field("rp_key", &"<redacted>")
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResponseStatus {
    /// `\r\n\r\n` not received yet.
    NeedHeader,
    /// Header complete; waiting for `content_length` body bytes.
    NeedBody {
        header_len: usize,
        content_length: usize,
    },
    Done(RegistResult),
}

impl Request {
    /// Build header + encrypted payload. `ambassador` must be 16 fresh random bytes.
    pub fn new(
        target: Target,
        ambassador: &Key,
        pin: u32,
        psn_id: PsnId<'_>,
        local_addr: &str,
    ) -> Result<Self, RegistError> {
        let (payload, crypt) = request_payload(target, ambassador, pin, psn_id)?;
        let header = request_header(target, payload.len(), local_addr)?;
        Ok(Self {
            target,
            header,
            payload,
            crypt,
        })
    }

    /// Registration through PSN: no PIN; the
    /// key comes from `secret`. `local_addr` is this machine's LAN address. Send [`Self::bytes`]
    /// as one RUDP session message; the whole response arrives in one datagram, so one call to
    /// [`Self::parse_response`] must return `Done`.
    pub fn new_psn(
        target: Target,
        ambassador: &Key,
        account_id: [u8; PSN_ACCOUNT_ID_SIZE],
        local_addr: &str,
        secret: &PsnSecret,
    ) -> Result<Self, RegistError> {
        if target < Target::Ps4_10 {
            return Err(RegistError::UnsupportedTarget(target));
        }
        let (payload, crypt) = payload_with(target, ambassador, 0, PsnId::AccountId(account_id), Some(secret))?;
        let header = request_header(target, payload.len(), local_addr)?;
        Ok(Self { target, header, payload, crypt })
    }

    /// Header followed by payload, as sent on the TCP stream.
    pub fn bytes(&self) -> Vec<u8> {
        [self.header.as_slice(), self.payload.as_slice()].concat()
    }

    /// Feed all bytes received on the TCP stream so far.
    pub fn parse_response(&self, received: &[u8]) -> Result<ResponseStatus, RegistError> {
        let Some(pos) = received.windows(4).position(|w| w == b"\r\n\r\n") else {
            if received.len() >= RESPONSE_BUF_SIZE {
                return Err(RegistError::BufTooSmall("response header"));
            }
            return Ok(ResponseStatus::NeedHeader);
        };
        let header_len = pos + 4;
        let (code, headers) = parse_http_response(&received[..header_len])?;

        if code != 200 {
            let reason = headers
                .iter()
                .find(|(k, _)| *k == b"RP-Application-Reason")
                .map(|(_, v)| c_strtoul(v, 16) as u32);
            return Err(RegistError::HttpStatus { code, reason });
        }

        let mut content_length = 0usize;
        for (k, v) in &headers {
            if *k == b"Content-Length" {
                content_length = c_strtoul(v, 0) as usize;
            }
        }
        if content_length == 0 {
            return Err(RegistError::InvalidResponse(
                "missing or invalid Content-Length",
            ));
        }
        if content_length > RESPONSE_BUF_SIZE - header_len {
            return Err(RegistError::BufTooSmall("response content"));
        }
        if received.len() < header_len + content_length {
            return Ok(ResponseStatus::NeedBody {
                header_len,
                content_length,
            });
        }

        let mut body = received[header_len..header_len + content_length].to_vec();
        self.crypt.decrypt(0, &mut body);
        parse_response_payload(self.target, &body).map(ResponseStatus::Done)
    }
}

/// Parses the decrypted response body.
pub fn parse_response_payload(target: Target, body: &[u8]) -> Result<RegistResult, RegistError> {
    let headers = http_header_parse(body)?;
    let ps5 = target.is_ps5();
    let mut r = RegistResult {
        target,
        ap_ssid: String::new(),
        ap_bssid: String::new(),
        ap_key: String::new(),
        ap_name: String::new(),
        server_mac: [0; 6],
        server_nickname: String::new(),
        rp_regist_key: [0; 16],
        rp_key_type: 0,
        rp_key: [0; 16],
    };
    let (nickname_key, regist_key_key, mac_key): (&[u8], &[u8], &[u8]) = if ps5 {
        (b"PS5-Nickname", b"PS5-RegistKey", b"PS5-Mac")
    } else {
        (b"PS4-Nickname", b"PS4-RegistKey", b"PS4-Mac")
    };
    let (mut mac_found, mut regist_key_found, mut key_found) = (false, false, false);

    for (key, value) in headers {
        let string_field = match key {
            b"AP-Ssid" => Some((&mut r.ap_ssid, 0x30)),
            b"AP-Bssid" => Some((&mut r.ap_bssid, 0x20)),
            b"AP-Key" => Some((&mut r.ap_key, 0x50)),
            b"AP-Name" => Some((&mut r.ap_name, 0x20)),
            k if k == nickname_key => Some((&mut r.server_nickname, 0x20)),
            _ => None,
        };
        if let Some((field, cap)) = string_field {
            // Values that would not fit the field are skipped.
            if value.len() < cap {
                *field = String::from_utf8_lossy(value).into_owned();
            }
            continue;
        }

        if key == regist_key_key {
            r.rp_regist_key = [0; 16];
            match parse_hex(&mut r.rp_regist_key, value) {
                Some(_) => regist_key_found = true,
                None => r.rp_regist_key = [0; 16],
            }
        } else if key == b"RP-KeyType" {
            r.rp_key_type = c_strtoul(value, 0) as u32;
        } else if key == b"RP-Key" {
            if parse_hex(&mut r.rp_key, value) == Some(16) {
                key_found = true;
            } else {
                r.rp_key = [0; 16];
            }
        } else if key == mac_key {
            if parse_hex(&mut r.server_mac, value) == Some(6) {
                mac_found = true;
            } else {
                r.server_mac = [0; 6];
            }
        }
        // RP-SupportCmd and unknown keys are ignored.
    }

    if !regist_key_found {
        return Err(RegistError::InvalidResponse("missing or invalid RegistKey"));
    }
    if !key_found {
        return Err(RegistError::InvalidResponse("missing or invalid RP-Key"));
    }
    if !mac_found {
        return Err(RegistError::InvalidResponse("missing or invalid Mac"));
    }
    Ok(r)
}

/// Parses the status line and headers. Returns the status code and the headers.
/// Header lines as `(key, value)` byte slices.
type Headers<'a> = Vec<(&'a [u8], &'a [u8])>;

fn parse_http_response(buf: &[u8]) -> Result<(i64, Headers<'_>), RegistError> {
    let rest = buf
        .strip_prefix(b"HTTP/1.1 ")
        .ok_or(RegistError::InvalidData("response is not HTTP/1.1"))?;
    let nl = rest
        .iter()
        .position(|&b| b == b'\n')
        .ok_or(RegistError::InvalidData("no status line"))?;
    let line_length = nl + 1;
    if rest.len() <= line_length {
        return Err(RegistError::InvalidData("nothing after status line"));
    }
    let code = c_strtoul(&rest[..nl], 10) as i64;
    if code == 0 {
        return Err(RegistError::InvalidData("bad status code"));
    }
    Ok((code, http_header_parse(&rest[line_length..])?))
}

/// Parses header lines, with these quirks:
/// stops at the first NUL, accepts both CR and LF as terminators, drops an unterminated last
/// line, and returns entries, in reverse wire order.
fn http_header_parse(buf: &[u8]) -> Result<Headers<'_>, RegistError> {
    const FAIL: RegistError = RegistError::InvalidData("malformed header line");
    let mut headers = Vec::new();
    let mut key_start = 0usize;
    let mut key_end = 0usize;
    let mut value_start: Option<usize> = None;
    let end = buf.len();
    let mut i = 0usize;
    while i < end {
        let c = buf[i];
        if c == 0 {
            break;
        }
        match value_start {
            None => {
                if c == b':' {
                    if key_start == i {
                        return Err(FAIL);
                    }
                    key_end = i;
                    i += 1;
                    if i == end {
                        return Err(FAIL);
                    }
                    if buf[i] == b' ' {
                        i += 1;
                    }
                    if i == end {
                        return Err(FAIL);
                    }
                    // As in C, the loop increment below skips the first value byte unexamined.
                    value_start = Some(i);
                } else if c == b'\r' || c == b'\n' {
                    if key_start + 1 < i {
                        return Err(FAIL);
                    }
                    key_start = i + 1;
                }
            }
            Some(v) => {
                if c == b'\r' || c == b'\n' {
                    if v == i {
                        return Err(FAIL);
                    }
                    headers.push((&buf[key_start..key_end], c_str(&buf[v..i])));
                    key_start = i + 1;
                    value_start = None;
                }
            }
        }
        i += 1;
    }
    headers.reverse();
    Ok(headers)
}

fn c_str(b: &[u8]) -> &[u8] {
    &b[..b.iter().position(|&c| c == 0).unwrap_or(b.len())]
}

/// `parse_hex`: even length, case-insensitive. Returns bytes written.
fn parse_hex(out: &mut [u8], hex: &[u8]) -> Option<usize> {
    if !hex.len().is_multiple_of(2) || hex.len() / 2 > out.len() {
        return None;
    }
    fn nibble(c: u8) -> Option<u8> {
        (c as char).to_digit(16).map(|d| d as u8)
    }
    for (i, pair) in hex.as_chunks::<2>().0.iter().enumerate() {
        out[i] = (nibble(pair[0])? << 4) | nibble(pair[1])?;
    }
    Some(hex.len() / 2)
}

/// C `strtoul`/`strtoull` (radix 0, 10 or 16): leading whitespace, optional sign, optional
/// `0x` prefix (radix 0/16), leading `0` means octal for radix 0. Overflow saturates;
/// a minus sign negates with wraparound. No digits yields 0.
fn c_strtoul(s: &[u8], radix: u32) -> u64 {
    let mut i = 0;
    while i < s.len() && matches!(s[i], b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c) {
        i += 1;
    }
    let neg = match s.get(i) {
        Some(b'-') => {
            i += 1;
            true
        }
        Some(b'+') => {
            i += 1;
            false
        }
        _ => false,
    };
    let has_hex_prefix = s.get(i) == Some(&b'0')
        && matches!(s.get(i + 1), Some(b'x' | b'X'))
        && s.get(i + 2).is_some_and(u8::is_ascii_hexdigit);
    let radix = match radix {
        0 if has_hex_prefix => {
            i += 2;
            16
        }
        0 if s.get(i) == Some(&b'0') => 8,
        0 => 10,
        16 if has_hex_prefix => {
            i += 2;
            16
        }
        r => r,
    };
    let mut v: u64 = 0;
    let mut overflow = false;
    while let Some(d) = s.get(i).and_then(|&c| (c as char).to_digit(radix)) {
        match v
            .checked_mul(u64::from(radix))
            .and_then(|x| x.checked_add(u64::from(d)))
        {
            Some(n) => v = n,
            None => overflow = true,
        }
        i += 1;
    }
    if overflow {
        u64::MAX
    } else if neg {
        v.wrapping_neg()
    } else {
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Shared inputs.
    const AMBASSADOR: Key = [
        0x13, 0x37, 0xde, 0xad, 0xbe, 0xef, 0xc0, 0xff, 0xee, 0x42, 0x63, 0x68, 0x69, 0x61, 0x6b,
        0x69,
    ];
    const PIN: u32 = 13374201;
    const PSN_ID: &str = "ExampleUser12345";
    const AEROPAUSE_PRE10: Key = [
        0x0b, 0xe1, 0x2f, 0xbb, 0x4c, 0x7c, 0x99, 0x4a, 0x41, 0x1e, 0x2d, 0x4c, 0xa4, 0x19, 0xf4,
        0x35,
    ];

    #[test]
    fn debug_hides_keys() {
        let r = RegistResult {
            target: Target::Ps5_1,
            ap_ssid: "home-ssid".into(),
            ap_bssid: "home-bssid".into(),
            ap_key: "wifi-secret".into(),
            ap_name: String::new(),
            server_mac: [0x9e; 6],
            server_nickname: "PS5".into(),
            rp_regist_key: [0xab; 16],
            rp_key_type: 0,
            rp_key: [0xcd; 16],
        };
        let shown = format!("{r:?} {:?}", ResponseStatus::Done(r.clone()));
        assert!(shown.contains("<redacted>") && shown.contains("PS5"), "{shown}");
        for leak in ["171", "205", "158", "wifi-secret", "home-ssid", "home-bssid"] {
            assert!(!shown.contains(leak), "{leak} in {shown}");
        }

        let secret = PsnSecret { custom_data1: [0xab; 16], data1: [0xcd; 16], data2: [0xef; 16] };
        let req = Request::new_psn(Target::Ps5_1, &AMBASSADOR, [0x11; 8], "10.0.0.2", &secret).unwrap();
        let shown = format!("{req:?}");
        assert!(shown.starts_with("Request") && !shown.contains('['), "only sizes: {shown}");
    }

    #[test]
    fn aeropause_ps4_pre10() {
        assert_eq!(RpCrypt::init_regist_ps4_pre10(&AMBASSADOR, PIN).aeropause_ps4_pre10(), AEROPAUSE_PRE10);
    }

    #[test]
    fn pin_bright_ps4_pre10() {
        let c = RpCrypt::init_regist_ps4_pre10(&AMBASSADOR, PIN);
        assert_eq!(
            c.bright(),
            &[
                0x3f, 0xd0, 0xd6, 0x4f, 0xdc, 0xbb, 0x3e, 0xcc, 0x50, 0xba, 0xed, 0xef, 0x97, 0x34,
                0xc7, 0xc9
            ]
        );
    }

    #[test]
    fn request_payload_ps4_pre10() {
        // Expected: 0x11c x 'A', aeropause, 'A' up to 0x1e0, then the ciphertext.
        let mut expected = vec![0x41u8; 0x1e0];
        expected[0x11c..0x12c].copy_from_slice(&AEROPAUSE_PRE10);
        expected.extend_from_slice(&[
            0xf2, 0xfd, 0x4d, 0xdc, 0x86, 0x21, 0xda, 0x3d, 0x9f, 0x35, 0xf3, 0xdf, 0x82, 0x58,
            0x65, 0x08, 0x6f, 0xb5, 0xee, 0xd1, 0x1e, 0xdd, 0xdd, 0xaa, 0x5a, 0xce, 0x28, 0xdf,
            0x2f, 0x13, 0x9c, 0x0c, 0x66, 0x6f, 0xec, 0x1c, 0x5b, 0xc1, 0x97, 0x04, 0x0e, 0xd8,
            0x77, 0x55, 0x4a, 0xe2, 0xb2, 0x31, 0x64, 0x7c, 0x9f, 0xb5, 0x27, 0x3f,
        ]);
        let (payload, _) =
            request_payload(Target::Ps4_9, &AMBASSADOR, PIN, PsnId::OnlineId(PSN_ID)).unwrap();
        assert_eq!(payload.len(), 534);
        assert_eq!(payload, expected);
    }

    #[test]
    fn request_header_format() {
        let h = request_header(Target::Ps5_1, 0x1e0 + 100, DEFAULT_LOCAL_ADDR).unwrap();
        assert_eq!(
            h,
            b"POST /sie/ps5/rp/sess/rgst HTTP/1.1\r\n HTTP/1.1\r\nHOST: 10.0.2.15\r\nUser-Agent: remoteplay Windows\r\n\
              Connection: close\r\nContent-Length: 580\r\nRP-Version: 1.0\r\n\r\n"
        );
        let h = request_header(Target::Ps4_8, 534, DEFAULT_LOCAL_ADDR).unwrap();
        assert_eq!(
            h,
            b"POST /sce/rp/regist HTTP/1.1\r\n HTTP/1.1\r\nHOST: 10.0.2.15\r\nUser-Agent: remoteplay Windows\r\n\
              Connection: close\r\nContent-Length: 534\r\n\r\n"
        );
        let h = String::from_utf8(request_header(Target::Ps4_10, 1, "1.2.3.4").unwrap()).unwrap();
        assert!(
            h.starts_with("POST /sie/ps4/rp/sess/rgst ") && h.ends_with("RP-Version: 10.0\r\n\r\n")
        );
        assert_eq!(
            request_header(Target::Ps5Unknown, 1, "x"),
            Err(RegistError::UnsupportedTarget(Target::Ps5Unknown))
        );
        assert!(matches!(
            request_header(Target::Ps5_1, 1, &"9".repeat(200)),
            Err(RegistError::BufTooSmall(_))
        ));
    }

    #[test]
    fn search_packets() {
        assert_eq!(search_request(Target::Ps5_1), b"SRC3\0");
        assert_eq!(search_request(Target::Ps4_10), b"SRC2\0");
        assert!(is_search_response(Target::Ps5_1, b"RES3\0junk"));
        assert!(!is_search_response(Target::Ps5_1, b"RES2"));
        assert!(!is_search_response(Target::Ps4_9, b"RES"));
    }

    /// >= 10 payload: no upstream vector, so check layout and round-trip with the same crypt.
    #[test]
    fn request_payload_ps5_layout() {
        let account = [1, 2, 3, 4, 5, 6, 7, 8];
        let (payload, crypt) =
            request_payload(Target::Ps5_1, &AMBASSADOR, PIN, PsnId::AccountId(account)).unwrap();
        let expected_crypt =
            RpCrypt::init_regist(Target::Ps5_1, &AMBASSADOR, 0x41 & 0x1f, PIN).unwrap();
        assert_eq!(crypt, expected_crypt);
        let aero = crypt.aeropause(0x41 >> 3).unwrap();
        assert_eq!(payload[0xc7..0xcf], aero[8..]);
        assert_eq!(payload[0x191..0x199], aero[..8]);
        assert_eq!(payload[0], b'A');
        assert_eq!(payload[0x18d], b'A');
        let mut inner = payload[0x1e0..].to_vec();
        crypt.decrypt(0, &mut inner);
        assert_eq!(
            inner,
            format!("Client-Type: {CLIENT_TYPE}\r\nNp-AccountId: AQIDBAUGBwg=\r\n").as_bytes()
        );
        assert!(matches!(
            request_payload(Target::Ps4_10, &AMBASSADOR, PIN, PsnId::OnlineId(PSN_ID)),
            Err(RegistError::InvalidData(_))
        ));
    }

    #[test]
    fn psn_request_uses_the_psn_key_and_the_local_address() {
        let account = [1, 2, 3, 4, 5, 6, 7, 8];
        let secret = PsnSecret { custom_data1: [0x11; 16], data1: [0x22; 16], data2: [0x33; 16] };
        let req = Request::new_psn(Target::Ps5_1, &AMBASSADOR, account, "192.168.1.20", &secret).unwrap();
        let crypt = RpCrypt::init_regist_psn(
            Target::Ps5_1, &AMBASSADOR, 0x41 & 0x1f, &secret.custom_data1, &secret.data1, &secret.data2,
        )
        .unwrap();
        assert_eq!(req.crypt, crypt);
        let aero = crypt.aeropause_psn(0x41 >> 3).unwrap();
        assert_eq!(req.payload[0xc7..0xcf], aero[8..]);
        assert_eq!(req.payload[0x191..0x199], aero[..8]);
        let mut inner = req.payload[0x1e0..].to_vec();
        crypt.decrypt(0, &mut inner);
        assert_eq!(inner, format!("Client-Type: {CLIENT_TYPE}\r\nNp-AccountId: AQIDBAUGBwg=\r\n").as_bytes());
        let header = String::from_utf8(req.header.clone()).unwrap();
        assert!(header.starts_with("POST /sie/ps5/rp/sess/rgst HTTP/1.1\r\n"));
        assert!(header.contains("\r\nHOST: 192.168.1.20\r\n"));
        // The PIN path is untouched by the PSN one.
        let (pin_payload, _) = request_payload(Target::Ps5_1, &AMBASSADOR, PIN, PsnId::AccountId(account)).unwrap();
        assert_ne!(pin_payload, req.payload);
        assert!(matches!(
            Request::new_psn(Target::Ps4_9, &AMBASSADOR, account, "192.168.1.20", &secret),
            Err(RegistError::UnsupportedTarget(_))
        ));
    }

    #[test]
    fn pre10_account_id_uses_windows_client_type() {
        let (payload, crypt) =
            request_payload(Target::Ps4_9, &AMBASSADOR, PIN, PsnId::AccountId([0xff; 8])).unwrap();
        let mut inner = payload[0x1e0..].to_vec();
        crypt.decrypt(0, &mut inner);
        assert_eq!(
            inner,
            b"Client-Type: Windows\r\nNp-AccountId: //////////8=\r\n"
        );
    }

    fn response_for(req: &Request, status: &str, plain_body: &[u8]) -> Vec<u8> {
        let mut body = plain_body.to_vec();
        req.crypt.encrypt(0, &mut body);
        let mut out = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\n\r\n",
            body.len()
        )
        .into_bytes();
        out.extend_from_slice(&body);
        out
    }

    const PS5_BODY: &[u8] = b"AP-Ssid: ssid\r\nAP-Bssid: bssid\r\nAP-Key: key\r\nAP-Name: name\r\n\
        PS5-Mac: a0B1c2D3e4F5\r\nPS5-RegistKey: 0011223344556677\r\nPS5-Nickname: Living Room\r\n\
        RP-KeyType: 0x10\r\nRP-Key: 000102030405060708090a0b0c0d0e0f\r\nRP-SupportCmd: 7\r\nX-Unknown: y\r\n";

    #[test]
    fn response_round_trip_ps5() {
        let req = Request::new(
            Target::Ps5_1,
            &AMBASSADOR,
            PIN,
            PsnId::AccountId([9; 8]),
            DEFAULT_LOCAL_ADDR,
        )
        .unwrap();
        assert_eq!(req.bytes().len(), req.header.len() + req.payload.len());
        let resp = response_for(&req, "200 OK", PS5_BODY);
        let header_len = resp.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;

        assert_eq!(
            req.parse_response(&resp[..10]),
            Ok(ResponseStatus::NeedHeader)
        );
        assert_eq!(
            req.parse_response(&resp[..header_len + 3]),
            Ok(ResponseStatus::NeedBody {
                header_len,
                content_length: PS5_BODY.len()
            })
        );
        let ResponseStatus::Done(r) = req.parse_response(&resp).unwrap() else {
            panic!("not done")
        };
        assert_eq!(r.target, Target::Ps5_1);
        assert_eq!(
            (
                r.ap_ssid.as_str(),
                r.ap_bssid.as_str(),
                r.ap_key.as_str(),
                r.ap_name.as_str()
            ),
            ("ssid", "bssid", "key", "name")
        );
        assert_eq!(r.server_mac, [0xa0, 0xb1, 0xc2, 0xd3, 0xe4, 0xf5]);
        assert_eq!(r.server_nickname, "Living Room");
        assert_eq!(
            r.rp_regist_key,
            [
                0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0, 0, 0, 0, 0, 0, 0, 0
            ]
        );
        assert_eq!(r.rp_key_type, 16);
        assert_eq!(
            r.rp_key,
            [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15]
        );
    }

    #[test]
    fn response_ps4_keys_ignored_for_ps5() {
        let body = b"PS4-Mac: a0b1c2d3e4f5\r\nPS4-RegistKey: 00\r\nRP-Key: 000102030405060708090a0b0c0d0e0f\r\n";
        assert!(matches!(
            parse_response_payload(Target::Ps5_1, body),
            Err(RegistError::InvalidResponse(_))
        ));
        let r = parse_response_payload(Target::Ps4_10, body).unwrap();
        assert_eq!(r.rp_regist_key[0], 0);
        assert_eq!(r.server_mac[5], 0xf5);
    }

    #[test]
    fn response_missing_or_invalid_fields() {
        let ok_key = "RP-Key: 000102030405060708090a0b0c0d0e0f\r\n";
        let ok_mac = "PS5-Mac: a0b1c2d3e4f5\r\n";
        let ok_rk = "PS5-RegistKey: 0011\r\n";
        for body in [
            format!("{ok_key}{ok_mac}"),
            format!("{ok_rk}{ok_mac}"),
            format!("{ok_rk}{ok_key}"),
            format!("{ok_rk}{ok_key}PS5-Mac: a0b1c2d3e4\r\n"),
            format!("{ok_rk}{ok_mac}RP-Key: 0001\r\n"),
            format!("PS5-RegistKey: 0g\r\n{ok_key}{ok_mac}"),
            format!("PS5-RegistKey: {}\r\n{ok_key}{ok_mac}", "00".repeat(17)),
        ] {
            assert!(
                matches!(
                    parse_response_payload(Target::Ps5_1, body.as_bytes()),
                    Err(RegistError::InvalidResponse(_))
                ),
                "{body:?}"
            );
        }
        // Unterminated last line is dropped (parser quirk).
        let body = format!("{ok_rk}{ok_key}PS5-Mac: a0b1c2d3e4f5");
        assert!(matches!(
            parse_response_payload(Target::Ps5_1, body.as_bytes()),
            Err(RegistError::InvalidResponse(_))
        ));
        // Too-long string is skipped, not an error.
        let body = format!(
            "{ok_rk}{ok_key}{ok_mac}PS5-Nickname: {}\r\n",
            "n".repeat(0x20)
        );
        assert_eq!(
            parse_response_payload(Target::Ps5_1, body.as_bytes())
                .unwrap()
                .server_nickname,
            ""
        );
    }

    #[test]
    fn response_http_errors() {
        let req = Request::new(
            Target::Ps5_1,
            &AMBASSADOR,
            PIN,
            PsnId::AccountId([9; 8]),
            DEFAULT_LOCAL_ADDR,
        )
        .unwrap();
        assert_eq!(
            req.parse_response(
                b"HTTP/1.1 403 Forbidden\r\nRP-Application-Reason: 80108b09\r\n\r\n"
            ),
            Err(RegistError::HttpStatus {
                code: 403,
                reason: Some(crate::session::reason::REGIST_FAILED)
            })
        );
        assert_eq!(
            req.parse_response(b"HTTP/1.1 500 Err\r\nX: y\r\n\r\n"),
            Err(RegistError::HttpStatus {
                code: 500,
                reason: None
            })
        );
        assert!(matches!(
            req.parse_response(b"HTTP/1.0 200 OK\r\nX: y\r\n\r\n"),
            Err(RegistError::InvalidData(_))
        ));
        assert!(matches!(
            req.parse_response(b"HTTP/1.1 abc\r\nX: y\r\n\r\n"),
            Err(RegistError::InvalidData(_))
        ));
        assert!(matches!(
            req.parse_response(b"HTTP/1.1 200 OK\r\nX: y\r\n\r\n"),
            Err(RegistError::InvalidResponse(_))
        ));
        assert!(matches!(
            req.parse_response(b"HTTP/1.1 200 OK\r\nContent-Length: 1500\r\n\r\n"),
            Err(RegistError::BufTooSmall(_))
        ));
        assert!(matches!(
            req.parse_response(&[b'x'; RESPONSE_BUF_SIZE]),
            Err(RegistError::BufTooSmall(_))
        ));
    }

    #[test]
    fn header_parse_quirks() {
        // Reverse wire order; earliest duplicate is processed last.
        let h = http_header_parse(b"A: 1\r\nB: 2\r\nA: 3\r\n").unwrap();
        assert_eq!(h, vec![(&b"A"[..], &b"3"[..]), (b"B", b"2"), (b"A", b"1")]);
        assert!(http_header_parse(b": x\r\n").is_err());
        assert!(http_header_parse(b"noclon\r\n").is_err());
        assert!(http_header_parse(b"K:").is_err());
        assert!(http_header_parse(b"K: ").is_err());
        assert_eq!(http_header_parse(b"K: v\r\n\0Z: z\r\n").unwrap().len(), 1);
    }

    #[test]
    fn psn_account_id_base64() {
        assert_eq!(
            parse_psn_account_id("AQIDBAUGBwg="),
            Ok([1, 2, 3, 4, 5, 6, 7, 8])
        );
        assert!(parse_psn_account_id("AQID").is_err());
        assert!(parse_psn_account_id("!!!").is_err());
    }

    #[test]
    fn strtoul_like_c() {
        assert_eq!(c_strtoul(b"0x10", 0), 16);
        assert_eq!(c_strtoul(b"010", 0), 8);
        assert_eq!(c_strtoul(b" 42abc", 0), 42);
        assert_eq!(c_strtoul(b"80108b09", 16), 0x80108b09);
        assert_eq!(c_strtoul(b"0x80108b09", 16), 0x80108b09);
        assert_eq!(c_strtoul(b"zz", 10), 0);
        assert_eq!(c_strtoul(b"200 OK", 10), 200);
    }
}
