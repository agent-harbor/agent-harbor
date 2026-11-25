// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! TCP `connect(2)` redirection for the command-trace interpose shim.
//!
//! The configuration is intentionally process-scoped and explicit. `connect()`
//! receives resolved socket addresses, not the original hostname, so a
//! connect is matched by its destination IP/port pair, against two kinds of
//! rule:
//!
//! * literal rules ([`ENV_CONNECT_REDIRECTS`]), `IP:port=target` pairs the
//!   launcher resolved before the process started;
//! * host rules ([`ENV_CONNECT_REDIRECT_HOSTS`]), `host:port=target`. The
//!   shim interposes `getaddrinfo(3)` and, when this process resolves a host
//!   a host rule names, records every address the lookup returned (IPv4 and
//!   IPv6). A connect to a recorded address on the rule's port is redirected
//!   like a literal match. A provider host whose DNS answers with a
//!   different address at different times (round robin, a second address
//!   family) is therefore redirected at whatever address the process itself
//!   was handed, not only at the addresses the launcher saw
//!   (`specs/LLM-Request-Capture.md` § Egress capture guard).
//!
//! Neither kind does DNS or proxy-policy work inside an interposed call: the
//! hook only reads the answer the process's own lookup produced. A client
//! that resolves without `getaddrinfo(3)` (its own DNS stub, DNS over HTTPS)
//! is not seen by the host rules; under fail-closed mode its connects to
//! provider addresses that no literal rule names are refused, not leaked.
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
use std::ffi::CStr;
use std::fs::OpenOptions;
use std::io::Write;
use std::mem;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

/// Comma-separated redirect rules:
/// `DEST_HOST:DEST_PORT=REDIRECT_HOST:REDIRECT_PORT`.
pub const ENV_CONNECT_REDIRECTS: &str = "AH_CMDTRACE_CONNECT_REDIRECTS";

/// Comma-separated host rules: `HOST:PORT=REDIRECT_HOST:REDIRECT_PORT`, where
/// `HOST` is a DNS name (matched case-insensitively, a trailing dot ignored)
/// and the redirect target is a literal socket address. A connect to any
/// address this process's `getaddrinfo(3)` returned for `HOST`, on `PORT`, is
/// redirected (module docs). One malformed rule disables them all, as for
/// [`ENV_CONNECT_REDIRECTS`].
pub const ENV_CONNECT_REDIRECT_HOSTS: &str = "AH_CMDTRACE_CONNECT_REDIRECT_HOSTS";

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

/// One [`ENV_CONNECT_REDIRECT_HOSTS`] rule.
#[derive(Debug, Clone, PartialEq, Eq)]
struct HostRule {
    /// The routed host, lower-case, without a trailing dot.
    host: String,
    /// The destination port the rule redirects.
    port: u16,
    to: SocketAddr,
}

static REDIRECT_RULES: OnceCell<Option<Vec<RedirectRule>>> = OnceCell::new();
static HOST_RULES: OnceCell<Option<Vec<HostRule>>> = OnceCell::new();
static DEBUG_LOG_PATH: OnceCell<Option<String>> = OnceCell::new();
static FAIL_CLOSED: OnceCell<bool> = OnceCell::new();

/// How many distinct (address, host rule) pairs one process records. A
/// provider host has a handful of addresses; the bound only keeps the table
/// fixed-size, so the hooks never allocate or lock for it. An address that
/// no longer fits is not redirected (under fail-closed mode: refused), and
/// the debug log says so (`table-full`).
const RESOLVED_CAPACITY: usize = 1024;

/// The addresses routed hosts resolved to in this process (module docs).
static RESOLVED: ResolvedAddresses<RESOLVED_CAPACITY> = ResolvedAddresses::new();

