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
//!    production, or a test-controlled stub), drops every **internal** A/AAAA
//!    answer from the reply (DNS rebinding: see
//!    [`dns_rebinding`](crate::process::dns_rebinding) and
//!    [`filter_reply`](crate::process::dns_filter::filter_reply)), and adds
//!    each remaining address to the nftables **dynamic timeout set** the
//!    deny-by-default `output` chain admits (`@allowed_egress` /
//!    `@allowed_egress6`), with a timeout of `max(DNS TTL, min-TTL floor)`;
//!    then returns the filtered answer (`REFUSED` when no address is left);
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
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use super::dns_rebinding::{AnswerFilter, AnswerVerdict, RebindingPolicy};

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
/// DNS record type CNAME (RFC 1035 §3.2.2): its RDATA is one domain name.
const RTYPE_CNAME: u16 = 5;
/// DNS record type DNAME (RFC 6672 §2.1): its RDATA is one domain name.
const RTYPE_DNAME: u16 = 39;
/// The EDNS(0) OPT pseudo-record (RFC 6891 §6.1.2).
const RTYPE_OPT: u16 = 41;
/// Response code NXDOMAIN (RFC 1035 §4.1.1): the answer to a denied name.
pub const RCODE_NXDOMAIN: u8 = 3;
/// Response code REFUSED (RFC 1035 §4.1.1, "refuses to perform the specified
/// operation for policy reasons"): the answer to an allowed lookup that
/// resolved only to internal addresses (see [`filter_reply`]).
pub const RCODE_REFUSED: u8 = 5;
/// The AD (authenticated data) bit of the header's fourth byte (RFC 4035
/// §3.2.3): cleared in a reply the filter rebuilt, which no longer holds the
/// data the upstream validated.
const FLAG_AD: u8 = 0x20;
/// The longest domain name on the wire, in bytes (RFC 1035 §2.3.4).
const MAX_NAME_LEN: usize = 255;
/// The size of the fixed DNS header (RFC 1035 §4.1.1).
const HEADER_LEN: usize = 12;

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
    /// The `nft` the resolver runs to admit resolved addresses: the absolute
    /// path the launcher resolved through root-controlled entries before the
    /// sandbox forked (`ProcessManager` does this). The resolver runs it on
    /// every allowed lookup, while the workload runs, with `CAP_NET_ADMIN`, so
    /// it is never a name looked up on a `PATH` the workload could plant a
    /// program on. A path that is not absolute is never run.
    pub nft: PathBuf,
    /// The DNS-rebinding defence: which internal answers for an allowed name
    /// still pass (see [`super::dns_rebinding`]). It comes from the launcher
    /// alone (the host's networks, the static allowlist, the operator's
    /// internal-answer allowlist); neither the declared hosts nor an EG0
    /// grant change it. A malformed operator allowlist fails the resolver
    /// before it is ready.
    pub rebinding: RebindingPolicy,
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
    build_error_response(query, RCODE_NXDOMAIN)
}

/// Build a response with response code `rcode` echoing the query's header id
/// and its first question, with `QR=1`, `RA=1` and no answer, authority or
/// additional records. Returns `None` if the question cannot be parsed.
pub fn build_error_response(query: &[u8], rcode: u8) -> Option<Vec<u8>> {
    let q = parse_first_question(query)?;
    // Header (12) + the single question we parsed.
    let mut resp = query.get(0..q.end)?.to_vec();
    // Flags byte 2: set QR (0x80), preserve Opcode + RD; clear AA/TC.
    let opcode_rd = query[2] & 0b0111_1001; // Opcode(4) + RD(1) bits.
    resp[2] = 0x80 | opcode_rd;
    // Flags byte 3: RA (0x80) + the response code (its low four bits).
    resp[3] = 0x80 | (rcode & 0x0f);
    // QDCOUNT is the one question echoed; zero the remaining counts.
    resp[4] = 0;
    resp[5] = 1;
    resp[6] = 0;
    resp[7] = 0;
    resp[8] = 0;
    resp[9] = 0;
    resp[10] = 0;
    resp[11] = 0;
    Some(resp)
}

// --------------------------------------------------------------------------
// The DNS-rebinding filter over upstream replies (see `dns_rebinding`).
// --------------------------------------------------------------------------

/// The section of a message a record is in (RFC 1035 §4.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Section {
    Answer,
    Authority,
    Additional,
}

/// One resource record of a message, located by offsets.
#[derive(Debug, Clone)]
struct RecordAt {
    section: Section,
    /// The offset of the owner name (the record's first byte).
    start: usize,
    rtype: u16,
    ttl: u32,
    /// The RDATA's span.
    rdata: std::ops::Range<usize>,
}

impl RecordAt {
    /// The offset just past the record.
    fn end(&self) -> usize {
        self.rdata.end
    }
}

