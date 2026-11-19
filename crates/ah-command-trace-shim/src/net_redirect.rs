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
//!
//! A connect that matches no rule normally proceeds to its own destination.
//! With [`ENV_CONNECT_REDIRECT_FAIL_CLOSED`] set, a TCP connect to a
//! destination outside the host (not loopback, not unspecified) that matches
//! no rule is refused instead (`ECONNREFUSED`), so a hermetic run whose
//! provider traffic is redirected to a local MITM cannot fall through to a
//! real host it did not redirect (`specs/SSH-Remote-Sessions.md` SRS-AREQ1).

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
/// When truthy (`1`, `true`, `yes`, `on`), refuse every TCP connect to a
/// non-local destination that matches no redirect rule (module docs). Off by
/// default: production agents keep reaching hosts outside the capture (git,
/// package registries, web tools); only a hermetic run turns it on.
pub const ENV_CONNECT_REDIRECT_FAIL_CLOSED: &str = "AH_CMDTRACE_CONNECT_REDIRECT_FAIL_CLOSED";

/// What the connect hooks do with one `connect(2)`/`connectx(2)` destination.
#[derive(Debug, PartialEq, Eq)]
pub enum ConnectAction {
    /// Connect to the given replacement sockaddr (bytes and length).
    Redirect(Vec<u8>, libc::socklen_t),
    /// Fail the call with `ECONNREFUSED` without touching the socket.
    Refuse,
    /// Connect to the requested destination unchanged.
    Proceed,
}

#[derive(Debug, Clone, Copy)]
struct RedirectRule {
    from: SocketAddr,
    to: SocketAddr,
}

static REDIRECT_RULES: OnceCell<Option<Vec<RedirectRule>>> = OnceCell::new();
static DEBUG_LOG_PATH: OnceCell<Option<String>> = OnceCell::new();
static FAIL_CLOSED: OnceCell<bool> = OnceCell::new();

/// Returns true when the redirect environment is present and parses cleanly.
pub fn is_configured() -> bool {
    rules().is_some_and(|rules| !rules.is_empty())
}

/// Whether unmatched non-local connects are refused
/// ([`ENV_CONNECT_REDIRECT_FAIL_CLOSED`]). Read once per process, like the rules.
pub fn is_fail_closed() -> bool {
    *FAIL_CLOSED.get_or_init(|| {
        std::env::var(ENV_CONNECT_REDIRECT_FAIL_CLOSED).is_ok_and(|value| is_truthy(&value))
    })
}

fn is_truthy(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

/// A destination on this host: loopback (including an IPv4-mapped loopback
/// IPv6 address) or the unspecified address, which `connect(2)` treats as this
/// host. Everything else may leave the host.
fn is_local_destination(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_unspecified(),
        IpAddr::V6(v6) => {
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback() || v4.is_unspecified())
        }
    }
}

/// Whether a destination no rule matches is refused: only in fail-closed mode,
/// and only when it can leave the host.
fn refuses_unmatched(requested: SocketAddr, fail_closed: bool) -> bool {
    fail_closed && !is_local_destination(requested.ip())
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

/// Decide what a `connect()`/`connectx()` to `addr` does: redirect it when a
/// configured rule matches this TCP stream socket's destination, refuse it when
/// fail-closed mode is on and the destination is a non-local address no rule
/// matches, and otherwise let it proceed. Malformed or unsupported inputs (a
/// non-TCP socket, a non-IP address family) always proceed.
///
/// # Safety
///
/// `addr` must be either null or a valid sockaddr pointer for `addrlen` bytes,
/// matching the invariants required by libc `connect(2)`.
pub unsafe fn connect_action(
    fd: libc::c_int,
    addr: *const libc::sockaddr,
    addrlen: libc::socklen_t,
) -> ConnectAction {
    if !is_tcp_stream_socket(fd) {
        return ConnectAction::Proceed;
    }

    let Some(requested) = (unsafe { socket_addr_from_sockaddr(addr, addrlen) }) else {
        return ConnectAction::Proceed;
    };
    let rule = rules().and_then(|rules| rules.iter().find(|rule| rule.from == requested));
    if let Some(rule) = rule {
        log_connect(requested, Some(rule.to), "redirect");
        return match sockaddr_from_socket_addr(rule.to) {
            Some((bytes, len)) => ConnectAction::Redirect(bytes, len),
            None => ConnectAction::Proceed,
        };
    }
    if refuses_unmatched(requested, is_fail_closed()) {
        log_connect(requested, None, "refused");
        return ConnectAction::Refuse;
    }
    log_connect(
        requested,
        None,
        if rules().is_some() {
            "no-match"
        } else {
            "no-rules"
        },
    );
    ConnectAction::Proceed
}

/// Set the calling thread's `errno`, for a hook that fails a call itself.
pub fn set_errno(value: libc::c_int) {
    #[cfg(target_os = "linux")]
    // SAFETY: this thread's errno slot.
    unsafe {
        *libc::__errno_location() = value;
    }
    #[cfg(not(target_os = "linux"))]
    // SAFETY: this thread's errno slot.
    unsafe {
        *libc::__error() = value;
    }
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
    // One `write(2)` per line: the file is shared by every shimmed process of
    // a launch, and `O_APPEND` keeps a single small write whole, while
    // `writeln!` on a `File` may split a line into several writes that
    // another process's line can land between.
    let line = format!(
        "{{\"event\":\"connect\",\"pid\":{},\"requested\":\"{}\",\"redirected\":{},\"result\":\"{}\"}}\n",
        std::process::id(),
        requested,
        redirected,
        result
    );
    let _ = file.write_all(line.as_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_destinations_are_never_refused() {
        for addr in [
            "127.0.0.1:443",
            "127.8.9.10:80",
            "0.0.0.0:443",
            "[::1]:443",
            "[::]:443",
            "[::ffff:127.0.0.1]:443",
        ] {
            let addr: SocketAddr = addr.parse().unwrap();
            assert!(!refuses_unmatched(addr, true), "{addr} is local");
        }
    }

    #[test]
    fn non_local_destinations_are_refused_only_when_fail_closed() {
        for addr in [
            "192.0.2.10:443",
            "10.0.0.1:22",
            "[2001:db8::1]:443",
            "[::ffff:192.0.2.10]:443",
        ] {
            let addr: SocketAddr = addr.parse().unwrap();
            assert!(
                refuses_unmatched(addr, true),
                "{addr} is refused when fail-closed"
            );
            assert!(!refuses_unmatched(addr, false), "{addr} proceeds otherwise");
        }
    }

    #[test]
    fn fail_closed_spellings() {
        for value in ["1", "true", "TRUE", " yes ", "on"] {
            assert!(is_truthy(value), "{value:?}");
        }
        for value in ["", "0", "false", "off", "no", "2"] {
            assert!(!is_truthy(value), "{value:?}");
        }
    }
}
