//! Socket-level network tuning for the stream, and the LAN discovery loops ([`discovery`]).
//!
//! Marks packets this Mac sends (controller input, feedback, congestion
//! reports) as interactive video so Wi-Fi and DSCP-aware routers queue them
//! ahead of bulk traffic. Video from the console is marked by the console, not
//! by us.
//!
//! - IP: DSCP AF41 (RFC 8325 maps it to WMM AC_VI).
//! - Apple platforms: also `SO_NET_SERVICE_TYPE = NET_SERVICE_TYPE_VI`, which
//!   is what selects the Wi-Fi access category there (`<sys/socket.h>`).

pub mod discovery;

use std::io;
use std::net::{IpAddr, UdpSocket};

/// DSCP AF41 (RFC 8325 maps it to Wi-Fi WMM video, AC_VI).
pub const STREAM_DSCP: u8 = 34;

/// IPv4 TOS / IPv6 traffic class byte: DSCP in the top six bits (0x88).
const TOS_BYTE: u8 = STREAM_DSCP << 2;

/// Marks a UDP socket's outgoing packets for low-latency video on Wi-Fi and DSCP-aware routers.
pub fn mark_stream_socket(sock: &UdpSocket) -> io::Result<()> {
    if sock.local_addr()?.is_ipv4() {
        socket2::SockRef::from(sock).set_tos_v4(u32::from(TOS_BYTE))?;
    } else {
        set_tclass_v6(sock)?;
        // Dual-stack socket talking to an IPv4 console: v4-mapped traffic uses IP_TOS.
        let _ = socket2::SockRef::from(sock).set_tos_v4(u32::from(TOS_BYTE));
    }
    set_service_type(sock)
}

