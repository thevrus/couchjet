//! Session init request (`GET .../sess/init` -> `RP-Nonce`), sans-IO.
//!
//! Spec: `docs/protocol/session.md` sections 2 and 3.
//!
//! Flow driven by the caller:
//! 1. TCP connect to `console:`[`PORT`] (timeout [`CONNECT_TIMEOUT`]), send [`init_request`].
//! 2. Feed everything received to [`parse_init_response`] until it is not `None`
//!    (timeout [`RESPONSE_TIMEOUT`]), then close the connection.
//! 3. On [`InitResult::VersionMismatch`] retry with the server's target (at most 3 requests total,
//!    see [`MAX_INIT_REQUESTS`]). On success build the ctrl crypto with
//!    [`RpCrypt::init_auth`]`(target, nonce, rp_key)` and continue in [`crate::ctrl`].

use crate::rpcrypt::{self, RpCrypt, RpCryptError};
use crate::target::Target;
use base64::Engine as _;
use std::time::Duration;

/// Session HTTP and ctrl TCP port.
pub const PORT: u16 = 9295;
/// Stream connection (Takion) UDP port.
pub const STREAM_PORT: u16 = 9296;
pub const CONNECT_TIMEOUT: Duration = Duration::from_millis(5000);
pub const RESPONSE_TIMEOUT: Duration = Duration::from_millis(5000);
/// Wait after the init request before connecting ctrl (spec section 1).
pub const CTRL_CONNECT_DELAY: Duration = Duration::from_millis(10);
/// Wait for a session id or PIN request after ctrl starts.
pub const CTRL_SESSION_ID_TIMEOUT: Duration = Duration::from_millis(10000);
/// Initial request plus up to two retries on RP-Version mismatch.
pub const MAX_INIT_REQUESTS: usize = 3;
/// HTTP request and response header buffers are 512 bytes.
pub const HTTP_BUF_SIZE: usize = 512;
pub const DID_SIZE: usize = 32;

/// RP-Application-Reason codes.
pub mod reason {
    pub const REGIST_FAILED: u32 = 0x8010_8b09;
    pub const INVALID_PSN_ID: u32 = 0x8010_8b02;
    pub const IN_USE: u32 = 0x8010_8b10;
    pub const CRASH: u32 = 0x8010_8b15;
    pub const RP_VERSION: u32 = 0x8010_8b11;
    pub const UNKNOWN: u32 = 0x8010_8bff;
}

/// Text for an RP-Application-Reason code.
pub fn reason_string(code: u32) -> &'static str {
    match code {
        reason::REGIST_FAILED => "Regist failed, probably invalid PIN",
        reason::INVALID_PSN_ID => "Invalid PSN ID",
        reason::IN_USE => "Remote is already in use",
        reason::CRASH => "Remote Play on Console crashed",
        reason::RP_VERSION => "RP-Version mismatch",
        _ => "unknown",
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionError {
    /// No RP-Version string for this target (`Ps4Unknown` / `Ps5Unknown`).
    UnknownTarget,
    /// The request would not fit the 512-byte buffer.
    RequestTooLong,
    /// Response header longer than 512 bytes or not parseable HTTP.
    BadResponse(&'static str),
    RpCrypt(RpCryptError),
}

impl std::fmt::Display for SessionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SessionError::UnknownTarget => f.write_str("session: target has no RP-Version"),
            SessionError::RequestTooLong => f.write_str("session: request exceeds 512 bytes"),
            SessionError::BadResponse(why) => write!(f, "session: bad response: {why}"),
            SessionError::RpCrypt(e) => write!(f, "session: {e}"),
        }
    }
}

impl std::error::Error for SessionError {}

impl From<RpCryptError> for SessionError {
    fn from(e: RpCryptError) -> Self {
        SessionError::RpCrypt(e)
    }
}

/// `nibble_char`: including the quirk that values 0xa..0xf
/// map to `'a' + v` ('k'..'p'). Latent for ASCII-hex regist keys (spec 2.2).
fn nibble_char(v: u8) -> char {
    match v {
        0..=9 => (b'0' + v) as char,
        0xa..=0xf => (b'a' + v) as char,
        _ => '0',
    }
}

