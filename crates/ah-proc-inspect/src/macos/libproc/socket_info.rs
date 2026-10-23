// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Socket descriptors: `proc_pidfdinfo(PROC_PIDFDSOCKETINFO)`.
//!
//! The socket record carries the address family, type and protocol, the
//! bytes queued in each direction, and — for TCP — the connection state and
//! both endpoints. That is the whole of macOS L3 network inspection
//! (`specs/Agent-Anti-Halting.md` § "macOS: libproc FD Enumeration"): there
//! is no retransmission counter or RTT outside the private NetworkStatistics
//! framework.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use serde::{Deserialize, Serialize};

use super::ffi::{self, tsi_state};
use super::pidfdinfo_struct;
use crate::error::InspectError;
use crate::types::{SocketDomain, SocketInfo, SocketState, SocketType};

/// What `PROC_PIDFDSOCKETINFO` reports about one socket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MacSocketInfo {
    /// Address family.
    pub domain: SocketDomain,
    /// Socket type.
    pub socket_type: SocketType,
    /// `IPPROTO_*` (6 = TCP, 17 = UDP; 0 for Unix sockets).
    pub protocol: i32,
    /// The TCP connection state, for TCP sockets.
    pub tcp_state: Option<SocketState>,
    /// The raw `TSI_S_*` value, for TCP sockets.
    pub tcp_state_raw: Option<i32>,
    /// Local endpoint (`ip:port`, `[ip6]:port`, or a Unix socket path).
    pub local: Option<String>,
    /// Remote endpoint, when connected.
    pub remote: Option<String>,
    /// Bytes queued in the receive buffer (data the process has not read).
    pub recv_queue_bytes: u32,
    /// Bytes queued in the send buffer (data the peer has not acknowledged,
    /// for TCP).
    pub send_queue_bytes: u32,
}

impl MacSocketInfo {
    /// Whether this is a TCP socket.
    pub fn is_tcp(&self) -> bool {
        self.tcp_state.is_some()
    }

    /// Whether this is an Internet-domain socket.
    pub fn is_inet(&self) -> bool {
        matches!(self.domain, SocketDomain::Inet | SocketDomain::Inet6)
    }

    /// The generic [`SocketInfo`].
    pub fn to_socket_info(&self) -> SocketInfo {
        SocketInfo {
            domain: self.domain,
            socket_type: self.socket_type,
            state: self.tcp_state,
            local_addr: self.local.clone(),
            remote_addr: self.remote.clone(),
        }
    }
}

/// Map a `TSI_S_*` TCP state to [`SocketState`].
pub fn socket_state_from_tsi(state: i32) -> SocketState {
    match state {
        tsi_state::CLOSED => SocketState::Closed,
        tsi_state::LISTEN => SocketState::Listen,
        tsi_state::SYN_SENT => SocketState::SynSent,
        tsi_state::SYN_RECEIVED => SocketState::SynReceived,
        tsi_state::ESTABLISHED => SocketState::Established,
        tsi_state::CLOSE_WAIT => SocketState::CloseWait,
        tsi_state::FIN_WAIT_1 => SocketState::FinWait1,
        tsi_state::CLOSING => SocketState::Closing,
        tsi_state::LAST_ACK => SocketState::LastAck,
        tsi_state::FIN_WAIT_2 => SocketState::FinWait2,
        tsi_state::TIME_WAIT => SocketState::TimeWait,
        other => SocketState::Other(u8::try_from(other).unwrap_or(u8::MAX)),
    }
}

fn domain_from_family(family: i32) -> SocketDomain {
    match family {
        libc::AF_INET => SocketDomain::Inet,
        libc::AF_INET6 => SocketDomain::Inet6,
        libc::AF_UNIX => SocketDomain::Unix,
        _ => SocketDomain::Unknown,
    }
}

fn type_from_raw(raw: i32) -> SocketType {
    match raw {
        libc::SOCK_STREAM => SocketType::Stream,
        libc::SOCK_DGRAM => SocketType::Datagram,
        libc::SOCK_RAW => SocketType::Raw,
        _ => SocketType::Unknown,
    }
}