/// Read the redirect configuration (rules, host rules, fail-closed mode,
/// debug log) now. Called from the shim's constructor, while the process is
/// the image the loader started: a connect or `getaddrinfo` hook that first
/// reads it in a child forked from a multithreaded process would take the
/// standard library's environment lock and the `OnceCell` initialisation
/// lock there, either of which another thread may have held at the fork
/// (`crate::fork_window`).
pub fn latch_config() {
    let _ = rules();
    let _ = host_rules();
    let _ = is_fail_closed();
    let _ = debug_log_path();
}

/// Returns true when the redirect environment is present and parses cleanly.
pub fn is_configured() -> bool {
    rules().is_some_and(|rules| !rules.is_empty())
        || host_rules().is_some_and(|rules| !rules.is_empty())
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

fn host_rules() -> Option<&'static [HostRule]> {
    HOST_RULES
        .get_or_init(|| parse_host_rules(&std::env::var(ENV_CONNECT_REDIRECT_HOSTS).ok()?))
        .as_ref()
        .map(Vec::as_slice)
}

/// Parses [`ENV_CONNECT_REDIRECT_HOSTS`]; `None` when it is empty or any rule
/// is malformed.
fn parse_host_rules(raw: &str) -> Option<Vec<HostRule>> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let mut rules = Vec::new();
    for raw_rule in raw.split(',') {
        let (from, to) = raw_rule.trim().split_once('=')?;
        let (host, port) = split_host_port(from.trim())?;
        let host = normalize_host_name(host.as_bytes())?;
        let port = port.parse::<u16>().ok()?;
        let to = parse_socket_addr(to.trim())?;
        rules.push(HostRule { host, port, to });
    }
    Some(rules)
}

/// A host name as rules hold it: lower-case, one trailing dot (the DNS root)
/// removed. Only the characters of a DNS name or an IP literal are accepted,
/// which also keeps the name safe to write into the JSON debug log.
fn normalize_host_name(raw: &[u8]) -> Option<String> {
    let raw = raw.strip_suffix(b".").unwrap_or(raw);
    if raw.is_empty()
        || !raw
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_' | b':'))
    {
        return None;
    }
    Some(String::from_utf8_lossy(raw).to_ascii_lowercase())
}

/// Whether the name a process asked `getaddrinfo(3)` for is the rule's
/// `host`, compared without allocating (the call runs inside the hook).
fn host_name_matches(rule_host: &str, requested: &[u8]) -> bool {
    let requested = requested.strip_suffix(b".").unwrap_or(requested);
    requested.eq_ignore_ascii_case(rule_host.as_bytes())
}

/// Record the addresses a successful `getaddrinfo(node, …)` returned when
/// `node` is a host a host rule names. Called by the `getaddrinfo` hook
/// after the real call, before the caller sees the result, so the addresses
/// are known before the process can connect to them.
///
/// # Safety
///
/// `node` must be null or a NUL-terminated string, and `result` null or the
/// head of the `addrinfo` list the call returned, not yet freed.
pub unsafe fn record_resolved(node: *const libc::c_char, result: *const libc::addrinfo) {
    if node.is_null() || result.is_null() {
        return;
    }
    let Some(rules) = host_rules() else {
        return;
    };
    let name = unsafe { CStr::from_ptr(node) }.to_bytes();
    for (index, rule) in rules.iter().enumerate() {
        if !host_name_matches(&rule.host, name) {
            continue;
        }
        let mut entry = result;
        while !entry.is_null() {
            let info = unsafe { &*entry };
            if let Some(addr) = unsafe { socket_addr_from_sockaddr(info.ai_addr, info.ai_addrlen) }
            {
                match RESOLVED.insert(addr.ip(), index) {
                    Recorded::New => log_resolve(&rule.host, addr.ip(), "recorded"),
                    Recorded::Known => {}
                    Recorded::Full => log_resolve(&rule.host, addr.ip(), "table-full"),
                }
            }
            entry = info.ai_next;
        }
    }
}

