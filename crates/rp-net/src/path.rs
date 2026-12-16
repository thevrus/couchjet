//! Network facts about this device: how it reaches the network ([`Link`], from the platform
//! shell), which interface a socket's route leaves through, and whether a peer shares a
//! physical link's subnet.

use std::net::{IpAddr, UdpSocket};
use std::sync::atomic::{AtomicU8, Ordering};

/// How the client reaches the network, as the platform shell reports it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum Link {
    #[default]
    Unknown = 0,
    Wired = 1,
    WiFi = 2,
}

/// The latest [`Link`], set from one thread and read from any without a lock.
#[derive(Debug, Default)]
pub struct AtomicLink(AtomicU8);

impl AtomicLink {
    pub fn set(&self, link: Link) {
        self.0.store(link as u8, Ordering::Relaxed);
    }

    pub fn get(&self) -> Link {
        match self.0.load(Ordering::Relaxed) {
            1 => Link::Wired,
            2 => Link::WiFi,
            _ => Link::Unknown,
        }
    }
}

/// The VPN interface `sock`'s traffic leaves through, e.g. `"utun4"`; `None` when it goes
/// out a physical link. Asks for the route of this socket, not whether a VPN is on: a split
/// tunnel that leaves the home network alone carries nothing of the stream. `sock` must be
/// connected, so its local address is the one the OS chose for the peer.
pub fn tunnel_interface(sock: &UdpSocket) -> Option<String> {
    let local = sock.local_addr().ok()?.ip();
    let name = ifaddrs::list()?.into_iter().find(|a| a.ip == local)?.name;
    is_tunnel_interface(&name).then_some(name)
}

/// Whether `peer` sits on the subnet of a physical (non-VPN) interface of this device. A
/// console that does is reachable without the VPN; one reached only through a tunnel (a
/// WireGuard or Tailscale link back home) needs it. A home subnet that matches the local
/// one (both 192.168.1.0/24) reads as on the LAN; nothing here tells the two apart. Where the
/// interfaces cannot be listed (Windows, for now), every peer reads as on the LAN, as it did
/// before this check: the wake is tried rather than refused.
pub fn on_physical_lan(peer: IpAddr) -> bool {
    let Some(addrs) = ifaddrs::list() else {
        return true;
    };
    addrs.iter().any(|a| {
        !is_tunnel_interface(&a.name)
            && a.mask
                .is_some_and(|m| !m.is_unspecified() && same_subnet(a.ip, peer, m))
    })
}

fn same_subnet(a: IpAddr, b: IpAddr, mask: IpAddr) -> bool {
    match (a, b, mask) {
        (IpAddr::V4(a), IpAddr::V4(b), IpAddr::V4(m)) => {
            a.to_bits() & m.to_bits() == b.to_bits() & m.to_bits()
        }
        (IpAddr::V6(a), IpAddr::V6(b), IpAddr::V6(m)) => {
            a.to_bits() & m.to_bits() == b.to_bits() & m.to_bits()
        }
        _ => false,
    }
}

/// Interface names VPNs use: `utun` (Network Extension, WireGuard and Tailscale on Apple),
/// `ipsec` and `ppp` (built-in IKEv2/L2TP), `tun`/`tap` (OpenVPN), `wg`, `tailscale`.
/// Whether an interface name is a tunnel (VPN) interface: how the verdict decides a VPN is
/// carrying the stream, exported so the apps' "VPN on" notices answer the same way.
pub fn is_tunnel_interface(name: &str) -> bool {
    ["utun", "ipsec", "ppp", "tun", "tap", "wg", "tailscale"]
        .iter()
        .any(|p| name.starts_with(p))
}

/// One address of one interface.
struct IfAddr {
    name: String,
    ip: IpAddr,
    mask: Option<IpAddr>,
}

#[cfg(unix)]
mod ifaddrs {
    use super::IfAddr;
    use std::ffi::CStr;
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

