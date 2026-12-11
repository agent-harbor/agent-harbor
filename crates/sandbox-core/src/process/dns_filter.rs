// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! DNS-informed dynamic egress allowlist (EX8b) — the in-netns filtering
//! resolver.
//!
//! This is the `toFQDN` / Cilium / Alibaba-OpenSandbox `dns+nft` pattern,
//! running **entirely inside the sandbox network namespace** so the
//! slirp4netns guest→host-loopback restriction that blocked the EX8 SNI broker
//! does not apply. A small forwarding DNS resolver:
//!
//! 1. binds a netns-local address (`127.0.0.1:53`) that the guest's
//!    `/etc/resolv.conf` points at;
//! 2. on every query, parses the QNAME and checks it against the third-party
//!    Extra's declared MCP-host allowlist (exact + `*.suffix` wildcard);
//! 3. **allowed** → forwards the query upstream (to slirp's `10.0.2.3` in
//!    production, or a test-controlled stub), and for every A/AAAA answer adds
//!    the resolved IP to the nftables **dynamic timeout set** the deny-by-default
//!    `output` chain admits (`@allowed_egress` / `@allowed_egress6`), with a
//!    timeout of `max(DNS TTL, min-TTL floor)`; then returns the answer;
//! 4. **denied** → returns `NXDOMAIN` so the guest cannot resolve (and, even if
//!    it hard-codes an IP, the deny-by-default `output` chain drops it).
//!
//! Because every re-resolution refreshes the set with the *current* IPs (with a
//! fresh timeout), **CDN IP rotation is tracked automatically** — the exact
//! brittleness the static-IP EX8 mechanism had.
//!
//! Honest residual (documented in `specs/Extras.md`): DNS-based filtering
//! authorizes *IPs* keyed on the *name the guest asked for*; it does not verify
//! the TLS SNI actually sent, so a shared-CDN edge IP or a domain-fronting guest
//! could still reach an unintended origin behind an allowed IP. The transparent
//! SNI-inspecting proxy is the ultimate hardening tier (Sandbox-Profiles
//! brokered egress).

use std::collections::HashSet;
use std::io::BufRead;
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::os::unix::io::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::process::CommandExt;
use std::process::Command as StdCommand;
use std::sync::{Arc, RwLock};
use std::time::Duration;

/// nftables object names shared between the ruleset builder and the resolver's
/// dynamic-set population path.
pub const NFT_TABLE: &str = "ah_egress";
/// IPv4 dynamic timeout set the `output` chain admits (`@allowed_egress`).
pub const NFT_SET_V4: &str = "allowed_egress";
/// IPv6 dynamic timeout set the `output` chain admits (`@allowed_egress6`).
pub const NFT_SET_V6: &str = "allowed_egress6";
/// The firewall mark stamped on the resolver's *upstream* DNS sockets so the
/// deny-by-default `output` chain can admit **only** the resolver (not the
/// guest) to the upstream resolver address. Robust regardless of UID mapping
/// (a guest that stays namespace-root under single-UID mapping still cannot
/// forge this mark without `CAP_NET_ADMIN`, which the sandbox drops before
/// exec).
pub const RESOLVER_FW_MARK: u32 = 0x1;

/// DNS record type A (IPv4 address).
const QTYPE_A: u16 = 1;
/// DNS record type AAAA (IPv6 address).
const QTYPE_AAAA: u16 = 28;

/// Runtime configuration for the in-netns filtering resolver.
#[derive(Debug, Clone)]
pub struct ResolverConfig {
    /// Address the resolver listens on for guest queries (the guest's
    /// `resolv.conf` nameserver). Always a netns-local loopback address.
    pub bind_addr: SocketAddr,
    /// Upstream resolver the *allowed* queries are forwarded to (slirp's
    /// `10.0.2.3:53` in production, a stub in tests).
    pub upstream: SocketAddr,
    /// The declared MCP-host allowlist (exact hosts and `*.suffix` wildcards).
    pub allow_hosts: Vec<String>,
    /// The minimum element timeout floor (seconds): every admitted IP lives in
    /// the nftables set for at least this long, to avoid a gap between a short
    /// upstream TTL expiring and the next re-resolution.
    pub min_ttl_secs: u32,
    /// **EG0 — the egress-broker grant control channel.** An optional raw file
    /// descriptor for one end of a pre-connected Unix socket (a `socketpair`)
    /// that the *trusted* launcher/broker holds the other end of. When present,
    /// the resolver spawns a control thread that reads newline-delimited
    /// [`ResolverControlMessage`]s from this fd and applies them to a *mutable*
    /// allowlist (`AddHost` → [`AllowlistMatcher::add`]).
    ///
    /// **Authentication is by capability, not by port or path**: the control
    /// channel is an inherited fd created before the guest `exec`, so the guest
    /// (which `exec`s with only stdin/stdout/stderr and never inherits this fd)
    /// cannot reach it and therefore cannot self-grant egress. Only the
    /// broker/supervisor holding the peer fd may send `AddHost`. `None` ⇒ the
    /// allowlist is fixed for the session (the EX8b static behavior).
    pub control_fd: Option<RawFd>,
}

// The resolver control-channel wire format lives in the cross-platform
// `sandbox-proto` crate (the single source of truth), so the egress broker and
// its consumers build on every platform while this Linux-only resolver decodes
// the same lines. Re-exported here to preserve the
// `sandbox_core::process::dns_filter::ResolverControlMessage` path.
pub use sandbox_proto::ResolverControlMessage;

/// Serve the resolver's runtime control channel: read newline-delimited
/// [`ResolverControlMessage`]s from `control_fd` and apply each to `matcher`.
///
/// Runs on its own thread for the resolver's lifetime. The fd is taken over as a
/// [`UnixStream`](std::os::unix::net::UnixStream); on EOF or a read error the
/// loop ends (the allowlist keeps whatever grants it accumulated — add-only, so
/// a dropped control channel can never *narrow* egress). Applying a grant is a
/// write-lock on the shared matcher, held only briefly.
fn run_control_channel(control_fd: RawFd, matcher: Arc<RwLock<AllowlistMatcher>>) {
    // SAFETY: `control_fd` is one end of a socketpair created by the trusted
    // launcher and handed to this resolver exclusively; we take sole ownership
    // here and never dup/close it elsewhere.
    let stream = unsafe { std::os::unix::net::UnixStream::from_raw_fd(control_fd) };
    let reader = std::io::BufReader::new(stream);
    for line in reader.lines() {
        let Ok(line) = line else {
            break;
        };
        match ResolverControlMessage::decode(&line) {
            Some(ResolverControlMessage::AddHost { host }) => {
                if let Ok(mut m) = matcher.write() {
                    m.add(&host);
                }
                tracing::info!(
                    target: "ah::sandbox::dns",
                    host = %host,
                    "EG0: egress broker granted a domain — admitted to the running allowlist"
                );
            }
            None => {
                tracing::warn!(
                    target: "ah::sandbox::dns",
                    line = %line,
                    "EG0: ignoring unrecognized resolver control line"
                );
            }
        }
    }
    tracing::debug!(
        target: "ah::sandbox::dns",
        "EG0: resolver control channel closed"
    );
}