/// Locate the end of the question section and every record of `msg`.
///
/// `None` when the message does not hold what its header counts promise: a
/// truncated or malformed name, a record running past the end, or an A or
/// AAAA record whose RDATA is not one address (4 or 16 bytes). A reply the
/// filter cannot read whole is refused, never relayed, so no parser in the
/// guest reads an address the filter did not judge.
fn locate_records(msg: &[u8]) -> Option<(usize, Vec<RecordAt>)> {
    let qdcount = read_u16(msg, 4)?;
    let sections = [
        (Section::Answer, read_u16(msg, 6)?),
        (Section::Authority, read_u16(msg, 8)?),
        (Section::Additional, read_u16(msg, 10)?),
    ];
    let mut pos = HEADER_LEN;
    for _ in 0..qdcount {
        // QTYPE + QCLASS follow the name.
        pos = skip_name(msg, pos)?.checked_add(4)?;
        if pos > msg.len() {
            return None;
        }
    }
    let question_end = pos;
    let mut records = Vec::new();
    for (section, count) in sections {
        for _ in 0..count {
            let start = pos;
            let after_name = skip_name(msg, pos)?;
            let rtype = read_u16(msg, after_name)?;
            let ttl = read_u32(msg, after_name + 4)?;
            let rdlen = usize::from(read_u16(msg, after_name + 8)?);
            let rdata = after_name + 10..after_name + 10 + rdlen;
            if rdata.end > msg.len() {
                return None;
            }
            let address_len = match rtype {
                QTYPE_A => Some(4),
                QTYPE_AAAA => Some(16),
                _ => None,
            };
            if address_len.is_some_and(|len| len != rdlen) {
                return None;
            }
            pos = rdata.end;
            records.push(RecordAt {
                section,
                start,
                rtype,
                ttl,
                rdata,
            });
        }
    }
    Some((question_end, records))
}

/// The address an A or AAAA record carries (`locate_records` checked the
/// RDATA length); `None` for a record of another type.
fn record_address(msg: &[u8], record: &RecordAt) -> Option<IpAddr> {
    let rdata = msg.get(record.rdata.clone())?;
    match record.rtype {
        QTYPE_A => <[u8; 4]>::try_from(rdata).ok().map(IpAddr::from),
        QTYPE_AAAA => <[u8; 16]>::try_from(rdata).ok().map(IpAddr::from),
        _ => None,
    }
}

/// Read the possibly compressed name at `pos` (RFC 1035 §4.1.4) as its
/// labels. A compression pointer must point into the message after the
/// header and before the previous one (the name's own start, for the first),
/// so a name cannot loop; a name longer than 255 bytes is malformed.
fn read_name_labels(msg: &[u8], mut pos: usize) -> Option<Vec<Vec<u8>>> {
    let mut labels = Vec::new();
    let mut wire_len = 1; // the root label
    let mut limit = pos;
    loop {
        let len = *msg.get(pos)?;
        match len & 0xc0 {
            0x00 if len == 0 => return Some(labels),
            0x00 => {
                let label = msg.get(pos + 1..pos + 1 + usize::from(len))?;
                wire_len += 1 + label.len();
                if wire_len > MAX_NAME_LEN {
                    return None;
                }
                labels.push(label.to_vec());
                pos += 1 + label.len();
            }
            0xc0 => {
                let target = usize::from(read_u16(msg, pos)? & 0x3fff);
                if target < HEADER_LEN || target >= limit {
                    return None;
                }
                limit = target;
                pos = target;
            }
            // 0x40 and 0x80: reserved label types (RFC 6891 §5).
            _ => return None,
        }
    }
}

/// Writes names into a message being built, compressed (RFC 1035 §4.1.4):
/// a name is written up to its first suffix already in the message, then a
/// pointer to that suffix. Suffixes compare byte for byte, so every name
/// keeps its case.
#[derive(Default)]
struct NameWriter {
    /// Each suffix written so far and its offset.
    suffixes: Vec<(Vec<Vec<u8>>, u16)>,
}

impl NameWriter {
    /// Note that the name `suffix` is written out at `offset`.
    fn note(&mut self, suffix: &[Vec<u8>], offset: usize) {
        // A pointer holds a 14-bit offset.
        if let Some(at) = u16::try_from(offset).ok().filter(|at| *at < 0x4000) {
            self.suffixes.push((suffix.to_vec(), at));
        }
    }

    /// Note the suffixes of a name already in the message, uncompressed, at
    /// `offset`.
    fn register(&mut self, labels: &[Vec<u8>], mut offset: usize) {
        for i in 0..labels.len() {
            self.note(&labels[i..], offset);
            offset += 1 + labels[i].len();
        }
    }

    /// Append the name `labels` to `out`, compressed. Each suffix is noted
    /// only once its first label is written, so no pointer points at itself
    /// or ahead.
    fn write(&mut self, out: &mut Vec<u8>, labels: &[Vec<u8>]) {
        for i in 0..labels.len() {
            let suffix = &labels[i..];
            if let Some((_, at)) = self.suffixes.iter().find(|(known, _)| known == suffix) {
                out.extend_from_slice(&(0xc000 | at).to_be_bytes());
                return;
            }
            self.note(suffix, out.len());
            // `read_name_labels` read each label from one length byte.
            out.push(labels[i].len() as u8);
            out.extend_from_slice(&labels[i]);
        }
        out.push(0);
    }
}

/// What the rebinding filter made of an upstream reply to an allowed lookup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilteredReply {
    /// The reply to relay to the guest: the upstream's own bytes when no
    /// address was refused; else the reply without the refused records, or a
    /// `REFUSED` response when the answer kept no address.
    pub reply: Vec<u8>,
    /// The answer section's addresses that passed, with their TTLs: what the
    /// resolver admits to the nftables sets for an A or AAAA lookup.
    pub admitted: Vec<(IpAddr, u32)>,
    /// The addresses refused, in any section, with what makes each internal.
    pub refused: Vec<(IpAddr, String)>,
    /// The internal addresses that passed because the operator's
    /// internal-answer allowlist names them, with what makes each internal.
    pub operator_allowed: Vec<(IpAddr, String)>,
    /// The reply could not be read whole: answered `REFUSED`, nothing
    /// admitted.
    pub malformed: bool,
}

