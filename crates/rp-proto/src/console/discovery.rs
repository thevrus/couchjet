//! LAN discovery (SRCH) and wake-up (WAKEUP) datagrams, sans-IO. The socket loops that send
//! them live in `rp_net::discovery`.
//!
//! Wire format: HTTP-like text, `\n` line endings, NUL-terminated datagram.
//! Console replies `HTTP/1.1 200 Ok` (ready) or `HTTP/1.1 620 Server Standby`.

use crate::target::{Console, Target};
use std::net::{IpAddr, Ipv4Addr};

/// Whether two console names (a [`Host::host_name`], a PSN device name, one a person typed) are
/// one name: case, accents and the curly apostrophe are ignored, so the console's "Ann’s PS5" is
/// the "ann's ps5" someone typed. The apps match the home-network console to the account's by
/// this rule.
pub fn same_console_name(a: &str, b: &str) -> bool {
    use unicode_normalization::UnicodeNormalization as _;
    use unicode_normalization::char::is_combining_mark;
    let plain = |s: &str| -> String {
        s.replace('\u{2019}', "'").nfd().filter(|c| !is_combining_mark(*c)).flat_map(char::to_lowercase).collect()
    };
    plain(a) == plain(b)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostState {
    Ready,
    Standby,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Host {
    pub addr: IpAddr,
    pub state: HostState,
    pub host_name: Option<String>,
    pub host_type: Option<String>,
    pub host_id: Option<String>,
    pub host_request_port: Option<u16>,
    pub system_version: Option<String>,
    pub protocol_version: Option<String>,
    pub running_app_titleid: Option<String>,
    pub running_app_name: Option<String>,
}

impl Host {
    /// A PS5 when the reply carries the PS5 protocol version, else (any other or none) a PS4.
    pub fn console(&self) -> Console {
        if self.protocol_version.as_deref() == Some(Console::Ps5.discovery_proto()) {
            Console::Ps5
        } else {
            Console::Ps4
        }
    }

    /// The console's generation from its `system-version`, for registration.
    pub fn target(&self) -> Target {
        Target::from_system_version(self.system_version.as_deref().unwrap_or(""), self.console())
    }
}

pub fn srch_packet(console: Console) -> Vec<u8> {
    let mut p = format!(
        "SRCH * HTTP/1.1\ndevice-discovery-protocol-version:{}\n",
        console.discovery_proto()
    )
    .into_bytes();
    p.push(0);
    p
}

/// The `credential` of a [`wakeup_packet`]: the registration key's bytes up to the first NUL,
/// read as ASCII hex. `None` for a key that is not hex text.
pub fn wake_credential(regist_key: &[u8; 16]) -> Option<u64> {
    let len = regist_key.iter().position(|&b| b == 0).unwrap_or(16);
    u64::from_str_radix(std::str::from_utf8(&regist_key[..len]).ok()?, 16).ok()
}

/// `credential`: see [`wake_credential`].
pub fn wakeup_packet(console: Console, credential: u64) -> Vec<u8> {
    let mut p = format!(
        "WAKEUP * HTTP/1.1\nclient-type:vr\nauth-type:R\nmodel:w\napp-type:r\n\
         user-credential:{credential}\ndevice-discovery-protocol-version:{}\n",
        console.discovery_proto()
    )
    .into_bytes();
    p.push(0);
    p
}

/// Parse a discovery reply. Returns `None` for anything that isn't a valid response.
pub fn parse_response(addr: IpAddr, buf: &[u8]) -> Option<Host> {
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    let text = std::str::from_utf8(&buf[..end]).ok()?;
    let mut lines = text.lines();
    let status = lines.next()?.strip_prefix("HTTP/1.1 ")?;
    let code: u16 = status.split_whitespace().next()?.parse().ok()?;
    let mut h = Host {
        addr,
        state: match code {
            200 => HostState::Ready,
            620 => HostState::Standby,
            _ => HostState::Unknown,
        },
        host_name: None,
        host_type: None,
        host_id: None,
        host_request_port: None,
        system_version: None,
        protocol_version: None,
        running_app_titleid: None,
        running_app_name: None,
    };
    for line in lines {
        let Some((k, v)) = line.split_once(':') else { continue };
        let v = Some(v.trim().to_owned());
        match k.trim() {
            "host-name" => h.host_name = v,
            "host-type" => h.host_type = v,
            "host-id" => h.host_id = v,
            "host-request-port" => h.host_request_port = v.and_then(|s| s.parse().ok()),
            "system-version" => h.system_version = v,
            "device-discovery-protocol-version" => h.protocol_version = v,
            "running-app-titleid" => h.running_app_titleid = v,
            "running-app-name" => h.running_app_name = v,
            _ => {}
        }
    }
    Some(h)
}

/// An IPv4 range in CIDR form, e.g. `192.168.1.0/24`, for a unicast sweep.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Subnet {
    net: Ipv4Addr,
    prefix: u8,
}

impl Subnet {
    /// Smallest prefix accepted: a /22 is 1022 hosts. Wider ranges are refused
    /// so a typo can't turn into a sweep of 65k addresses.
    pub const MIN_PREFIX: u8 = 22;

    /// Parses `a.b.c.d/n`. Host bits are cleared, so `192.168.1.7/24` is `192.168.1.0/24`.
    /// A bare address is a /32.
    pub fn parse(s: &str) -> Option<Subnet> {
        let (ip, prefix) = Self::split(s)?;
        if prefix < Self::MIN_PREFIX {
            return None;
        }
        Some(Self::masked(ip, prefix))
    }

    /// Parses like [`Subnet::parse`] (host bits cleared, a bare address is a /32) but clamps a
    /// too-wide range to [`Subnet::MIN_PREFIX`] instead of refusing it: the network a device is
    /// on may be wider than a sweep may be, and the part that matters is the device's own part.
    pub fn parse_clamped(s: &str) -> Option<Subnet> {
        let (ip, prefix) = Self::split(s)?;
        Some(Self::masked(ip, prefix.max(Self::MIN_PREFIX)))
    }

    fn split(s: &str) -> Option<(Ipv4Addr, u8)> {
        let (ip, prefix) = match s.trim().split_once('/') {
            Some((ip, p)) => (ip, p.parse().ok()?),
            None => (s.trim(), 32),
        };
        if prefix > 32 {
            return None;
        }
        Some((ip.parse().ok()?, prefix))
    }

    fn masked(ip: Ipv4Addr, prefix: u8) -> Subnet {
        Subnet { net: Ipv4Addr::from(u32::from(ip) & Self::mask(prefix)), prefix }
    }

    fn mask(prefix: u8) -> u32 {
        if prefix == 0 { 0 } else { u32::MAX << (32 - prefix) }
    }

    /// Addresses to probe. Skips the network and broadcast addresses, except on
    /// /31 and /32 where every address is a host.
    pub fn hosts(&self) -> impl Iterator<Item = Ipv4Addr> {
        let first = u32::from(self.net);
        let last = first | !Self::mask(self.prefix);
        let (lo, hi) = if self.prefix >= 31 { (first, last) } else { (first + 1, last - 1) };
        (lo..=hi).map(Ipv4Addr::from)
    }
}

impl std::fmt::Display for Subnet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.net, self.prefix)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credential_is_hex_text_up_to_the_nul() {
        let mut k = [0u8; 16];
        k[..8].copy_from_slice(b"1234abcd");
        assert_eq!(wake_credential(&k), Some(0x1234abcd));
        assert_eq!(wake_credential(&[b'f'; 16]), Some(u64::MAX));
        // Binary keys and empty keys give nothing, and the error says no more than that.
        assert_eq!(wake_credential(&[0xFF; 16]), None);
        assert_eq!(wake_credential(&[0; 16]), None);
    }

    #[test]
    fn srch_matches_format() {
        assert_eq!(
            srch_packet(Console::Ps5),
            b"SRCH * HTTP/1.1\ndevice-discovery-protocol-version:00030010\n\0"
        );
    }

    #[test]
    fn wakeup_matches_format() {
        let p = wakeup_packet(Console::Ps5, 0x1234);
        assert_eq!(
            p,
            b"WAKEUP * HTTP/1.1\nclient-type:vr\nauth-type:R\nmodel:w\napp-type:r\n\
              user-credential:4660\ndevice-discovery-protocol-version:00030010\n\0"
        );
    }

    #[test]
    fn parses_standby_ps5() {
        let raw = b"HTTP/1.1 620 Server Standby\nhost-id:AABBCCDDEEFF\nhost-type:PS5\n\
                    host-name:Living Room\nhost-request-port:997\n\
                    device-discovery-protocol-version:00030010\nsystem-version:09050000\n\0";
        let h = parse_response("192.168.1.20".parse().unwrap(), raw).unwrap();
        assert_eq!(h.state, HostState::Standby);
        assert_eq!(h.console(), Console::Ps5);
        assert_eq!(h.host_name.as_deref(), Some("Living Room"));
        assert_eq!(h.host_request_port, Some(997));
    }

    #[test]
    fn subnet_parses_and_clears_host_bits() {
        assert_eq!(Subnet::parse("192.168.1.7/24").unwrap().to_string(), "192.168.1.0/24");
        assert_eq!(Subnet::parse(" 10.0.0.5 ").unwrap().to_string(), "10.0.0.5/32");
        assert!(Subnet::parse("10.0.0.0/16").is_none(), "wider than /22 is refused");
        assert!(Subnet::parse("10.0.0.0/33").is_none());
        assert!(Subnet::parse("10.0.0/24").is_none());
        assert!(Subnet::parse("10.0.0.0/x").is_none());
    }

    #[test]
    fn subnet_hosts_skip_network_and_broadcast() {
        let h: Vec<_> = Subnet::parse("192.168.1.0/24").unwrap().hosts().collect();
        assert_eq!(h.len(), 254);
        assert_eq!(h[0], Ipv4Addr::new(192, 168, 1, 1));
        assert_eq!(h[253], Ipv4Addr::new(192, 168, 1, 254));
        assert_eq!(Subnet::parse("10.0.0.0/22").unwrap().hosts().count(), 1022);
        assert_eq!(Subnet::parse("10.0.0.0/31").unwrap().hosts().count(), 2);
        let one: Vec<_> = Subnet::parse("10.0.0.9").unwrap().hosts().collect();
        assert_eq!(one, [Ipv4Addr::new(10, 0, 0, 9)]);
    }

    #[test]
    fn rejects_garbage() {
        assert!(parse_response("10.0.0.1".parse().unwrap(), b"SRCH * HTTP/1.1\n").is_none());
        assert!(parse_response("10.0.0.1".parse().unwrap(), b"\xff\xfe").is_none());
    }

    #[test]
    fn names_match_without_case_accents_or_the_curly_apostrophe() {
        assert!(same_console_name("Ann\u{2019}s PS5", "ann's ps5"));
        assert!(same_console_name("Salle de séjour", "SALLE DE SEJOUR"));
        assert!(!same_console_name("Den", "Den 2"));
    }
}
