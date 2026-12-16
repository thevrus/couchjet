//! The HTTP-over-TCP dialect the console speaks for session init, ctrl and registration:
//! one request writer, one header parser and the C number readers the reference client uses
//! on header values.
//!
//! Duplicate headers: the first one on the wire wins, for every exchange.

/// Request header: `start` (the request line and the `Host` line, each ending in `\r\n`), then
/// `User-Agent`, `Connection`, `Content-Length`, `extra` in order and the blank line. `None`
/// when the result would not be shorter than `buf_size`, the console's request buffer.
pub(crate) fn request(
    start: &str,
    connection: &str,
    content_length: usize,
    extra: &[(&str, &str)],
    buf_size: usize,
) -> Option<Vec<u8>> {
    let mut s = format!(
        "{start}User-Agent: remoteplay Windows\r\nConnection: {connection}\r\nContent-Length: {content_length}\r\n"
    );
    for (k, v) in extra {
        s.push_str(k);
        s.push_str(": ");
        s.push_str(v);
        s.push_str("\r\n");
    }
    s.push_str("\r\n");
    (s.len() < buf_size).then(|| s.into_bytes())
}

/// A response header. Headers are kept in wire order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Response<'a> {
    pub code: u32,
    pub headers: Headers<'a>,
    /// Length of the header including the final `\r\n\r\n`.
    pub header_len: usize,
}

/// Parse a response header once `\r\n\r\n` is in `buf`. `Ok(None)`: need more bytes. The header
/// must be shorter than `max_header` bytes while incomplete and at most `max_header` once whole.
pub(crate) fn parse_response(buf: &[u8], max_header: usize) -> Result<Option<Response<'_>>, &'static str> {
    let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
        if buf.len() >= max_header {
            return Err("header too long");
        }
        return Ok(None);
    };
    let header_len = end + 4;
    if header_len > max_header {
        return Err("header too long");
    }
    let rest = buf.strip_prefix(b"HTTP/1.1 ").ok_or("not HTTP/1.1")?;
    let status_end = rest.iter().position(|&b| b == b'\r' || b == b'\n').ok_or("no status line")?;
    let digits = rest.iter().take_while(|b| b.is_ascii_digit()).count();
    let code: u32 = std::str::from_utf8(&rest[..digits])
        .ok()
        .and_then(|d| d.parse().ok())
        .filter(|&c| c != 0)
        .ok_or("bad status")?;
    let headers = Headers::parse(&rest[status_end..header_len - "HTTP/1.1 ".len()])?;
    Ok(Some(Response { code, headers, header_len }))
}

/// `Name: value` lines, in wire order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Headers<'a>(Vec<(&'a [u8], &'a [u8])>);

impl<'a> Headers<'a> {
    /// Lines end in CR, LF or both, and empty lines are skipped. Parsing stops at the first NUL
    /// (the registration body is NUL padded) and drops an unterminated last line. One space after
    /// the `:` is dropped. A line without a name or `:`, or with an empty value, is an error.
    pub fn parse(buf: &'a [u8]) -> Result<Self, &'static str> {
        let buf = &buf[..buf.iter().position(|&b| b == 0).unwrap_or(buf.len())];
        let terminated = buf.iter().rposition(|&b| b == b'\r' || b == b'\n').map_or(0, |i| i + 1);
        let mut headers = Vec::new();
        for line in buf[..terminated].split(|&b| b == b'\r' || b == b'\n').filter(|l| !l.is_empty()) {
            let colon = line.iter().position(|&b| b == b':').ok_or("header line without ':'")?;
            let (name, value) = (&line[..colon], &line[colon + 1..]);
            let value = value.strip_prefix(b" ").unwrap_or(value);
            if name.is_empty() {
                return Err("empty header name");
            }
            if value.is_empty() {
                return Err("empty header value");
            }
            headers.push((name, value));
        }
        Ok(Self(headers))
    }

    /// The first header with this exact (case-sensitive) name.
    pub fn bytes(&self, name: &str) -> Option<&'a [u8]> {
        self.0.iter().find(|(k, _)| *k == name.as_bytes()).map(|(_, v)| *v)
    }