/// Format an Internet endpoint of a socket of address family `family`, or
/// `None` for the unspecified one.
///
/// `insi_vflag` says which half of the address union the kernel filled, and
/// for an `AF_INET6` socket it can carry **both** bits: a dual-stack socket
/// (`IPV6_V6ONLY` off, the macOS default) bound to `::` is `INI_IPV4 |
/// INI_IPV6`, with the address in the IPv6 half. Reading the IPv4 half
/// first, as the bits alone suggest, renders such a listener on `[::]:8080`
/// as `0.0.0.0:8080` — an IPv4-only socket it is not. So the family decides
/// the notation, and the bits only which half to read:
///
/// - an `AF_INET` socket is IPv4;
/// - an `AF_INET6` socket is IPv6: the IPv6 half when `INI_IPV6` is set,
///   otherwise (a dual-stack socket that connected to, or accepted from, an
///   IPv4 peer, which XNU stores as plain IPv4) the IPv4 half as the
///   IPv4-mapped address the application itself sees (`[::ffff:a.b.c.d]`).
///
/// XNU: `fill_ininfo` in `bsd/kern/proc_info.c`; the dual-stack `inp_vflag`
/// in `tcp6_usr_bind` / `tcp6_usr_connect` (`bsd/netinet/tcp_usrreq.c`).
fn endpoint(family: i32, vflag: u8, addr: &ffi::in_sockinfo_addr, port_raw: i32) -> Option<String> {
    // The port is stored in network byte order in the low 16 bits.
    let port = u16::from_be(port_raw as u16);
    // SAFETY (both reads): the union members are plain byte data; reading
    // either is defined, and `insi_vflag` says which one the kernel filled.
    let v4 = || Ipv4Addr::from(unsafe { addr.ina_46.i46a_addr4 });
    let v6 = || Ipv6Addr::from(unsafe { addr.ina_6 });
    let ip = if family == libc::AF_INET6 {
        if vflag & ffi::INI_IPV6 != 0 {
            IpAddr::V6(v6())
        } else {
            IpAddr::V6(v4().to_ipv6_mapped())
        }
    } else if vflag & ffi::INI_IPV4 != 0 || family == libc::AF_INET {
        IpAddr::V4(v4())
    } else {
        IpAddr::V6(v6())
    };
    if ip.is_unspecified() && port == 0 {
        return None;
    }
    Some(match ip {
        IpAddr::V4(v4) => format!("{v4}:{port}"),
        IpAddr::V6(v6) => format!("[{v6}]:{port}"),
    })
}

/// The `sun_path` of a `sockaddr_un` stored at `offset` inside the raw
/// `un_sockinfo` bytes, or `None` when it is unnamed.
fn unix_path(raw: &[u8; ffi::UN_SOCKINFO_SIZE], offset: usize) -> Option<String> {
    // sockaddr_un: sun_len (u8), sun_family (u8), sun_path[104].
    let start = offset.checked_add(2)?;
    let end = (offset + ffi::SOCK_MAXADDRLEN).min(raw.len());
    let path_bytes = raw.get(start..end)?;
    let len = path_bytes.iter().position(|&b| b == 0).unwrap_or(path_bytes.len());
    (len > 0).then(|| String::from_utf8_lossy(&path_bytes[..len]).into_owned())
}

/// Decode a `socket_fdinfo`.
pub(crate) fn decode(info: &ffi::socket_fdinfo) -> MacSocketInfo {
    let psi = &info.psi;
    let mut socket = MacSocketInfo {
        domain: domain_from_family(psi.soi_family),
        socket_type: type_from_raw(psi.soi_type),
        protocol: psi.soi_protocol,
        tcp_state: None,
        tcp_state_raw: None,
        local: None,
        remote: None,
        recv_queue_bytes: psi.soi_rcv.sbi_cc,
        send_queue_bytes: psi.soi_snd.sbi_cc,
    };
    match psi.soi_kind {
        ffi::SOCKINFO_TCP => {
            // SAFETY: `soi_kind == SOCKINFO_TCP` means the kernel filled
            // `pri_tcp`; the union is plain data.
            let tcp = unsafe { psi.soi_proto.pri_tcp };
            socket.tcp_state = Some(socket_state_from_tsi(tcp.tcpsi_state));
            socket.tcp_state_raw = Some(tcp.tcpsi_state);
            let ini = &tcp.tcpsi_ini;
            socket.local = endpoint(
                psi.soi_family,
                ini.insi_vflag,
                &ini.insi_laddr,
                ini.insi_lport,
            );
            socket.remote = endpoint(
                psi.soi_family,
                ini.insi_vflag,
                &ini.insi_faddr,
                ini.insi_fport,
            );
        }
        ffi::SOCKINFO_IN => {
            // SAFETY: `soi_kind == SOCKINFO_IN` means `pri_in` is valid.
            let ini = unsafe { psi.soi_proto.pri_in };
            socket.local = endpoint(
                psi.soi_family,
                ini.insi_vflag,
                &ini.insi_laddr,
                ini.insi_lport,
            );
            socket.remote = endpoint(
                psi.soi_family,
                ini.insi_vflag,
                &ini.insi_faddr,
                ini.insi_fport,
            );
        }
        ffi::SOCKINFO_UN => {
            // SAFETY: the raw member covers the whole union.
            let raw = unsafe { psi.soi_proto.raw };
            socket.local = unix_path(&raw, ffi::UN_SOCKINFO_ADDR_OFFSET);
            socket.remote = unix_path(&raw, ffi::UN_SOCKINFO_CADDR_OFFSET);
        }
        _ => {}
    }
    socket
}

