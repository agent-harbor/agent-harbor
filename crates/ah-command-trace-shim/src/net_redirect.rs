// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! TCP `connect(2)` redirection for the command-trace interpose shim.
//!
//! The configuration is intentionally process-scoped and explicit. `connect()`
//! receives resolved socket addresses, not the original hostname, so rules match
//! literal destination IP/port pairs. This keeps the hook deterministic and
//! avoids DNS or proxy-policy work inside an interposed libc call.
//!
//! macOS networking stacks can use either `connect(2)` or `connectx(2)`.
//! The shim redirects both paths through the same literal socket-address rules
//! so Rust clients that use Apple's extended connect syscall are captured too.

use once_cell::sync::OnceCell;
use std::fs::OpenOptions;
use std::io::Write;
use std::mem;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

/// Comma-separated redirect rules:
/// `DEST_HOST:DEST_PORT=REDIRECT_HOST:REDIRECT_PORT`.
pub const ENV_CONNECT_REDIRECTS: &str = "AH_CMDTRACE_CONNECT_REDIRECTS";

/// Opt-in debug logging for smoke tests that need to discover unmatched
/// destination sockets. This is intentionally disabled by default because it
/// runs inside the interposed `connect(2)` path.
pub const ENV_CONNECT_REDIRECT_DEBUG: &str = "AH_CMDTRACE_CONNECT_REDIRECT_DEBUG";
pub const ENV_CONNECT_REDIRECT_LOG: &str = "AH_CMDTRACE_CONNECT_REDIRECT_LOG";

#[derive(Debug, Clone, Copy)]
struct RedirectRule {
    from: SocketAddr,
    to: SocketAddr,
}

static REDIRECT_RULES: OnceCell<Option<Vec<RedirectRule>>> = OnceCell::new();
static DEBUG_LOG_PATH: OnceCell<Option<String>> = OnceCell::new();

/// Returns true when the redirect environment is present and parses cleanly.
pub fn is_configured() -> bool {
    rules().is_some_and(|rules| !rules.is_empty())
}

fn rules() -> Option<&'static [RedirectRule]> {
    REDIRECT_RULES.get_or_init(parse_rules_from_env).as_ref().map(Vec::as_slice)
}

fn parse_rules_from_env() -> Option<Vec<RedirectRule>> {
    let raw = std::env::var(ENV_CONNECT_REDIRECTS).ok()?;
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }

    let mut rules = Vec::new();
    for raw_rule in raw.split(',') {
        let raw_rule = raw_rule.trim();
        if raw_rule.is_empty() {
            return None;
        }

        let (from, to) = raw_rule.split_once('=')?;
        let from = parse_socket_addr(from.trim())?;
        let to = parse_socket_addr(to.trim())?;
        rules.push(RedirectRule { from, to });
    }

    if rules.is_empty() { None } else { Some(rules) }
}

fn parse_socket_addr(raw: &str) -> Option<SocketAddr> {
    if let Ok(addr) = raw.parse::<SocketAddr>() {
        return Some(addr);
    }

    let (host, port) = split_host_port(raw)?;
    let port = port.parse::<u16>().ok()?;
    let ip = parse_literal_host(host)?;
    Some(SocketAddr::new(ip, port))
}

fn split_host_port(raw: &str) -> Option<(&str, &str)> {
    if let Some(rest) = raw.strip_prefix('[') {
        let end = rest.find(']')?;
        let host = &rest[..end];
        let port = rest[end + 1..].strip_prefix(':')?;
        if host.is_empty() || port.is_empty() {
            return None;
        }
        return Some((host, port));
    }

    let (host, port) = raw.rsplit_once(':')?;
    if host.is_empty() || port.is_empty() || host.contains(':') {
        return None;
    }
    Some((host, port))
}

fn parse_literal_host(raw: &str) -> Option<IpAddr> {
    match raw {
        "localhost" => Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        _ => raw.parse::<IpAddr>().ok(),
    }
}

/// Returns a replacement sockaddr for `connect()` when a configured rule
/// matches this TCP stream socket. Malformed or unsupported inputs fail open by
/// returning `None`.
///
/// # Safety
///
/// `addr` must be either null or a valid sockaddr pointer for `addrlen` bytes,
/// matching the invariants required by libc `connect(2)`.
pub unsafe fn redirected_sockaddr(
    fd: libc::c_int,
    addr: *const libc::sockaddr,
    addrlen: libc::socklen_t,
) -> Option<(Vec<u8>, libc::socklen_t)> {
    if !is_tcp_stream_socket(fd) {
        return None;
    }

    let requested = unsafe { socket_addr_from_sockaddr(addr, addrlen)? };
    let Some(rules) = rules() else {
        log_connect(requested, None, "no-rules");
        return None;
    };
    let Some(rule) = rules.iter().find(|rule| rule.from == requested) else {
        log_connect(requested, None, "no-match");
        return None;
    };
    log_connect(requested, Some(rule.to), "redirect");
    sockaddr_from_socket_addr(rule.to)
}