/// Regist key as sent in `RP-Registkey`: bytes up to the first NUL, hex via `format_hex`.
pub fn regist_key_hex(regist_key: &[u8; 16]) -> String {
    let len = regist_key.iter().position(|&b| b == 0).unwrap_or(regist_key.len());
    regist_key[..len]
        .iter()
        .flat_map(|&b| [nibble_char(b >> 4), nibble_char(b & 0xf)])
        .collect()
}

/// Init request path for a target.
pub fn init_path(target: Target) -> &'static str {
    match target {
        Target::Ps4_8 | Target::Ps4_9 => "/sce/rp/session",
        t if t.is_ps5() => "/sie/ps5/rp/sess/init",
        _ => "/sie/ps4/rp/sess/init",
    }
}

/// Session init request bytes. `host` is the numeric IP string.
pub fn init_request(target: Target, host: &str, regist_key: &[u8; 16]) -> Result<Vec<u8>, SessionError> {
    init_request_at(target, host, PORT, regist_key)
}

/// The same request for a console reached through PSN: `Host` names the console's public
/// address and the port the hole was punched to.
pub fn init_request_at(target: Target, host: &str, port: u16, regist_key: &[u8; 16]) -> Result<Vec<u8>, SessionError> {
    let rp_version = target.rp_version().ok_or(SessionError::UnknownTarget)?;
    let req = format!(
        "GET {} HTTP/1.1\r\n\
         Host: {host}:{port}\r\n\
         User-Agent: remoteplay Windows\r\n\
         Connection: close\r\n\
         Content-Length: 0\r\n\
         RP-Registkey: {}\r\n\
         Rp-Version: {rp_version}\r\n\
         \r\n",
        init_path(target),
        regist_key_hex(regist_key),
    );
    if req.len() >= HTTP_BUF_SIZE {
        return Err(SessionError::RequestTooLong);
    }
    Ok(req.into_bytes())
}

/// Parses an `RP-Version` value into a target.
pub fn rp_version_parse(s: &str, is_ps5: bool) -> Option<Target> {
    match (is_ps5, s) {
        (true, "1.0") => Some(Target::Ps5_1),
        (false, "8.0") => Some(Target::Ps4_8),
        (false, "9.0") => Some(Target::Ps4_9),
        (false, "10.0") => Some(Target::Ps4_10),
        _ => None,
    }
}

/// Parsed HTTP response header. Header order is the wire order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpResponse<'a> {
    pub code: u32,
    pub headers: Vec<(&'a str, &'a str)>,
    /// Length of the header including the final `\r\n\r\n`.
    pub header_len: usize,
}

impl<'a> HttpResponse<'a> {
    /// First header with this exact (case-sensitive) name, matching a last-assignment-wins
    /// scan of the reversed header list.
    pub fn get(&self, key: &str) -> Option<&'a str> {
        self.headers.iter().find(|(k, _)| *k == key).map(|(_, v)| *v)
    }

    pub fn get_ignore_case(&self, key: &str) -> Option<&'a str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(key)).map(|(_, v)| *v)
    }
}

/// Parse an HTTP/1.1 response header once `\r\n\r\n` is in `buf`.
/// `Ok(None)` = need more bytes. Header must fit `max_header`.
pub(crate) fn parse_http_header(buf: &[u8], max_header: usize) -> Result<Option<HttpResponse<'_>>, SessionError> {
    let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
        if buf.len() >= max_header {
            return Err(SessionError::BadResponse("header too long"));
        }
        return Ok(None);
    };
    let header_len = end + 4;
    if header_len > max_header {
        return Err(SessionError::BadResponse("header too long"));
    }
    let text = std::str::from_utf8(&buf[..end]).map_err(|_| SessionError::BadResponse("non-UTF-8 header"))?;
    let mut lines = text.split("\r\n");
    let status = lines.next().unwrap_or_default();
    let rest = status
        .strip_prefix("HTTP/1.1 ")
        .ok_or(SessionError::BadResponse("not HTTP/1.1"))?;
    let digits: &str = &rest[..rest.bytes().take_while(u8::is_ascii_digit).count()];
    let code: u32 = digits.parse().map_err(|_| SessionError::BadResponse("bad status"))?;
    if code == 0 {
        return Err(SessionError::BadResponse("bad status"));
    }
    let mut headers = Vec::new();
    for line in lines {
        let (k, v) = line.split_once(':').ok_or(SessionError::BadResponse("header line without ':'"))?;
        if k.is_empty() {
            return Err(SessionError::BadResponse("empty header name"));
        }
        let v = v.strip_prefix(' ').unwrap_or(v);
        if v.is_empty() {
            return Err(SessionError::BadResponse("empty header value"));
        }
        headers.push((k, v));
    }
    Ok(Some(HttpResponse { code, headers, header_len }))
}