/// The redirect target of a host rule whose host resolved, in this process,
/// to `requested`'s address, and whose port is `requested`'s port.
fn resolved_redirect(requested: SocketAddr) -> Option<SocketAddr> {
    let rules = host_rules()?;
    let index = RESOLVED.find(requested.ip(), |index| {
        rules.get(index).is_some_and(|rule| rule.port == requested.port())
    })?;
    rules.get(index).map(|rule| rule.to)
}

/// What [`ResolvedAddresses::insert`] did.
#[derive(Debug, PartialEq, Eq)]
enum Recorded {
    /// The pair was not known and is now.
    New,
    /// The pair was already recorded.
    Known,
    /// The table is full; the pair is not recorded.
    Full,
}

/// One recorded (address, host rule) pair. The address is kept as an IPv6
/// address (an IPv4 address in its IPv4-mapped form) split into two words.
struct ResolvedSlot {
    /// Set, with release ordering, after the other fields are written.
    ready: AtomicBool,
    rule: AtomicUsize,
    high: AtomicU64,
    low: AtomicU64,
}

impl ResolvedSlot {
    const fn new() -> Self {
        Self {
            ready: AtomicBool::new(false),
            rule: AtomicUsize::new(0),
            high: AtomicU64::new(0),
            low: AtomicU64::new(0),
        }
    }
}

/// An append-only, fixed-size set of (address, host rule index) pairs.
///
/// Lock-free on purpose: it is written from inside the `getaddrinfo` hook
/// (Node resolves on libuv's thread pool) and read from inside the connect
/// hooks, and a lock would deadlock a child forked while another thread held
/// it. A slot is claimed with one `fetch_add` and published by its `ready`
/// flag. Two threads recording the same pair at once may both claim a slot;
/// the duplicate is harmless.
struct ResolvedAddresses<const N: usize> {
    /// Slots claimed so far (may exceed `N` once the table is full).
    claimed: AtomicUsize,
    slots: [ResolvedSlot; N],
}

impl<const N: usize> ResolvedAddresses<N> {
    const fn new() -> Self {
        Self {
            claimed: AtomicUsize::new(0),
            slots: [const { ResolvedSlot::new() }; N],
        }
    }

    /// The address as the table keys it: IPv6, IPv4 in its mapped form, so
    /// that a dual-stack socket's `::ffff:a.b.c.d` matches `a.b.c.d`.
    fn key(ip: IpAddr) -> (u64, u64) {
        let bits = match ip {
            IpAddr::V4(v4) => u128::from(v4.to_ipv6_mapped()),
            IpAddr::V6(v6) => u128::from(v6),
        };
        ((bits >> 64) as u64, bits as u64)
    }

    fn insert(&self, ip: IpAddr, rule: usize) -> Recorded {
        if self.find(ip, |known| known == rule).is_some() {
            return Recorded::Known;
        }
        let (high, low) = Self::key(ip);
        let index = self.claimed.fetch_add(1, Ordering::AcqRel);
        let Some(slot) = self.slots.get(index) else {
            return Recorded::Full;
        };
        slot.rule.store(rule, Ordering::Relaxed);
        slot.high.store(high, Ordering::Relaxed);
        slot.low.store(low, Ordering::Relaxed);
        slot.ready.store(true, Ordering::Release);
        Recorded::New
    }

    /// The first rule recorded for `ip` that `accept` takes.
    fn find(&self, ip: IpAddr, mut accept: impl FnMut(usize) -> bool) -> Option<usize> {
        let (high, low) = Self::key(ip);
        let claimed = self.claimed.load(Ordering::Acquire).min(N);
        self.slots[..claimed]
            .iter()
            .filter(|slot| slot.ready.load(Ordering::Acquire))
            .filter(|slot| {
                slot.high.load(Ordering::Relaxed) == high && slot.low.load(Ordering::Relaxed) == low
            })
            .map(|slot| slot.rule.load(Ordering::Relaxed))
            .find(|rule| accept(*rule))
    }
}

