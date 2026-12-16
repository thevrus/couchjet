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
mod path;

pub use path::{AtomicLink, Link, is_tunnel_interface, on_physical_lan, tunnel_interface};

use std::io;
use std::net::UdpSocket;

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
    const SO_NET_SERVICE_TYPE: libc::c_int = 0x1116;
    const NET_SERVICE_TYPE_VI: libc::c_int = 3;
    setsockopt_int(
        sock,
        libc::SOL_SOCKET,
        SO_NET_SERVICE_TYPE,
        NET_SERVICE_TYPE_VI,
    )
}

#[cfg(not(target_vendor = "apple"))]
fn set_service_type(_sock: &UdpSocket) -> io::Result<()> {
    Ok(())
}

// socket2 0.6.5 has no IPV6_TCLASS setter (only `set_recv_tclass_v6`), so use libc.
#[cfg(unix)]
fn set_tclass_v6(sock: &UdpSocket) -> io::Result<()> {
    setsockopt_int(
        sock,
        libc::IPPROTO_IPV6,
        libc::IPV6_TCLASS,
        libc::c_int::from(TOS_BYTE),
    )
}

/// `setsockopt(2)` with an `int` value.
#[cfg(unix)]
fn setsockopt_int(
    sock: &UdpSocket,
    level: libc::c_int,
    name: libc::c_int,
    val: libc::c_int,
) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    // SAFETY: valid fd borrowed from `sock`; `val` outlives the call and the length matches its
    // type.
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
        super::setsockopt_int(sock, level, name, val)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dscp_is_af41() {
        assert_eq!(TOS_BYTE, 0x88);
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