/// Outcome of the session init request.
#[derive(Clone, PartialEq, Eq)]
pub enum InitResult {
    /// HTTP 200 with a valid 16-byte `RP-Nonce`. `rp_version` is the server's header if any.
    Ok { nonce: rpcrypt::Key, rp_version: Option<String> },
    /// RP-Version mismatch: retry with `server_target`.
    VersionMismatch { server_target: Target },
    /// Anything else. `reason` is `RP-Application-Reason` (0 if absent).
    Failed { http_code: u32, reason: u32, rp_version: Option<String>, nonce_invalid: bool },
}

impl std::fmt::Debug for InitResult {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            InitResult::Ok { rp_version, .. } => f
                .debug_struct("Ok")
                .field("rp_version", rp_version)
                .finish_non_exhaustive(),
            InitResult::VersionMismatch { server_target } => f
                .debug_struct("VersionMismatch")
                .field("server_target", server_target)
                .finish(),
            InitResult::Failed { http_code, reason, rp_version, nonce_invalid } => f
                .debug_struct("Failed")
                .field("http_code", http_code)
                .field("reason", &format_args!("{reason:#x} ({})", reason_string(*reason)))
                .field("rp_version", rp_version)
                .field("nonce_invalid", nonce_invalid)
                .finish(),
        }
    }
}

/// C `strtoul(value, NULL, 16)`: optional `0x`, hex digits up to the first non-digit.
fn strtoul_hex(s: &str) -> u32 {
    let s = s.trim_start();
    let s = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")).unwrap_or(s);
    s.chars()
        .map_while(|c| c.to_digit(16))
        .fold(0u64, |acc, d| (acc << 4 | u64::from(d)).min(u64::from(u32::MAX))) as u32
}

/// Parse the init response. `target` is the target the request
/// was sent with. `Ok(None)`: header incomplete.
pub fn parse_init_response(buf: &[u8], target: Target) -> Result<Option<InitResult>, SessionError> {
    let Some(resp) = parse_http_header(buf, HTTP_BUF_SIZE)? else {
        return Ok(None);
    };
    let nonce = resp.get("RP-Nonce");
    let rp_version = resp.get_ignore_case("RP-Version").map(str::to_owned);
    let reason = resp.get("RP-Application-Reason").map(strtoul_hex).unwrap_or(0);

    if resp.code == 200
        && let Some(nonce) = nonce
    {
        let decoded = base64::engine::general_purpose::STANDARD.decode(nonce.trim_end());
        return Ok(Some(match decoded.ok().and_then(|d| <rpcrypt::Key>::try_from(d).ok()) {
            Some(nonce) => InitResult::Ok { nonce, rp_version },
            None => InitResult::Failed { http_code: resp.code, reason, rp_version, nonce_invalid: true },
        }));
    }

    let ours = target.rp_version().unwrap_or("");
    if matches!(reason, reason::RP_VERSION | reason::UNKNOWN)
        && let Some(server) = rp_version.as_deref()
        && server != ours
    {
        let server_target = match rp_version_parse(server, target.is_ps5()) {
            Some(t) => Some(t),
            // "probably nonsense, let's try with 9.0"
            None if server == "5.0" => Some(Target::Ps4_9),
            None => None,
        };
        if let Some(server_target) = server_target {
            return Ok(Some(InitResult::VersionMismatch { server_target }));
        }
    }
    Ok(Some(InitResult::Failed { http_code: resp.code, reason, rp_version, nonce_invalid: false }))
}

/// `connect_info.did`: fixed prefix, 16 random bytes, 6 zero bytes.
pub fn make_did(random: &[u8; 16]) -> [u8; DID_SIZE] {
    let mut did = [0u8; DID_SIZE];
    did[..10].copy_from_slice(&[0x00, 0x18, 0x00, 0x00, 0x00, 0x07, 0x00, 0x40, 0x00, 0x80]);
    did[10..26].copy_from_slice(random);
    did
}