/// Case-insensitive hostname allowlist supporting exact matches and `*.suffix`
/// wildcards (Cilium `matchPattern`-style).
#[derive(Debug, Clone)]
pub struct AllowlistMatcher {
    exact: HashSet<String>,
    /// Suffixes (each begins with a `.`) admitted for any non-empty sub-label,
    /// e.g. `*.example.com` → `.example.com` matches `a.example.com` and
    /// `a.b.example.com`.
    suffixes: Vec<String>,
    /// `*` in the allowlist admits every hostname (present only when explicitly
    /// declared; the launch path never emits it).
    allow_all: bool,
}

impl AllowlistMatcher {
    /// Build a matcher from declared hosts. Each host is lowercased and its
    /// trailing dot stripped; a `*.` prefix becomes a suffix rule; a bare `*`
    /// admits everything.
    pub fn new(hosts: &[String]) -> Self {
        let mut exact = HashSet::new();
        let mut suffixes = Vec::new();
        let mut allow_all = false;
        for raw in hosts {
            let host = normalize_name(raw);
            if host.is_empty() {
                continue;
            }
            if host == "*" {
                allow_all = true;
            } else if let Some(rest) = host.strip_prefix("*.") {
                // Store as ".rest" so a match requires at least one sub-label.
                suffixes.push(format!(".{rest}"));
            } else {
                exact.insert(host);
            }
        }
        Self {
            exact,
            suffixes,
            allow_all,
        }
    }

    /// Admit an additional host at runtime (the EG0 egress-broker grant path).
    ///
    /// This is the mutation the resolver's control channel applies when the
    /// domain broker approves an `AddHost` grant: it **widens** the allowlist
    /// (add-only — it never removes an entry, so a grant can only open egress,
    /// never silently close it). A `*.suffix` host becomes a suffix rule, a bare
    /// `*` flips `allow_all`, anything else is an exact host. An empty/whitespace
    /// host is ignored.
    pub fn add(&mut self, host: &str) {
        let host = normalize_name(host);
        if host.is_empty() {
            return;
        }
        if host == "*" {
            self.allow_all = true;
        } else if let Some(rest) = host.strip_prefix("*.") {
            let suffix = format!(".{rest}");
            if !self.suffixes.contains(&suffix) {
                self.suffixes.push(suffix);
            }
        } else {
            self.exact.insert(host);
        }
    }

    /// Whether `name` (a QNAME, any case, optional trailing dot) is admitted.
    pub fn is_allowed(&self, name: &str) -> bool {
        if self.allow_all {
            return true;
        }
        let name = normalize_name(name);
        if name.is_empty() {
            return false;
        }
        if self.exact.contains(&name) {
            return true;
        }
        self.suffixes
            .iter()
            .any(|suffix| name.len() > suffix.len() && name.ends_with(suffix.as_str()))
    }
}

/// Lowercase and strip a single trailing dot from a DNS name for comparison.
fn normalize_name(name: &str) -> String {
    let trimmed = name.trim().trim_end_matches('.');
    trimmed.to_ascii_lowercase()
}

// --------------------------------------------------------------------------
// DNS wire-format parsing (RFC 1035) — minimal, compression-aware.
// --------------------------------------------------------------------------

fn read_u16(buf: &[u8], pos: usize) -> Option<u16> {
    Some(u16::from_be_bytes([*buf.get(pos)?, *buf.get(pos + 1)?]))
}

fn read_u32(buf: &[u8], pos: usize) -> Option<u32> {
    Some(u32::from_be_bytes([
        *buf.get(pos)?,
        *buf.get(pos + 1)?,
        *buf.get(pos + 2)?,
        *buf.get(pos + 3)?,
    ]))
}

/// Advance past a wire-format name starting at `pos`, returning the offset of
/// the first byte *after* the name. Compression pointers (top two bits set)
/// terminate the name in two bytes without being followed — sufficient for
/// skipping. Returns `None` on a malformed/truncated name.
fn skip_name(buf: &[u8], mut pos: usize) -> Option<usize> {
    loop {
        let len = *buf.get(pos)?;
        if len == 0 {
            return Some(pos + 1);
        }
        if len & 0xc0 == 0xc0 {
            // Compression pointer: two bytes, terminates the name.
            buf.get(pos + 1)?;
            return Some(pos + 2);
        }
        if len & 0xc0 != 0 {
            // Reserved label type — malformed.
            return None;
        }
        pos += 1 + len as usize;
    }
}

/// Read an uncompressed label sequence (a QNAME) starting at `pos`, returning
/// the dotted name and the offset after it. Questions never use compression, so
/// a pointer here is treated as malformed.
fn read_qname(buf: &[u8], mut pos: usize) -> Option<(String, usize)> {
    let mut labels: Vec<String> = Vec::new();
    loop {
        let len = *buf.get(pos)?;
        if len == 0 {
            let name = labels.join(".");
            return Some((name, pos + 1));
        }
        if len & 0xc0 != 0 {
            return None;
        }
        let start = pos + 1;
        let end = start + len as usize;
        let label = buf.get(start..end)?;
        labels.push(String::from_utf8_lossy(label).into_owned());
        pos = end;
    }
}

/// The parsed first question of a DNS message: the QNAME, its QTYPE, and the
/// offset at which the question section ends (past QTYPE+QCLASS).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedQuestion {
    pub name: String,
    pub qtype: u16,
    /// Offset just past the (single) parsed question's QTYPE+QCLASS.
    pub end: usize,
}

