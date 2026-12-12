// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The DNS-rebinding defence of the in-netns filtering resolver (EX8b):
//! which A/AAAA answers for an **allowed** name the resolver refuses.
//!
//! The resolver admits the addresses an allowed name resolves to. Many of
//! those names are declared by third-party Extensions, whose publishers
//! control the names' DNS: such a name can resolve to an address inside the
//! networks the host reaches ("DNS rebinding"), and the sandbox would then
//! connect there. The targets are a private range, the cloud
//! instance-metadata service at `169.254.169.254`, a service on the host's
//! own LAN, or slirp4netns's resolver `10.0.2.3`, which forwards to the
//! host's resolver: admitting it reopens unfiltered DNS. So an answer is
//! **internal**, and refused, when it lies in
//!
//! - a range the IANA IPv4 and IPv6 Special-Purpose Address Registries do
//!   not mark globally reachable, multicast, or IPv6 space outside `2000::/3`
//!   (the classifier [`ah_outbound_address::non_global_reason`], shared with
//!   the server's outbound fetches; it judges the IPv6 forms that embed an
//!   IPv4 address, IPv4-mapped among them, by the embedded address);
//! - a network of one of the host's own interfaces, found by the launcher
//!   before it forks ([`host_interface_networks`]): only that side of the
//!   fork sees the host's interfaces, and slirp4netns's traffic leaves from
//!   them. An IPv6 address that embeds an IPv4 one is judged by both;
//! - slirp4netns's own network ([`SLIRP_NETWORK`]: its gateway `10.0.2.2`,
//!   which reaches the host's loopback, and its resolver `10.0.2.3`).
//!
//! Nothing admits slirp4netns's network, nor what slirp4netns's host-reach
//! policy never opens whatever a launch admits (SEC-464): a loopback,
//! unspecified or link-local address and the cloud metadata services, in
//! any IPv6 form that embeds one. An internal answer passes in two cases
//! only:
//!
//! - the launch's static allowlist already admits that address (an address
//!   range or a pre-resolved address of the launch): the sandbox reaches it
//!   either way, so the answer widens nothing, and refusing it would only
//!   break resolving the name;
//! - the queried name, or the address's network, is a **private
//!   destination** of the launch, the one list slirp4netns's host-reach
//!   policy admits too ([`ProcessManager::with_private_destinations`], the
//!   user's `sandbox-private-destinations.toml`, and the launcher's
//!   host-reach admissions; see `exception_entries`). They come from the
//!   user's sealed configuration and the launcher, never from an Extension,
//!   and are checked as [`OutboundAllowList`] entries: exact host names,
//!   addresses and CIDR networks, never a wildcard or a `/0`. Each such pass
//!   is logged.
//!
//! Nothing an Extension, the agent or a runtime egress grant (EG0
//! `AddHost`) controls reaches this filter: they widen the resolver's *name*
//! allowlist ([`AllowlistMatcher`]), which only decides whether a name is
//! resolved at all.
//!
//! The resolver applies the verdicts in [`filter_reply`]: refused records
//! are dropped from the answer the guest receives and are never added to
//! the nftables sets, and a lookup left with no address is answered
//! `REFUSED`.
//!
// The link targets are absolute: this module also has outer docs in
// `process/mod.rs`, and rustdoc then resolves these lines from `process`.
//! [`host_interface_networks`]: crate::process::dns_rebinding::host_interface_networks
//! [`SLIRP_NETWORK`]: crate::process::dns_rebinding::SLIRP_NETWORK
//! [`ProcessManager::with_private_destinations`]: crate::process::ProcessManager::with_private_destinations
//! [`OutboundAllowList`]: ah_outbound_address::OutboundAllowList
//! [`AllowlistMatcher`]: crate::process::dns_filter::AllowlistMatcher
//! [`filter_reply`]: crate::process::dns_filter::filter_reply

use std::net::{IpAddr, Ipv4Addr};

use ah_outbound_address::{OutboundAllowList, non_global_reason};

use super::slirp4netns_host_reach::{Refusal, classify};
use super::{EgressNetwork, PrivateDestination};