/// `<sys/socket.h>`: `SO_NET_SERVICE_TYPE 0x1116`, `NET_SERVICE_TYPE_VI 3` (interactive video).
#[cfg(target_vendor = "apple")]
fn set_service_type(sock: &UdpSocket) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    const SO_NET_SERVICE_TYPE: libc::c_int = 0x1116;
    const NET_SERVICE_TYPE_VI: libc::c_int = 3;
    let val = NET_SERVICE_TYPE_VI;
    // SAFETY: valid fd borrowed from `sock`; `val` outlives the call and the
    // length matches its type.
    let rc = unsafe {
        libc::setsockopt(
            sock.as_raw_fd(),
            libc::SOL_SOCKET,
            SO_NET_SERVICE_TYPE,
            (&raw const val).cast(),
            size_of::<libc::c_int>() as libc::socklen_t,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(not(target_vendor = "apple"))]
fn set_service_type(_sock: &UdpSocket) -> io::Result<()> {
    Ok(())
}

// socket2 0.6.5 has no IPV6_TCLASS setter (only `set_recv_tclass_v6`), so use libc.
#[cfg(unix)]
fn set_tclass_v6(sock: &UdpSocket) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    let val = libc::c_int::from(TOS_BYTE);
    // SAFETY: valid fd borrowed from `sock`; `val` outlives the call and the
    // length matches its type.
    let rc = unsafe {
        libc::setsockopt(
            sock.as_raw_fd(),
            libc::IPPROTO_IPV6,
            libc::IPV6_TCLASS,
            (&raw const val).cast(),
            size_of::<libc::c_int>() as libc::socklen_t,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(not(unix))]
fn set_tclass_v6(_sock: &UdpSocket) -> io::Result<()> {
    Err(io::Error::from(io::ErrorKind::Unsupported))
}

/// Sets or clears Don't-Fragment on a UDP socket's outgoing packets, for path-MTU probing.
///
/// - macOS: `IP_DONTFRAG` (`<netinet/in.h>`), `IPV6_DONTFRAG` (`<netinet6/in6.h>`).
/// - Linux: `IP_MTU_DISCOVER` / `IPV6_MTU_DISCOVER` = `*_PMTUDISC_DO` (on) or `*_PMTUDISC_DONT`
///   (off: never set DF; the kernel default, `WANT`, is not restored).
/// - Windows: `IP_DONTFRAGMENT` / `IPV6_DONTFRAG` (`DWORD` boolean).
/// - Elsewhere: `io::ErrorKind::Unsupported`; callers skip the MTU search.
///
/// An IPv6 socket also gets the IPv4 option, best effort, for v4-mapped traffic. macOS refuses it
/// there (EINVAL, ignored).
///
/// The size error is the OS's: `EMSGSIZE` on Unix, `WSAEMSGSIZE` (10040) on Windows. Match on
/// the error, not on `libc::EMSGSIZE`, in portable code.
///
/// What a too-big datagram does with DF on:
/// - Larger than the outgoing interface's MTU: `send` fails with `EMSGSIZE` (macOS:
///   `ip_output_list`; Linux: "rejected ... bigger than the known path MTU", which includes MTU
///   values learned from ICMP).
/// - Fits the interface but not a smaller link further on: the router drops it and answers with
///   ICMP "fragmentation needed". macOS reports that only to a *connected* socket, as `so_error`
///   on a later call (`udp_ctlinput`, exact 4-tuple match); an unconnected socket sees nothing
///   and the datagram is silently lost. Linux likewise drops early packets while discovery runs.
///   So an MTU search needs a reply timeout as well as `EMSGSIZE`.
pub fn set_dont_fragment(sock: &UdpSocket, on: bool) -> io::Result<()> {
    if sock.local_addr()?.is_ipv4() {
        df::set_v4(sock, on)
    } else {
        df::set_v6(sock, on)?;
        let _ = df::set_v4(sock, on);
        Ok(())
    }
}

#[cfg(any(target_vendor = "apple", target_os = "linux", target_os = "android"))]
mod df {
    use std::io;
    use std::net::UdpSocket;
    use std::os::fd::AsRawFd;

    #[cfg(target_vendor = "apple")]
    const V4: (libc::c_int, libc::c_int) = (libc::IPPROTO_IP, libc::IP_DONTFRAG);
    /// `<netinet6/in6.h>`: `IPV6_DONTFRAG 62`; libc 0.2 has no Apple binding for it.
    #[cfg(target_vendor = "apple")]
    const V6: (libc::c_int, libc::c_int) = (libc::IPPROTO_IPV6, 62);

    #[cfg(target_vendor = "apple")]
    fn value(on: bool, _v6: bool) -> libc::c_int {
        libc::c_int::from(on)
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    const V4: (libc::c_int, libc::c_int) = (libc::IPPROTO_IP, libc::IP_MTU_DISCOVER);
    #[cfg(any(target_os = "linux", target_os = "android"))]
    const V6: (libc::c_int, libc::c_int) = (libc::IPPROTO_IPV6, libc::IPV6_MTU_DISCOVER);

    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn value(on: bool, v6: bool) -> libc::c_int {
        match (on, v6) {
            (true, false) => libc::IP_PMTUDISC_DO,
            (false, false) => libc::IP_PMTUDISC_DONT,
            (true, true) => libc::IPV6_PMTUDISC_DO,
            (false, true) => libc::IPV6_PMTUDISC_DONT,
        }
    }

    pub(super) fn set_v4(sock: &UdpSocket, on: bool) -> io::Result<()> {
        set(sock, V4, value(on, false))
    }

    pub(super) fn set_v6(sock: &UdpSocket, on: bool) -> io::Result<()> {
        set(sock, V6, value(on, true))
    }

    fn set(
        sock: &UdpSocket,
        (level, name): (libc::c_int, libc::c_int),
        val: libc::c_int,
    ) -> io::Result<()> {
        // SAFETY: valid fd borrowed from `sock`; `val` outlives the call and the length matches
        // its type.
        let rc = unsafe {
            libc::setsockopt(
                sock.as_raw_fd(),
                level,
                name,
                (&raw const val).cast(),
                size_of::<libc::c_int>() as libc::socklen_t,
            )
        };
        if rc == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
}

#[cfg(windows)]
mod df {
    use std::io;
    use std::net::UdpSocket;
    use std::os::windows::io::AsRawSocket;
    use windows_sys::Win32::Networking::WinSock::{
        IP_DONTFRAGMENT, IPPROTO_IP, IPPROTO_IPV6, IPV6_DONTFRAG, SOCKET, setsockopt,
    };

    pub(super) fn set_v4(sock: &UdpSocket, on: bool) -> io::Result<()> {
        set(sock, IPPROTO_IP, IP_DONTFRAGMENT, on)
    }

    pub(super) fn set_v6(sock: &UdpSocket, on: bool) -> io::Result<()> {
        set(sock, IPPROTO_IPV6, IPV6_DONTFRAG, on)
    }

    fn set(sock: &UdpSocket, level: i32, name: i32, on: bool) -> io::Result<()> {
        let val = u32::from(on); // DWORD boolean
        // SAFETY: valid socket borrowed from `sock`; `val` outlives the call and the length
        // matches its type.
        let rc = unsafe {
            setsockopt(
                sock.as_raw_socket() as SOCKET,
                level,
                name,
                (&raw const val).cast(),
                size_of::<u32>() as i32,
            )
        };
        if rc == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
}

#[cfg(not(any(
    windows,
    target_vendor = "apple",
    target_os = "linux",
    target_os = "android"
)))]
mod df {
    use std::io;
    use std::net::UdpSocket;

    pub(super) fn set_v4(_sock: &UdpSocket, _on: bool) -> io::Result<()> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }

    pub(super) fn set_v6(_sock: &UdpSocket, _on: bool) -> io::Result<()> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }
}