    /// [`Self::bytes`] as text; a non-UTF-8 value counts as absent.
    pub fn get(&self, name: &str) -> Option<&'a str> {
        self.bytes(name).and_then(|v| std::str::from_utf8(v).ok())
    }

    pub fn get_ignore_case(&self, name: &str) -> Option<&'a str> {
        self.0
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name.as_bytes()))
            .and_then(|(_, v)| std::str::from_utf8(v).ok())
    }

    /// An `RP-Application-Reason` value: hex, as `strtoul(v, NULL, 16)`, saturating at `u32::MAX`.
    pub fn reason(&self) -> Option<u32> {
        self.bytes("RP-Application-Reason").map(|v| saturate_u32(c_strtoul(v, 16)))
    }
}

pub(crate) fn saturate_u32(v: u64) -> u32 {
    u32::try_from(v).unwrap_or(u32::MAX)
}

/// C `strtoul`/`strtoull` (radix 0, 10 or 16): leading whitespace, optional sign, optional
/// `0x` prefix (radix 0/16), leading `0` means octal for radix 0. Overflow saturates;
/// a minus sign negates with wraparound. No digits yields 0.
pub(crate) fn c_strtoul(s: &[u8], radix: u32) -> u64 {
    let (neg, v) = c_strto(s, radix);
    if neg { v.wrapping_neg() } else { v }
}

/// C `atoi` on a decimal string: like [`c_strtoul`] with radix 10, but signed and saturating
/// at the `i64` range.
pub(crate) fn c_atoi(s: &str) -> i64 {
    let (neg, v) = c_strto(s.as_bytes(), 10);
    let v = i64::try_from(v).unwrap_or(i64::MAX);
    if neg { -v } else { v }
}

/// The sign and the saturated magnitude.
fn c_strto(s: &[u8], radix: u32) -> (bool, u64) {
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
        match v.checked_mul(u64::from(radix)).and_then(|x| x.checked_add(u64::from(d))) {
            Some(n) => v = n,
            None => overflow = true,
        }
        i += 1;
    }
    (neg, if overflow { u64::MAX } else { v })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_rules() {
        let h = Headers::parse(b"A: 1\r\nB: 2\r\nA: 3\r\n").unwrap();
        assert_eq!(h.get("A"), Some("1"), "first on the wire wins");
        assert_eq!(h.get("a"), None);
        assert_eq!(h.get_ignore_case("a"), Some("1"));
        assert!(Headers::parse(b": x\r\n").is_err());
        assert!(Headers::parse(b"noclon\r\n").is_err());
        assert!(Headers::parse(b"K:\r\n").is_err());
        assert!(Headers::parse(b"K: \r\n").is_err());
        assert_eq!(Headers::parse(b"K: v\r\n\0Z: z\r\n").unwrap().0.len(), 1);
        assert_eq!(Headers::parse(b"K: v\nL: w").unwrap().0.len(), 1, "unterminated last line dropped");
    }

    #[test]
    fn response_header() {
        let r = parse_response(b"HTTP/1.1 403 Forbidden\r\nRP-Application-Reason: 80108b09\r\n\r\nbody", 512)
            .unwrap()
            .unwrap();
        assert_eq!((r.code, r.header_len, r.headers.reason()), (403, 59, Some(0x8010_8b09)));
        assert_eq!(parse_response(b"HTTP/1.1 200", 512), Ok(None));
        assert!(parse_response(b"HTTP/1.0 200 OK\r\n\r\n", 512).is_err());
        assert!(parse_response(b"HTTP/1.1 abc\r\n\r\n", 512).is_err());
        assert!(parse_response(&[b'x'; 512], 512).is_err());
    }

    #[test]
    fn numbers_like_c() {
        assert_eq!(c_strtoul(b"0x10", 0), 16);
        assert_eq!(c_strtoul(b"010", 0), 8);
        assert_eq!(c_strtoul(b" 42abc", 0), 42);
        assert_eq!(c_strtoul(b"80108b09", 16), 0x80108b09);
        assert_eq!(c_strtoul(b"0x80108b09", 16), 0x80108b09);
        assert_eq!(c_strtoul(b"zz", 10), 0);
        assert_eq!(c_strtoul(b"200 OK", 10), 200);
        assert_eq!(c_atoi(" -12x"), -12);
        assert_eq!(c_atoi("09050000"), 9_050_000);
    }
}