/// Read and decode the socket at descriptor `fd` of `pid`.
///
/// # Errors
///
/// As `proc_pidfdinfo`: the descriptor may have been closed since it was
/// listed.
pub fn socket_info(pid: u32, fd: i32) -> Result<MacSocketInfo, InspectError> {
    // SAFETY: `socket_fdinfo` is plain data; the flavour fills it.
    let info: ffi::socket_fdinfo =
        unsafe { pidfdinfo_struct(pid, fd, ffi::PROC_PIDFDSOCKETINFO, "PROC_PIDFDSOCKETINFO") }?;
    Ok(decode(&info))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tsi_states_map_to_named_socket_states() {
        assert_eq!(
            socket_state_from_tsi(tsi_state::SYN_SENT),
            SocketState::SynSent
        );
        assert_eq!(
            socket_state_from_tsi(tsi_state::ESTABLISHED),
            SocketState::Established
        );
        assert_eq!(
            socket_state_from_tsi(tsi_state::LISTEN),
            SocketState::Listen
        );
        assert_eq!(
            socket_state_from_tsi(tsi_state::TIME_WAIT),
            SocketState::TimeWait
        );
        assert_eq!(socket_state_from_tsi(99), SocketState::Other(99));
    }

    #[test]
    fn endpoints_format_v4_and_v6_and_hide_the_unspecified_one() {
        let v4 = ffi::in_sockinfo_addr {
            ina_46: ffi::in4in6_addr {
                i46a_pad32: [0; 3],
                i46a_addr4: [127, 0, 0, 1],
            },
        };
        let port = i32::from(8080u16.to_be());
        assert_eq!(
            endpoint(libc::AF_INET, ffi::INI_IPV4, &v4, port).as_deref(),
            Some("127.0.0.1:8080")
        );
        let unspecified = ffi::in_sockinfo_addr { ina_6: [0; 16] };
        assert_eq!(
            endpoint(libc::AF_INET6, ffi::INI_IPV6, &unspecified, 0),
            None
        );
        let mut loopback6 = [0u8; 16];
        loopback6[15] = 1;
        let v6 = ffi::in_sockinfo_addr { ina_6: loopback6 };
        assert_eq!(
            endpoint(
                libc::AF_INET6,
                ffi::INI_IPV6,
                &v6,
                i32::from(443u16.to_be())
            )
            .as_deref(),
            Some("[::1]:443")
        );
    }

    /// A dual-stack `AF_INET6` socket carries both version bits; it is
    /// rendered in IPv6 notation from the IPv6 half, never as the IPv4 its
    /// first bit suggests — and a dual-stack socket talking to an IPv4 peer
    /// (XNU stores the peer as plain IPv4) as the IPv4-mapped address.
    #[test]
    fn dual_stack_sockets_render_as_ipv6() {
        let unspecified = ffi::in_sockinfo_addr { ina_6: [0; 16] };
        let port = i32::from(8080u16.to_be());
        assert_eq!(
            endpoint(
                libc::AF_INET6,
                ffi::INI_IPV4 | ffi::INI_IPV6,
                &unspecified,
                port
            )
            .as_deref(),
            Some("[::]:8080")
        );
        let peer = ffi::in_sockinfo_addr {
            ina_46: ffi::in4in6_addr {
                i46a_pad32: [0; 3],
                i46a_addr4: [192, 168, 1, 7],
            },
        };
        assert_eq!(
            endpoint(libc::AF_INET6, ffi::INI_IPV4, &peer, port).as_deref(),
            Some("[::ffff:192.168.1.7]:8080")
        );
        assert_eq!(
            endpoint(libc::AF_INET, ffi::INI_IPV4, &peer, port).as_deref(),
            Some("192.168.1.7:8080")
        );
    }

    #[test]
    fn unix_paths_are_read_from_the_sockaddr_and_unnamed_ones_are_none() {
        let mut raw = [0u8; ffi::UN_SOCKINFO_SIZE];
        let path = b"/tmp/agent.sock";
        let start = ffi::UN_SOCKINFO_ADDR_OFFSET + 2;
        raw[start..start + path.len()].copy_from_slice(path);
        assert_eq!(
            unix_path(&raw, ffi::UN_SOCKINFO_ADDR_OFFSET).as_deref(),
            Some("/tmp/agent.sock")
        );
        assert_eq!(unix_path(&raw, ffi::UN_SOCKINFO_CADDR_OFFSET), None);
    }
}