/// The VPN interface `sock`'s traffic leaves through, e.g. `"utun4"`; `None` when it goes
/// out a physical link. Asks for the route of this socket, not whether a VPN is on: a split
/// tunnel that leaves the home network alone carries nothing of the stream. `sock` must be
/// connected, so its local address is the one the OS chose for the peer.
pub fn tunnel_interface(sock: &UdpSocket) -> Option<String> {
    let local = sock.local_addr().ok()?.ip();
    let name = ifaddrs::list().into_iter().find(|a| a.ip == local)?.name;
    is_tunnel(&name).then_some(name)
}

/// Whether `peer` sits on the subnet of a physical (non-VPN) interface of this device. A
/// console that does is reachable without the VPN; one reached only through a tunnel (a
/// WireGuard or Tailscale link back home) needs it. A home subnet that matches the local
/// one (both 192.168.1.0/24) reads as on the LAN; nothing here tells the two apart.
pub fn on_physical_lan(peer: IpAddr) -> bool {
    ifaddrs::list()
        .iter()
        .any(|a| !is_tunnel(&a.name) && a.mask.is_some_and(|m| !m.is_unspecified() && same_subnet(a.ip, peer, m)))
}

fn same_subnet(a: IpAddr, b: IpAddr, mask: IpAddr) -> bool {
    match (a, b, mask) {
        (IpAddr::V4(a), IpAddr::V4(b), IpAddr::V4(m)) => a.to_bits() & m.to_bits() == b.to_bits() & m.to_bits(),
        (IpAddr::V6(a), IpAddr::V6(b), IpAddr::V6(m)) => a.to_bits() & m.to_bits() == b.to_bits() & m.to_bits(),
        _ => false,
    }
}

