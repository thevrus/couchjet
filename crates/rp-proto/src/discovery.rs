//! LAN discovery (SRCH) and wake-up (WAKEUP) datagrams, sans-IO. The socket loops that send
//! them live in `rp_net::discovery`.
//!
//! Wire format: HTTP-like text, `\n` line endings, NUL-terminated datagram.
//! Console replies `HTTP/1.1 200 Ok` (ready) or `HTTP/1.1 620 Server Standby`.

use std::net::{IpAddr, Ipv4Addr};

pub const PORT_PS4: u16 = 987;
pub const PORT_PS5: u16 = 9302;
pub const PROTO_PS4: &str = "00020020";
pub const PROTO_PS5: &str = "00030010";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Console {
    Ps4,
    Ps5,
}

impl Console {
    pub fn port(self) -> u16 {
        match self {
            Console::Ps4 => PORT_PS4,
            Console::Ps5 => PORT_PS5,
        }
    }
    pub fn proto(self) -> &'static str {
        match self {
            Console::Ps4 => PROTO_PS4,
            Console::Ps5 => PROTO_PS5,
        }
    }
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
    pub fn console(&self) -> Console {
        if self.protocol_version.as_deref() == Some(PROTO_PS5) {
            Console::Ps5
        } else {
            Console::Ps4
        }
    }
}

pub fn srch_packet(console: Console) -> Vec<u8> {
    let mut p = format!(
        "SRCH * HTTP/1.1\ndevice-discovery-protocol-version:{}\n",
        console.proto()
    )
    .into_bytes();
    p.push(0);
    p
}

/// `credential` is the registration key parsed as hex.
pub fn wakeup_packet(console: Console, credential: u64) -> Vec<u8> {
    let mut p = format!(
        "WAKEUP * HTTP/1.1\nclient-type:vr\nauth-type:R\nmodel:w\napp-type:r\n\
         user-credential:{credential}\ndevice-discovery-protocol-version:{}\n",
        console.proto()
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
        let (ip, prefix) = match s.trim().split_once('/') {
            Some((ip, p)) => (ip, p.parse().ok()?),
            None => (s.trim(), 32),
        };
        let ip: Ipv4Addr = ip.parse().ok()?;
        if !(Self::MIN_PREFIX..=32).contains(&prefix) {
            return None;
        }
        Some(Subnet { net: Ipv4Addr::from(u32::from(ip) & Self::mask(prefix)), prefix })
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
}