/// slirp4netns's network inside the sandbox's network namespace: its default
/// `--cidr` (`10.0.2.0/24`), which `ProcessManager::spawn_slirp4netns_with_fd`
/// does not change. It holds the gateway [`super::SLIRP_HOST_ADDR`]
/// (`10.0.2.2`, the host's loopback when host loopback ports are named), the
/// resolver `10.0.2.3` the filtering resolver forwards to, and the guest's
/// own `10.0.2.100` (<https://github.com/rootless-containers/slirp4netns>,
/// "Default configuration").
pub const SLIRP_NETWORK: (Ipv4Addr, u8) = (Ipv4Addr::new(10, 0, 2, 0), 24);

/// An internal address range found at run time, and what it is (for the
/// log line of a refusal).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct InternalNetwork {
    /// The range.
    pub network: EgressNetwork,
    /// What it is, e.g. `host network (eth0)`.
    pub what: String,
}

/// What the resolver's rebinding filter takes from the launch, beside the
/// static IANA ranges.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RebindingPolicy {
    /// The networks of the host's interfaces ([`host_interface_networks`]).
    pub host_networks: Vec<InternalNetwork>,
    /// The ranges the launch's static egress allowlist admits whole
    /// (`ProcessManager::egress_admitted`): an internal answer inside one
    /// widens nothing.
    pub statically_admitted: Vec<EgressNetwork>,
    /// The operator's internal-answer allowlist, unparsed
    /// ([`OutboundAllowList`] syntax).
    pub operator_allowlist: Vec<String>,
}

/// Why the filter passed or refused one answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AnswerVerdict {
    /// A globally reachable address.
    Public,
    /// Internal, but the launch's static allowlist already admits it.
    AlreadyAdmitted {
        /// What makes it internal.
        internal: String,
    },
    /// Internal, and the operator's allowlist names the queried host or
    /// the address's network.
    OperatorAllowed {
        /// What makes it internal.
        internal: String,
    },
    /// Internal: dropped from the answer and never admitted.
    Refused {
        /// What makes it internal.
        internal: String,
    },
}

impl AnswerVerdict {
    /// Whether the answer is passed to the guest and admitted.
    pub fn passes(&self) -> bool {
        !matches!(self, Self::Refused { .. })
    }
}

/// The resolver's rebinding filter: a [`RebindingPolicy`] with the operator's
/// allowlist parsed.
#[derive(Debug, Clone)]
pub struct AnswerFilter {
    host_networks: Vec<InternalNetwork>,
    statically_admitted: Vec<EgressNetwork>,
    operator: OutboundAllowList,
}

impl AnswerFilter {
    /// Build the filter.
    ///
    /// # Errors
    ///
    /// The operator's allowlist names a malformed entry (a wildcard among
    /// them: see [`OutboundAllowList`]).
    pub fn new(policy: &RebindingPolicy) -> Result<Self, String> {
        Ok(Self {
            host_networks: policy.host_networks.clone(),
            statically_admitted: policy.statically_admitted.clone(),
            operator: parse_operator_allowlist(&policy.operator_allowlist)?,
        })
    }

    /// The operator's allowlist, for the resolver's start-up log line.
    pub fn operator_allowlist(&self) -> &OutboundAllowList {
        &self.operator
    }

    /// Judge the answer `ip` to a lookup of `qname`.
    ///
    /// slirp4netns's network, and what no admission opens (a loopback,
    /// unspecified or link-local address, a cloud metadata service), are
    /// refused before anything else is consulted; then a public address
    /// passes; an internal one passes only when the static allowlist already
    /// admits it or the launch's private destinations name the queried host
    /// or the address's network.
    pub fn judge(&self, qname: &str, ip: IpAddr) -> AnswerVerdict {
        let embedded = embedded_ipv4(ip).map(IpAddr::V4);
        if let Some(internal) =
            slirp_network_reason(ip).or_else(|| embedded.and_then(slirp_network_reason))
        {
            return AnswerVerdict::Refused { internal };
        }
        if let Some(what) = never_admitted(ip).or_else(|| embedded.and_then(never_admitted)) {
            return AnswerVerdict::Refused {
                internal: format!("{what}, which no admission opens"),
            };
        }
        let Some(internal) = self.internal_reason(ip, embedded) else {
            return AnswerVerdict::Public;
        };
        if self.statically_admitted.iter().any(|network| network.contains(ip)) {
            return AnswerVerdict::AlreadyAdmitted { internal };
        }
        if self.operator.permits_host(qname) || self.operator.permits_addr(ip) {
            return AnswerVerdict::OperatorAllowed { internal };
        }
        AnswerVerdict::Refused { internal }
    }