/// Parse the header + first question of a query. Returns `None` if the message
/// is truncated, has no question, or the QNAME is malformed.
pub fn parse_first_question(msg: &[u8]) -> Option<ParsedQuestion> {
    if msg.len() < 12 {
        return None;
    }
    let qdcount = read_u16(msg, 4)?;
    if qdcount == 0 {
        return None;
    }
    let (name, after_name) = read_qname(msg, 12)?;
    let qtype = read_u16(msg, after_name)?;
    // QCLASS occupies after_name+2..after_name+4.
    read_u16(msg, after_name + 2)?;
    Some(ParsedQuestion {
        name,
        qtype,
        end: after_name + 4,
    })
}

/// Extract every A/AAAA answer as `(IP, TTL seconds)` from a DNS response,
/// walking the answer section with compression-aware name skipping. Malformed
/// tails stop the walk (best-effort — whatever was parsed is returned).
pub fn extract_answer_ips(msg: &[u8]) -> Vec<(IpAddr, u32)> {
    let mut out = Vec::new();
    let Some(qdcount) = read_u16(msg, 4) else {
        return out;
    };
    let Some(ancount) = read_u16(msg, 6) else {
        return out;
    };
    // Skip the question section.
    let mut pos = 12usize;
    for _ in 0..qdcount {
        match skip_name(msg, pos) {
            Some(after) => pos = after + 4, // + QTYPE(2) + QCLASS(2)
            None => return out,
        }
    }
    // Walk the answer resource records.
    for _ in 0..ancount {
        let Some(after_name) = skip_name(msg, pos) else {
            return out;
        };
        let Some(rtype) = read_u16(msg, after_name) else {
            return out;
        };
        let Some(ttl) = read_u32(msg, after_name + 4) else {
            return out;
        };
        let Some(rdlen) = read_u16(msg, after_name + 8) else {
            return out;
        };
        let rdata_start = after_name + 10;
        let rdata_end = rdata_start + rdlen as usize;
        if msg.len() < rdata_end {
            return out;
        }
        match rtype {
            QTYPE_A if rdlen == 4 => {
                let b = &msg[rdata_start..rdata_end];
                out.push((IpAddr::from([b[0], b[1], b[2], b[3]]), ttl));
            }
            QTYPE_AAAA if rdlen == 16 => {
                let mut b = [0u8; 16];
                b.copy_from_slice(&msg[rdata_start..rdata_end]);
                out.push((IpAddr::from(b), ttl));
            }
            _ => {}
        }
        pos = rdata_end;
    }
    out
}

/// Build an `NXDOMAIN` response echoing the query's header id and question
/// section, with `QR=1`, `RA=1`, `RCODE=3` and zero answer/authority/additional
/// records. Returns `None` if the question cannot be parsed.
pub fn build_nxdomain(query: &[u8]) -> Option<Vec<u8>> {
    let q = parse_first_question(query)?;
    // Header (12) + the single question we parsed.
    let mut resp = query.get(0..q.end)?.to_vec();
    // Flags byte 2: set QR (0x80), preserve Opcode + RD; clear AA/TC.
    let opcode_rd = query[2] & 0b0111_1001; // Opcode(4) + RD(1) bits.
    resp[2] = 0x80 | opcode_rd;
    // Flags byte 3: RA (0x80) + RCODE=3 (NXDOMAIN).
    resp[3] = 0x80 | 0x03;
    // QDCOUNT stays 1; zero the remaining counts.
    resp[6] = 0;
    resp[7] = 0;
    resp[8] = 0;
    resp[9] = 0;
    resp[10] = 0;
    resp[11] = 0;
    Some(resp)
}

// --------------------------------------------------------------------------
// The forwarding resolver process (runs inside the sandbox netns).
// --------------------------------------------------------------------------

/// Stamp `RESOLVER_FW_MARK` on a socket so the deny-by-default `output` chain
/// admits it to the upstream resolver. Requires `CAP_NET_ADMIN` (held by the
/// resolver, which forks off the still-privileged namespace root before the
/// guest's capability drop).
fn set_fw_mark(fd: RawFd) -> std::io::Result<()> {
    let mark: u32 = RESOLVER_FW_MARK;
    let ret = unsafe {
        nix::libc::setsockopt(
            fd,
            nix::libc::SOL_SOCKET,
            nix::libc::SO_MARK,
            &mark as *const u32 as *const nix::libc::c_void,
            std::mem::size_of::<u32>() as nix::libc::socklen_t,
        )
    };
    if ret != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Whether `reply` genuinely answers `query`: it must echo the query's
/// transaction id AND ask the same first question (name + qtype). This rejects
/// off-path/forged answers that carry an attacker-chosen A record but do not
/// correspond to the outstanding query.
fn reply_matches_query(query: &[u8], reply: &[u8]) -> bool {
    // Transaction id (header bytes 0..2) must match.
    match (read_u16(query, 0), read_u16(reply, 0)) {
        (Some(qid), Some(rid)) if qid == rid => {}
        _ => return false,
    }
    // The (first) question name and type must match.
    match (parse_first_question(query), parse_first_question(reply)) {
        (Some(qq), Some(rq)) => {
            normalize_name(&qq.name) == normalize_name(&rq.name) && qq.qtype == rq.qtype
        }
        _ => false,
    }
}

/// Whether a received datagram is a trusted upstream reply to `query`. Requires
/// the responder to be the upstream resolver AND the reply to echo the query's
/// transaction id + question. This is the belt-and-suspenders half of the
/// loopback-spray defence: even if a datagram reached the socket from an
/// unexpected source, it is discarded unless it provably answers the query.
fn reply_is_trusted(upstream: SocketAddr, from: SocketAddr, query: &[u8], reply: &[u8]) -> bool {
    from == upstream && reply_matches_query(query, reply)
}

/// Send `query` on an already-prepared (marked, timed-out) UDP socket and return
/// the first *trusted* upstream reply. The socket is first `connect`ed to the
/// upstream so the kernel drops any datagram whose source is not the upstream
/// resolver — closing the loopback-spray injection where a guest sprays a
/// crafted answer at the resolver's ephemeral port (permitted by the
/// `oifname "lo" accept` rule). The guest cannot forge `source == upstream`
/// because `CAP_NET_RAW` is dropped in the sandbox. The reply is additionally
/// validated (source + transaction id + question name); a spoofed/mismatched
/// reply is rejected as an error so the caller does NOT populate the allow set.
fn query_upstream_socket(
    sock: &UdpSocket,
    upstream: SocketAddr,
    query: &[u8],
) -> std::io::Result<Vec<u8>> {
    // Connect so the kernel filters incoming datagrams to the upstream only.
    sock.connect(upstream)?;
    sock.send(query)?;
    let mut buf = vec![0u8; 4096];
    let (n, from) = sock.recv_from(&mut buf)?;
    let reply = &buf[..n];
    if !reply_is_trusted(upstream, from, query, reply) {
        tracing::warn!(
            target: "ah::sandbox::dns",
            from = %from,
            upstream = %upstream,
            "EX8b: rejected untrusted DNS reply (source/txn-id/qname mismatch)"
        );
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "untrusted DNS reply (source/transaction-id/question-name mismatch)",
        ));
    }
    buf.truncate(n);
    Ok(buf)
}