    /// Every IPv4/IPv6 address of every interface, from `getifaddrs(3)`; `None` when they
    /// cannot be listed, which is not the same as none.
    pub(super) fn list() -> Option<Vec<IfAddr>> {
        let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
        // SAFETY: `head` is a valid out-pointer; on success the list is freed below.
        if unsafe { libc::getifaddrs(&mut head) } != 0 {
            return None;
        }
        let mut out = Vec::new();
        let mut cur = head;
        while !cur.is_null() {
            // SAFETY: `cur` is a node of the list `getifaddrs` returned, still alive.
            let ifa = unsafe { &*cur };
            // SAFETY: `ifa_addr` and `ifa_netmask` are null or point at a sockaddr of their
            // `sa_family`; `ifa_name` is a NUL-terminated string owned by the list.
            if let Some(ip) = unsafe { addr(ifa.ifa_addr) } {
                let name = unsafe { CStr::from_ptr(ifa.ifa_name) }
                    .to_string_lossy()
                    .into_owned();
                out.push(IfAddr {
                    name,
                    ip,
                    mask: unsafe { addr(ifa.ifa_netmask) },
                });
            }
            cur = ifa.ifa_next;
        }
        // SAFETY: `head` came from a successful `getifaddrs` and is freed once.
        unsafe { libc::freeifaddrs(head) };
        Some(out)
    }

    /// # Safety
    /// `sa` is null or points at a valid sockaddr whose size matches its `sa_family`.
    unsafe fn addr(sa: *const libc::sockaddr) -> Option<IpAddr> {
        if sa.is_null() {
            return None;
        }
        // SAFETY: the caller guarantees `sa` is valid for its family.
        unsafe {
            match i32::from((*sa).sa_family) {
                libc::AF_INET => {
                    let sin = &*sa.cast::<libc::sockaddr_in>();
                    Some(Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr)).into())
                }
                libc::AF_INET6 => {
                    let sin6 = &*sa.cast::<libc::sockaddr_in6>();
                    Some(Ipv6Addr::from(sin6.sin6_addr.s6_addr).into())
                }
                _ => None,
            }
        }
    }
}

/// Windows: not listed yet (`GetAdaptersAddresses` would do it). `None`: the interfaces are
/// unknown, which is not the same as none.
#[cfg(not(unix))]
mod ifaddrs {
    pub(super) fn list() -> Option<Vec<super::IfAddr>> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_link_reads_back_as_set() {
        let cell = AtomicLink::default();
        assert_eq!(cell.get(), Link::Unknown);
        for l in [Link::Wired, Link::WiFi, Link::Unknown] {
            cell.set(l);
            assert_eq!(cell.get(), l);
        }
    }

    #[test]
    fn vpn_names_are_tunnels_and_links_are_not() {
        for name in [
            "utun4",
            "ipsec0",
            "ppp0",
            "tun0",
            "tap1",
            "wg0",
            "tailscale0",
        ] {
            assert!(is_tunnel_interface(name), "{name}");
        }
        for name in ["en0", "en7", "lo0", "bridge100", "awdl0", "eth0", "wlan0"] {
            assert!(!is_tunnel_interface(name), "{name}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn loopback_is_found_and_is_no_tunnel() {
        let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        sock.connect(sock.local_addr().unwrap()).unwrap();
        let local = sock.local_addr().unwrap().ip();
        let lo = ifaddrs::list()
            .unwrap()
            .into_iter()
            .find(|a| a.ip == local)
            .expect("loopback interface");
        assert!(lo.name.starts_with("lo"), "{}", lo.name);
        assert_eq!(tunnel_interface(&sock), None);
        assert!(on_physical_lan("127.0.0.2".parse().unwrap()));
    }

    #[test]
    fn subnet_match_uses_the_mask() {
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        let m24 = ip("255.255.255.0");
        assert!(same_subnet(ip("192.168.1.20"), ip("192.168.1.30"), m24));
        assert!(!same_subnet(ip("192.168.1.20"), ip("192.168.2.30"), m24));
        assert!(!same_subnet(ip("192.168.1.20"), ip("fe80::1"), m24));
        assert!(same_subnet(
            ip("fe80::1"),
            ip("fe80::2"),
            ip("ffff:ffff:ffff:ffff::")
        ));
    }
}