/// Apply the DNS-rebinding defence ([`super::dns_rebinding`]) to `reply`, the
/// upstream's answer to `query`, a lookup of the allowed name `qname`.
///
/// Every A and AAAA record, in any section, is judged as an answer to
/// `qname` ([`AnswerFilter::judge`]):
///
/// - none refused: the reply is relayed byte for byte;
/// - refused records only outside the answer section: the reply keeps its
///   question and answer sections as sent, its authority section is
///   dropped, and its additional section keeps only the EDNS(0) OPT record;
/// - refused records in the answer section, and some address passed: the
///   answer section is rebuilt from the CNAME/DNAME chain and the addresses
///   that passed (other records, signatures over the changed sets among
///   them, are dropped; names are decompressed and compressed again), with
///   the authority and additional sections dropped as above;
/// - every address in the answer section refused: `REFUSED`
///   ([`RCODE_REFUSED`]), so the lookup fails rather than resolving to an
///   internal address or to nothing;
/// - a reply the filter cannot read whole: `REFUSED`, nothing admitted.
///
/// A rebuilt reply has its AD bit cleared. Only the answer section's
/// addresses that passed are ever admitted ([`FilteredReply::admitted`]).
pub fn filter_reply(
    query: &[u8],
    reply: &[u8],
    filter: &AnswerFilter,
    qname: &str,
) -> FilteredReply {
    let refuse_whole = |malformed: bool, refused: Vec<(IpAddr, String)>| FilteredReply {
        reply: build_error_response(query, RCODE_REFUSED).unwrap_or_default(),
        admitted: Vec::new(),
        refused,
        operator_allowed: Vec::new(),
        malformed,
    };
    let Some((question_end, records)) = locate_records(reply) else {
        return refuse_whole(true, Vec::new());
    };

    let mut admitted = Vec::new();
    let mut refused = Vec::new();
    let mut operator_allowed = Vec::new();
    // Per record: whether it is an address the filter refused.
    let mut refused_record = vec![false; records.len()];
    let mut refused_answer = false;
    for (record, refused_flag) in records.iter().zip(refused_record.iter_mut()) {
        let Some(ip) = record_address(reply, record) else {
            continue;
        };
        match filter.judge(qname, ip) {
            AnswerVerdict::Refused { internal } => {
                *refused_flag = true;
                refused_answer |= record.section == Section::Answer;
                refused.push((ip, internal));
                continue;
            }
            AnswerVerdict::OperatorAllowed { internal } => operator_allowed.push((ip, internal)),
            AnswerVerdict::Public | AnswerVerdict::AlreadyAdmitted { .. } => {}
        }
        if record.section == Section::Answer {
            admitted.push((ip, record.ttl));
        }
    }

    if refused.is_empty() {
        return FilteredReply {
            reply: reply.to_vec(),
            admitted,
            refused,
            operator_allowed,
            malformed: false,
        };
    }
    if refused_answer && admitted.is_empty() {
        let mut whole = refuse_whole(false, refused);
        whole.operator_allowed = operator_allowed;
        return whole;
    }

    let rebuilt = rebuild_reply(
        reply,
        question_end,
        &records,
        &refused_record,
        refused_answer,
    );
    match rebuilt {
        Some(reply) => FilteredReply {
            reply,
            admitted,
            refused,
            operator_allowed,
            malformed: false,
        },
        // A name the relay would have passed as sent but cannot be read
        // whole: refuse rather than relay the internal records.
        None => refuse_whole(true, refused),
    }
}

/// Rebuild `reply` without the records `refused_record` marks (see
/// [`filter_reply`]): its header (AD cleared, counts recomputed) and question
/// section as sent; the answer section as sent when `rebuild_answer` is
/// false, else rebuilt from its CNAME/DNAME records and the addresses that
/// passed; no authority records; and the first EDNS(0) OPT record of the
/// additional section. `None` when a name to rebuild cannot be read.
fn rebuild_reply(
    reply: &[u8],
    question_end: usize,
    records: &[RecordAt],
    refused_record: &[bool],
    rebuild_answer: bool,
) -> Option<Vec<u8>> {
    let mut out = reply.get(..question_end)?.to_vec();
    out[3] &= !FLAG_AD;
    let answers: Vec<(usize, &RecordAt)> = records
        .iter()
        .enumerate()
        .filter(|(_, record)| record.section == Section::Answer)
        .collect();

    let ancount = if !rebuild_answer {
        // The answer section follows the question section, which is copied
        // unchanged, so its names' compression pointers stay valid.
        if let Some((_, last)) = answers.last() {
            out.extend_from_slice(reply.get(question_end..last.end())?);
        }
        answers.len()
    } else {
        let mut names = NameWriter::default();
        // The question's name at offset 12 is the usual target of the
        // answers' owner names. `read_name_labels` reads it only when it is
        // uncompressed (no pointer can point before it), as `register` needs.
        if let Some(labels) = read_name_labels(reply, HEADER_LEN) {
            names.register(&labels, HEADER_LEN);
        }
        let mut kept = 0usize;
        for (index, record) in answers {
            let keep = match record.rtype {
                RTYPE_CNAME | RTYPE_DNAME => true,
                QTYPE_A | QTYPE_AAAA => !refused_record[index],
                _ => false,
            };
            if !keep {
                continue;
            }
            let owner = read_name_labels(reply, record.start)?;
            names.write(&mut out, &owner);
            let after_name = skip_name(reply, record.start)?;
            // TYPE, CLASS and TTL as sent.
            out.extend_from_slice(reply.get(after_name..after_name + 8)?);
            if matches!(record.rtype, RTYPE_CNAME | RTYPE_DNAME) {
                let target = read_name_labels(reply, record.rdata.start)?;
                let rdlen_at = out.len();
                out.extend_from_slice(&[0, 0]);
                names.write(&mut out, &target);
                let rdlen = u16::try_from(out.len() - rdlen_at - 2).ok()?;
                out[rdlen_at..rdlen_at + 2].copy_from_slice(&rdlen.to_be_bytes());
            } else {
                out.extend_from_slice(reply.get(after_name + 8..record.end())?);
            }
            kept += 1;
        }
        kept
    };

    // The EDNS(0) OPT record (owner name the root, no names in its RDATA)
    // tells the guest the upstream's UDP payload size and extended flags.
    let opt = records.iter().find(|record| {
        record.section == Section::Additional
            && record.rtype == RTYPE_OPT
            && reply.get(record.start) == Some(&0)
    });
    if let Some(opt) = opt {
        out.extend_from_slice(reply.get(opt.start..opt.end())?);
    }

    let ancount = u16::try_from(ancount).ok()?;
    out[6..8].copy_from_slice(&ancount.to_be_bytes());
    out[8..10].copy_from_slice(&0u16.to_be_bytes());
    out[10..12].copy_from_slice(&u16::from(opt.is_some()).to_be_bytes());
    Some(out)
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
fn populate_nft_sets(nft: &Path, ips: &[(IpAddr, u32)], min_ttl: u32) {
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
        add_elements(nft, NFT_SET_V4, &v4);
    }
    if !v6.is_empty() {
        add_elements(nft, NFT_SET_V6, &v6);
    }
}