/// Interface names VPNs use: `utun` (Network Extension, WireGuard and Tailscale on Apple),
/// `ipsec` and `ppp` (built-in IKEv2/L2TP), `tun`/`tap` (OpenVPN), `wg`, `tailscale`.
fn is_tunnel(name: &str) -> bool {
    ["utun", "ipsec", "ppp", "tun", "tap", "wg", "tailscale"].iter().any(|p| name.starts_with(p))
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

    /// Every IPv4/IPv6 address of every interface, from `getifaddrs(3)`.
    pub(super) fn list() -> Vec<IfAddr> {
        let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
        // SAFETY: `head` is a valid out-pointer; on success the list is freed below.
        if unsafe { libc::getifaddrs(&mut head) } != 0 {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut cur = head;
        while !cur.is_null() {
            // SAFETY: `cur` is a node of the list `getifaddrs` returned, still alive.
            let ifa = unsafe { &*cur };
            // SAFETY: `ifa_addr` and `ifa_netmask` are null or point at a sockaddr of their
            // `sa_family`; `ifa_name` is a NUL-terminated string owned by the list.
            if let Some(ip) = unsafe { addr(ifa.ifa_addr) } {
                let name = unsafe { CStr::from_ptr(ifa.ifa_name) }.to_string_lossy().into_owned();
                out.push(IfAddr { name, ip, mask: unsafe { addr(ifa.ifa_netmask) } });
            }
            cur = ifa.ifa_next;
        }
        // SAFETY: `head` came from a successful `getifaddrs` and is freed once.
        unsafe { libc::freeifaddrs(head) };
        out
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

/// Windows: not detected yet (`GetAdaptersAddresses` would do it).
#[cfg(not(unix))]
mod ifaddrs {
    pub(super) fn list() -> Vec<super::IfAddr> {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dscp_is_af41() {
        assert_eq!(TOS_BYTE, 0x88);
    }

    #[test]
    fn vpn_names_are_tunnels_and_links_are_not() {
        for name in ["utun4", "ipsec0", "ppp0", "tun0", "tap1", "wg0", "tailscale0"] {
            assert!(is_tunnel(name), "{name}");
        }
        for name in ["en0", "en7", "lo0", "bridge100", "awdl0", "eth0", "wlan0"] {
            assert!(!is_tunnel(name), "{name}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn loopback_is_found_and_is_no_tunnel() {
        let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        sock.connect(sock.local_addr().unwrap()).unwrap();
        let local = sock.local_addr().unwrap().ip();
        let lo = ifaddrs::list().into_iter().find(|a| a.ip == local).expect("loopback interface");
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
        assert!(same_subnet(ip("fe80::1"), ip("fe80::2"), ip("ffff:ffff:ffff:ffff::")));
    }

    #[test]
    fn marks_ipv4() {
        let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        mark_stream_socket(&sock).unwrap();
        let tos = socket2::SockRef::from(&sock).tos_v4().unwrap();
        assert_eq!(tos, 0x88);
    }

    #[cfg(unix)]
    #[test]
    fn marks_ipv6() {
        use std::os::fd::AsRawFd;
        let Ok(sock) = UdpSocket::bind("[::1]:0") else {
            eprintln!("skipping: IPv6 loopback unavailable");
            return;
        };
        mark_stream_socket(&sock).unwrap();
        let mut val: libc::c_int = 0;
        let mut len = size_of::<libc::c_int>() as libc::socklen_t;
        let rc = unsafe {
            libc::getsockopt(
                sock.as_raw_fd(),
                libc::IPPROTO_IPV6,
                libc::IPV6_TCLASS,
                (&raw mut val).cast(),
                &mut len,
            )
        };
        assert_eq!(rc, 0, "{}", io::Error::last_os_error());
        assert_eq!(val, 0x88);
    }

    /// With DF on, a datagram bigger than the loopback MTU fails at send with EMSGSIZE; with DF
    /// off the same datagram goes out fragmented. A larger send buffer keeps the socket's own
    /// size limit (macOS `net.inet.udp.maxdgram`) out of the way. The EMSGSIZE half runs on macOS
    /// only: Linux loopback's 65536 MTU leaves no oversize datagram to send, so there it only
    /// checks that the option is accepted.
    #[cfg(any(target_vendor = "apple", target_os = "linux"))]
    #[test]
    fn dont_fragment_turns_an_oversize_send_into_emsgsize() {
        let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        sock.connect(sock.local_addr().unwrap()).unwrap();
        socket2::SockRef::from(&sock)
            .set_send_buffer_size(1 << 17)
            .unwrap();
        // Bigger than lo0 (16384 on macOS) and lo (65536 on Linux), under the UDP maximum.
        let big = vec![0u8; 65_000];
        let mtu_bound = cfg!(target_vendor = "apple");

        set_dont_fragment(&sock, false).unwrap();
        if mtu_bound {
            sock.send(&big).expect("DF off: fragmented");
        }
        set_dont_fragment(&sock, true).unwrap();
        let small = vec![0u8; 1_000];
        sock.send(&small).expect("DF on: small datagram still goes");
        if mtu_bound {
            let err = sock.send(&big).expect_err("DF on: too big for lo0");
            assert_eq!(err.raw_os_error(), Some(libc::EMSGSIZE), "{err}");
        }
    }

    #[cfg(any(target_vendor = "apple", target_os = "linux", target_os = "android"))]
    #[test]
    fn dont_fragment_works_on_ipv6() {
        let Ok(sock) = UdpSocket::bind("[::1]:0") else {
            eprintln!("skipping: IPv6 loopback unavailable");
            return;
        };
        set_dont_fragment(&sock, true).unwrap();
        set_dont_fragment(&sock, false).unwrap();
    }
}