/// Forward a raw query to the upstream resolver over a freshly-marked UDP
/// socket and return the raw response bytes. The socket is connected to the
/// upstream and the reply is validated (source + txn id + qname), so a guest
/// cannot inject an arbitrary IP into the allow set by spraying a forged answer.
fn forward_upstream(upstream: SocketAddr, query: &[u8]) -> std::io::Result<Vec<u8>> {
    let bind_any: SocketAddr = if upstream.is_ipv6() {
        "[::]:0".parse().expect("valid v6 wildcard")
    } else {
        "0.0.0.0:0".parse().expect("valid v4 wildcard")
    };
    let sock = UdpSocket::bind(bind_any)?;
    // Keep the SO_MARK stamp so the reply routes correctly and the deny-by-
    // default `output` chain admits ONLY the resolver to the upstream.
    set_fw_mark(sock.as_raw_fd())?;
    sock.set_read_timeout(Some(Duration::from_secs(2)))?;
    query_upstream_socket(&sock, upstream, query)
}

/// Add the resolved IPs to the nftables dynamic timeout sets so the guest's
/// subsequent connection to them is admitted. Each IP's element timeout is
/// `max(record TTL, min_ttl)`. Best-effort: an `nft` failure is logged but does
/// not fail the query (the connection would then simply be dropped —
/// fail-closed).
fn populate_nft_sets(ips: &[(IpAddr, u32)], min_ttl: u32) {
    let mut v4: Vec<String> = Vec::new();
    let mut v6: Vec<String> = Vec::new();
    for (ip, ttl) in ips {
        let timeout = (*ttl).max(min_ttl).max(1);
        match ip {
            IpAddr::V4(a) => v4.push(format!("{a} timeout {timeout}s")),
            IpAddr::V6(a) => v6.push(format!("{a} timeout {timeout}s")),
        }
    }
    if !v4.is_empty() {
        add_elements(NFT_SET_V4, &v4);
    }
    if !v6.is_empty() {
        add_elements(NFT_SET_V6, &v6);
    }
}

/// `nft add element inet <table> <set> { <elem>, ... }`.
fn add_elements(set: &str, elems: &[String]) {
    let spec = format!("{{ {} }}", elems.join(", "));
    let mut nft_cmd = StdCommand::new("nft");
    nft_cmd.args(["add", "element", "inet", NFT_TABLE, set, &spec]);
    // EG4: the filtering resolver is forked from the sandbox grandchild and runs
    // under the production non-root `uid_map`, so an execve of `nft` here would
    // lose CAP_NET_ADMIN and the dynamic-set update would fail. Raise the cap into
    // the ambient set of the forked `nft` child (only) so `add element` succeeds —
    // this is the grant path that opens egress for an approved/allowed host.
    unsafe {
        nft_cmd.pre_exec(super::raise_net_admin_ambient);
    }
    let status = nft_cmd.status();
    match status {
        Ok(s) if s.success() => {}
        Ok(s) => tracing::warn!(
            target: "ah::sandbox::dns",
            set = set,
            spec = %spec,
            status = ?s.code(),
            "EX8b: nft add element rejected the dynamic egress update"
        ),
        Err(e) => tracing::warn!(
            target: "ah::sandbox::dns",
            set = set,
            error = %e,
            "EX8b: failed to run nft to populate the dynamic egress set"
        ),
    }
}

/// Run the in-netns filtering resolver.
///
/// Binds `cfg.bind_addr`; on success signals readiness by writing a single byte
/// to `ready_fd` (so the caller can proceed to exec the guest only once the
/// resolver is listening); then loops **forever** serving queries. Returns
/// `Err` only when the initial bind fails (before the readiness signal), so the
/// caller can fail the session closed.
pub fn run_filtering_resolver(cfg: &ResolverConfig, ready_fd: RawFd) -> std::io::Result<()> {
    // The allowlist is shared behind an `RwLock` so the EG0 control channel can
    // widen it at runtime (grant application) while the DNS loop reads it.
    let matcher = Arc::new(RwLock::new(AllowlistMatcher::new(&cfg.allow_hosts)));
    let sock = UdpSocket::bind(cfg.bind_addr)?;

    // Spawn the runtime control channel (EG0) if the trusted launcher wired one:
    // a background thread applies `AddHost` grants from the egress broker.
    if let Some(control_fd) = cfg.control_fd {
        let matcher = Arc::clone(&matcher);
        std::thread::spawn(move || run_control_channel(control_fd, matcher));
    }

    // Signal readiness: the resolver is now listening.
    let _ = nix::unistd::write(ready_fd, b"R");
    let _ = nix::unistd::close(ready_fd);

    tracing::info!(
        target: "ah::sandbox::dns",
        bind = %cfg.bind_addr,
        upstream = %cfg.upstream,
        hosts = ?cfg.allow_hosts,
        "EX8b: in-netns filtering DNS resolver listening"
    );

    let mut buf = vec![0u8; 4096];
    loop {
        let (n, client) = match sock.recv_from(&mut buf) {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!(target: "ah::sandbox::dns", error = %e, "recv_from failed");
                continue;
            }
        };
        let query = &buf[..n];
        let Some(question) = parse_first_question(query) else {
            continue;
        };

        // Read the (possibly runtime-widened) allowlist under the shared lock.
        let allowed = matcher.read().map(|m| m.is_allowed(&question.name)).unwrap_or(false);
        if !allowed {
            // Denied: the guest cannot resolve this name.
            if let Some(resp) = build_nxdomain(query) {
                let _ = sock.send_to(&resp, client);
            }
            tracing::debug!(
                target: "ah::sandbox::dns",
                qname = %question.name,
                "EX8b: denied DNS query (NXDOMAIN)"
            );
            continue;
        }

        // Allowed: forward upstream, admit answers, then relay to the guest.
        let response = match forward_upstream(cfg.upstream, query) {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!(
                    target: "ah::sandbox::dns",
                    qname = %question.name,
                    error = %e,
                    "EX8b: upstream forward failed"
                );
                continue;
            }
        };

        // Admit resolved IPs to the dynamic set BEFORE relaying the answer, so
        // the guest never races a connect ahead of the firewall update.
        if question.qtype == QTYPE_A || question.qtype == QTYPE_AAAA {
            let ips = extract_answer_ips(&response);
            if !ips.is_empty() {
                populate_nft_sets(&ips, cfg.min_ttl_secs);
                tracing::debug!(
                    target: "ah::sandbox::dns",
                    qname = %question.name,
                    ips = ?ips,
                    "EX8b: admitted resolved IP(s) to the dynamic egress set"
                );
            }
        }

        let _ = sock.send_to(&response, client);
    }
}