/// `nft add element inet <table> <set> { <elem>, ... }`, with the `nft` at the
/// absolute path `nft` and a fixed environment (`network_helpers`): never a
/// bare name looked up on `PATH`, where the workload could have planted its
/// own `nft` to run with this process's `CAP_NET_ADMIN` and delete the egress
/// tables.
fn add_elements(nft: &Path, set: &str, elems: &[String]) {
    let spec = format!("{{ {} }}", elems.join(", "));
    let Some(mut nft_cmd) = super::network_helpers::helper_command(nft, "nft") else {
        tracing::warn!(
            target: "ah::sandbox::dns",
            nft = %nft.display(),
            "EX8b: refusing to run an nft that is not an absolute path; the dynamic \
             egress set is not updated (fail-closed)"
        );
        return;
    };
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

/// Run the in-netns filtering resolver. The calling process becomes the
/// resolver: call it in a process forked for it, from a single thread.
///
/// Binds `cfg.bind_addr`, then confines the process to `CAP_NET_ADMIN` under
/// `NO_NEW_PRIVS` (see `resolver_confinement`; the bind comes first because
/// port 53 needs `CAP_NET_BIND_SERVICE`). On success it signals readiness by
/// writing a single byte to `ready_fd` (so the caller can proceed to exec the
/// guest only once the resolver is listening, confined); then it loops
/// **forever** serving queries. Returns `Err` only when the bind or the
/// confinement fails (before the readiness signal), so the caller can fail the
/// session closed.
pub fn run_filtering_resolver(cfg: &ResolverConfig, ready_fd: RawFd) -> std::io::Result<()> {
    // The allowlist is shared behind an `RwLock` so the EG0 control channel can
    // widen it at runtime (grant application) while the DNS loop reads it.
    let matcher = Arc::new(RwLock::new(AllowlistMatcher::new(&cfg.allow_hosts)));
    // The DNS-rebinding filter is fixed for the session; a malformed operator
    // allowlist fails the resolver before it is ready (fail-closed).
    let answer_filter = AnswerFilter::new(&cfg.rebinding)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;
    let sock = UdpSocket::bind(cfg.bind_addr)?;

    // Before any thread starts (capabilities are per thread, and the control
    // thread must inherit the confined set) and before readiness, so a guest
    // never runs beside an unconfined resolver.
    super::resolver_confinement::confine_to_net_admin()?;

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
        host_networks = cfg.rebinding.host_networks.len(),
        statically_admitted = cfg.rebinding.statically_admitted.len(),
        operator_internal_answer_allowlist = %answer_filter.operator_allowlist(),
        "EX8b: in-netns filtering DNS resolver listening; internal answers for allowed \
         names are refused unless the operator's internal-answer allowlist names them"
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

        // DNS rebinding: an allowed name's internal answers are dropped from
        // the reply and never admitted (see `dns_rebinding`).
        let filtered = filter_reply(query, &response, &answer_filter, &question.name);
        log_filtered_reply(&question.name, &filtered);

        // Admit resolved IPs to the dynamic set BEFORE relaying the answer, so
        // the guest never races a connect ahead of the firewall update.
        if (question.qtype == QTYPE_A || question.qtype == QTYPE_AAAA)
            && !filtered.admitted.is_empty()
        {
            populate_nft_sets(&cfg.nft, &filtered.admitted, cfg.min_ttl_secs);
            tracing::debug!(
                target: "ah::sandbox::dns",
                qname = %question.name,
                ips = ?filtered.admitted,
                "EX8b: admitted resolved IP(s) to the dynamic egress set"
            );
        }

        if !filtered.reply.is_empty() {
            let _ = sock.send_to(&filtered.reply, client);
        }
    }
}