fn is_tcp_stream_socket(fd: libc::c_int) -> bool {
    let mut socket_type: libc::c_int = 0;
    let mut len = mem::size_of::<libc::c_int>() as libc::socklen_t;
    let result = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_TYPE,
            &mut socket_type as *mut _ as *mut libc::c_void,
            &mut len,
        )
    };

    result == 0 && socket_type == libc::SOCK_STREAM
}

unsafe fn socket_addr_from_sockaddr(
    addr: *const libc::sockaddr,
    addrlen: libc::socklen_t,
) -> Option<SocketAddr> {
    if addr.is_null() {
        return None;
    }

    let family = unsafe { (*addr).sa_family as libc::c_int };
    match family {
        libc::AF_INET if addrlen as usize >= mem::size_of::<libc::sockaddr_in>() => {
            let addr_in = unsafe { &*(addr as *const libc::sockaddr_in) };
            let ip = Ipv4Addr::from(u32::from_be(addr_in.sin_addr.s_addr));
            let port = u16::from_be(addr_in.sin_port);
            Some(SocketAddr::new(IpAddr::V4(ip), port))
        }
        libc::AF_INET6 if addrlen as usize >= mem::size_of::<libc::sockaddr_in6>() => {
            let addr_in6 = unsafe { &*(addr as *const libc::sockaddr_in6) };
            let ip = Ipv6Addr::from(addr_in6.sin6_addr.s6_addr);
            let port = u16::from_be(addr_in6.sin6_port);
            Some(SocketAddr::new(IpAddr::V6(ip), port))
        }
        _ => None,
    }
}

fn sockaddr_from_socket_addr(addr: SocketAddr) -> Option<(Vec<u8>, libc::socklen_t)> {
    match addr {
        SocketAddr::V4(addr) => {
            let mut sockaddr: libc::sockaddr_in = unsafe { mem::zeroed() };
            #[cfg(target_os = "macos")]
            {
                sockaddr.sin_len = mem::size_of::<libc::sockaddr_in>() as u8;
            }
            sockaddr.sin_family = libc::AF_INET as _;
            sockaddr.sin_port = addr.port().to_be();
            sockaddr.sin_addr = libc::in_addr {
                s_addr: u32::from(*addr.ip()).to_be(),
            };
            let len = mem::size_of::<libc::sockaddr_in>() as libc::socklen_t;
            Some((bytes_of(&sockaddr), len))
        }
        SocketAddr::V6(addr) => {
            let mut sockaddr: libc::sockaddr_in6 = unsafe { mem::zeroed() };
            #[cfg(target_os = "macos")]
            {
                sockaddr.sin6_len = mem::size_of::<libc::sockaddr_in6>() as u8;
            }
            sockaddr.sin6_family = libc::AF_INET6 as _;
            sockaddr.sin6_port = addr.port().to_be();
            sockaddr.sin6_flowinfo = addr.flowinfo();
            sockaddr.sin6_addr = libc::in6_addr {
                s6_addr: addr.ip().octets(),
            };
            sockaddr.sin6_scope_id = addr.scope_id();
            let len = mem::size_of::<libc::sockaddr_in6>() as libc::socklen_t;
            Some((bytes_of(&sockaddr), len))
        }
    }
}

fn bytes_of<T>(value: &T) -> Vec<u8> {
    let len = mem::size_of::<T>();
    unsafe { std::slice::from_raw_parts(value as *const T as *const u8, len).to_vec() }
}

fn debug_log_path() -> Option<&'static str> {
    DEBUG_LOG_PATH.get_or_init(parse_debug_log_path).as_ref().map(String::as_str)
}

fn parse_debug_log_path() -> Option<String> {
    if let Ok(path) = std::env::var(ENV_CONNECT_REDIRECT_LOG) {
        if !path.trim().is_empty() {
            return Some(path);
        }
    }

    let enabled = std::env::var(ENV_CONNECT_REDIRECT_DEBUG)
        .map(|value| value != "0" && !value.eq_ignore_ascii_case("false"))
        .unwrap_or(false);
    if !enabled {
        return None;
    }

    for name in ["AH_RAW_TLS_MITM_OUT_DIR", "AH_MITMPROXY_CONNECT_OUT_DIR"] {
        if let Ok(outdir) = std::env::var(name) {
            if !outdir.trim().is_empty() {
                return Some(format!("{outdir}/native-connect-redirect.log"));
            }
        }
    }

    None
}

fn log_connect(requested: SocketAddr, redirected: Option<SocketAddr>, result: &str) {
    let Some(path) = debug_log_path() else {
        return;
    };

    let redirected = redirected
        .map(|addr| format!("\"{addr}\""))
        .unwrap_or_else(|| "null".to_string());
    let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) else {
        return;
    };
    let _ = writeln!(
        file,
        "{{\"event\":\"connect\",\"pid\":{},\"requested\":\"{}\",\"redirected\":{},\"result\":\"{}\"}}",
        std::process::id(),
        requested,
        redirected,
        result
    );
}
