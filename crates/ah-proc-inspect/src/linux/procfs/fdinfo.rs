// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Parser for `/proc/[pid]/fd/*` and `/proc/[pid]/fdinfo/*` files.
//!
//! This module provides functionality for enumerating and inspecting file
//! descriptors opened by a process.
//!
//! # `/proc/[pid]/fd/`
//!
//! This directory contains symbolic links for each open file descriptor.
//! The link target indicates what the FD refers to:
//!
//! - Regular files: `/path/to/file`
//! - Sockets: `socket:[inode]`
//! - Pipes: `pipe:[inode]`
//! - Anonymous inodes: `anon_inode:[type]`
//! - TTYs: `/dev/pts/N` or `/dev/ttyN`
//!
//! # `/proc/[pid]/fdinfo/`
//!
//! This directory contains a file for each FD with additional metadata:
//!
//! ```text
//! pos:    0
//! flags:  02000002
//! mnt_id: 25
//! ```
//!
//! For sockets, additional lines may include:
//! ```text
//! scm_fds:
//! ```
//!
//! # Socket Identification
//!
//! To identify socket details, we need to cross-reference the socket inode
//! with `/proc/net/tcp`, `/proc/net/tcp6`, `/proc/net/udp`, `/proc/net/udp6`,
//! and `/proc/net/unix`.
//!
//! # References
//!
//! - proc(5) man page: <https://man7.org/linux/man-pages/man5/proc.5.html>

use crate::error::InspectError;
use crate::types::{FdInfo, FdType, SocketDomain, SocketInfo, SocketState, SocketType};
use std::collections::HashMap;
use std::fs;
use std::path::Path;

/// Information extracted from the fd symlink target.
#[derive(Debug, Clone)]
pub struct FdLinkInfo {
    /// The file descriptor number.
    pub fd: u32,

    /// The type of the file descriptor.
    pub fd_type: FdType,

    /// The raw link target path or description.
    pub target: String,

    /// For sockets, the inode number.
    pub socket_inode: Option<u64>,
}

/// Parses a `/proc/[pid]/fd/N` symlink target to determine the FD type.
///
/// # Arguments
///
/// * `fd` - The file descriptor number
/// * `target` - The symlink target (result of readlink)
///
/// # Returns
///
/// Information about the file descriptor type and target.
pub fn parse_fd_link(fd: u32, target: &str) -> FdLinkInfo {
    // Check for socket
    if let Some(rest) = target.strip_prefix("socket:[") {
        if let Some(inode_str) = rest.strip_suffix(']') {
            let socket_inode = inode_str.parse::<u64>().ok();
            return FdLinkInfo {
                fd,
                fd_type: FdType::Socket,
                target: target.to_string(),
                socket_inode,
            };
        }
    }

    // Check for pipe
    if target.starts_with("pipe:[") {
        return FdLinkInfo {
            fd,
            fd_type: FdType::Pipe,
            target: target.to_string(),
            socket_inode: None,
        };
    }

    // Check for TTY
    if target.starts_with("/dev/pts/") || target.starts_with("/dev/tty") {
        return FdLinkInfo {
            fd,
            fd_type: FdType::Tty,
            target: target.to_string(),
            socket_inode: None,
        };
    }

    // Check for anonymous inode
    if target.starts_with("anon_inode:") {
        // Various special types: eventfd, eventpoll, inotify, etc.
        return FdLinkInfo {
            fd,
            fd_type: FdType::Unknown, // Could differentiate further if needed
            target: target.to_string(),
            socket_inode: None,
        };
    }

    // Default to file
    FdLinkInfo {
        fd,
        fd_type: FdType::File,
        target: target.to_string(),
        socket_inode: None,
    }
}