/// Build the deny-by-default nftables ruleset for the DNS-informed dynamic
/// allowlist (EX8b). The `output` chain drops by default and accepts only:
/// loopback (guest↔resolver), the resolver's **marked** upstream DNS, and
/// destinations present in the dynamic timeout sets the resolver populates.
///
/// Pure/string-only so it can be unit-tested without a namespace.
pub fn build_dynamic_egress_nft_ruleset(
    upstream: SocketAddr,
    mark: u32,
    allow: &[super::EgressNetwork],
) -> String {
    let up_ip = upstream.ip();
    let up_port = upstream.port();
    let (daddr_kw, ip_str) = match up_ip {
        IpAddr::V4(a) => ("ip daddr", a.to_string()),
        IpAddr::V6(a) => ("ip6 daddr", a.to_string()),
    };
    let mut r = String::new();
    r.push_str(&format!("table inet {NFT_TABLE} {{\n"));
    r.push_str(&format!(
        "  set {NFT_SET_V4} {{ type ipv4_addr; flags timeout; size 65535; }}\n"
    ));
    r.push_str(&format!(
        "  set {NFT_SET_V6} {{ type ipv6_addr; flags timeout; size 65535; }}\n"
    ));
    r.push_str("  chain output {\n");
    r.push_str("    type filter hook output priority 0; policy drop;\n");
    // Loopback carries guest↔resolver DNS and any local IPC.
    r.push_str("    oifname \"lo\" accept\n");
    // Only the resolver's marked sockets may reach the upstream resolver — the
    // guest cannot bypass the filter by querying the upstream directly.
    r.push_str(&format!(
        "    meta mark 0x{mark:x} {daddr_kw} {ip_str} udp dport {up_port} accept\n"
    ));
    r.push_str(&format!(
        "    meta mark 0x{mark:x} {daddr_kw} {ip_str} tcp dport {up_port} accept\n"
    ));
    // IP-literal base URLs and allowlisted address ranges never issue a DNS
    // query, so they cannot populate the dynamic sets. Admit those immutable
    // launch-time destinations directly; this also preserves them when
    // hostname rules or a runtime broker activate the dynamic resolver in the
    // same session.
    for network in allow {
        r.push_str(&format!("    {} accept\n", network.nft_match()));
    }
    // The dynamic, timeout-flagged sets the resolver populates on allowed
    // resolutions (CDN rotation is tracked because every re-resolution refreshes
    // these with the current IPs and a fresh timeout).
    r.push_str(&format!("    ip daddr @{NFT_SET_V4} accept\n"));
    r.push_str(&format!("    ip6 daddr @{NFT_SET_V6} accept\n"));
    r.push_str("  }\n");
    r.push_str("}\n");
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr};

    #[test]
    fn matcher_exact_and_wildcard() {
        let m = AllowlistMatcher::new(&[
            "api.example.com".to_string(),
            "*.cdn.example.net".to_string(),
        ]);
        assert!(m.is_allowed("api.example.com"));
        assert!(m.is_allowed("API.example.com.")); // case + trailing dot
        assert!(!m.is_allowed("evil.com"));
        assert!(!m.is_allowed("example.com"));
        // Wildcard admits sub-labels (single and multi) but not the bare apex.
        assert!(m.is_allowed("a.cdn.example.net"));
        assert!(m.is_allowed("a.b.cdn.example.net"));
        assert!(!m.is_allowed("cdn.example.net"));
        // A near-miss suffix that is not label-aligned must not match.
        assert!(!m.is_allowed("xcdn.example.net"));
    }

    #[test]
    fn matcher_star_admits_all() {
        let m = AllowlistMatcher::new(&["*".to_string()]);
        assert!(m.is_allowed("anything.example.org"));
    }

    // EG0: the runtime grant path widens (never narrows) the allowlist.
    #[test]
    fn matcher_add_admits_new_host_at_runtime() {
        let mut m = AllowlistMatcher::new(&["api.example.com".to_string()]);
        assert!(!m.is_allowed("granted.test"));
        // Grant an exact host.
        m.add("granted.test");
        assert!(m.is_allowed("granted.test"));
        // The original entry is preserved (add-only).
        assert!(m.is_allowed("api.example.com"));
        // Grant a wildcard suffix.
        m.add("*.cdn.granted.test");
        assert!(m.is_allowed("a.cdn.granted.test"));
        assert!(!m.is_allowed("cdn.granted.test"));
        // Case + trailing dot are normalized on add.
        m.add("Other.TEST.");
        assert!(m.is_allowed("other.test"));
        // Empty/whitespace grants are ignored.
        m.add("   ");
        assert!(!m.is_allowed(""));
    }

    // EG0: the resolver control-line protocol round-trips and fails closed on
    // unrecognized/empty lines.
    #[test]
    fn resolver_control_message_roundtrip() {
        let msg = ResolverControlMessage::AddHost {
            host: "granted.test".to_string(),
        };
        assert_eq!(msg.encode(), "add-host granted.test\n");
        // Decode tolerates the trailing newline being stripped by a line reader.
        assert_eq!(
            ResolverControlMessage::decode("add-host granted.test"),
            Some(msg)
        );
        // Surrounding whitespace is trimmed.
        assert_eq!(
            ResolverControlMessage::decode("  add-host  spaced.test  "),
            Some(ResolverControlMessage::AddHost {
                host: "spaced.test".to_string()
            })
        );
        // Unknown verbs and empty lines decode to None (ignored, fail-closed).
        assert_eq!(ResolverControlMessage::decode(""), None);
        assert_eq!(ResolverControlMessage::decode("remove-host x"), None);
        assert_eq!(ResolverControlMessage::decode("add-host "), None);
    }

    // EG0: end-to-end over a real socketpair — a control `AddHost` written to the
    // trusted end flips a previously-denied host to allowed on the resolver's
    // shared matcher (the exact grant-application the egress broker performs).
    #[test]
    fn control_channel_grant_widens_shared_matcher() {
        use std::io::Write;
        use std::os::unix::io::IntoRawFd;

        let (broker_end, resolver_end) =
            std::os::unix::net::UnixStream::pair().expect("socketpair");
        let matcher = Arc::new(RwLock::new(AllowlistMatcher::new(&[
            "fixed.test".to_string()
        ])));
        assert!(!matcher.read().unwrap().is_allowed("granted.test"));

        let control_fd = resolver_end.into_raw_fd();
        let matcher_bg = Arc::clone(&matcher);
        let handle = std::thread::spawn(move || run_control_channel(control_fd, matcher_bg));

        // The broker grants the domain.
        let mut broker_end = broker_end;
        broker_end
            .write_all(
                ResolverControlMessage::AddHost {
                    host: "granted.test".to_string(),
                }
                .encode()
                .as_bytes(),
            )
            .expect("send grant");
        broker_end.flush().ok();

        // Wait for the control thread to apply the grant.
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while std::time::Instant::now() < deadline {
            if matcher.read().unwrap().is_allowed("granted.test") {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            matcher.read().unwrap().is_allowed("granted.test"),
            "control AddHost must widen the shared matcher"
        );
        assert!(
            matcher.read().unwrap().is_allowed("fixed.test"),
            "the original allowlist entry must be preserved"
        );

        // Closing the broker end ends the control thread cleanly (add-only, so no
        // narrowing on close).
        drop(broker_end);
        handle.join().expect("control thread joins on channel close");
        assert!(matcher.read().unwrap().is_allowed("granted.test"));
    }

    /// Encode a QNAME as wire-format labels.
    fn encode_name(name: &str) -> Vec<u8> {
        let mut out = Vec::new();
        for label in name.split('.').filter(|l| !l.is_empty()) {
            out.push(label.len() as u8);
            out.extend_from_slice(label.as_bytes());
        }
        out.push(0);
        out
    }

    fn build_query(id: u16, name: &str, qtype: u16) -> Vec<u8> {
        let mut msg = Vec::new();
        msg.extend_from_slice(&id.to_be_bytes());
        msg.extend_from_slice(&0x0100u16.to_be_bytes()); // RD
        msg.extend_from_slice(&1u16.to_be_bytes()); // QDCOUNT
        msg.extend_from_slice(&0u16.to_be_bytes()); // ANCOUNT
        msg.extend_from_slice(&0u16.to_be_bytes()); // NSCOUNT
        msg.extend_from_slice(&0u16.to_be_bytes()); // ARCOUNT
        msg.extend_from_slice(&encode_name(name));
        msg.extend_from_slice(&qtype.to_be_bytes());
        msg.extend_from_slice(&1u16.to_be_bytes()); // QCLASS IN
        msg
    }

    #[test]
    fn parse_question_roundtrip() {
        let q = build_query(0x1234, "foo.bar.example.com", QTYPE_A);
        let parsed = parse_first_question(&q).expect("parse");
        assert_eq!(parsed.name, "foo.bar.example.com");
        assert_eq!(parsed.qtype, QTYPE_A);
    }

    #[test]
    fn nxdomain_shape() {
        let q = build_query(0xabcd, "denied.example.com", QTYPE_A);
        let resp = build_nxdomain(&q).expect("nxdomain");
        assert_eq!(&resp[0..2], &0xabcdu16.to_be_bytes()); // id echoed
        assert_eq!(resp[2] & 0x80, 0x80); // QR
        assert_eq!(resp[3] & 0x0f, 0x03); // RCODE=3
        assert_eq!(read_u16(&resp, 4), Some(1)); // QDCOUNT preserved
        assert_eq!(read_u16(&resp, 6), Some(0)); // ANCOUNT zero
        // The question is echoed back.
        let parsed = parse_first_question(&resp).expect("question echoed");
        assert_eq!(parsed.name, "denied.example.com");
    }

    /// Build a response with an A and an AAAA answer, using a compression
    /// pointer for the answer names (the common wire encoding).
    fn build_response_with_answers(name: &str, v4: Ipv4Addr, v6: Ipv6Addr, ttl: u32) -> Vec<u8> {
        let mut msg = Vec::new();
        msg.extend_from_slice(&0x1234u16.to_be_bytes()); // id
        msg.extend_from_slice(&0x8180u16.to_be_bytes()); // QR+RD+RA
        msg.extend_from_slice(&1u16.to_be_bytes()); // QDCOUNT
        msg.extend_from_slice(&2u16.to_be_bytes()); // ANCOUNT
        msg.extend_from_slice(&0u16.to_be_bytes()); // NSCOUNT
        msg.extend_from_slice(&0u16.to_be_bytes()); // ARCOUNT
        let qname_off = msg.len();
        msg.extend_from_slice(&encode_name(name));
        msg.extend_from_slice(&QTYPE_A.to_be_bytes());
        msg.extend_from_slice(&1u16.to_be_bytes()); // QCLASS
        // A record — name via compression pointer to the question name.
        let ptr = 0xc000u16 | (qname_off as u16);
        msg.extend_from_slice(&ptr.to_be_bytes());
        msg.extend_from_slice(&QTYPE_A.to_be_bytes());
        msg.extend_from_slice(&1u16.to_be_bytes()); // CLASS
        msg.extend_from_slice(&ttl.to_be_bytes());
        msg.extend_from_slice(&4u16.to_be_bytes()); // RDLENGTH
        msg.extend_from_slice(&v4.octets());
        // AAAA record.
        msg.extend_from_slice(&ptr.to_be_bytes());
        msg.extend_from_slice(&QTYPE_AAAA.to_be_bytes());
        msg.extend_from_slice(&1u16.to_be_bytes());
        msg.extend_from_slice(&ttl.to_be_bytes());
        msg.extend_from_slice(&16u16.to_be_bytes());
        msg.extend_from_slice(&v6.octets());
        msg
    }

    #[test]
    fn extract_ips_from_compressed_answers() {
        let v4 = Ipv4Addr::new(203, 0, 113, 7);
        let v6 = Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1);
        let resp = build_response_with_answers("host.example.com", v4, v6, 42);
        let ips = extract_answer_ips(&resp);
        assert_eq!(ips.len(), 2);
        assert!(ips.contains(&(IpAddr::V4(v4), 42)));
        assert!(ips.contains(&(IpAddr::V6(v6), 42)));
    }

    #[test]
    fn ruleset_admits_marked_upstream_and_sets() {
        let up: SocketAddr = "10.0.2.3:53".parse().unwrap();
        let allowed_v4 = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 44));
        let allowed_v6 = IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 44));
        let range =
            super::super::EgressNetwork::new(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 0)), 24)
                .expect("a valid range");
        let r = build_dynamic_egress_nft_ruleset(
            up,
            RESOLVER_FW_MARK,
            &[allowed_v4.into(), allowed_v6.into(), range],
        );
        assert!(r.contains("ip daddr 198.51.100.0/24 accept"));
        assert!(r.contains("policy drop"));
        assert!(r.contains("oifname \"lo\" accept"));
        assert!(r.contains("meta mark 0x1 ip daddr 10.0.2.3 udp dport 53 accept"));
        assert!(r.contains("meta mark 0x1 ip daddr 10.0.2.3 tcp dport 53 accept"));
        assert!(r.contains("ip daddr 192.0.2.44 accept"));
        assert!(r.contains("ip6 daddr 2001:db8::2c accept"));
        assert!(r.contains("ip daddr @allowed_egress accept"));
        assert!(r.contains("ip6 daddr @allowed_egress6 accept"));
        assert!(r.contains("flags timeout"));
    }

    #[test]
    fn truncated_message_is_rejected_cleanly() {
        assert!(parse_first_question(&[0u8; 5]).is_none());
        assert!(build_nxdomain(&[0u8; 5]).is_none());
        assert!(extract_answer_ips(&[0u8; 5]).is_empty());
    }

    /// Build a response with a single A answer, echoing `id` and `name` (name
    /// via a compression pointer to the question at offset 12).
    fn build_a_response(id: u16, name: &str, ip: Ipv4Addr, ttl: u32) -> Vec<u8> {
        let mut msg = Vec::new();
        msg.extend_from_slice(&id.to_be_bytes());
        msg.extend_from_slice(&0x8180u16.to_be_bytes()); // QR+RD+RA
        msg.extend_from_slice(&1u16.to_be_bytes()); // QDCOUNT
        msg.extend_from_slice(&1u16.to_be_bytes()); // ANCOUNT
        msg.extend_from_slice(&0u16.to_be_bytes()); // NSCOUNT
        msg.extend_from_slice(&0u16.to_be_bytes()); // ARCOUNT
        let qname_off = msg.len();
        msg.extend_from_slice(&encode_name(name));
        msg.extend_from_slice(&QTYPE_A.to_be_bytes());
        msg.extend_from_slice(&1u16.to_be_bytes()); // QCLASS
        let ptr = 0xc000u16 | (qname_off as u16);
        msg.extend_from_slice(&ptr.to_be_bytes());
        msg.extend_from_slice(&QTYPE_A.to_be_bytes());
        msg.extend_from_slice(&1u16.to_be_bytes()); // CLASS
        msg.extend_from_slice(&ttl.to_be_bytes());
        msg.extend_from_slice(&4u16.to_be_bytes()); // RDLENGTH
        msg.extend_from_slice(&ip.octets());
        msg
    }

    /// SECURITY (EX8b): the resolver must NOT admit an IP carried by a spoofed
    /// DNS reply. A malicious guest, permitted by the `oifname "lo" accept`
    /// rule, sprays a crafted answer (matching the verbatim-forwarded txn id,
    /// attacker-chosen A record) at the resolver's ephemeral upstream port to
    /// win the race against the real upstream and inject an arbitrary IP into
    /// `@allowed_egress`. The fix connects the upstream socket (kernel drops
    /// any non-upstream source) and validates the reply (source + txn id +
    /// qname). This test exercises BOTH: the pure reply-trust predicate rejects
    /// spoofs, AND a real connected socket drops an off-path loopback spray
    /// while delivering the genuine upstream reply.
    #[test]
    fn dns_filter_rejects_spoofed_upstream_reply() {
        let loopback = Ipv4Addr::LOCALHOST;
        // A fake upstream and a fake off-path attacker, both on loopback — the
        // exact `oifname "lo" accept` surface the guest can spray to.
        let upstream_sock = UdpSocket::bind((loopback, 0)).expect("bind fake upstream");
        let upstream: SocketAddr = upstream_sock.local_addr().expect("upstream addr");
        let attacker_sock = UdpSocket::bind((loopback, 0)).expect("bind attacker");
        let attacker: SocketAddr = attacker_sock.local_addr().expect("attacker addr");

        let query = build_query(0x1234, "allowed.test", QTYPE_A);
        let good = Ipv4Addr::new(203, 0, 113, 5);
        let evil = Ipv4Addr::new(6, 6, 6, 6);
        let genuine = build_a_response(0x1234, "allowed.test", good, 60);

        // ---- 1) Pure reply-trust predicate (source + txn id + qname). ----
        // Genuine reply from the upstream is trusted; its IP is admitted.
        assert!(reply_is_trusted(upstream, upstream, &query, &genuine));
        assert_eq!(extract_answer_ips(&genuine), vec![(IpAddr::V4(good), 60)]);
        // The SAME bytes arriving from a NON-upstream source → rejected.
        assert!(
            !reply_is_trusted(upstream, attacker, &query, &genuine),
            "a reply from a non-upstream source must be rejected"
        );
        // From the upstream, but with a mismatched transaction id → rejected.
        let wrong_id = build_a_response(0x9999, "allowed.test", evil, 60);
        assert!(
            !reply_is_trusted(upstream, upstream, &query, &wrong_id),
            "a reply with a mismatched txn id must be rejected"
        );
        // From the upstream, right id, but a DIFFERENT question name → rejected.
        let wrong_name = build_a_response(0x1234, "evil.test", evil, 60);
        assert!(
            !reply_is_trusted(upstream, upstream, &query, &wrong_name),
            "a reply answering a different question name must be rejected"
        );

        // ---- 2) End-to-end over a real (unmarked) socket: the connected
        // socket drops the off-path spray at the OS level, and only the
        // validated genuine upstream reply is returned. ----
        let resolver_sock = UdpSocket::bind((loopback, 0)).expect("bind resolver sock");
        resolver_sock
            .set_read_timeout(Some(Duration::from_millis(500)))
            .expect("set read timeout");
        // Connect to the upstream exactly as `query_upstream_socket` does.
        resolver_sock.connect(upstream).expect("connect upstream");
        let resolver_addr: SocketAddr = resolver_sock.local_addr().expect("resolver addr");

        // The attacker sprays a crafted answer (matching txn id, evil IP) at the
        // resolver's ephemeral port.
        let spoof = build_a_response(0x1234, "allowed.test", evil, 60);
        attacker_sock.send_to(&spoof, resolver_addr).expect("attacker spray");
        // Because the socket is connected to the upstream, the kernel drops the
        // spray: the resolver never receives it (recv times out).
        let mut buf = vec![0u8; 4096];
        let sprayed = resolver_sock.recv(&mut buf);
        assert!(
            sprayed.is_err(),
            "connected socket must drop the off-path loopback spray; got {sprayed:?}"
        );

        // The genuine upstream reply IS delivered and passes validation; only
        // its (good) IP is admitted — the attacker's IP never enters the set.
        upstream_sock.send_to(&genuine, resolver_addr).expect("upstream reply");
        let n = resolver_sock.recv(&mut buf).expect("genuine reply delivered");
        assert!(reply_is_trusted(upstream, upstream, &query, &buf[..n]));
        let ips = extract_answer_ips(&buf[..n]);
        assert_eq!(ips, vec![(IpAddr::V4(good), 60)]);
        assert!(
            !ips.iter().any(|(ip, _)| *ip == IpAddr::V4(evil)),
            "the attacker's IP must never be admitted to the allow set"
        );
    }

    /// A `*.suffix` rule admits a name only with a non-empty sub-label
    /// before the suffix: not the suffix itself with a leading dot (an empty
    /// sub-label), and not an unrelated name, however long it is.
    #[test]
    fn a_suffix_rule_needs_a_non_empty_sub_label_before_the_suffix() {
        let m = AllowlistMatcher::new(&["*.cdn.example.net".to_string()]);
        assert!(m.is_allowed("a.cdn.example.net"));
        assert!(!m.is_allowed(".cdn.example.net"));
        assert!(!m.is_allowed("a-much-longer-unrelated-host.example.org"));
        assert!(!m.is_allowed("cdn.example.net.attacker.test"));
    }

    /// The refusal's flags (RFC 1035 §4.1.1): QR, RA and RCODE 3 set, the
    /// query's opcode and RD echoed, AA and TC cleared, whatever else the
    /// query's flag byte claimed; and no answer, authority or additional
    /// records.
    #[test]
    fn nxdomain_echoes_only_the_opcode_and_rd_of_the_query() {
        let mut query = build_query(0x0102, "denied.example.com", QTYPE_A);
        let resp = build_nxdomain(&query).expect("nxdomain");
        assert_eq!(resp[2], 0x81, "QR + RD: {:#04x}", resp[2]);
        assert_eq!(resp[3], 0x83, "RA + RCODE 3: {:#04x}", resp[3]);
        assert_eq!(&resp[6..12], &[0; 6]);

        // Opcode 2 (STATUS) with AA and TC claimed and no RD.
        query[2] = (2 << 3) | 0x04 | 0x02;
        let resp = build_nxdomain(&query).expect("nxdomain");
        assert_eq!(resp[2], 0x80 | (2 << 3), "{:#04x}", resp[2]);
        assert_eq!(resp[3], 0x83, "{:#04x}", resp[3]);
    }

    /// An address record whose RDATA has the wrong length for its type is
    /// skipped and the walk goes on to the next answer: a malformed upstream
    /// answer neither stops the resolver nor yields an address.
    #[test]
    fn an_address_record_of_the_wrong_length_is_skipped() {
        fn answer(msg: &mut Vec<u8>, name_ptr: u16, rtype: u16, rdata: &[u8]) {
            msg.extend_from_slice(&name_ptr.to_be_bytes());
            msg.extend_from_slice(&rtype.to_be_bytes());
            msg.extend_from_slice(&1u16.to_be_bytes()); // CLASS IN
            msg.extend_from_slice(&60u32.to_be_bytes()); // TTL
            msg.extend_from_slice(&(rdata.len() as u16).to_be_bytes());
            msg.extend_from_slice(rdata);
        }
        let good = Ipv4Addr::new(203, 0, 113, 9);
        let mut msg = Vec::new();
        msg.extend_from_slice(&0x4321u16.to_be_bytes()); // id
        msg.extend_from_slice(&0x8180u16.to_be_bytes()); // QR+RD+RA
        msg.extend_from_slice(&1u16.to_be_bytes()); // QDCOUNT
        msg.extend_from_slice(&3u16.to_be_bytes()); // ANCOUNT
        msg.extend_from_slice(&0u16.to_be_bytes()); // NSCOUNT
        msg.extend_from_slice(&0u16.to_be_bytes()); // ARCOUNT
        let name_ptr = 0xc000u16 | msg.len() as u16;
        msg.extend_from_slice(&encode_name("host.example.com"));
        msg.extend_from_slice(&QTYPE_AAAA.to_be_bytes());
        msg.extend_from_slice(&1u16.to_be_bytes()); // QCLASS
        // An AAAA record carrying 4 bytes, an A record carrying 16.
        answer(&mut msg, name_ptr, QTYPE_AAAA, &[192, 0, 2, 66]);
        answer(
            &mut msg,
            name_ptr,
            QTYPE_A,
            &Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 0x42).octets(),
        );
        answer(&mut msg, name_ptr, QTYPE_A, &good.octets());
        assert_eq!(extract_answer_ips(&msg), vec![(IpAddr::V4(good), 60)]);
    }
}
