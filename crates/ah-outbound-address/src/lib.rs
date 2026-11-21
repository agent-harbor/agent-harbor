// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! **The server's outbound address policy**: which network destinations a
//! server-side fetch of a URL someone else supplied may reach
//! (`specs/Hosted-Tenant-Isolation.md` § "The server's network position").
//!
//! When the server fetches a URL a tenant (or an organization admin) supplied
//! — a workspace feed sweep or a repository fetcher round of a tenant's
//! repository (`ah-repository-fetcher`, used by `ah_rest_server::workspace_feed`),
//! the GitLab install flow's token exchange
//! (`ah_rest_server::handlers::gitlab_oauth`) — the request leaves from the server's
//! network position, which reaches what no tenant should: loopback services,
//! the private network the server runs in, an internal anonymous Git server,
//! the cloud instance-metadata service at `169.254.169.254`. A fetch that
//! lets the supplier choose the destination is a server-side request forgery
//! (SSRF) gadget unless the destination is vetted first.
//!
//! This module is the one place that decides it:
//!
//! * [`non_global_reason`] classifies an address as globally routable or not,
//!   against the IANA special-purpose address registries
//!   (<https://www.iana.org/assignments/iana-ipv4-special-registry/>,
//!   <https://www.iana.org/assignments/iana-ipv6-special-registry/>), with the
//!   IPv6 forms that embed an IPv4 address (IPv4-mapped, IPv4-compatible,
//!   NAT64 and 6to4) judged by the address they embed, and any other IPv6
//!   address outside the global unicast space `2000::/3` refused;
//! * [`OutboundAllowList`] is the operator's exception list: host names, and
//!   addresses or CIDR networks, a fetch may reach although they are not
//!   global (an operator's own internal forge);
//! * [`vet_host`] resolves a host through a [`HostResolver`] and refuses it
//!   when **any** of its addresses is non-global and not allow-listed. The
//!   caller must then connect to the addresses it returns and nothing else
//!   (it *pins* the connection), or a DNS answer that changes between the
//!   check and the connection — DNS rebinding — would bypass the check.
//!
//! The policy lives in its own crate (it was `ah_rest_server::outbound_address`,
//! which still re-exports it) so the repository state fetcher can vet its
//! multi-tenant fetches with it without depending on the REST server.
//!
//! Std's `Ipv4Addr::is_global` / `Ipv6Addr::is_global` are still unstable
//! (<https://github.com/rust-lang/rust/issues/27709>), hence the classifier
//! here.

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, ToSocketAddrs};

/// Why `ip` is not a globally routable unicast address, or `None` when it is.
///
/// The reason is a short noun phrase ("loopback address") a refusal quotes.
///
/// Conservative where the registry is fine-grained: the whole of
/// `192.0.0.0/24` and `2001::/23` (IETF protocol assignments) are treated as
/// non-global although a few anycast entries in them are global, because no
/// repository or forge is served from them.
pub fn non_global_reason(ip: IpAddr) -> Option<&'static str> {
    match ip {
        IpAddr::V4(v4) => non_global_v4_reason(v4),
        IpAddr::V6(v6) => non_global_v6_reason(v6),
    }
}

/// Whether `ip` is a globally routable unicast address
/// ([`non_global_reason`] is `None`).
pub fn is_global(ip: IpAddr) -> bool {
    non_global_reason(ip).is_none()
}

/// Whether `ip` lies in `network/prefix` (both of the same family).
fn v4_in(ip: Ipv4Addr, network: [u8; 4], prefix: u32) -> bool {
    let mask = u32::MAX.checked_shl(32 - prefix).unwrap_or(0);
    (u32::from(ip) & mask) == (u32::from(Ipv4Addr::from(network)) & mask)
}

fn v6_in(ip: Ipv6Addr, network: Ipv6Addr, prefix: u32) -> bool {
    let mask = u128::MAX.checked_shl(128 - prefix).unwrap_or(0);
    (u128::from(ip) & mask) == (u128::from(network) & mask)
}