/// Log what the rebinding filter did to one reply: each refusal as a
/// warning (an allowed name answering with an internal address is what a
/// rebinding attack looks like), each internal answer the operator's
/// allowlist passed, and an unreadable reply.
fn log_filtered_reply(qname: &str, filtered: &FilteredReply) {
    for (address, internal) in &filtered.refused {
        tracing::warn!(
            target: "ah::sandbox::dns",
            qname = %qname,
            address = %address,
            internal = %internal,
            "EX8b: refused an internal answer for an allowed name (possible DNS rebinding)"
        );
    }
    for (address, internal) in &filtered.operator_allowed {
        tracing::info!(
            target: "ah::sandbox::dns",
            qname = %qname,
            address = %address,
            internal = %internal,
            "EX8b: passed an internal answer the operator's internal-answer allowlist names"
        );
    }
    if filtered.malformed {
        tracing::warn!(
            target: "ah::sandbox::dns",
            qname = %qname,
            "EX8b: refused an upstream reply the rebinding filter cannot read"
        );
    }
}

/// Build the deny-by-default nftables ruleset for the DNS-informed dynamic
/// allowlist (EX8b). The `output` chain drops by default and accepts only:
/// loopback (guest↔resolver), the resolver's **marked** upstream DNS (any
/// other packet to the upstream's DNS port is dropped, even when an admitted
/// range covers the upstream), the launch's static ranges (`allow`), and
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
    // Nothing else reaches the upstream's DNS port, even when an address
    // range below covers the upstream (slirp's resolver forwards to the
    // host's, unfiltered): the filtering resolver is the only way to it.
    r.push_str(&format!(
        "    {daddr_kw} {ip_str} udp dport {up_port} drop\n"
    ));
    r.push_str(&format!(
        "    {daddr_kw} {ip_str} tcp dport {up_port} drop\n"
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

    // ------------------------------------------------------------------
    // DNS rebinding: the reply filter (`filter_reply`).
    // ------------------------------------------------------------------

    use super::super::EgressNetwork;
    use super::super::dns_rebinding::{InternalNetwork, RebindingPolicy};

    /// The name every reply below answers.
    const QNAME: &str = "app.rebind.test";
    /// Where `app`, `rebind` and `test` of [`QNAME`] start in its query.
    const AT_QNAME: [u8; 2] = [0xc0, 12];
    const AT_TEST: [u8; 2] = [0xc0, 23];
    /// The question section of a [`QNAME`] query ends here.
    const QUESTION_END: usize = 12 + 17 + 4;

    /// The filter of a launch whose host network is `93.184.216.0/24` (a
    /// globally reachable range, so only the host-network rule refuses it)
    /// and whose operator lists `operator`.
    fn rebinding_filter(operator: &[&str]) -> AnswerFilter {
        AnswerFilter::new(&RebindingPolicy {
            host_networks: vec![InternalNetwork {
                network: EgressNetwork::new(IpAddr::V4(Ipv4Addr::new(93, 184, 216, 0)), 24)
                    .expect("valid network"),
                what: "host network (test0)".into(),
            }],
            statically_admitted: vec![
                EgressNetwork::new(IpAddr::V4(Ipv4Addr::new(10, 40, 0, 0)), 16)
                    .expect("valid network"),
            ],
            operator_allowlist: operator.iter().map(|entry| entry.to_string()).collect(),
        })
        .expect("a valid policy")
    }

    /// The bytes of a resource record of class IN.
    fn rr(owner: &[u8], rtype: u16, ttl: u32, rdata: &[u8]) -> Vec<u8> {
        let mut record = owner.to_vec();
        record.extend_from_slice(&rtype.to_be_bytes());
        record.extend_from_slice(&1u16.to_be_bytes());
        record.extend_from_slice(&ttl.to_be_bytes());
        record.extend_from_slice(&(rdata.len() as u16).to_be_bytes());
        record.extend_from_slice(rdata);
        record
    }

    /// An EDNS(0) OPT record: the root name, a 1232-byte payload size.
    fn opt() -> Vec<u8> {
        let mut record = vec![0];
        record.extend_from_slice(&RTYPE_OPT.to_be_bytes());
        record.extend_from_slice(&1232u16.to_be_bytes());
        record.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
        record
    }

    /// A reply to `build_query(0x4242, qname, qtype)` holding `records`, each
    /// with its section (0 answer, 1 authority, 2 additional; in order), and
    /// `flags3` as the header's fourth byte.
    fn reply_to(qname: &str, qtype: u16, flags3: u8, records: &[(usize, Vec<u8>)]) -> Vec<u8> {
        let mut msg = build_query(0x4242, qname, qtype);
        msg[2] = 0x81;
        msg[3] = flags3;
        let mut counts = [0u16; 3];
        for (section, record) in records {
            counts[*section] += 1;
            msg.extend_from_slice(record);
        }
        for (i, count) in counts.iter().enumerate() {
            msg[6 + 2 * i..8 + 2 * i].copy_from_slice(&count.to_be_bytes());
        }
        msg
    }

    /// Read the name at `pos`, following compression pointers, independently
    /// of the code under test: the dotted name and the offset past it.
    fn test_name(msg: &[u8], mut pos: usize) -> (String, usize) {
        let mut labels = Vec::new();
        let mut end = None;
        for _ in 0..64 {
            let len = usize::from(msg[pos]);
            if len == 0 {
                return (labels.join("."), end.unwrap_or(pos + 1));
            }
            if len & 0xc0 == 0xc0 {
                end.get_or_insert(pos + 2);
                pos = usize::from(u16::from_be_bytes([msg[pos], msg[pos + 1]]) & 0x3fff);
                continue;
            }
            labels.push(String::from_utf8(msg[pos + 1..pos + 1 + len].to_vec()).unwrap());
            pos += 1 + len;
        }
        panic!("a compression loop at {pos}");
    }

    /// One record of a message, as [`decode`] reads it.
    #[derive(Debug, PartialEq, Eq)]
    struct Decoded {
        owner: String,
        rtype: u16,
        ttl: u32,
        rdata: Vec<u8>,
        /// The name a CNAME or DNAME points to.
        target: Option<String>,
    }

    /// Decode every record of `msg` by section, independently of the code
    /// under test, checking that nothing follows the last one.
    fn decode(msg: &[u8]) -> [Vec<Decoded>; 3] {
        let u16_at = |at: usize| usize::from(u16::from_be_bytes([msg[at], msg[at + 1]]));
        let mut pos = 12;
        for _ in 0..u16_at(4) {
            pos = test_name(msg, pos).1 + 4;
        }
        let mut sections: [Vec<Decoded>; 3] = Default::default();
        for (i, section) in sections.iter_mut().enumerate() {
            for _ in 0..u16_at(6 + 2 * i) {
                let (owner, after) = test_name(msg, pos);
                let rtype = u16::from_be_bytes([msg[after], msg[after + 1]]);
                let ttl = u32::from_be_bytes(msg[after + 4..after + 8].try_into().unwrap());
                let rdlen = u16_at(after + 8);
                let rdata = msg[after + 10..after + 10 + rdlen].to_vec();
                let target = matches!(rtype, RTYPE_CNAME | RTYPE_DNAME).then(|| {
                    let (name, end) = test_name(msg, after + 10);
                    assert_eq!(end, after + 10 + rdlen, "the RDATA length of {owner}");
                    name
                });
                section.push(Decoded {
                    owner,
                    rtype,
                    ttl,
                    rdata,
                    target,
                });
                pos = after + 10 + rdlen;
            }
        }
        assert_eq!(pos, msg.len(), "bytes after the last record");
        sections
    }

    fn v4(a: u8, b: u8, c: u8, d: u8) -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(a, b, c, d))
    }

    /// A reply with only public addresses is relayed byte for byte, and all
    /// of them are admitted.
    #[test]
    fn dns_rebinding_filter_relays_a_public_reply_unchanged() {
        let query = build_query(0x4242, QNAME, QTYPE_A);
        let reply = reply_to(
            QNAME,
            QTYPE_A,
            0xa0,
            &[
                (0, rr(&AT_QNAME, QTYPE_A, 300, &[1, 1, 1, 1])),
                (0, rr(&AT_QNAME, QTYPE_A, 60, &[1, 0, 0, 1])),
                (2, opt()),
            ],
        );
        let filtered = filter_reply(&query, &reply, &rebinding_filter(&[]), QNAME);
        assert_eq!(filtered.reply, reply);
        assert_eq!(
            filtered.admitted,
            [(v4(1, 1, 1, 1), 300), (v4(1, 0, 0, 1), 60)]
        );
        assert_eq!((filtered.refused, filtered.malformed), (vec![], false));
    }

    /// Internal answers are dropped and the rest of the chain kept: a
    /// CNAME (its target compressed against the question), the public
    /// address, the OPT record. The authority section, signatures over the
    /// changed answer and internal glue go; AD is cleared. Only the public
    /// address is admitted.
    #[test]
    fn dns_rebinding_filter_drops_internal_answers_and_keeps_the_chain() {
        let query = build_query(0x4242, QNAME, QTYPE_A);
        // `edge.cdn.test`, its `test` a pointer into the question; it starts
        // at 45, after the CNAME's owner pointer and fixed fields.
        let mut target = vec![4];
        target.extend_from_slice(b"edge");
        target.push(3);
        target.extend_from_slice(b"cdn");
        target.extend_from_slice(&AT_TEST);
        let at_target = [0xc0, 45];
        assert_eq!(QUESTION_END + 2 + 10, 45);
        let reply = reply_to(
            QNAME,
            QTYPE_A,
            0xa0, // RA + AD
            &[
                (0, rr(&AT_QNAME, RTYPE_CNAME, 600, &target)),
                (0, rr(&at_target, QTYPE_A, 300, &[10, 1, 2, 3])),
                (0, rr(&at_target, QTYPE_A, 300, &[1, 1, 1, 1])),
                (0, rr(&at_target, QTYPE_A, 300, &[93, 184, 216, 34])),
                (0, rr(&at_target, 46, 300, &[0xde, 0xad])),
                (1, rr(&[0xc0, 16], 2, 900, &AT_QNAME)),
                (2, rr(&at_target, QTYPE_A, 300, &[192, 168, 1, 1])),
                (2, opt()),
            ],
        );
        let filtered = filter_reply(&query, &reply, &rebinding_filter(&[]), QNAME);
        assert!(!filtered.malformed);
        assert_eq!(filtered.admitted, [(v4(1, 1, 1, 1), 300)]);
        let refused: Vec<IpAddr> = filtered.refused.iter().map(|(ip, _)| *ip).collect();
        assert_eq!(
            refused,
            [v4(10, 1, 2, 3), v4(93, 184, 216, 34), v4(192, 168, 1, 1)]
        );
        assert!(
            filtered.refused[1].1.contains("host network (test0)"),
            "{:?}",
            filtered.refused
        );

        let out = &filtered.reply;
        assert_eq!(&out[..2], &[0x42, 0x42]);
        assert_eq!(out[3] & FLAG_AD, 0, "AD must be cleared");
        assert_eq!(out[3] & 0x0f, 0, "NOERROR");
        assert_eq!(&out[12..QUESTION_END], &reply[12..QUESTION_END]);
        let [answers, authority, additional] = decode(out);
        assert_eq!(
            answers,
            [
                Decoded {
                    owner: QNAME.into(),
                    rtype: RTYPE_CNAME,
                    ttl: 600,
                    rdata: out[QUESTION_END + 12..QUESTION_END + 12 + target.len()].to_vec(),
                    target: Some("edge.cdn.test".into()),
                },
                Decoded {
                    owner: "edge.cdn.test".into(),
                    rtype: QTYPE_A,
                    ttl: 300,
                    rdata: vec![1, 1, 1, 1],
                    target: None,
                },
            ]
        );
        assert_eq!(authority, []);
        assert_eq!(additional.len(), 1);
        assert_eq!(additional[0].rtype, RTYPE_OPT);
        // The rebuilt reply is no larger than the one it replaces.
        assert!(out.len() < reply.len());
    }

    /// A lookup whose every answer is internal fails with REFUSED and admits
    /// nothing: slirp4netns's resolver, a private address, and an
    /// IPv4-mapped one.
    #[test]
    fn dns_rebinding_filter_refuses_a_lookup_left_without_addresses() {
        let cases: [(u16, &[u8]); 4] = [
            (QTYPE_A, &[10, 0, 2, 3]),
            (QTYPE_A, &[169, 254, 169, 254]),
            (
                QTYPE_AAAA,
                &[0xfe, 0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1],
            ),
            (
                QTYPE_AAAA,
                &[0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff, 10, 1, 2, 3],
            ),
        ];
        for (qtype, rdata) in cases {
            let query = build_query(0x4242, QNAME, qtype);
            let reply = reply_to(QNAME, qtype, 0x80, &[(0, rr(&AT_QNAME, qtype, 300, rdata))]);
            let filtered = filter_reply(&query, &reply, &rebinding_filter(&[]), QNAME);
            assert_eq!(
                filtered.reply,
                build_error_response(&query, RCODE_REFUSED).unwrap(),
                "{rdata:?}"
            );
            assert_eq!(filtered.reply[3] & 0x0f, RCODE_REFUSED);
            assert_eq!(filtered.admitted, []);
            assert_eq!(filtered.refused.len(), 1);
            assert!(!filtered.malformed);
        }
    }

    /// An internal address outside the answer section (glue) is stripped,
    /// and the answers are relayed as sent.
    #[test]
    fn dns_rebinding_filter_strips_internal_glue() {
        let query = build_query(0x4242, QNAME, QTYPE_A);
        let answer = rr(&AT_QNAME, QTYPE_A, 300, &[1, 1, 1, 1]);
        let reply = reply_to(
            QNAME,
            QTYPE_A,
            0x80,
            &[
                (0, answer.clone()),
                (1, rr(&[0xc0, 16], 2, 900, &AT_QNAME)),
                (2, rr(&AT_QNAME, QTYPE_A, 300, &[127, 0, 0, 1])),
            ],
        );
        let filtered = filter_reply(&query, &reply, &rebinding_filter(&[]), QNAME);
        assert_eq!(filtered.admitted, [(v4(1, 1, 1, 1), 300)]);
        assert_eq!(filtered.refused.len(), 1);
        let mut expected = reply[..QUESTION_END].to_vec();
        expected[8..12].copy_from_slice(&[0, 0, 0, 0]);
        expected.extend_from_slice(&answer);
        assert_eq!(filtered.reply, expected);
    }

    /// The operator's allowlist passes an internal answer only for the name
    /// it lists, as asked by the workload: not for another name, not through
    /// a CNAME to the listed name, and never for slirp4netns's resolver.
    /// An address the static allowlist admits passes for any name.
    #[test]
    fn dns_rebinding_filter_operator_exceptions_are_keyed_on_the_query() {
        let filter = rebinding_filter(&["git.corp.test", "10.0.2.0/24"]);
        let lookup = |qname: &str, records: &[(usize, Vec<u8>)]| {
            let query = build_query(0x4242, qname, QTYPE_A);
            let reply = reply_to(qname, QTYPE_A, 0x80, records);
            (reply.clone(), filter_reply(&query, &reply, &filter, qname))
        };
        let (reply, listed) = lookup(
            "git.corp.test",
            &[(0, rr(&AT_QNAME, QTYPE_A, 300, &[10, 20, 0, 5]))],
        );
        assert_eq!(listed.reply, reply);
        assert_eq!(listed.admitted, [(v4(10, 20, 0, 5), 300)]);
        assert_eq!(listed.operator_allowed.len(), 1);

        let (_, other) = lookup(
            "other.corp.test",
            &[(0, rr(&AT_QNAME, QTYPE_A, 300, &[10, 20, 0, 5]))],
        );
        assert_eq!(other.reply[3] & 0x0f, RCODE_REFUSED);

        // `evil.rebind.test` CNAME `git.corp.test` A 10.20.0.5.
        let cname = rr(&AT_QNAME, RTYPE_CNAME, 300, &encode_name("git.corp.test"));
        // The CNAME's RDATA follows the 18-byte question name, QTYPE and
        // QCLASS, and the CNAME's owner pointer and fixed fields.
        let at_git = [0xc0, (12 + 18 + 4 + 2 + 10) as u8];
        let (_, chained) = lookup(
            "evil.rebind.test",
            &[(0, cname), (0, rr(&at_git, QTYPE_A, 300, &[10, 20, 0, 5]))],
        );
        assert_eq!(chained.reply[3] & 0x0f, RCODE_REFUSED);
        assert_eq!(chained.admitted, []);

        let (_, slirp) = lookup(
            "git.corp.test",
            &[(0, rr(&AT_QNAME, QTYPE_A, 300, &[10, 0, 2, 3]))],
        );
        assert_eq!(slirp.reply[3] & 0x0f, RCODE_REFUSED);
        assert_eq!(slirp.operator_allowed, []);

        let (reply, admitted) = lookup(
            "any.rebind.test",
            &[(0, rr(&AT_QNAME, QTYPE_A, 300, &[10, 40, 3, 4]))],
        );
        assert_eq!(admitted.reply, reply);
        assert_eq!(admitted.admitted, [(v4(10, 40, 3, 4), 300)]);
    }

    /// A reply the filter cannot read whole is refused and admits nothing:
    /// counts promising absent records, an address of the wrong length, and
    /// a compression loop in a name the filter must rebuild.
    #[test]
    fn dns_rebinding_filter_refuses_unreadable_replies() {
        let query = build_query(0x4242, QNAME, QTYPE_A);
        let mut short = reply_to(
            QNAME,
            QTYPE_A,
            0x80,
            &[(0, rr(&AT_QNAME, QTYPE_A, 300, &[1, 1, 1, 1]))],
        );
        short[7] = 2;
        let long_a = reply_to(
            QNAME,
            QTYPE_A,
            0x80,
            &[(0, rr(&AT_QNAME, QTYPE_A, 300, &[1, 1, 1, 1, 0]))],
        );
        // The first answer's owner points at itself; the second, internal,
        // forces a rebuild that must read it.
        let looping = reply_to(
            QNAME,
            QTYPE_A,
            0x80,
            &[
                (
                    0,
                    rr(&[0xc0, QUESTION_END as u8], QTYPE_A, 300, &[1, 1, 1, 1]),
                ),
                (0, rr(&AT_QNAME, QTYPE_A, 300, &[10, 1, 2, 3])),
            ],
        );
        for reply in [short, long_a, looping] {
            let filtered = filter_reply(&query, &reply, &rebinding_filter(&[]), QNAME);
            assert!(filtered.malformed, "{reply:?}");
            assert_eq!(
                filtered.reply,
                build_error_response(&query, RCODE_REFUSED).unwrap()
            );
            assert_eq!(filtered.admitted, []);
        }
    }

    /// A rebuilt name longer than 255 bytes, or reached through a pointer
    /// into the header, is malformed.
    #[test]
    fn dns_rebinding_names_are_bounded() {
        let mut msg = vec![0u8; 12];
        for _ in 0..5 {
            msg.push(63);
            msg.extend_from_slice(&[b'a'; 63]);
        }
        msg.push(0);
        assert_eq!(read_name_labels(&msg, 12), None, "a 321-byte name");
        let header_pointer = [0u8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xc0, 2];
        assert_eq!(read_name_labels(&header_pointer, 12), None);
        let mut fine = vec![0u8; 12];
        fine.extend_from_slice(&encode_name("a.b"));
        fine.extend_from_slice(&[1, b'c', 0xc0, 12]);
        assert_eq!(
            read_name_labels(&fine, 17),
            Some(vec![b"c".to_vec(), b"a".to_vec(), b"b".to_vec()])
        );
    }

    /// REFUSED echoes the query's id and its one question.
    #[test]
    fn refused_response_shape() {
        let query = build_query(0xbeef, QNAME, QTYPE_AAAA);
        let resp = build_error_response(&query, RCODE_REFUSED).expect("a response");
        assert_eq!(&resp[..2], &[0xbe, 0xef]);
        assert_eq!(resp[2] & 0x80, 0x80);
        assert_eq!(resp[3] & 0x0f, RCODE_REFUSED);
        assert_eq!(&resp[4..12], &[0, 1, 0, 0, 0, 0, 0, 0]);
        assert_eq!(&resp[12..], &query[12..]);
    }

    /// Only the resolver's marked sockets reach the upstream's DNS port,
    /// even when an admitted range covers the upstream's address: the drop
    /// comes after the marked accepts and before every other accept.
    #[test]
    fn ruleset_drops_unmarked_traffic_to_the_upstream_dns_port() {
        let up: SocketAddr = "10.0.2.3:53".parse().unwrap();
        let covering = EgressNetwork::new(v4(10, 0, 0, 0), 8).expect("valid range");
        let r = build_dynamic_egress_nft_ruleset(up, RESOLVER_FW_MARK, &[covering]);
        let at = |rule: &str| r.find(rule).unwrap_or_else(|| panic!("no {rule:?} in\n{r}"));
        let marked = at("meta mark 0x1 ip daddr 10.0.2.3 tcp dport 53 accept");
        let udp_drop = at("    ip daddr 10.0.2.3 udp dport 53 drop\n");
        let tcp_drop = at("    ip daddr 10.0.2.3 tcp dport 53 drop\n");
        let range = at("ip daddr 10.0.0.0/8 accept");
        let sets = at("ip daddr @allowed_egress accept");
        assert!(
            marked < udp_drop && udp_drop < tcp_drop && tcp_drop < range && range < sets,
            "{r}"
        );
    }
}