    /// What makes `ip` internal: a special-purpose range, or a host network
    /// it (or the IPv4 address it embeds) lies in. `None` for a public one.
    fn internal_reason(&self, ip: IpAddr, embedded: Option<IpAddr>) -> Option<String> {
        if let Some(reason) = non_global_reason(ip) {
            return Some(reason.to_string());
        }
        let host_network = |ip: IpAddr| {
            self.host_networks
                .iter()
                .find(|internal| internal.network.contains(ip))
                .map(|internal| format!("{} ({})", internal.what, internal.network))
        };
        host_network(ip).or_else(|| {
            let v4 = embedded?;
            host_network(v4).map(|what| format!("{what}, embedded as {v4}"))
        })
    }
}

/// Parse a launch's internal-answer exceptions ([`OutboundAllowList`]
/// syntax: exact host names, addresses and CIDR networks; no wildcards).
///
/// # Errors
///
/// The first malformed entry, named; and, as slirp4netns's private
/// destinations refuse them, a `/0` network (it would pass every internal
/// answer) and an entry whose address is a loopback, unspecified or
/// link-local address or a cloud metadata service, which no admission opens.
pub fn parse_operator_allowlist(entries: &[String]) -> Result<OutboundAllowList, String> {
    let invalid = |why: String| format!("the internal-answer exceptions are invalid: {why}");
    for entry in entries {
        if let Some(why) = never_an_exception(entry) {
            return Err(invalid(format!("{entry:?} {why}")));
        }
    }
    OutboundAllowList::parse(entries).map_err(|error| invalid(error.to_string()))
}

/// The internal-answer exceptions of a launch, as [`parse_operator_allowlist`]
/// entries, from its private destinations and its host-reach admissions:
/// the same list slirp4netns's host-reach policy admits (SEC-464), so a
/// destination the user or the launcher names is both resolved and reached.
/// A named service gives its name (the answer for that name passes, whatever
/// internal address it is), a service its address, a range its network; a
/// repeated entry is listed once.
pub(crate) fn exception_entries<'a>(
    destinations: impl IntoIterator<Item = &'a PrivateDestination>,
    host_reach_admissions: &[EgressNetwork],
) -> Vec<String> {
    let mut entries: Vec<String> = Vec::new();
    let named = destinations.into_iter().map(|destination| match destination {
        PrivateDestination::Range(range) => range.to_string(),
        PrivateDestination::Service(service) => service.ip().to_string(),
        PrivateDestination::NamedService { name, .. } => name.clone(),
    });
    for entry in named.chain(host_reach_admissions.iter().map(ToString::to_string)) {
        if !entries.contains(&entry) {
            entries.push(entry);
        }
    }
    entries
}

/// Why `entry` may never be an internal-answer exception, if it may not: a
/// `/0` network, or an address (a network's base address) that no admission
/// opens ([`never_admitted`]).
fn never_an_exception(entry: &str) -> Option<String> {
    let entry = entry.trim();
    let (address, prefix) = match entry.split_once('/') {
        Some((address, prefix)) => (address, Some(prefix.trim())),
        None => (entry, None),
    };
    if prefix.and_then(|prefix| prefix.parse::<u8>().ok()) == Some(0) {
        return Some("is a /0 network, which would pass every internal answer".to_string());
    }
    let unbracketed = address
        .strip_prefix('[')
        .and_then(|inner| inner.strip_suffix(']'))
        .unwrap_or(address);
    let ip = unbracketed.parse::<IpAddr>().ok()?;
    never_admitted(ip).map(|what| format!("is {what}, which no admission opens"))
}

/// What `ip` is when slirp4netns's host-reach policy refuses it whatever a
/// launch admits (`slirp4netns_host_reach::classify`): the host's loopback,
/// an unspecified address, a link-local address or a cloud metadata
/// service. `None` for every other address, private ones included.
fn never_admitted(ip: IpAddr) -> Option<&'static str> {
    match classify(ip)? {
        Refusal::Loopback => Some("a loopback address"),
        Refusal::Unspecified => Some("an unspecified address"),
        Refusal::LinkLocal => Some("a link-local address"),
        Refusal::Metadata => Some("a cloud metadata service"),
        _ => None,
    }
}