fn non_global_v4_reason(ip: Ipv4Addr) -> Option<&'static str> {
    // Ordered most specific first: `169.254.169.254` before `169.254/16`.
    const RANGES: &[([u8; 4], u32, &str)] = &[
        (
            [169, 254, 169, 254],
            32,
            "the cloud instance-metadata address",
        ),
        ([0, 0, 0, 0], 8, "\"this network\" (0.0.0.0/8) address"),
        ([10, 0, 0, 0], 8, "private (RFC 1918) address"),
        (
            [100, 64, 0, 0],
            10,
            "carrier-grade NAT shared (100.64.0.0/10) address",
        ),
        ([127, 0, 0, 0], 8, "loopback address"),
        ([169, 254, 0, 0], 16, "link-local address"),
        ([172, 16, 0, 0], 12, "private (RFC 1918) address"),
        (
            [192, 0, 0, 0],
            24,
            "IETF protocol assignment (192.0.0.0/24) address",
        ),
        ([192, 0, 2, 0], 24, "documentation (TEST-NET-1) address"),
        ([192, 88, 99, 0], 24, "6to4 relay anycast address"),
        ([192, 168, 0, 0], 16, "private (RFC 1918) address"),
        ([198, 18, 0, 0], 15, "benchmarking (198.18.0.0/15) address"),
        ([198, 51, 100, 0], 24, "documentation (TEST-NET-2) address"),
        ([203, 0, 113, 0], 24, "documentation (TEST-NET-3) address"),
        ([224, 0, 0, 0], 4, "multicast address"),
        ([255, 255, 255, 255], 32, "broadcast address"),
        ([240, 0, 0, 0], 4, "reserved (240.0.0.0/4) address"),
    ];
    RANGES
        .iter()
        .find(|(network, prefix, _)| v4_in(ip, *network, *prefix))
        .map(|(_, _, reason)| *reason)
}

fn non_global_v6_reason(ip: Ipv6Addr) -> Option<&'static str> {
    if ip.is_unspecified() {
        return Some("unspecified address");
    }
    if ip.is_loopback() {
        return Some("loopback address");
    }
    // An IPv4-mapped address (`::ffff:a.b.c.d`) is how a dual-stack socket
    // spells an IPv4 destination: it reaches exactly the IPv4 address.
    if let Some(v4) = ip.to_ipv4_mapped() {
        return non_global_v4_reason(v4);
    }
    let segments = ip.segments();
    let embedded_v4 = |high: u16, low: u16| {
        Ipv4Addr::new((high >> 8) as u8, high as u8, (low >> 8) as u8, low as u8)
    };
    // NAT64 well-known prefix `64:ff9b::/96` (RFC 6052): a translator
    // reaches the embedded IPv4 address, so it is judged by that.
    if v6_in(ip, Ipv6Addr::new(0x64, 0xff9b, 0, 0, 0, 0, 0, 0), 96) {
        return non_global_v4_reason(embedded_v4(segments[6], segments[7]));
    }
    // 6to4 `2002::/16` (RFC 3056) embeds the IPv4 address in bits 16..48.
    if v6_in(ip, Ipv6Addr::new(0x2002, 0, 0, 0, 0, 0, 0, 0), 16) {
        return non_global_v4_reason(embedded_v4(segments[1], segments[2]))
            .map(|_| "6to4 address embedding a non-global IPv4 address");
    }
    const RANGES: &[(Ipv6Addr, u32, &str)] = &[
        // `::/96` less `::` and `::1` (handled above): the deprecated
        // IPv4-compatible form (RFC 4291 §2.5.5.1), routed nowhere.
        (
            Ipv6Addr::new(0, 0, 0, 0, 0, 0, 0, 0),
            96,
            "deprecated IPv4-compatible IPv6 address",
        ),
        (
            Ipv6Addr::new(0x64, 0xff9b, 1, 0, 0, 0, 0, 0),
            48,
            "local-use NAT64 (64:ff9b:1::/48) address",
        ),
        (
            Ipv6Addr::new(0x100, 0, 0, 0, 0, 0, 0, 0),
            64,
            "discard-only (100::/64) address",
        ),
        (
            Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 0),
            32,
            "documentation (2001:db8::/32) address",
        ),
        (
            Ipv6Addr::new(0x2001, 0, 0, 0, 0, 0, 0, 0),
            23,
            "IETF protocol assignment (2001::/23, Teredo included) address",
        ),
        (
            Ipv6Addr::new(0x3fff, 0, 0, 0, 0, 0, 0, 0),
            20,
            "documentation (3fff::/20) address",
        ),
        (
            Ipv6Addr::new(0x5f00, 0, 0, 0, 0, 0, 0, 0),
            16,
            "segment-routing SID (5f00::/16) address",
        ),
        (
            Ipv6Addr::new(0xfc00, 0, 0, 0, 0, 0, 0, 0),
            7,
            "unique-local (fc00::/7) address",
        ),
        (
            Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 0),
            10,
            "link-local address",
        ),
        (
            Ipv6Addr::new(0xfec0, 0, 0, 0, 0, 0, 0, 0),
            10,
            "deprecated site-local address",
        ),
        (
            Ipv6Addr::new(0xff00, 0, 0, 0, 0, 0, 0, 0),
            8,
            "multicast address",
        ),
    ];
    if let Some((_, _, reason)) =
        RANGES.iter().find(|(network, prefix, _)| v6_in(ip, *network, *prefix))
    {
        return Some(reason);
    }
    // Every global unicast allocation IANA has made lies in `2000::/3`
    // (<https://www.iana.org/assignments/ipv6-address-space/>); the rest of
    // the space is reserved or unassigned, and parts of it embed IPv4
    // addresses in ways the ranges above do not name (the SIIT
    // `::ffff:0:a.b.c.d` form, say). Refused rather than enumerated.
    if !v6_in(ip, Ipv6Addr::new(0x2000, 0, 0, 0, 0, 0, 0, 0), 3) {
        return Some("address outside the global unicast space (2000::/3)");
    }
    None
}