/// Enumerates all file descriptors for a process.
///
/// # Arguments
///
/// * `pid` - The process ID
///
/// # Returns
///
/// A vector of file descriptor information.
///
/// # Notes
///
/// - FDs that cannot be read (permission denied) are skipped.
/// - The set of FDs may change while this function executes.
pub fn enumerate_fds(pid: u32) -> Result<Vec<FdInfo>, InspectError> {
    let fd_dir = format!("{}/{}/fd", super::PROC_ROOT, pid);
    let fd_path = Path::new(&fd_dir);

    // Read the fd directory
    let entries = fs::read_dir(fd_path).map_err(|e| super::map_io_error(pid, fd_path, e))?;

    // Try to load socket info for correlation
    let socket_info = load_socket_info().unwrap_or_default();

    let mut fds = Vec::new();

    for entry in entries {
        let entry = match entry {
            Ok(e) => e,
            Err(_) => continue, // Skip entries we can't read
        };

        let fd_name = entry.file_name();
        let fd_str = fd_name.to_string_lossy();

        // Parse the FD number from the directory entry name
        let fd_num: u32 = match fd_str.parse() {
            Ok(n) => n,
            Err(_) => continue, // Skip non-numeric entries
        };

        // Read the symlink target
        let link_path = entry.path();
        let target = match fs::read_link(&link_path) {
            Ok(t) => t.to_string_lossy().to_string(),
            Err(_) => continue, // Skip FDs we can't read
        };

        // Parse the link target
        let link_info = parse_fd_link(fd_num, &target);

        // Build FdInfo
        let fd_info = match link_info.fd_type {
            FdType::Socket => {
                // Try to look up socket details
                let sock_info =
                    link_info.socket_inode.and_then(|inode| socket_info.get(&inode).cloned());

                FdInfo {
                    fd: fd_num,
                    fd_type: FdType::Socket,
                    path: Some(target),
                    socket_info: sock_info,
                }
            }
            fd_type => FdInfo {
                fd: fd_num,
                fd_type,
                path: Some(target),
                socket_info: None,
            },
        };

        fds.push(fd_info);
    }

    // Sort by FD number for consistent output
    fds.sort_by_key(|f| f.fd);

    Ok(fds)
}

/// Socket information indexed by inode.
type SocketInfoMap = HashMap<u64, SocketInfo>;

/// Loads socket information from `/proc/net/*` for correlation with FD inodes.
///
/// This reads from `/proc/net/tcp`, `/proc/net/tcp6`, `/proc/net/udp`,
/// `/proc/net/udp6`, and `/proc/net/unix` to build a map of socket inodes
/// to their details.
fn load_socket_info() -> Result<SocketInfoMap, InspectError> {
    let mut sockets = SocketInfoMap::new();

    // Load TCP sockets (IPv4)
    if let Ok(content) = fs::read_to_string("/proc/net/tcp") {
        parse_inet_sockets(
            &content,
            SocketDomain::Inet,
            SocketType::Stream,
            &mut sockets,
        );
    }

    // Load TCP sockets (IPv6)
    if let Ok(content) = fs::read_to_string("/proc/net/tcp6") {
        parse_inet_sockets(
            &content,
            SocketDomain::Inet6,
            SocketType::Stream,
            &mut sockets,
        );
    }

    // Load UDP sockets (IPv4)
    if let Ok(content) = fs::read_to_string("/proc/net/udp") {
        parse_inet_sockets(
            &content,
            SocketDomain::Inet,
            SocketType::Datagram,
            &mut sockets,
        );
    }

    // Load UDP sockets (IPv6)
    if let Ok(content) = fs::read_to_string("/proc/net/udp6") {
        parse_inet_sockets(
            &content,
            SocketDomain::Inet6,
            SocketType::Datagram,
            &mut sockets,
        );
    }

    // Load Unix domain sockets
    if let Ok(content) = fs::read_to_string("/proc/net/unix") {
        parse_unix_sockets(&content, &mut sockets);
    }

    Ok(sockets)
}

/// Parses `/proc/net/tcp` or similar files.
///
/// Format (columns are hex values separated by spaces):
/// ```text
///   sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
///    0: 00000000:0050 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 12345
/// ```
fn parse_inet_sockets(
    content: &str,
    domain: SocketDomain,
    socket_type: SocketType,
    sockets: &mut SocketInfoMap,
) {
    for line in content.lines().skip(1) {
        // Skip header
        let fields: Vec<&str> = line.split_whitespace().collect();

        // Need at least 10 fields: sl, local, remote, st, ..., inode
        if fields.len() < 10 {
            continue;
        }

        // Parse local address (field 1)
        let local_addr = parse_hex_addr(fields[1], domain);

        // Parse remote address (field 2)
        let remote_addr = parse_hex_addr(fields[2], domain);

        // Parse state (field 3)
        let state = parse_tcp_state(fields[3]);

        // Parse inode (field 9)
        let inode: u64 = match fields[9].parse() {
            Ok(n) => n,
            Err(_) => continue,
        };

        // Skip sockets with inode 0 (not fully initialized)
        if inode == 0 {
            continue;
        }

        let info = SocketInfo {
            domain,
            socket_type,
            state,
            local_addr,
            remote_addr,
        };

        sockets.insert(inode, info);
    }
}