/// The address `ip` is slirp4netns's network, or one its IPv4-embedding
/// form reaches.
fn slirp_network_reason(ip: IpAddr) -> Option<String> {
    let (network, prefix) = SLIRP_NETWORK;
    let slirp = EgressNetwork::new(IpAddr::V4(network), prefix).ok()?;
    slirp.contains(ip).then(|| {
        format!("slirp4netns's network ({slirp}: its gateway to the host and its resolver)")
    })
}

/// The IPv4 address an IPv6 address carries, for the forms whose traffic
/// reaches that IPv4 address (or did, for the deprecated ones):
///
/// - IPv4-mapped `::ffff:a.b.c.d` (RFC 4291 §2.5.5.2): a dual-stack socket's
///   spelling of an IPv4 destination;
/// - IPv4-compatible `::a.b.c.d` (RFC 4291 §2.5.5.1, deprecated);
/// - the NAT64 well-known prefix `64:ff9b::/96` (RFC 6052 §2.1): a
///   translator reaches the embedded address;
/// - 6to4 `2002:aabb:ccdd::/48` (RFC 3056 §2): a relay reaches it.
///
/// See <https://www.rfc-editor.org/rfc/rfc4291>,
/// <https://www.rfc-editor.org/rfc/rfc6052> and
/// <https://www.rfc-editor.org/rfc/rfc3056>.
pub fn embedded_ipv4(ip: IpAddr) -> Option<Ipv4Addr> {
    let IpAddr::V6(v6) = ip else {
        return None;
    };
    let s = v6.segments();
    let v4 = |high: u16, low: u16| {
        let [a, b] = high.to_be_bytes();
        let [c, d] = low.to_be_bytes();
        Ipv4Addr::new(a, b, c, d)
    };
    match s {
        [0, 0, 0, 0, 0, 0xffff, high, low] | [0, 0, 0, 0, 0, 0, high, low] => Some(v4(high, low)),
        [0x64, 0xff9b, 0, 0, 0, 0, high, low] => Some(v4(high, low)),
        [0x2002, high, low, ..] => Some(v4(high, low)),
        _ => None,
    }
}

/// The networks of the host's own interfaces, as this process sees them:
/// every address with its netmask, and the peer of a point-to-point link
/// (a VPN's far end). Down interfaces count: they can come up during the
/// session.
///
/// Call it in the launcher, before the sandbox forks: slirp4netns runs in
/// the launcher's network namespace, so these are the networks the
/// sandbox's traffic reaches; the sandbox's own namespace sees none of them.
///
/// # Errors
///
/// `getifaddrs(3)` failed
/// (<https://man7.org/linux/man-pages/man3/getifaddrs.3.html>).
pub fn host_interface_networks() -> std::io::Result<Vec<InternalNetwork>> {
    use nix::ifaddrs::getifaddrs;
    use nix::net::if_::InterfaceFlags;

    let mut networks: Vec<InternalNetwork> = Vec::new();
    let mut add = |network: EgressNetwork, what: String| {
        if !networks.iter().any(|known| known.network == network) {
            networks.push(InternalNetwork { network, what });
        }
    };
    for interface in getifaddrs().map_err(std::io::Error::from)? {
        let Some(address) = interface.address.as_ref().and_then(sockaddr_ip) else {
            continue;
        };
        let prefix = interface.netmask.as_ref().and_then(sockaddr_ip).and_then(netmask_prefix_len);
        let name = &interface.interface_name;
        // A missing or non-contiguous netmask: the address alone.
        let network = EgressNetwork::containing(address, prefix.unwrap_or(full_prefix(address)));
        add(network, format!("host network ({name})"));
        let peer = interface
            .flags
            .contains(InterfaceFlags::IFF_POINTOPOINT)
            .then(|| interface.destination.as_ref().and_then(sockaddr_ip))
            .flatten();
        if let Some(peer) = peer {
            add(
                EgressNetwork::from(peer),
                format!("host point-to-point peer ({name})"),
            );
        }
    }
    Ok(networks)
}

/// The IP address of an IPv4 or IPv6 socket address.
fn sockaddr_ip(address: &nix::sys::socket::SockaddrStorage) -> Option<IpAddr> {
    if let Some(v4) = address.as_sockaddr_in() {
        return Some(IpAddr::V4(Ipv4Addr::from(v4.ip())));
    }
    address.as_sockaddr_in6().map(|v6| IpAddr::V6(v6.ip()))
}