/// One entry of an [`OutboundAllowList`].
#[derive(Debug, Clone, PartialEq, Eq)]
enum AllowEntry {
    /// A host name, lower-case and without a trailing dot: a URL naming
    /// exactly this host may reach whatever it resolves to.
    Host(String),
    /// An address network: a non-global address inside it may be reached,
    /// whatever host name led to it.
    Network { network: IpAddr, prefix: u8 },
}

/// The operator's exceptions to the outbound address policy: host names,
/// addresses and CIDR networks a vetted fetch may reach although they are not
/// globally routable. Empty by default — then only global addresses are
/// reached.
///
/// Each entry is one of
///
/// * a host name (`git.internal.example`), matched exactly and
///   case-insensitively against the URL's host: the host is trusted with
///   whatever it resolves to;
/// * an IP address (`10.1.2.3`, `fd00::5`), the network of that one address;
/// * a CIDR network (`10.0.0.0/8`, `fd00::/8`).
///
/// No wildcards: an allow-listed name is an operator's statement about one
/// host, and a pattern would let a tenant mint names under it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OutboundAllowList {
    entries: Vec<AllowEntry>,
}

impl OutboundAllowList {
    /// The empty list: only global addresses are reachable.
    pub fn none() -> Self {
        Self::default()
    }

    /// Parse the configured entries (see the type documentation); the error
    /// names the first malformed entry.
    pub fn parse<S: AsRef<str>>(entries: &[S]) -> Result<Self, String> {
        let mut parsed = Vec::with_capacity(entries.len());
        for entry in entries {
            parsed.push(parse_entry(entry.as_ref())?);
        }
        Ok(Self { entries: parsed })
    }

    /// Whether the list is empty.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Whether the host name `host` is allow-listed by name.
    pub fn permits_host(&self, host: &str) -> bool {
        let host = normalize_host(host);
        self.entries
            .iter()
            .any(|entry| matches!(entry, AllowEntry::Host(name) if *name == host))
    }

    /// Whether `ip` lies in an allow-listed network. An IPv4-mapped IPv6
    /// address is matched as the IPv4 address it is.
    pub fn permits_addr(&self, ip: IpAddr) -> bool {
        let ip = ip.to_canonical();
        self.entries.iter().any(|entry| match (entry, ip) {
            (
                AllowEntry::Network {
                    network: IpAddr::V4(network),
                    prefix,
                },
                IpAddr::V4(ip),
            ) => v4_in(ip, network.octets(), u32::from(*prefix)),
            (
                AllowEntry::Network {
                    network: IpAddr::V6(network),
                    prefix,
                },
                IpAddr::V6(ip),
            ) => v6_in(ip, *network, u32::from(*prefix)),
            _ => false,
        })
    }
}