/// Parses a hex address like "0100007F:1F90" (127.0.0.1:8080) to a readable string.
fn parse_hex_addr(hex_addr: &str, domain: SocketDomain) -> Option<String> {
    let parts: Vec<&str> = hex_addr.split(':').collect();
    if parts.len() != 2 {
        return None;
    }

    let port = u16::from_str_radix(parts[1], 16).ok()?;

    // For IPv4, the address is stored in little-endian
    match domain {
        SocketDomain::Inet => {
            let addr = u32::from_str_radix(parts[0], 16).ok()?;
            // Convert from little-endian
            let bytes = addr.to_le_bytes();
            Some(format!(
                "{}.{}.{}.{}:{}",
                bytes[0], bytes[1], bytes[2], bytes[3], port
            ))
        }
        SocketDomain::Inet6 => {
            // IPv6 addresses are more complex; use hex representation for now
            // A full implementation would parse and format as proper IPv6
            if parts[0] == "00000000000000000000000000000000" {
                Some(format!("::::{}", port))
            } else if parts[0] == "00000000000000000000FFFF00000000" {
                // IPv4-mapped IPv6
                Some(format!("::ffff:0.0.0.0:{}", port))
            } else {
                Some(format!("[{}]:{}", parts[0], port))
            }
        }
        _ => None,
    }
}

/// Parses TCP state from hex value.
///
/// TCP states (from include/net/tcp_states.h):
/// - 01: ESTABLISHED
/// - 02: SYN_SENT
/// - 03: SYN_RECV
/// - 04: FIN_WAIT1
/// - 05: FIN_WAIT2
/// - 06: TIME_WAIT
/// - 07: CLOSE
/// - 08: CLOSE_WAIT
/// - 09: LAST_ACK
/// - 0A: LISTEN
/// - 0B: CLOSING
fn parse_tcp_state(hex_state: &str) -> Option<SocketState> {
    let state = u8::from_str_radix(hex_state, 16).ok()?;
    Some(match state {
        0x01 => SocketState::Established,
        0x02 => SocketState::SynSent,
        0x03 => SocketState::SynReceived,
        0x04 => SocketState::FinWait1,
        0x05 => SocketState::FinWait2,
        0x06 => SocketState::TimeWait,
        0x07 => SocketState::Closed,
        0x08 => SocketState::CloseWait,
        0x09 => SocketState::LastAck,
        0x0A => SocketState::Listen,
        0x0B => SocketState::Closing,
        n => SocketState::Other(n),
    })
}