/// Ctrl/launch-spec crypto from the init nonce.
pub fn init_rpcrypt(target: Target, nonce: &rpcrypt::Key, rp_key: &rpcrypt::Key) -> Result<RpCrypt, SessionError> {
    Ok(RpCrypt::init_auth(target, nonce, rp_key)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn regist_key_hex_cuts_at_nul_and_keeps_nibble_quirk() {
        let mut k = [0u8; 16];
        k[..8].copy_from_slice(b"1a2b3c4d");
        assert_eq!(regist_key_hex(&k), "3161326233633464");
        let mut k = [0u8; 16];
        k[0] = 0xab;
        assert_eq!(regist_key_hex(&k), "kl");
    }

    #[test]
    fn ps5_request_bytes() {
        let mut k = [0u8; 16];
        k[..8].copy_from_slice(b"12345678");
        let r = init_request(Target::Ps5_1, "192.168.1.2", &k).unwrap();
        assert_eq!(
            std::str::from_utf8(&r).unwrap(),
            "GET /sie/ps5/rp/sess/init HTTP/1.1\r\n\
             Host: 192.168.1.2:9295\r\n\
             User-Agent: remoteplay Windows\r\n\
             Connection: close\r\n\
             Content-Length: 0\r\n\
             RP-Registkey: 3132333435363738\r\n\
             Rp-Version: 1.0\r\n\
             \r\n"
        );
        let remote = init_request_at(Target::Ps5_1, "192.168.1.2", 50123, &k).unwrap();
        let lan = String::from_utf8(r).unwrap();
        assert_eq!(String::from_utf8(remote).unwrap(), lan.replace(":9295\r\n", ":50123\r\n"));
        assert!(init_request(Target::Ps5Unknown, "x", &k).is_err());
        assert_eq!(init_path(Target::Ps4_9), "/sce/rp/session");
        assert_eq!(init_path(Target::Ps4_10), "/sie/ps4/rp/sess/init");
    }

    #[test]
    fn response_ok() {
        let resp = b"HTTP/1.1 200 OK\r\nRP-Version: 1.0\r\nRP-Nonce: AAECAwQFBgcICQoLDA0ODw==\r\n\r\n";
        assert_eq!(parse_init_response(&resp[..20], Target::Ps5_1).unwrap(), None);
        match parse_init_response(resp, Target::Ps5_1).unwrap().unwrap() {
            InitResult::Ok { nonce, rp_version } => {
                assert_eq!(nonce, core::array::from_fn(|i| i as u8));
                assert_eq!(rp_version.as_deref(), Some("1.0"));
            }
            r => panic!("{r:?}"),
        }
    }

    #[test]
    fn response_bad_nonce_and_mismatch() {
        let resp = b"HTTP/1.1 200 OK\r\nRP-Nonce: AAEC\r\n\r\n";
        assert!(matches!(
            parse_init_response(resp, Target::Ps5_1).unwrap().unwrap(),
            InitResult::Failed { nonce_invalid: true, .. }
        ));
        let resp = b"HTTP/1.1 403 Forbidden\r\nRP-Application-Reason: 80108b11\r\nRP-Version: 9.0\r\n\r\n";
        assert_eq!(
            parse_init_response(resp, Target::Ps4_10).unwrap().unwrap(),
            InitResult::VersionMismatch { server_target: Target::Ps4_9 }
        );
        let resp = b"HTTP/1.1 403 Forbidden\r\nRP-Application-Reason: 80108b11\r\nRP-Version: 5.0\r\n\r\n";
        assert_eq!(
            parse_init_response(resp, Target::Ps4_10).unwrap().unwrap(),
            InitResult::VersionMismatch { server_target: Target::Ps4_9 }
        );
        let resp = b"HTTP/1.1 403 Forbidden\r\nRP-Application-Reason: 80108b10\r\n\r\n";
        assert!(matches!(
            parse_init_response(resp, Target::Ps5_1).unwrap().unwrap(),
            InitResult::Failed { http_code: 403, reason: reason::IN_USE, .. }
        ));
        assert!(parse_init_response(&[b'x'; 600], Target::Ps5_1).is_err());
    }

    #[test]
    fn did_layout() {
        let d = make_did(&[0xee; 16]);
        assert_eq!(&d[..10], [0, 0x18, 0, 0, 0, 7, 0, 0x40, 0, 0x80]);
        assert_eq!(&d[10..26], [0xee; 16]);
        assert_eq!(&d[26..], [0; 6]);
    }
}