impl fmt::Display for OutboundAllowList {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let rendered: Vec<String> = self
            .entries
            .iter()
            .map(|entry| match entry {
                AllowEntry::Host(name) => name.clone(),
                AllowEntry::Network { network, prefix } => format!("{network}/{prefix}"),
            })
            .collect();
        write!(f, "[{}]", rendered.join(", "))
    }
}

fn normalize_host(host: &str) -> String {
    host.trim_end_matches('.').to_ascii_lowercase()
}

fn parse_entry(raw: &str) -> Result<AllowEntry, String> {
    let entry = raw.trim();
    let invalid = |why: &str| Err(format!("allow-list entry {raw:?} {why}"));
    if entry.is_empty() {
        return invalid("is empty");
    }
    if let Some((address, prefix)) = entry.split_once('/') {
        let Ok(network) = address.parse::<IpAddr>() else {
            return invalid("is not an address network (`<address>/<prefix>`)");
        };
        let max = if network.is_ipv4() { 32 } else { 128 };
        let Ok(prefix) = prefix.parse::<u8>() else {
            return invalid("has a prefix length that is not a number");
        };
        if prefix > max {
            return invalid("has a prefix length longer than the address");
        }
        let canonical = network.to_canonical();
        if canonical.is_ipv4() && network.is_ipv6() {
            // `::ffff:a.b.c.d/n` names the IPv4 network `a.b.c.d/(n-96)`. A
            // shorter prefix reaches past the IPv4-mapped block; clamping it
            // would silently admit every IPv4 address.
            if prefix < 96 {
                return invalid("is an IPv4-mapped network with a prefix shorter than 96");
            }
            return Ok(AllowEntry::Network {
                network: canonical,
                prefix: prefix - 96,
            });
        }
        return Ok(AllowEntry::Network { network, prefix });
    }
    // A bracketed IPv6 literal, as URLs spell it, is accepted too.
    let unbracketed = entry.strip_prefix('[').and_then(|e| e.strip_suffix(']')).unwrap_or(entry);
    if let Ok(address) = unbracketed.parse::<IpAddr>() {
        let address = address.to_canonical();
        return Ok(AllowEntry::Network {
            network: address,
            prefix: if address.is_ipv4() { 32 } else { 128 },
        });
    }
    let host = normalize_host(entry);
    let label_ok = |label: &str| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    };
    if host.is_empty() || host.len() > 253 || !host.split('.').all(label_ok) {
        return invalid("is neither a host name, an IP address nor a CIDR network");
    }
    // A name whose last label is numeric (`127.1`, `0x7f.1`, `2130706433`)
    // is an IPv4 address to the URL parser (WHATWG "ends in a number"), so
    // it can never match a URL's host by name: refuse it rather than accept
    // an entry that admits nothing. Spell the address in dotted-quad form.
    let last = host.rsplit('.').next().unwrap_or_default();
    let numeric = last.bytes().all(|b| b.is_ascii_digit())
        || last
            .strip_prefix("0x")
            .is_some_and(|hex| hex.bytes().all(|b| b.is_ascii_hexdigit()));
    if numeric {
        return invalid("is a numeric IPv4 spelling; write the address in dotted-quad form");
    }
    Ok(AllowEntry::Host(host))
}

/// How a host name becomes addresses: the system resolver in production, a
/// fixed table in the tests that need a name to resolve somewhere the
/// system's resolver would not send it (DNS rebinding cannot be staged with
/// the system resolver).
pub trait HostResolver: Send + Sync {
    /// Every address `host` resolves to for `port`.
    fn resolve(&self, host: &str, port: u16) -> std::io::Result<Vec<IpAddr>>;
}

/// The system resolver (`getaddrinfo`), through [`ToSocketAddrs`].
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemResolver;

impl HostResolver for SystemResolver {
    fn resolve(&self, host: &str, port: u16) -> std::io::Result<Vec<IpAddr>> {
        let mut addresses: Vec<IpAddr> =
            (host, port).to_socket_addrs()?.map(|address| address.ip()).collect();
        addresses.dedup();
        Ok(addresses)
    }
}