/// The prefix length of a contiguous netmask (`255.255.255.0` is 24), or
/// `None` for a non-contiguous one.
pub fn netmask_prefix_len(netmask: IpAddr) -> Option<u8> {
    let (ones, zeros, bits) = match netmask {
        IpAddr::V4(mask) => {
            let mask = u32::from(mask);
            (mask.leading_ones(), mask.trailing_zeros(), u32::BITS)
        }
        IpAddr::V6(mask) => {
            let mask = u128::from(mask);
            (mask.leading_ones(), mask.trailing_zeros(), u128::BITS)
        }
    };
    // Contiguous: the leading ones and the trailing zeros make up the whole
    // mask (an all-zero mask is all trailing zeros).
    if ones + zeros == bits {
        u8::try_from(ones).ok()
    } else {
        None
    }
}

/// The full-length prefix of `ip`'s family.
fn full_prefix(ip: IpAddr) -> u8 {
    if ip.is_ipv4() { 32 } else { 128 }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv6Addr;

    /// An IPv6 address with these segments.
    fn v6(segments: [u16; 8]) -> IpAddr {
        IpAddr::V6(Ipv6Addr::from(segments))
    }

    /// A filter with `host` as the only host network and `operator` as the
    /// operator's allowlist.
    fn filter(host: &[(&str, u8)], admitted: &[(&str, u8)], operator: &[&str]) -> AnswerFilter {
        let network = |(addr, prefix): &(&str, u8)| {
            EgressNetwork::new(addr.parse().expect("address"), *prefix).expect("network")
        };
        AnswerFilter::new(&RebindingPolicy {
            host_networks: host
                .iter()
                .map(|n| InternalNetwork {
                    network: network(n),
                    what: "host network (test0)".to_string(),
                })
                .collect(),
            statically_admitted: admitted.iter().map(network).collect(),
            operator_allowlist: operator.iter().map(|e| (*e).to_string()).collect(),
        })
        .expect("a valid policy")
    }

    fn ip(text: &str) -> IpAddr {
        text.parse().expect("an address")
    }

    /// Every range the task names, each boundary, and their IPv4-mapped
    /// forms, are internal; the public neighbours are not.
    #[test]
    fn dns_rebinding_judges_each_internal_range() {
        let f = filter(&[("93.184.216.0", 24)], &[], &[]);
        let refused = [
            // 10/8, 172.16/12, 192.168/16, 127/8, 169.254/16.
            "10.0.0.0",
            "10.255.255.255",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.0.1",
            "192.168.255.255",
            "127.0.0.1",
            "127.255.255.254",
            "169.254.0.1",
            "169.254.169.254",
            // slirp4netns's resolver and gateway.
            "10.0.2.3",
            "10.0.2.2",
            // The host's network (a public prefix here, so only the
            // runtime list can refuse it).
            "93.184.216.0",
            "93.184.216.34",
            "93.184.216.255",
            // fc00::/7, fe80::/10, ::1.
            "fc00::1",
            "fdff:ffff::1",
            "fe80::1",
            "febf::1",
            "::1",
            // IPv4-mapped forms of all of the above.
            "::ffff:10.1.2.3",
            "::ffff:172.16.5.4",
            "::ffff:192.168.1.10",
            "::ffff:127.0.0.1",
            "::ffff:169.254.169.254",
            "::ffff:10.0.2.3",
            "::ffff:93.184.216.34",
            // Other forms that reach an IPv4 address.
            "64:ff9b::a00:203",
            "64:ff9b::5db8:d822",
            "2002:5db8:d822::1",
            "::10.0.2.3",
        ];
        for address in refused {
            assert!(
                matches!(
                    f.judge("x.rebind.test", ip(address)),
                    AnswerVerdict::Refused { .. }
                ),
                "{address} must be refused: {:?}",
                f.judge("x.rebind.test", ip(address))
            );
        }
        let public = [
            "9.255.255.255",
            "11.0.0.0",
            "172.15.255.255",
            "172.32.0.0",
            "192.167.255.255",
            "192.169.0.0",
            "169.253.255.255",
            "169.255.0.0",
            "93.184.215.255",
            "93.184.217.0",
            "1.1.1.1",
            "2606:4700:4700::1111",
            "64:ff9b::101:101",
        ];
        for address in public {
            assert_eq!(
                f.judge("x.rebind.test", ip(address)),
                AnswerVerdict::Public,
                "{address} is public"
            );
        }
    }

    /// The operator's allowlist admits an internal answer for the host it
    /// names, or inside the network it names, and for nothing else; it
    /// never admits slirp4netns's network.
    #[test]
    fn dns_rebinding_operator_allowlist_is_exact_and_never_reaches_slirp() {
        let f = filter(
            &[("93.184.216.0", 24)],
            &[],
            &["git.corp.test", "10.20.0.0/16", "10.0.2.0/24"],
        );
        assert!(matches!(
            f.judge("git.corp.test", ip("10.1.2.3")),
            AnswerVerdict::OperatorAllowed { .. }
        ));
        assert!(matches!(
            f.judge("GIT.corp.test.", ip("93.184.216.34")),
            AnswerVerdict::OperatorAllowed { .. }
        ));
        assert!(matches!(
            f.judge("other.test", ip("10.20.9.9")),
            AnswerVerdict::OperatorAllowed { .. }
        ));
        // Not a suffix match: the name is exact.
        assert!(matches!(
            f.judge("evil.git.corp.test", ip("10.1.2.3")),
            AnswerVerdict::Refused { .. }
        ));
        assert!(matches!(
            f.judge("other.test", ip("10.1.2.3")),
            AnswerVerdict::Refused { .. }
        ));
        // slirp4netns's network: never, by name or by network entry.
        for address in [
            "10.0.2.3",
            "10.0.2.2",
            "::ffff:10.0.2.3",
            "64:ff9b::a00:203",
        ] {
            assert!(
                matches!(
                    f.judge("git.corp.test", ip(address)),
                    AnswerVerdict::Refused { .. }
                ),
                "{address}"
            );
        }
    }

    /// An internal answer the static allowlist already admits passes; one
    /// next to it does not.
    #[test]
    fn dns_rebinding_statically_admitted_answers_pass() {
        let f = filter(&[], &[("10.1.2.0", 24)], &[]);
        assert!(matches!(
            f.judge("x.test", ip("10.1.2.3")),
            AnswerVerdict::AlreadyAdmitted { .. }
        ));
        assert!(matches!(
            f.judge("x.test", ip("10.1.3.3")),
            AnswerVerdict::Refused { .. }
        ));
        // Not even a static range admits slirp4netns's network.
        let f = filter(&[], &[("10.0.0.0", 8)], &[]);
        assert!(matches!(
            f.judge("x.test", ip("10.0.2.3")),
            AnswerVerdict::Refused { .. }
        ));
    }

    /// Wildcards and other malformed entries fail the policy, and so do the
    /// entries slirp4netns's private destinations refuse: a `/0` network and
    /// an address no admission opens, in any spelling.
    #[test]
    fn dns_rebinding_operator_allowlist_rejects_wildcards() {
        for entry in [
            "*",
            "*.corp.test",
            "",
            "10.0.0.0/33",
            "0.0.0.0/0",
            "::/0",
            "169.254.169.254",
            "169.254.0.0/16",
            "::ffff:169.254.169.254",
            "fd00:ec2::254",
            "127.0.0.1",
            "[::1]",
            "fe80::1",
            "0.0.0.0",
        ] {
            let policy = RebindingPolicy {
                operator_allowlist: vec![entry.to_string()],
                ..RebindingPolicy::default()
            };
            assert!(
                AnswerFilter::new(&policy).is_err(),
                "{entry:?} must be refused"
            );
        }
    }

    /// What no admission opens is refused for every name, whatever the
    /// static allowlist and the private destinations say: a launch cannot
    /// turn the metadata service, a loopback or a link-local address into an
    /// answer, as slirp4netns's host-reach policy cannot reach one.
    #[test]
    fn dns_rebinding_never_admitted_answers_pass_no_list() {
        let f = filter(
            &[],
            &[("169.254.0.0", 16), ("127.0.0.0", 8), ("0.0.0.0", 8)],
            &["meta.test"],
        );
        for address in [
            "169.254.169.254",
            "169.254.7.7",
            "127.0.0.1",
            "0.0.0.0",
            "::ffff:169.254.169.254",
            "64:ff9b::a9fe:a9fe",
            "fe80::1",
            "fd00:ec2::254",
            "::1",
        ] {
            assert!(
                matches!(
                    f.judge("meta.test", ip(address)),
                    AnswerVerdict::Refused { .. }
                ),
                "{address} passed"
            );
        }
        // A private destination's other internal addresses still pass.
        assert!(matches!(
            f.judge("meta.test", ip("10.9.9.9")),
            AnswerVerdict::OperatorAllowed { .. }
        ));
    }

    /// The exceptions are the private destinations: a named service's name,
    /// a service's address, a range's network, and the host-reach
    /// admissions' networks, each once.
    #[test]
    fn dns_rebinding_exceptions_come_from_the_private_destinations() {
        let destinations: Vec<PrivateDestination> = [
            "llm.lan:11434",
            "192.168.1.7:8443",
            "[fd12::7]:8443",
            "10.20.0.0/16",
            "llm.lan:443",
        ]
        .iter()
        .map(|text| text.parse().expect(text))
        .collect();
        let admissions = [
            EgressNetwork::new(ip("172.16.5.0"), 24).expect("range"),
            EgressNetwork::new(ip("10.20.0.0"), 16).expect("range"),
        ];
        let entries = exception_entries(&destinations, &admissions);
        assert_eq!(
            entries,
            [
                "llm.lan",
                "192.168.1.7",
                "fd12::7",
                "10.20.0.0/16",
                "172.16.5.0/24"
            ]
        );
        let f = AnswerFilter::new(&RebindingPolicy {
            operator_allowlist: entries,
            ..RebindingPolicy::default()
        })
        .expect("valid exceptions");
        for (qname, address) in [
            ("llm.lan", "10.1.1.1"),
            ("x.test", "192.168.1.7"),
            ("x.test", "fd12::7"),
            ("x.test", "10.20.3.4"),
            ("x.test", "172.16.5.9"),
        ] {
            assert!(
                matches!(
                    f.judge(qname, ip(address)),
                    AnswerVerdict::OperatorAllowed { .. }
                ),
                "{qname} {address}"
            );
        }
        // A service admits its address only, not its neighbours.
        assert!(matches!(
            f.judge("x.test", ip("192.168.1.8")),
            AnswerVerdict::Refused { .. }
        ));
    }

    #[test]
    fn dns_rebinding_embedded_ipv4_forms() {
        let ten = Ipv4Addr::new(10, 0, 2, 3);
        assert_eq!(embedded_ipv4(ip("::ffff:10.0.2.3")), Some(ten));
        assert_eq!(embedded_ipv4(ip("::10.0.2.3")), Some(ten));
        assert_eq!(embedded_ipv4(ip("64:ff9b::10.0.2.3")), Some(ten));
        assert_eq!(
            embedded_ipv4(v6([0x2002, 0x0a00, 0x0203, 0, 0, 0, 0, 1])),
            Some(ten)
        );
        assert_eq!(embedded_ipv4(ip("2606:4700::1")), None);
        assert_eq!(embedded_ipv4(ip("10.0.2.3")), None);
    }

    #[test]
    fn dns_rebinding_netmask_prefix_lengths() {
        assert_eq!(netmask_prefix_len(ip("255.255.255.0")), Some(24));
        assert_eq!(netmask_prefix_len(ip("255.255.255.255")), Some(32));
        assert_eq!(netmask_prefix_len(ip("255.0.0.0")), Some(8));
        assert_eq!(netmask_prefix_len(ip("0.0.0.0")), Some(0));
        assert_eq!(netmask_prefix_len(ip("ffff:ffff:ffff:ffff::")), Some(64));
        assert_eq!(
            netmask_prefix_len(ip("ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff")),
            Some(128)
        );
        assert_eq!(netmask_prefix_len(ip("255.0.255.0")), None);
        assert_eq!(netmask_prefix_len(ip("0.255.255.255")), None);
    }

    /// The host's interfaces: every listed network holds no host bits, and
    /// every address `getifaddrs` reports lies in one of them.
    #[test]
    fn dns_rebinding_host_networks_cover_the_interfaces() {
        let networks = host_interface_networks().expect("getifaddrs");
        for internal in &networks {
            let network = internal.network;
            assert_eq!(
                EgressNetwork::new(network.addr(), network.prefix_len()).ok(),
                Some(network),
                "{} has host bits set",
                internal.what
            );
        }
        // Cross-check against getifaddrs itself: every interface address
        // lies in a listed network.
        for interface in nix::ifaddrs::getifaddrs().expect("getifaddrs") {
            let Some(address) = interface.address.as_ref().and_then(sockaddr_ip) else {
                continue;
            };
            assert!(
                networks.iter().any(|internal| internal.network.contains(address)),
                "{address} ({}) is in no listed network: {networks:?}",
                interface.interface_name
            );
        }
    }
}