/// The sockaddr a redirect connects to, in the family of the socket the
/// caller made (a socket connects only to an address of its own family, so
/// `requested`'s family is the socket's). An IPv6 socket redirected to an
/// IPv4 listener connects to its IPv4-mapped address, as a dual-stack socket
/// reaches IPv4 peers (RFC 4291 § 2.5.5.2,
/// https://www.rfc-editor.org/rfc/rfc4291#section-2.5.5.2); an IPv4 socket
/// redirected to an IPv4-mapped IPv6 target connects to the IPv4 address. A
/// pair with no such translation is returned unchanged, and that connect
/// fails rather than reaching the requested host.
fn redirect_target(requested: SocketAddr, to: SocketAddr) -> SocketAddr {
    match (requested, to) {
        (SocketAddr::V6(_), SocketAddr::V4(target)) => {
            SocketAddr::new(IpAddr::V6(target.ip().to_ipv6_mapped()), target.port())
        }
        (SocketAddr::V4(_), SocketAddr::V6(target)) => match target.ip().to_ipv4_mapped() {
            Some(v4) => SocketAddr::new(IpAddr::V4(v4), target.port()),
            None => to,
        },
        _ => to,
    }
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
    let literal = rules()
        .and_then(|rules| rules.iter().find(|rule| rule.from == requested))
        .map(|rule| rule.to);
    if let Some(to) = literal.or_else(|| resolved_redirect(requested)) {
        let to = redirect_target(requested, to);
        log_connect(requested, Some(to), "redirect");
        return match sockaddr_from_socket_addr(to) {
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
        if rules().is_some() || host_rules().is_some() {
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

/// Log what a host rule learned (`recorded`) or could not record
/// (`table-full`). Debug logging only, like [`log_connect`].
fn log_resolve(host: &str, address: IpAddr, result: &str) {
    let Some(path) = debug_log_path() else {
        return;
    };
    let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) else {
        return;
    };
    // `host` holds only DNS-name characters (`normalize_host_name`), so it
    // needs no JSON escaping. One write per line, as in `log_connect`.
    let line = format!(
        "{{\"event\":\"resolve\",\"pid\":{},\"host\":\"{}\",\"address\":\"{}\",\"result\":\"{}\"}}\n",
        std::process::id(),
        host,
        address,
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

    fn addr(raw: &str) -> SocketAddr {
        raw.parse().unwrap()
    }

    #[test]
    fn host_rules_parse_and_normalize() {
        let rules = parse_host_rules(
            " Coding.DashScope.aliyuncs.com.:443=127.0.0.1:4000 ,api.example:8443=[::1]:5000",
        )
        .expect("valid rules");
        assert_eq!(
            rules,
            vec![
                HostRule {
                    host: "coding.dashscope.aliyuncs.com".into(),
                    port: 443,
                    to: addr("127.0.0.1:4000"),
                },
                HostRule {
                    host: "api.example".into(),
                    port: 8443,
                    to: addr("[::1]:5000"),
                },
            ]
        );
    }

    #[test]
    fn one_malformed_host_rule_disables_them_all() {
        for raw in [
            "",
            "  ",
            "api.example:443=127.0.0.1:4000,",
            "api.example=127.0.0.1:4000",
            "api.example:443",
            "api.example:x=127.0.0.1:4000",
            "api.example:443=not-an-ip:4000",
            "api\"x.example:443=127.0.0.1:4000",
            ":443=127.0.0.1:4000",
            ".:443=127.0.0.1:4000",
        ] {
            assert_eq!(parse_host_rules(raw), None, "{raw:?}");
        }
    }

    #[test]
    fn host_names_match_case_insensitively_with_or_without_the_root_dot() {
        assert!(host_name_matches("api.example", b"api.example"));
        assert!(host_name_matches("api.example", b"API.Example."));
        assert!(!host_name_matches("api.example", b"api.example.com"));
        assert!(!host_name_matches("api.example", b"xapi.example"));
        assert!(!host_name_matches("api.example", b"api.example.."));
    }

    #[test]
    fn resolved_addresses_cover_both_families_per_rule() {
        let table = ResolvedAddresses::<8>::new();
        let v4: IpAddr = "213.226.0.181".parse().unwrap();
        let v6: IpAddr = "2001:db8::181".parse().unwrap();
        assert_eq!(table.insert(v4, 0), Recorded::New);
        assert_eq!(table.insert(v6, 0), Recorded::New);
        assert_eq!(table.insert(v4, 0), Recorded::Known);
        assert_eq!(
            table.insert(v4, 1),
            Recorded::New,
            "another rule, same address"
        );

        assert_eq!(table.find(v4, |rule| rule == 0), Some(0));
        assert_eq!(table.find(v4, |rule| rule == 1), Some(1));
        assert_eq!(table.find(v6, |_| true), Some(0));
        // A dual-stack socket's mapped form of a recorded IPv4 address.
        let mapped: IpAddr = "::ffff:213.226.0.181".parse().unwrap();
        assert_eq!(table.find(mapped, |rule| rule == 0), Some(0));
        let other: IpAddr = "213.226.0.180".parse().unwrap();
        assert_eq!(table.find(other, |_| true), None);
    }

    #[test]
    fn a_full_table_records_nothing_more() {
        let table = ResolvedAddresses::<2>::new();
        let a: IpAddr = "192.0.2.1".parse().unwrap();
        let b: IpAddr = "192.0.2.2".parse().unwrap();
        let c: IpAddr = "192.0.2.3".parse().unwrap();
        assert_eq!(table.insert(a, 0), Recorded::New);
        assert_eq!(table.insert(b, 0), Recorded::New);
        assert_eq!(table.insert(c, 0), Recorded::Full);
        assert_eq!(table.insert(c, 0), Recorded::Full);
        assert_eq!(table.find(c, |_| true), None);
        assert_eq!(table.find(a, |_| true), Some(0));
        assert_eq!(table.insert(b, 0), Recorded::Known);
    }

    #[test]
    fn the_table_is_shared_by_threads() {
        let table = std::sync::Arc::new(ResolvedAddresses::<64>::new());
        let writers: Vec<_> = (0..4u8)
            .map(|thread| {
                let table = table.clone();
                std::thread::spawn(move || {
                    for host in 0..8u8 {
                        let ip = IpAddr::V4(Ipv4Addr::new(192, 0, 2, thread * 8 + host));
                        assert_ne!(table.insert(ip, usize::from(thread)), Recorded::Full);
                    }
                })
            })
            .collect();
        for writer in writers {
            writer.join().unwrap();
        }
        for thread in 0..4u8 {
            for host in 0..8u8 {
                let ip = IpAddr::V4(Ipv4Addr::new(192, 0, 2, thread * 8 + host));
                assert_eq!(table.find(ip, |_| true), Some(usize::from(thread)));
            }
        }
    }

    #[test]
    fn a_redirect_keeps_the_family_of_the_socket() {
        let v4_target = addr("127.0.0.1:4000");
        assert_eq!(redirect_target(addr("192.0.2.1:443"), v4_target), v4_target);
        assert_eq!(
            redirect_target(addr("[2001:db8::1]:443"), v4_target),
            addr("[::ffff:127.0.0.1]:4000")
        );
        let v6_target = addr("[::1]:4000");
        assert_eq!(
            redirect_target(addr("[2001:db8::1]:443"), v6_target),
            v6_target
        );
        assert_eq!(
            redirect_target(addr("192.0.2.1:443"), addr("[::ffff:127.0.0.1]:4000")),
            v4_target
        );
        // No IPv4 form: unchanged, so the connect fails instead of leaving.
        assert_eq!(redirect_target(addr("192.0.2.1:443"), v6_target), v6_target);
    }
}