/// Vet the destination `host` (as a parsed URL names it) on `port`: the
/// addresses a connection may use, or why none may.
///
/// An IP literal is its own address. A host name is resolved through
/// `resolver`; it is refused when it resolves to nothing, or when **any**
/// address is non-global ([`non_global_reason`]) and not in `allow` — a name
/// with one public and one internal address is refused, since the
/// connection could use either. A host name `allow` names is trusted with
/// all its addresses.
///
/// The caller must connect to the returned addresses only (see the module
/// documentation): resolving the name again when connecting would let a DNS
/// answer that changed since this check reach a refused address.
pub fn vet_host<S: AsRef<str>>(
    host: &url::Host<S>,
    port: u16,
    allow: &OutboundAllowList,
    resolver: &dyn HostResolver,
) -> Result<Vec<IpAddr>, String> {
    let (name, addresses) = match host {
        url::Host::Ipv4(v4) => (v4.to_string(), vec![IpAddr::V4(*v4)]),
        url::Host::Ipv6(v6) => (format!("[{v6}]"), vec![IpAddr::V6(*v6)]),
        url::Host::Domain(domain) => {
            let domain = domain.as_ref();
            let addresses = resolver
                .resolve(domain, port)
                .map_err(|error| format!("host {domain} does not resolve: {error}"))?;
            if addresses.is_empty() {
                return Err(format!("host {domain} resolves to no address"));
            }
            if allow.permits_host(domain) {
                return Ok(addresses);
            }
            (domain.to_string(), addresses)
        }
    };
    for address in &addresses {
        if allow.permits_addr(*address) {
            continue;
        }
        if let Some(reason) = non_global_reason(*address) {
            return Err(format!(
                "host {name} resolves to {address} ({reason}), which this server does not \
                 fetch from unless its operator allow-lists the host or network"
            ));
        }
    }
    Ok(addresses)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn ip(s: &str) -> IpAddr {
        s.parse().expect("address")
    }

    /// Every IPv4 special-purpose range the policy refuses, by a
    /// representative address (and its edges where the prefix is odd).
    #[test]
    #[serial_test::parallel(env)]
    fn ipv4_special_purpose_ranges_are_not_global() {
        for (address, reason) in [
            ("0.0.0.0", "this network"),
            ("0.255.255.255", "this network"),
            ("10.0.0.1", "RFC 1918"),
            ("10.255.255.255", "RFC 1918"),
            ("100.64.0.1", "carrier-grade NAT"),
            ("100.127.255.255", "carrier-grade NAT"),
            ("127.0.0.1", "loopback"),
            ("127.255.0.9", "loopback"),
            ("169.254.169.254", "instance-metadata"),
            ("169.254.0.1", "link-local"),
            ("172.16.0.1", "RFC 1918"),
            ("172.31.255.255", "RFC 1918"),
            ("192.0.0.8", "IETF protocol"),
            ("192.0.2.1", "TEST-NET-1"),
            ("192.88.99.1", "6to4 relay"),
            ("192.168.1.1", "RFC 1918"),
            ("198.18.0.1", "benchmarking"),
            ("198.19.255.255", "benchmarking"),
            ("198.51.100.7", "TEST-NET-2"),
            ("203.0.113.9", "TEST-NET-3"),
            ("224.0.0.1", "multicast"),
            ("239.255.255.255", "multicast"),
            ("240.0.0.1", "reserved"),
            ("255.255.255.255", "broadcast"),
        ] {
            let got = non_global_reason(ip(address));
            assert!(
                got.is_some_and(|r| r.contains(reason)),
                "{address}: {got:?} (expected {reason})"
            );
        }
    }

    /// The neighbours of the refused IPv4 ranges are global.
    #[test]
    #[serial_test::parallel(env)]
    fn ipv4_public_addresses_are_global() {
        for address in [
            "1.1.1.1",
            "8.8.8.8",
            "9.255.255.255",
            "11.0.0.0",
            "100.63.255.255",
            "100.128.0.0",
            "126.255.255.255",
            "128.0.0.0",
            "169.253.255.255",
            "169.255.0.0",
            "172.15.255.255",
            "172.32.0.0",
            "192.0.1.0",
            "192.0.3.0",
            "192.167.255.255",
            "192.169.0.0",
            "198.17.255.255",
            "198.20.0.0",
            "223.255.255.255",
            "140.82.112.3",
        ] {
            assert_eq!(non_global_reason(ip(address)), None, "{address}");
        }
    }

    /// IPv6 special-purpose ranges, and the forms that embed an IPv4
    /// address, which are judged by the embedded address.
    #[test]
    #[serial_test::parallel(env)]
    fn ipv6_special_purpose_ranges_and_embedded_ipv4_forms_are_not_global() {
        for (address, reason) in [
            ("::", "unspecified"),
            ("::1", "loopback"),
            ("::ffff:127.0.0.1", "loopback"),
            ("::ffff:169.254.169.254", "instance-metadata"),
            ("::ffff:10.0.0.1", "RFC 1918"),
            ("::ffff:100.64.0.1", "carrier-grade NAT"),
            ("::127.0.0.1", "IPv4-compatible"),
            ("::8.8.8.8", "IPv4-compatible"),
            ("64:ff9b::7f00:1", "loopback"),
            ("64:ff9b::a9fe:a9fe", "instance-metadata"),
            ("64:ff9b:1::1", "local-use NAT64"),
            ("100::1", "discard-only"),
            ("2001::1", "Teredo"),
            ("2001:2::1", "IETF protocol"),
            ("2001:db8::1", "documentation"),
            ("2002:7f00:1::1", "6to4"),
            ("2002:c0a8:101::1", "6to4"),
            ("3fff::1", "documentation"),
            ("5f00::1", "segment-routing"),
            ("fc00::1", "unique-local"),
            ("fd00:ec2::254", "unique-local"),
            ("fe80::1", "link-local"),
            ("febf::1", "link-local"),
            ("fec0::1", "site-local"),
            ("ff02::1", "multicast"),
            ("ff0e::1", "multicast"),
        ] {
            let got = non_global_reason(ip(address));
            assert!(
                got.is_some_and(|r| r.contains(reason)),
                "{address}: {got:?} (expected {reason})"
            );
        }
    }

    /// Public IPv6 addresses, and embedded-IPv4 forms of public IPv4
    /// addresses, are global.
    #[test]
    #[serial_test::parallel(env)]
    fn ipv6_public_addresses_are_global() {
        for address in [
            "2606:4700:4700::1111",
            "2a00:1450:4001::200e",
            "::ffff:8.8.8.8",
            "64:ff9b::808:808",
            "2002:808:808::1",
            "2001:200::1",
            "2620:fe::fe",
            "3ffe::1",
        ] {
            assert_eq!(non_global_reason(ip(address)), None, "{address}");
        }
    }

    /// Outside `2000::/3`, addresses the special-purpose ranges do not name
    /// are refused too: reserved and unassigned space, the SIIT
    /// IPv4-translated form included.
    #[test]
    #[serial_test::parallel(env)]
    fn ipv6_outside_global_unicast_is_not_global() {
        for address in [
            "::ffff:0:7f00:1",
            "::1:0:0:1",
            "200::1",
            "4000::1",
            "e000::1",
            "fbff::1",
        ] {
            let got = non_global_reason(ip(address));
            assert!(
                got.is_some_and(|r| r.contains("2000::/3")),
                "{address}: {got:?}"
            );
        }
    }

    /// Entries parse as host names, single addresses or CIDR networks; a
    /// malformed one is refused with its text.
    #[test]
    #[serial_test::parallel(env)]
    fn allow_list_entries_parse_and_match() {
        let list = OutboundAllowList::parse(&[
            "Git.Internal.Example.",
            "10.20.0.0/16",
            "127.0.0.1",
            "[fd00::5]",
            "::ffff:192.168.7.0/120",
        ])
        .expect("parse");
        assert!(list.permits_host("git.internal.example"));
        assert!(list.permits_host("GIT.internal.example."));
        assert!(!list.permits_host("other.internal.example"));
        assert!(!list.permits_host("internal.example"));
        assert!(list.permits_addr(ip("10.20.3.4")));
        assert!(!list.permits_addr(ip("10.21.0.1")));
        assert!(list.permits_addr(ip("127.0.0.1")));
        assert!(!list.permits_addr(ip("127.0.0.2")));
        assert!(list.permits_addr(ip("::ffff:127.0.0.1")), "mapped form");
        assert!(list.permits_addr(ip("fd00::5")));
        assert!(!list.permits_addr(ip("fd00::6")));
        assert!(list.permits_addr(ip("192.168.7.200")), "mapped CIDR");
        assert!(!list.permits_addr(ip("192.168.8.1")));
        assert_eq!(
            list.to_string(),
            "[git.internal.example, 10.20.0.0/16, 127.0.0.1/32, fd00::5/128, 192.168.7.0/24]"
        );

        for bad in [
            "",
            "10.0.0.0/33",
            "fd00::/129",
            "10.0.0.0/x",
            "nope/8",
            "a b",
            "*.example",
            // Numeric IPv4 spellings a URL parser reads as addresses.
            "127.1",
            "2130706433",
            "0x7f.1",
            // Would clamp to 0.0.0.0/0 and admit every IPv4 address.
            "::ffff:0.0.0.0/80",
        ] {
            let error = OutboundAllowList::parse(&[bad]).expect_err(bad);
            assert!(error.contains(&format!("{bad:?}")), "{error}");
        }
    }

    struct Table(BTreeMap<&'static str, Vec<IpAddr>>);

    impl HostResolver for Table {
        fn resolve(&self, host: &str, _port: u16) -> std::io::Result<Vec<IpAddr>> {
            self.0
                .get(host)
                .cloned()
                .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "no such host"))
        }
    }

    /// `vet_host` refuses a literal or a name with any non-global address
    /// unless allow-listed, accepts global ones, and trusts an allow-listed
    /// name with all its addresses.
    #[test]
    #[serial_test::parallel(env)]
    fn vet_host_refuses_any_non_global_address_unless_allow_listed() {
        let resolver = Table(BTreeMap::from([
            ("public.example", vec![ip("140.82.112.3")]),
            ("mixed.example", vec![ip("140.82.112.3"), ip("10.0.0.7")]),
            ("metadata.example", vec![ip("169.254.169.254")]),
            ("forge.internal", vec![ip("10.9.9.9")]),
            ("empty.example", vec![]),
        ]));
        let none = OutboundAllowList::none();
        let domain = url::Host::Domain;

        assert_eq!(
            vet_host(&domain("public.example"), 443, &none, &resolver),
            Ok(vec![ip("140.82.112.3")])
        );
        let error = vet_host(&domain("mixed.example"), 443, &none, &resolver).unwrap_err();
        assert!(error.contains("10.0.0.7 (private"), "{error}");
        let error = vet_host(&domain("metadata.example"), 80, &none, &resolver).unwrap_err();
        assert!(error.contains("instance-metadata"), "{error}");
        let error = vet_host(&domain("nowhere.example"), 80, &none, &resolver).unwrap_err();
        assert!(error.contains("does not resolve"), "{error}");
        let error = vet_host(&domain("empty.example"), 80, &none, &resolver).unwrap_err();
        assert!(error.contains("resolves to no address"), "{error}");
        let error = vet_host(
            &url::Host::<&str>::Ipv4("127.0.0.1".parse().unwrap()),
            80,
            &none,
            &resolver,
        )
        .unwrap_err();
        assert!(error.contains("127.0.0.1 (loopback address)"), "{error}");
        let error = vet_host(
            &url::Host::<&str>::Ipv6("::ffff:169.254.169.254".parse().unwrap()),
            80,
            &none,
            &resolver,
        )
        .unwrap_err();
        assert!(error.contains("instance-metadata"), "{error}");

        let by_name = OutboundAllowList::parse(&["forge.internal"]).unwrap();
        assert_eq!(
            vet_host(&domain("forge.internal"), 443, &by_name, &resolver),
            Ok(vec![ip("10.9.9.9")])
        );
        // Allowing a name does not allow its address to other names.
        assert!(vet_host(&domain("mixed.example"), 443, &by_name, &resolver).is_err());
        let by_network = OutboundAllowList::parse(&["10.0.0.0/8"]).unwrap();
        assert!(vet_host(&domain("mixed.example"), 443, &by_network, &resolver).is_ok());
        assert!(vet_host(&domain("metadata.example"), 443, &by_network, &resolver).is_err());
    }
}