/// Parses `/proc/net/unix` for Unix domain sockets.
///
/// Format:
/// ```text
/// Num       RefCount Protocol Flags    Type St Inode Path
/// ffff...   00000002 00000000 00010000 0001 01 12345 /var/run/socket
/// ```
fn parse_unix_sockets(content: &str, sockets: &mut SocketInfoMap) {
    for line in content.lines().skip(1) {
        // Skip header
        let fields: Vec<&str> = line.split_whitespace().collect();

        // Need at least 7 fields
        if fields.len() < 7 {
            continue;
        }

        // Parse socket type (field 4)
        let socket_type = match fields[4] {
            "0001" => SocketType::Stream,
            "0002" => SocketType::Datagram,
            _ => SocketType::Unknown,
        };

        // Parse inode (field 6)
        let inode: u64 = match fields[6].parse() {
            Ok(n) => n,
            Err(_) => continue,
        };

        if inode == 0 {
            continue;
        }

        // Path is optional (field 7 if present)
        let path = if fields.len() > 7 {
            Some(fields[7].to_string())
        } else {
            None
        };

        let info = SocketInfo {
            domain: SocketDomain::Unix,
            socket_type,
            state: None, // Unix sockets don't have state in /proc/net/unix
            local_addr: path,
            remote_addr: None,
        };

        sockets.insert(inode, info);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_fd_link_socket() {
        let info = parse_fd_link(3, "socket:[12345]");
        assert_eq!(info.fd, 3);
        assert_eq!(info.fd_type, FdType::Socket);
        assert_eq!(info.socket_inode, Some(12345));
    }

    #[test]
    fn test_parse_fd_link_pipe() {
        let info = parse_fd_link(4, "pipe:[67890]");
        assert_eq!(info.fd, 4);
        assert_eq!(info.fd_type, FdType::Pipe);
        assert_eq!(info.socket_inode, None);
    }

    #[test]
    fn test_parse_fd_link_tty() {
        let info = parse_fd_link(0, "/dev/pts/0");
        assert_eq!(info.fd, 0);
        assert_eq!(info.fd_type, FdType::Tty);

        let info = parse_fd_link(1, "/dev/tty1");
        assert_eq!(info.fd_type, FdType::Tty);
    }

    #[test]
    fn test_parse_fd_link_file() {
        let info = parse_fd_link(5, "/home/user/file.txt");
        assert_eq!(info.fd, 5);
        assert_eq!(info.fd_type, FdType::File);
        assert_eq!(info.target, "/home/user/file.txt");
    }

    #[test]
    fn test_parse_fd_link_anon_inode() {
        let info = parse_fd_link(6, "anon_inode:[eventpoll]");
        assert_eq!(info.fd, 6);
        assert_eq!(info.fd_type, FdType::Unknown);
    }

    #[test]
    fn test_parse_hex_addr_ipv4() {
        // 127.0.0.1:8080 is stored as 0100007F:1F90 (little-endian IP, big-endian port)
        let addr = parse_hex_addr("0100007F:1F90", SocketDomain::Inet);
        assert_eq!(addr, Some("127.0.0.1:8080".to_string()));

        // 0.0.0.0:80
        let addr = parse_hex_addr("00000000:0050", SocketDomain::Inet);
        assert_eq!(addr, Some("0.0.0.0:80".to_string()));
    }

    #[test]
    fn test_parse_tcp_state() {
        assert_eq!(parse_tcp_state("01"), Some(SocketState::Established));
        assert_eq!(parse_tcp_state("0A"), Some(SocketState::Listen));
        assert_eq!(parse_tcp_state("06"), Some(SocketState::TimeWait));
        assert_eq!(parse_tcp_state("08"), Some(SocketState::CloseWait));
        assert_eq!(parse_tcp_state("07"), Some(SocketState::Closed));
    }

    #[test]
    fn test_parse_inet_sockets() {
        let content = r#"  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 00000000:0050 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 12345 1 0000000000000000 100 0 0 10 0
   1: 0100007F:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 23456 1 0000000000000000 100 0 0 10 0"#;

        let mut sockets = SocketInfoMap::new();
        parse_inet_sockets(
            content,
            SocketDomain::Inet,
            SocketType::Stream,
            &mut sockets,
        );

        assert_eq!(sockets.len(), 2);

        // Check first socket (0.0.0.0:80, LISTEN)
        let sock1 = sockets.get(&12345);
        assert!(sock1.is_some());
        if let Some(sock) = sock1 {
            assert_eq!(sock.domain, SocketDomain::Inet);
            assert_eq!(sock.socket_type, SocketType::Stream);
            assert_eq!(sock.state, Some(SocketState::Listen));
            assert_eq!(sock.local_addr, Some("0.0.0.0:80".to_string()));
        }

        // Check second socket (127.0.0.1:8080, LISTEN)
        let sock2 = sockets.get(&23456);
        assert!(sock2.is_some());
        if let Some(sock) = sock2 {
            assert_eq!(sock.local_addr, Some("127.0.0.1:8080".to_string()));
        }
    }

    #[test]
    fn test_parse_unix_sockets() {
        let content = r#"Num       RefCount Protocol Flags    Type St Inode Path
ffff88000c654000: 00000002 00000000 00010000 0001 01 34567 /var/run/test.sock
ffff88000c654400: 00000002 00000000 00010000 0002 01 45678"#;

        let mut sockets = SocketInfoMap::new();
        parse_unix_sockets(content, &mut sockets);

        assert_eq!(sockets.len(), 2);

        // Check first socket (stream with path)
        let sock1 = sockets.get(&34567);
        assert!(sock1.is_some());
        if let Some(sock) = sock1 {
            assert_eq!(sock.domain, SocketDomain::Unix);
            assert_eq!(sock.socket_type, SocketType::Stream);
            assert_eq!(sock.local_addr, Some("/var/run/test.sock".to_string()));
        }

        // Check second socket (dgram without path)
        let sock2 = sockets.get(&45678);
        assert!(sock2.is_some());
        if let Some(sock) = sock2 {
            assert_eq!(sock.socket_type, SocketType::Datagram);
            assert_eq!(sock.local_addr, None);
        }
    }
}
