// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What slirp4netns may reach on its host side: the TCP and UDP half of
//! SEC-464.
//!
//! [`super::slirp4netns_confinement::SocketFilter`] leaves slirp4netns
//! Internet sockets only. Those sockets live in the host's network namespace,
//! where slirp4netns opens the connections it makes for the sandbox. A
//! slirp4netns that a libslirp bug turned against its host could therefore
//! still open TCP and UDP to the host's loopback services (the Agent Harbor
//! REST server among them), to the cloud metadata service (`169.254.169.254`,
//! `fd00:ec2::254`) and to the host's LAN.
//!
//! A seccomp filter cannot read the address `connect(2)` and `sendto(2)` take
//! (it is behind a pointer). A supervisor that reads it and then lets the call
//! go on (`SECCOMP_USER_NOTIF_FLAG_CONTINUE`) checks memory the process can
//! still change before the kernel reads it again: seccomp_unotify(2) warns
//! that this "can't be used to implement a security policy"
//! (<https://man7.org/linux/man-pages/man2/seccomp_unotify.2.html>, "Design
//! goals; use of SECCOMP_USER_NOTIF_FLAG_CONTINUE").
//!
//! So the socket filter sends `connect(2)`, `sendto(2)` with an address, and
//! `sendmsg(2)` to a [`Broker`], a thread of the launcher
//! (`SECCOMP_RET_USER_NOTIF`), and the broker *performs* each allowed call
//! itself:
//!
//! 1. it copies the address (and, for `sendto(2)`, the data) out of the
//!    process (`process_vm_readv(2)`), then checks that the notification is
//!    still pending (`SECCOMP_IOCTL_NOTIF_ID_VALID`), so the memory it read
//!    was that process's;
//! 2. it decides on its own copy ([`HostReachPolicy`]);
//! 3. it takes the process's socket (`pidfd_getfd(2)`: the same open file
//!    description, so the same socket) and makes the call on it with that
//!    copy. What was checked is exactly what the kernel uses, and the process
//!    gets the call's result. A refused destination fails with `EACCES`.
//!
//! `sendmsg(2)` carries its address and control data inside a `msghdr`.
//! libslirp never calls it; slirp4netns calls it once, in the tap helper it
//! forks, to hand `tap0` to its main process (`sendfd` in its `main.c`), and
//! that is before the main process holds `tap0`, so before it has read a
//! single packet of the sandbox's. The first `sendmsg(2)` from a process other
//! than the main one therefore goes on unchanged; every other one fails with
//! `EPERM`.
//!
//! If the broker is gone (the launcher died or the launch ended), the calls
//! the filter sends it fail with `ENOSYS`: slirp4netns fails closed. No
//! later filter can take them over, because the socket filter lets no
//! process make a seccomp listener (a newer filter's listener would get a
//! call both filters send to one), nor take the broker's listener from the
//! launcher (`pidfd_getfd`, `ptrace`, `process_vm_*` fail). A `sendto(2)`
//! to `AF_UNSPEC`, which an IPv4 UDP socket reads as `AF_INET`, is refused.
//!
//! The policy refuses the host itself (loopback, the unspecified addresses,
//! every address one of the host's interfaces holds), link-local addresses
//! and the cloud metadata services, the host's LAN (every on-link prefix of
//! the host's interfaces, in public space as much as in private, and the far
//! end of each point-to-point link), the private and shared ranges a LAN
//! uses (RFC 1918, RFC 6598, unique local IPv6), multicast, broadcast and
//! the reserved ranges. It allows exactly two kinds of host destination,
//! both of which slirp4netns itself is configured to use:
//!
//! - port 53 of the nameservers in the host's `/etc/resolv.conf`, which
//!   libslirp forwards the sandbox's DNS to (`127.0.0.53` under
//!   systemd-resolved, `169.254.169.254` on Google Compute Engine), or
//!   `127.0.0.1` and `::1` when it lists none, as libslirp then does
//!   (`get_dns_addr_resolv_conf` in its `slirp.c`);
//! - TCP to `127.0.0.1` on the host loopback ports a launch names
//!   (`ProcessManager::with_host_loopback_ports`), the only ones its
//!   sandbox's firewall lets through to `10.0.2.2`.
//!
//! And it allows what the launch names for its sandbox: the addresses and
//! ranges of the egress allowlist and of
//! `ProcessManager::with_host_reach_admissions`, the private destinations
//! the user lists and the launcher adds (`super::private_destinations`, at
//! one port or at every one; interim, pending the owner's ruling), whatever
//! their range, the host's LAN and own addresses included, and the DNS
//! upstream of the in-netns resolver (`ProcessConfig::dns_upstream`, at its
//! port). No admission opens the host's loopback (the named host loopback
//! ports alone do), the unspecified addresses, link-local addresses or the
//! metadata services: an IP literal in an allowlist cannot open the metadata
//! service.
//!
//! The host's addresses and on-link prefixes are read when the launch
//! starts (`getifaddrs(3)`); a launch whose host cannot list them is refused,
//! since an empty list would leave the host's public addresses and LAN open.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd, RawFd};
use std::time::Duration;

use nix::libc;
use tracing::{debug, warn};

use super::private_destinations::{self, PrivateDestination};
use crate::Result;
use crate::error::Error;

// ---------------------------------------------------------------------------
// The policy
// ---------------------------------------------------------------------------

/// Why the policy refuses a destination.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// `0.0.0.0/8` and `::`: "this host" when connected to.
    Unspecified,
    /// `127.0.0.0/8` and `::1`.
    Loopback,
    /// A cloud metadata or host service address (see [`METADATA_V4`] and
    /// [`METADATA_V6`]).
    Metadata,
    /// `169.254.0.0/16` and `fe80::/10`.
    LinkLocal,
    /// The private and shared ranges a LAN uses: RFC 1918, `100.64.0.0/10`
    /// (RFC 6598), `fc00::/7` (RFC 4193) and the deprecated `fec0::/10`.
    Private,
    /// `224.0.0.0/4` and `ff00::/8`.
    Multicast,
    /// Reserved and special-purpose ranges, the limited broadcast among
    /// them.
    Reserved,
    /// An address one of the host's interfaces holds.
    HostAddress,
    /// An address in an on-link prefix of one of the host's interfaces, or
    /// the far end of one of its point-to-point links: the host's LAN, in
    /// whatever range.
    OnLink,
}

/// The transport of the socket a call is made on, as `SO_PROTOCOL` reports
/// it. Only TCP and UDP reach the two kinds of allowed host destination.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Transport {
    Tcp,
    Udp,
    /// ICMP echo sockets, and anything else.
    Other,
}

/// Cloud metadata and host service addresses outside the ranges refused
/// anyway: Alibaba Cloud's `100.100.100.200` and Azure's WireServer
/// `168.63.129.16` (which is in public space). `169.254.169.254` (AWS, GCP,
/// Azure, OCI, DigitalOcean) and `169.254.170.2` (ECS task metadata) are
/// link-local and named here so that a refusal says what they are.
pub(crate) const METADATA_V4: [Ipv4Addr; 4] = [
    Ipv4Addr::new(169, 254, 169, 254),
    Ipv4Addr::new(169, 254, 170, 2),
    Ipv4Addr::new(100, 100, 100, 200),
    Ipv4Addr::new(168, 63, 129, 16),
];

/// AWS's IPv6 instance metadata endpoint, `fd00:ec2::254` (in `fc00::/7`).
pub(crate) const METADATA_V6: [Ipv6Addr; 1] = [Ipv6Addr::new(0xfd00, 0xec2, 0, 0, 0, 0, 0, 0x254)];

/// `ip` as the kernel routes it: an IPv4-mapped IPv6 address
/// (`::ffff:a.b.c.d`, which an IPv6 socket without `IPV6_V6ONLY` connects to
/// over IPv4) is that IPv4 address.
pub(crate) fn canonical(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
        IpAddr::V4(_) => ip,
    }
}

/// The range-based refusal of `ip` (canonical), if any.
pub(crate) fn classify(ip: IpAddr) -> Option<Refusal> {
    match canonical(ip) {
        IpAddr::V4(v4) => classify_v4(v4),
        IpAddr::V6(v6) => classify_v6(v6),
    }
}

fn classify_v4(ip: Ipv4Addr) -> Option<Refusal> {
    let [a, b, c, _] = ip.octets();
    if a == 0 {
        return Some(Refusal::Unspecified);
    }
    if a == 127 {
        return Some(Refusal::Loopback);
    }
    if METADATA_V4.contains(&ip) {
        return Some(Refusal::Metadata);
    }
    if a == 169 && b == 254 {
        return Some(Refusal::LinkLocal);
    }
    if a == 10
        || (a == 172 && b & 0xf0 == 16)
        || (a == 192 && b == 168)
        || (a == 100 && b & 0xc0 == 64)
    {
        return Some(Refusal::Private);
    }
    if (224..240).contains(&a) {
        return Some(Refusal::Multicast);
    }
    // 240.0.0.0/4 (the limited broadcast 255.255.255.255 among them),
    // 192.0.0.0/24 (IETF protocol assignments) and 198.18.0.0/15
    // (benchmarking, also the "fake IP" range of local proxies).
    if a >= 240 || (a == 192 && b == 0 && c == 0) || (a == 198 && b & 0xfe == 18) {
        return Some(Refusal::Reserved);
    }
    None
}

fn classify_v6(ip: Ipv6Addr) -> Option<Refusal> {
    if ip.is_unspecified() {
        return Some(Refusal::Unspecified);
    }
    if ip.is_loopback() {
        return Some(Refusal::Loopback);
    }
    if METADATA_V6.contains(&ip) {
        return Some(Refusal::Metadata);
    }
    let s = ip.segments();
    if s[0] & 0xffc0 == 0xfe80 {
        return Some(Refusal::LinkLocal);
    }
    if s[0] & 0xfe00 == 0xfc00 || s[0] & 0xffc0 == 0xfec0 {
        return Some(Refusal::Private);
    }
    if s[0] & 0xff00 == 0xff00 {
        return Some(Refusal::Multicast);
    }
    // NAT64 (RFC 6052 64:ff9b::/96, RFC 8215 64:ff9b:1::/48) embeds an IPv4
    // address in its last 32 bits; a translator on this host would reach it.
    if s[0] == 0x64 && s[1] == 0xff9b && (s[2..6] == [0; 4] || s[2] == 1) {
        let embedded = Ipv4Addr::new((s[6] >> 8) as u8, s[6] as u8, (s[7] >> 8) as u8, s[7] as u8);
        return classify_v4(embedded);
    }
    // ::/8 (IPv4-compatible and other reserved forms); IPv4-mapped addresses
    // were made IPv4 by `canonical`.
    if s[0] & 0xff00 == 0 {
        return Some(Refusal::Reserved);
    }
    None
}

/// An address range, `addr/prefix_len` (RFC 4632).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct IpPrefix {
    addr: IpAddr,
    prefix_len: u8,
}

/// A range a launch admits its workload to: whole, or one address at one
/// port (a service on the LAN, `host:port`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AdmittedRange {
    range: IpPrefix,
    /// The one port admitted (TCP and UDP alike), or every port.
    port: Option<u16>,
}

impl AdmittedRange {
    /// `addr/prefix_len`, at every port.
    pub(crate) fn new(addr: IpAddr, prefix_len: u8) -> Self {
        Self {
            range: IpPrefix::new(addr, prefix_len),
            port: None,
        }
    }

    /// `addr` alone, at `port` alone.
    pub(crate) fn at_port(addr: IpAddr, port: u16) -> Self {
        Self {
            range: IpPrefix::new(addr, 128),
            port: Some(port),
        }
    }

    /// Whether this admits `destination` (canonical).
    fn admits(&self, destination: SocketAddr) -> bool {
        self.range.contains(destination.ip())
            && self.port.is_none_or(|port| port == destination.port())
    }
}

/// The netmask of an IPv4 prefix of `prefix_len` (at most 32) bits.
fn mask_v4(prefix_len: u8) -> u32 {
    u32::MAX.checked_shl(32 - u32::from(prefix_len)).unwrap_or(0)
}

/// The netmask of an IPv6 prefix of `prefix_len` (at most 128) bits.
fn mask_v6(prefix_len: u8) -> u128 {
    u128::MAX.checked_shl(128 - u32::from(prefix_len)).unwrap_or(0)
}

impl IpPrefix {
    /// `addr/prefix_len`, its host bits cleared (so equal ranges compare
    /// equal); a prefix longer than the family's is the address alone. An
    /// IPv4-mapped range of 96 bits or more (`::ffff:a.b.c.d/n`) is the IPv4
    /// range it maps, `a.b.c.d/(n - 96)`, since the kernel routes an
    /// IPv4-mapped destination over IPv4 (see [`canonical`]); a shorter one
    /// stays an IPv6 range, which holds no IPv4 address.
    pub(crate) fn new(addr: IpAddr, prefix_len: u8) -> Self {
        match addr {
            IpAddr::V4(v4) => {
                let prefix_len = prefix_len.min(32);
                Self {
                    addr: IpAddr::V4(Ipv4Addr::from(u32::from(v4) & mask_v4(prefix_len))),
                    prefix_len,
                }
            }
            IpAddr::V6(v6) => {
                let prefix_len = prefix_len.min(128);
                match v6.to_ipv4_mapped() {
                    Some(v4) if prefix_len >= 96 => Self::new(IpAddr::V4(v4), prefix_len - 96),
                    _ => Self {
                        addr: IpAddr::V6(Ipv6Addr::from(u128::from(v6) & mask_v6(prefix_len))),
                        prefix_len,
                    },
                }
            }
        }
    }

    /// Whether `ip` (made canonical) is in this range.
    pub(crate) fn contains(&self, ip: IpAddr) -> bool {
        match (self.addr, canonical(ip)) {
            (IpAddr::V4(range), IpAddr::V4(ip)) => {
                let mask = mask_v4(self.prefix_len);
                u32::from(range) & mask == u32::from(ip) & mask
            }
            (IpAddr::V6(range), IpAddr::V6(ip)) => {
                let mask = mask_v6(self.prefix_len);
                u128::from(range) & mask == u128::from(ip) & mask
            }
            _ => false,
        }
    }
}

/// Which destinations slirp4netns's host side may reach (see the module
/// documentation).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HostReachPolicy {
    /// Every address the host's interfaces held when the launch started.
    host_addresses: Vec<IpAddr>,
    /// The host's LAN when the launch started: the on-link prefix of each of
    /// those addresses, and the far end of each point-to-point link.
    on_link: Vec<IpPrefix>,
    /// Where DNS goes: port 53 of the nameservers libslirp forwards the
    /// sandbox's DNS to, and the upstream the launch names for its in-netns
    /// resolver (`ProcessConfig::dns_upstream`).
    resolvers: Vec<SocketAddr>,
    /// The host loopback ports the launch names (TCP to `127.0.0.1`).
    host_loopback_ports: Vec<u16>,
    /// The ranges the launch admits its workload to by name
    /// (`ProcessConfig::egress_allowlist_ips`,
    /// `ProcessManager::with_egress_allowlist_networks`,
    /// `ProcessManager::with_host_reach_admissions`, the private
    /// destinations): an address in one is the operator's choice for the
    /// sandbox, and slirp4netns may reach it whatever its range, the host's
    /// LAN and own addresses included. Never the host's loopback (reached
    /// through the named host loopback ports alone), link-local addresses or
    /// the metadata services.
    admitted: Vec<AdmittedRange>,
}

impl HostReachPolicy {
    /// A policy over the given host addresses, resolvers, host loopback ports
    /// and admitted ranges.
    pub(crate) fn new(
        host_addresses: Vec<IpAddr>,
        resolvers: Vec<SocketAddr>,
        host_loopback_ports: Vec<u16>,
        admitted: Vec<AdmittedRange>,
    ) -> Self {
        Self {
            host_addresses: host_addresses.into_iter().map(canonical).collect(),
            on_link: Vec::new(),
            resolvers: resolvers
                .into_iter()
                .map(|r| SocketAddr::new(canonical(r.ip()), r.port()))
                .collect(),
            host_loopback_ports,
            admitted,
        }
    }

    /// This policy, also refusing the host's LAN: `on_link`, the on-link
    /// prefixes of the host's interfaces and the far ends of its
    /// point-to-point links.
    pub(crate) fn with_on_link(mut self, on_link: Vec<IpPrefix>) -> Self {
        self.on_link = on_link;
        self
    }

    /// The policy of a launch on this host: its interfaces' addresses and
    /// on-link prefixes now, the nameservers of its `/etc/resolv.conf`, the
    /// host loopback ports, admitted ranges and DNS upstream the launch
    /// names, and the private destinations the launcher adds (`private`) and
    /// the user lists ([`private_destinations::from_user_config`], read now).
    ///
    /// # Errors
    ///
    /// A host whose interfaces cannot be listed is refused (an empty list
    /// would leave its public addresses and its LAN open), and so is a
    /// user's private-destination file that cannot be trusted or read.
    pub(crate) fn for_launch(
        host_loopback_ports: &[u16],
        admitted: Vec<AdmittedRange>,
        private: &[PrivateDestination],
        dns_upstream: Option<SocketAddr>,
    ) -> Result<Self> {
        let interfaces = host_interfaces().map_err(|e| {
            Error::Execution(format!(
                "sandbox network setup cannot be honoured: the host's interface addresses, which \
                 slirp4netns may not reach, cannot be listed (getifaddrs: {e}); refusing to run \
                 the command with internet access"
            ))
        })?;
        let users = private_destinations::from_user_config(&|key| std::env::var_os(key))?;
        let mut admitted = admitted;
        admitted.extend(private_destinations::admissions(
            private.iter().chain(&users),
        ));
        let resolv_conf = std::fs::read_to_string("/etc/resolv.conf").unwrap_or_default();
        Ok(Self::from_host(
            &interfaces,
            &resolv_conf,
            host_loopback_ports,
            admitted,
            dns_upstream,
        ))
    }

    /// The policy [`Self::for_launch`] builds, from what it read: the host's
    /// `interfaces` (their addresses refused, their on-link prefixes and
    /// point-to-point peers refused as the host's LAN), its `resolv_conf`
    /// (whose nameservers' port 53 stays open, with `dns_upstream`), and the
    /// launch's host loopback ports and admissions.
    pub(crate) fn from_host(
        interfaces: &[HostInterfaceAddress],
        resolv_conf: &str,
        host_loopback_ports: &[u16],
        admitted: Vec<AdmittedRange>,
        dns_upstream: Option<SocketAddr>,
    ) -> Self {
        let resolvers = resolv_conf_nameservers(resolv_conf)
            .into_iter()
            .map(|ip| SocketAddr::new(ip, 53))
            .chain(dns_upstream)
            .collect();
        Self::new(
            interfaces.iter().map(|interface| interface.address).collect(),
            resolvers,
            host_loopback_ports.to_vec(),
            admitted,
        )
        .with_on_link(interfaces.iter().flat_map(HostInterfaceAddress::on_link).collect())
    }

    /// Whether slirp4netns may send to `destination` over `transport`.
    pub(crate) fn check(
        &self,
        destination: SocketAddr,
        transport: Transport,
    ) -> std::result::Result<(), Refusal> {
        let destination = SocketAddr::new(canonical(destination.ip()), destination.port());
        let (ip, port) = (destination.ip(), destination.port());
        let stream_or_datagram = matches!(transport, Transport::Tcp | Transport::Udp);
        // DNS goes where libslirp forwards it: port 53 of a nameserver of the
        // host's, even a link-local or metadata one (GCE's resolver is its
        // metadata server's port 53, not its HTTP service).
        if stream_or_datagram && self.resolvers.contains(&destination) {
            return Ok(());
        }
        if transport == Transport::Tcp
            && ip == IpAddr::V4(Ipv4Addr::LOCALHOST)
            && self.host_loopback_ports.contains(&port)
        {
            return Ok(());
        }
        let refusal = classify(ip);
        // What no admission opens: an IP literal in an allowlist must not
        // reach the host's loopback, the metadata services or a link-local
        // neighbour.
        if let Some(
            never @ (Refusal::Loopback
            | Refusal::Unspecified
            | Refusal::Metadata
            | Refusal::LinkLocal),
        ) = refusal
        {
            return Err(never);
        }
        if self.admitted.iter().any(|admitted| admitted.admits(destination)) {
            return Ok(());
        }
        if self.host_addresses.contains(&ip) {
            return Err(Refusal::HostAddress);
        }
        if let Some(refusal) = refusal {
            return Err(refusal);
        }
        if self.on_link.iter().any(|prefix| prefix.contains(ip)) {
            return Err(Refusal::OnLink);
        }
        Ok(())
    }
}

/// The nameservers `resolv_conf` lists, as libslirp reads them
/// (`nameserver` lines, a `%scope` suffix dropped), or `127.0.0.1` and `::1`
/// when it lists none, the servers libslirp then uses.
pub(crate) fn resolv_conf_nameservers(resolv_conf: &str) -> Vec<IpAddr> {
    let listed: Vec<IpAddr> = resolv_conf
        .lines()
        .filter_map(|line| {
            let rest = line.strip_prefix("nameserver")?;
            if !rest.starts_with([' ', '\t']) {
                return None;
            }
            let address = rest.split_whitespace().next()?;
            let address = address.split('%').next()?;
            address.parse().ok()
        })
        .collect();
    if listed.is_empty() {
        vec![
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            IpAddr::V6(Ipv6Addr::LOCALHOST),
        ]
    } else {
        listed
    }
}

/// An address one of the host's interfaces holds, the length of its prefix
/// (`ifa_netmask`) and, on a point-to-point link, the address of the link's
/// far end (`ifa_dstaddr`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct HostInterfaceAddress {
    pub(crate) address: IpAddr,
    pub(crate) prefix_len: u8,
    pub(crate) peer: Option<IpAddr>,
}

impl HostInterfaceAddress {
    /// What this address puts on-link: its prefix (a connected route, by
    /// definition the host's LAN; not an empty `/0` prefix, which names no
    /// LAN, as the kernel adds no route for it) and, on a point-to-point
    /// link, the far end and the prefix around it, where the kernel puts that
    /// address's connected route (`fib_add_ifaddr` in
    /// `net/ipv4/fib_frontend.c`).
    pub(crate) fn on_link(&self) -> impl Iterator<Item = IpPrefix> + use<> {
        let Self {
            address,
            prefix_len,
            peer,
        } = *self;
        let around = move |ip: IpAddr| (prefix_len > 0).then(|| IpPrefix::new(ip, prefix_len));
        around(address)
            .into_iter()
            .chain(peer.and_then(around))
            .chain(peer.map(|peer| IpPrefix::new(peer, 128)))
    }
}

/// Every IPv4 and IPv6 address this host's interfaces hold, with its prefix
/// and point-to-point peer (`getifaddrs(3)`).
pub(crate) fn host_interfaces() -> std::io::Result<Vec<HostInterfaceAddress>> {
    let mut found = Vec::new();
    let mut list: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: `list` receives a list `freeifaddrs` releases below.
    if unsafe { libc::getifaddrs(&mut list) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    let mut entry = list;
    while !entry.is_null() {
        // SAFETY: `entry` is a node of the list `getifaddrs` returned.
        let node = unsafe { &*entry };
        // SAFETY: each pointer of a node is null or points at a socket
        // address of the family it names (for `ifa_ifu`, the far end of a
        // point-to-point link when `IFF_POINTOPOINT` is set).
        let address = unsafe { inet_address(node.ifa_addr) };
        if let Some(address) = address {
            let full = if address.is_ipv4() { 32 } else { 128 };
            // SAFETY: as above.
            let prefix_len = unsafe { inet_address(node.ifa_netmask) }
                .filter(|mask| mask.is_ipv4() == address.is_ipv4())
                .map_or(full, |mask| match mask {
                    IpAddr::V4(mask) => u32::from(mask).leading_ones() as u8,
                    IpAddr::V6(mask) => u128::from(mask).leading_ones() as u8,
                });
            let point_to_point = node.ifa_flags & libc::IFF_POINTOPOINT as libc::c_uint != 0;
            // SAFETY: as above.
            let peer = point_to_point.then(|| unsafe { inet_address(node.ifa_ifu) }).flatten();
            found.push(HostInterfaceAddress {
                address,
                prefix_len,
                peer,
            });
        }
        entry = node.ifa_next;
    }
    // SAFETY: `list` came from `getifaddrs` and is freed once.
    unsafe { libc::freeifaddrs(list) };
    Ok(found)
}

/// The IPv4 or IPv6 address `sa` holds, if it holds one.
///
/// # Safety
///
/// `sa` is null or points at a socket address of the family it names.
unsafe fn inet_address(sa: *const libc::sockaddr) -> Option<IpAddr> {
    if sa.is_null() {
        return None;
    }
    // SAFETY: `sa` points at a socket address (the caller's contract).
    match i32::from(unsafe { (*sa).sa_family }) {
        libc::AF_INET => {
            // SAFETY: an `AF_INET` address is a `sockaddr_in`.
            let sin = unsafe { &*sa.cast::<libc::sockaddr_in>() };
            Some(IpAddr::V4(Ipv4Addr::from(u32::from_be(
                sin.sin_addr.s_addr,
            ))))
        }
        libc::AF_INET6 => {
            // SAFETY: an `AF_INET6` address is a `sockaddr_in6`.
            let sin6 = unsafe { &*sa.cast::<libc::sockaddr_in6>() };
            Some(IpAddr::V6(Ipv6Addr::from(sin6.sin6_addr.s6_addr)))
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Socket addresses as the kernel reads them
// ---------------------------------------------------------------------------

/// `sizeof(struct sockaddr_storage)`: the longest address `connect(2)` and
/// `sendto(2)` accept (`move_addr_to_kernel` refuses a longer one with
/// `EINVAL`).
const SOCKADDR_MAX: usize = 128;

/// A destination the process passed, as the broker copied it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Destination {
    /// `AF_UNSPEC`: `connect(2)` dissolves a datagram socket's association.
    Unspecified,
    /// An `AF_INET` or `AF_INET6` address.
    Inet(SocketAddr),
}

/// Read the socket address in `raw` (`len` bytes, as passed), or the
/// `errno` the kernel would answer for it. An `AF_INET` address needs 16
/// bytes and an `AF_INET6` one 24 (`SIN6_LEN_RFC2133`), as `inet_*_connect`
/// demand; any other family is refused with `EAFNOSUPPORT` without asking
/// the kernel.
fn parse_destination(raw: &[u8]) -> std::result::Result<Destination, i32> {
    if raw.len() < 2 {
        return Err(libc::EINVAL);
    }
    let family = i32::from(u16::from_ne_bytes([raw[0], raw[1]]));
    match family {
        libc::AF_UNSPEC => Ok(Destination::Unspecified),
        libc::AF_INET => {
            if raw.len() < std::mem::size_of::<libc::sockaddr_in>() {
                return Err(libc::EINVAL);
            }
            let port = u16::from_be_bytes([raw[2], raw[3]]);
            let ip = Ipv4Addr::new(raw[4], raw[5], raw[6], raw[7]);
            Ok(Destination::Inet(SocketAddr::V4(SocketAddrV4::new(
                ip, port,
            ))))
        }
        libc::AF_INET6 => {
            if raw.len() < 24 {
                return Err(libc::EINVAL);
            }
            let port = u16::from_be_bytes([raw[2], raw[3]]);
            let mut octets = [0u8; 16];
            octets.copy_from_slice(&raw[8..24]);
            Ok(Destination::Inet(SocketAddr::V6(SocketAddrV6::new(
                Ipv6Addr::from(octets),
                port,
                0,
                0,
            ))))
        }
        _ => Err(libc::EAFNOSUPPORT),
    }
}

// ---------------------------------------------------------------------------
// The broker
// ---------------------------------------------------------------------------

/// How long the spawned process and the broker wait for each other while
/// the listener changes hands, and the broker for the handover itself.
const HANDOFF_TIMEOUT: Duration = Duration::from_secs(15);

/// The most data a brokered `sendto(2)` carries: a UDP datagram is at most
/// 65,535 bytes. A longer one fails with `EMSGSIZE`.
const SENDTO_MAX: usize = 65_536;

/// `SECCOMP_IOCTL_NOTIF_RECV`: `_IOWR('!', 0, struct seccomp_notif)`
/// (`linux/seccomp.h`; the generic `_IOC` encoding of x86_64 and aarch64).
const SECCOMP_IOCTL_NOTIF_RECV: libc::c_ulong = 0xc050_2100;
/// `SECCOMP_IOCTL_NOTIF_SEND`: `_IOWR('!', 1, struct seccomp_notif_resp)`.
const SECCOMP_IOCTL_NOTIF_SEND: libc::c_ulong = 0xc018_2101;
/// `SECCOMP_IOCTL_NOTIF_ID_VALID`: `_IOW('!', 2, __u64)` (Linux 5.9+), and
/// the `_IOR` number it had before, which kernels still accept.
const SECCOMP_IOCTL_NOTIF_ID_VALID: libc::c_ulong = 0x4008_2102;
const SECCOMP_IOCTL_NOTIF_ID_VALID_OLD: libc::c_ulong = 0x8008_2102;

/// The Yama LSM's ptrace scope, absent on a kernel without Yama. See
/// <https://www.kernel.org/doc/html/latest/admin-guide/LSM/Yama.html>.
const YAMA_PTRACE_SCOPE: &str = "/proc/sys/kernel/yama/ptrace_scope";

/// `CAP_SYS_PTRACE` (`linux/capability.h`).
const CAP_SYS_PTRACE: u32 = 19;

/// Why the Yama LSM keeps the broker from slirp4netns, if it does. Its
/// `pidfd_getfd(2)` and `process_vm_readv(2)` need ptrace-attach rights over
/// slirp4netns (`PTRACE_MODE_ATTACH_REALCREDS`), which Yama's `scope` 3
/// grants to no process and scope 2 only to a holder of `CAP_SYS_PTRACE`.
/// Scope 1 grants them to slirp4netns's ancestors, the launcher among them,
/// and scope 0, or a kernel without Yama (`None`), leaves the ordinary
/// checks.
fn yama_refusal(scope: Option<&str>, holds_cap_sys_ptrace: bool) -> Option<&'static str> {
    match scope.map(str::trim) {
        Some("3") => Some("Yama's ptrace scope is 3, under which no process may attach to another"),
        Some("2") if !holds_cap_sys_ptrace => Some(
            "Yama's ptrace scope is 2, under which only a holder of CAP_SYS_PTRACE may attach to \
             another, and this launcher holds none",
        ),
        _ => None,
    }
}

/// Fail closed on a kernel that cannot run the broker: it needs
/// `SECCOMP_RET_USER_NOTIF` (Linux 5.0), `pidfd_open(2)` (5.3) and
/// `pidfd_getfd(2)` (5.6), and a Yama ptrace scope that lets the launcher
/// attach to slirp4netns (see [`yama_refusal`]). The refusal names the
/// cause; without this check the launch would still fail closed, when
/// slirp4netns's listener cannot be taken (see [`Broker`]).
pub(crate) fn check_kernel_support() -> Result<()> {
    let refuse = |what: &str| {
        Err(Error::Execution(format!(
            "sandbox network setup cannot be honoured: this kernel lacks {what}, which confining \
             slirp4netns's reach to the host's loopback, metadata and LAN addresses needs (Linux \
             5.6 or newer); refusing to run the command with internet access"
        )))
    };
    let action: u32 = libc::SECCOMP_RET_USER_NOTIF;
    // SAFETY: `action` is a valid `u32` the call only reads.
    let rc = unsafe {
        libc::syscall(
            libc::SYS_seccomp,
            libc::SECCOMP_GET_ACTION_AVAIL,
            0 as libc::c_uint,
            &action as *const u32,
        )
    };
    if rc != 0 {
        return refuse("seccomp user notification");
    }
    // SAFETY: integer arguments only; a descriptor it returns is closed.
    let pidfd = unsafe { libc::syscall(libc::SYS_pidfd_open, libc::getpid(), 0) };
    if pidfd < 0 {
        return refuse("pidfd_open(2)");
    }
    // SAFETY: `pidfd` is the descriptor opened above; the bogus target
    // descriptor makes the call fail with EBADF where it exists.
    let got = unsafe { libc::syscall(libc::SYS_pidfd_getfd, pidfd, -1, 0) };
    let errno = std::io::Error::last_os_error().raw_os_error();
    // SAFETY: closes the descriptor opened above.
    unsafe { libc::close(pidfd as RawFd) };
    if got >= 0 {
        // SAFETY: an unexpected descriptor is closed.
        unsafe { libc::close(got as RawFd) };
    } else if errno == Some(libc::ENOSYS) {
        return refuse("pidfd_getfd(2)");
    }
    let scope = std::fs::read_to_string(YAMA_PTRACE_SCOPE).ok();
    let holds_cap_sys_ptrace = super::holds_effective_capability(CAP_SYS_PTRACE).unwrap_or(false);
    if let Some(why) = yama_refusal(scope.as_deref(), holds_cap_sys_ptrace) {
        return Err(Error::Execution(format!(
            "sandbox network setup cannot be honoured: {why}, so the launcher cannot broker \
             slirp4netns's connections to the host (pidfd_getfd(2) and process_vm_readv(2) need \
             ptrace-attach rights over it; kernel.yama.ptrace_scope 0 or 1 grants them); refusing \
             to run the command with internet access"
        )));
    }
    Ok(())
}

/// The spawned process's end of the listener handover, used in its
/// `pre_exec` (see [`Broker`]): two raw descriptors, so it can be copied
/// into the closure.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ChildEnd {
    handoff: RawFd,
    answer: RawFd,
}

impl ChildEnd {
    /// In the spawned process, right after it installed the socket filter
    /// with `listener` (see `SocketFilter::install_with_listener`): tell the
    /// broker its PID and the listener's number, wait until the broker holds
    /// its own copy, and close the listener, so that the program it execs
    /// never has it (a process holding its own listener could answer its own
    /// notifications). Async-signal-safe: system calls on stack data only.
    pub(crate) fn hand_over(self, listener: RawFd) -> std::io::Result<()> {
        let outcome = self.exchange(listener);
        // SAFETY: closes the listener this process installed; nothing here
        // uses it again.
        unsafe { libc::close(listener) };
        outcome
    }

    fn exchange(self, listener: RawFd) -> std::io::Result<()> {
        // SAFETY: plain system call.
        let pid = unsafe { libc::getpid() };
        let mut message = [0u8; 8];
        message[..4].copy_from_slice(&pid.to_ne_bytes());
        message[4..].copy_from_slice(&listener.to_ne_bytes());
        // One write of fewer than PIPE_BUF bytes: all or nothing.
        // SAFETY: `message` is valid for its length.
        let written = unsafe { libc::write(self.handoff, message.as_ptr().cast(), message.len()) };
        if written != message.len() as isize {
            return Err(std::io::Error::last_os_error());
        }
        let millis = HANDOFF_TIMEOUT.as_millis() as libc::c_int;
        let mut pollfd = libc::pollfd {
            fd: self.answer,
            events: libc::POLLIN,
            revents: 0,
        };
        loop {
            // SAFETY: `pollfd` is one valid entry.
            let polled = unsafe { libc::poll(&mut pollfd, 1, millis) };
            if polled > 0 {
                break;
            }
            if polled == 0 {
                return Err(std::io::Error::from_raw_os_error(libc::ETIMEDOUT));
            }
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() != Some(libc::EINTR) {
                return Err(err);
            }
        }
        let mut answer = [0u8; 1];
        // SAFETY: `answer` is valid for one byte.
        let read = unsafe { libc::read(self.answer, answer.as_mut_ptr().cast(), 1) };
        if read == 1 && answer[0] == b'K' {
            Ok(())
        } else {
            // The broker could not take the listener; it says why itself.
            Err(std::io::Error::from_raw_os_error(libc::EPERM))
        }
    }
}

/// The launcher's side of one slirp4netns's broker, made before the spawn
/// (see the module documentation).
///
/// [`Broker::start`] starts its thread, which waits for the spawned process
/// to hand over its listener ([`ChildEnd::hand_over`]) and then serves its
/// notifications until no process uses the filter any more. The thread
/// holds the only copy of the listener once the handover is done: if it
/// ends, every brokered call fails with `ENOSYS`.
pub(crate) struct Broker {
    child_end: Option<ChildEnd>,
    setup: std::sync::mpsc::Receiver<std::result::Result<i32, String>>,
}

impl Broker {
    /// Start the broker thread for one slirp4netns, under `policy`.
    pub(crate) fn start(policy: HostReachPolicy) -> Result<Self> {
        let pipe = || -> Result<(OwnedFd, OwnedFd)> {
            let mut fds = [0 as RawFd; 2];
            // SAFETY: `fds` holds two descriptors.
            if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
                return Err(Error::Execution(format!(
                    "Failed to create slirp4netns's broker pipe: {}",
                    std::io::Error::last_os_error()
                )));
            }
            // SAFETY: both descriptors were just created and are owned here.
            Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
        };
        let (handoff_read, handoff_write) = pipe()?;
        let (answer_read, answer_write) = pipe()?;
        let (setup_tx, setup_rx) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("slirp4netns-broker".to_string())
            .spawn(move || {
                let taken = take_listener(&handoff_read, &answer_write);
                drop(handoff_read);
                drop(answer_write);
                match taken {
                    Ok((listener, main)) => {
                        let _ = setup_tx.send(Ok(main.pid));
                        serve(&listener, main, &policy);
                        debug!("slirp4netns's broker ends: no process uses its filter any more");
                    }
                    Err(reason) => {
                        warn!("slirp4netns's broker could not start: {reason}");
                        let _ = setup_tx.send(Err(reason));
                    }
                }
            })
            .map_err(|e| {
                Error::Execution(format!("Failed to start slirp4netns's broker thread: {e}"))
            })?;
        Ok(Self {
            child_end: Some(ChildEnd {
                handoff: handoff_write.into_raw_fd(),
                answer: answer_read.into_raw_fd(),
            }),
            setup: setup_rx,
        })
    }

    /// The descriptors the spawned process's `pre_exec` uses.
    pub(crate) fn child_end(&self) -> ChildEnd {
        self.child_end.expect("the child end is closed only after the spawn")
    }

    /// Close this launcher's copies of the child's end, once the spawn
    /// returned: a child that never handed its listener over then ends the
    /// broker's wait at once.
    pub(crate) fn close_child_end(&mut self) {
        if let Some(end) = self.child_end.take() {
            // SAFETY: the descriptors are owned by this broker and closed once.
            unsafe {
                libc::close(end.handoff);
                libc::close(end.answer);
            }
        }
    }

    /// Why the broker could not take the listener, once the spawn failed;
    /// `None` if it did or the reason is unknown.
    pub(crate) fn setup_failure(&self) -> Option<String> {
        match self.setup.recv_timeout(HANDOFF_TIMEOUT) {
            Ok(Err(reason)) => Some(reason),
            _ => None,
        }
    }
}

impl Drop for Broker {
    fn drop(&mut self) {
        self.close_child_end();
    }
}

/// The process slirp4netns runs as: the one that handed its listener over.
struct MainProcess {
    pid: i32,
    pidfd: OwnedFd,
}

/// Wait for the spawned process to hand its listener over, take a copy
/// (`pidfd_getfd(2)`) and answer it.
fn take_listener(
    handoff: &OwnedFd,
    answer: &OwnedFd,
) -> std::result::Result<(OwnedFd, MainProcess), String> {
    let mut message = [0u8; 8];
    let read = super::read_with_deadline(handoff.as_raw_fd(), &mut message, HANDOFF_TIMEOUT)
        .map_err(|e| format!("slirp4netns did not hand over its seccomp listener: {e}"))?;
    if read != message.len() {
        return Err(format!(
            "slirp4netns did not hand over its seccomp listener ({read} bytes)"
        ));
    }
    let pid = i32::from_ne_bytes([message[0], message[1], message[2], message[3]]);
    let fd = i32::from_ne_bytes([message[4], message[5], message[6], message[7]]);
    let pidfd = pidfd_open(pid).map_err(|e| format!("pidfd_open({pid}) failed: {e}"))?;
    let listener = pidfd_getfd(&pidfd, fd)
        .map_err(|e| format!("could not take slirp4netns's seccomp listener: {e}"))?;
    // SAFETY: `answer` is the pipe's write end; one byte from a static.
    let written = unsafe { libc::write(answer.as_raw_fd(), b"K".as_ptr().cast(), 1) };
    if written != 1 {
        return Err(format!(
            "could not answer slirp4netns's handover: {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok((listener, MainProcess { pid, pidfd }))
}

fn pidfd_open(pid: i32) -> std::io::Result<OwnedFd> {
    // SAFETY: integer arguments only.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: a new descriptor owned here.
    Ok(unsafe { OwnedFd::from_raw_fd(fd as RawFd) })
}

fn pidfd_getfd(pidfd: &OwnedFd, target: RawFd) -> std::io::Result<OwnedFd> {
    // SAFETY: integer arguments only.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_getfd, pidfd.as_raw_fd(), target, 0) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: a new (close-on-exec) descriptor owned here.
    Ok(unsafe { OwnedFd::from_raw_fd(fd as RawFd) })
}

/// The thread group (process) of thread `tid`, from `/proc/<tid>/status`.
/// The caller checks afterwards that the notification of `tid` is still
/// pending, so `tid` named that thread throughout, and a live thread's
/// group keeps its PID.
fn thread_group(tid: i32) -> Option<i32> {
    let status = std::fs::read_to_string(format!("/proc/{tid}/status")).ok()?;
    status
        .lines()
        .find_map(|line| line.strip_prefix("Tgid:"))
        .and_then(|value| value.trim().parse().ok())
}

/// What the broker answers a notification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Answer {
    /// The call's result.
    Value(i64),
    /// The call fails with this `errno`.
    Errno(i32),
    /// The call goes on unchanged (the tap helper's one `sendmsg(2)`).
    Continue,
}

/// Serve `listener`'s notifications until no process uses the filter.
fn serve(listener: &OwnedFd, main: MainProcess, policy: &HostReachPolicy) {
    let mut state = BrokerState {
        main,
        tap_handover_done: false,
        payload: vec![0u8; SENDTO_MAX],
    };
    loop {
        let mut pollfd = libc::pollfd {
            fd: listener.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: `pollfd` is one valid entry.
        let polled = unsafe { libc::poll(&mut pollfd, 1, -1) };
        if polled < 0 {
            if std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            break;
        }
        if pollfd.revents & libc::POLLIN == 0 {
            // POLLHUP: every process under the filter has ended.
            break;
        }
        // SAFETY: an all-zero `seccomp_notif` is valid, and RECV needs it
        // zeroed.
        let mut notif: libc::seccomp_notif = unsafe { std::mem::zeroed() };
        // SAFETY: `notif` is a writable `seccomp_notif`.
        if unsafe {
            libc::ioctl(
                listener.as_raw_fd(),
                SECCOMP_IOCTL_NOTIF_RECV as _,
                &mut notif,
            )
        } != 0
        {
            match std::io::Error::last_os_error().raw_os_error() {
                // The caller was interrupted or died before it was received.
                Some(libc::EINTR | libc::ENOENT) => continue,
                _ => break,
            }
        }
        let answer = state.answer(listener, &notif, policy);
        let mut response = libc::seccomp_notif_resp {
            id: notif.id,
            val: 0,
            error: 0,
            flags: 0,
        };
        match answer {
            Answer::Value(value) => response.val = value,
            Answer::Errno(errno) => response.error = -errno,
            Answer::Continue => {
                response.flags = libc::SECCOMP_USER_NOTIF_FLAG_CONTINUE as u32;
            }
        }
        // SAFETY: `response` is a valid `seccomp_notif_resp`. ENOENT: the
        // caller was interrupted or died meanwhile; nothing to do.
        unsafe {
            libc::ioctl(
                listener.as_raw_fd(),
                SECCOMP_IOCTL_NOTIF_SEND as _,
                &mut response,
            )
        };
    }
}

/// What the broker remembers between notifications.
struct BrokerState {
    main: MainProcess,
    /// Whether the tap helper's one `sendmsg(2)` went on.
    tap_handover_done: bool,
    payload: Vec<u8>,
}

impl BrokerState {
    fn answer(
        &mut self,
        listener: &OwnedFd,
        notif: &libc::seccomp_notif,
        policy: &HostReachPolicy,
    ) -> Answer {
        let nr = libc::c_long::from(notif.data.nr);
        if nr == libc::SYS_sendmsg {
            // See the module documentation: only the tap helper's handover,
            // once, and before the main process holds `tap0`.
            let tap_helper = notif.pid as i32 != self.main.pid;
            if tap_helper && !self.tap_handover_done {
                self.tap_handover_done = true;
                return Answer::Continue;
            }
            return Answer::Errno(libc::EPERM);
        }
        let call = if nr == libc::SYS_connect {
            Call::Connect
        } else if nr == libc::SYS_sendto {
            Call::SendTo
        } else {
            return Answer::Errno(libc::EPERM);
        };
        let outcome = Caller::open(listener, notif, &self.main)
            .and_then(|caller| broker_call(&caller, notif, call, policy, &mut self.payload));
        match outcome {
            Ok(answer) => answer,
            Err(errno) => Answer::Errno(errno),
        }
    }
}

/// The calls the broker makes on a process's behalf.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Call {
    Connect,
    SendTo,
}

/// A process descriptor: slirp4netns's own, kept, or another's, opened for
/// one call.
enum PidFd<'a> {
    Main(&'a OwnedFd),
    Other(OwnedFd),
}

impl PidFd<'_> {
    fn fd(&self) -> &OwnedFd {
        match self {
            PidFd::Main(fd) => fd,
            PidFd::Other(fd) => fd,
        }
    }
}

/// The process a notification came from, opened for the broker.
struct Caller<'a> {
    listener: &'a OwnedFd,
    id: u64,
    /// The calling thread.
    tid: i32,
    pidfd: PidFd<'a>,
}

impl<'a> Caller<'a> {
    /// Open the caller's process, and check that the notification is still
    /// pending, so the thread ID was not reused by another thread in
    /// between.
    fn open(
        listener: &'a OwnedFd,
        notif: &libc::seccomp_notif,
        main: &'a MainProcess,
    ) -> std::result::Result<Self, i32> {
        let tid = notif.pid as i32;
        let pidfd = if tid == main.pid {
            PidFd::Main(&main.pidfd)
        } else {
            let tgid = thread_group(tid).ok_or(libc::EPERM)?;
            if tgid == main.pid {
                PidFd::Main(&main.pidfd)
            } else {
                PidFd::Other(pidfd_open(tgid).map_err(|_| libc::EPERM)?)
            }
        };
        let caller = Self {
            listener,
            id: notif.id,
            tid,
            pidfd,
        };
        caller.still_pending()?;
        Ok(caller)
    }

    fn still_pending(&self) -> std::result::Result<(), i32> {
        let mut id = self.id;
        // SAFETY: `id` is a valid `u64` the call reads.
        let mut rc = unsafe {
            libc::ioctl(
                self.listener.as_raw_fd(),
                SECCOMP_IOCTL_NOTIF_ID_VALID as _,
                &mut id,
            )
        };
        if rc != 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINVAL) {
            // SAFETY: as above, with the number kernels before 5.9 know.
            rc = unsafe {
                libc::ioctl(
                    self.listener.as_raw_fd(),
                    SECCOMP_IOCTL_NOTIF_ID_VALID_OLD as _,
                    &mut id,
                )
            };
        }
        if rc == 0 { Ok(()) } else { Err(libc::ENOENT) }
    }

    /// Copy `buf.len()` bytes at `address` out of the caller, then check the
    /// notification is still pending (so the memory was the caller's).
    fn read(&self, address: u64, buf: &mut [u8]) -> std::result::Result<(), i32> {
        if buf.is_empty() {
            return Ok(());
        }
        let local = libc::iovec {
            iov_base: buf.as_mut_ptr().cast(),
            iov_len: buf.len(),
        };
        let remote = libc::iovec {
            iov_base: address as usize as *mut libc::c_void,
            iov_len: buf.len(),
        };
        // SAFETY: `local` covers `buf`; `remote` is only read, in the caller.
        let read = unsafe { libc::process_vm_readv(self.tid, &local, 1, &remote, 1, 0) };
        if read != buf.len() as isize {
            return Err(libc::EFAULT);
        }
        self.still_pending()
    }

    /// The caller's descriptor `fd`: the same open file description.
    fn descriptor(&self, fd: RawFd) -> std::result::Result<OwnedFd, i32> {
        pidfd_getfd(self.pidfd.fd(), fd).map_err(|e| e.raw_os_error().unwrap_or(libc::EBADF))
    }
}

/// `getsockopt(fd, SOL_SOCKET, option)` as an integer.
fn socket_option(fd: &OwnedFd, option: libc::c_int) -> std::result::Result<libc::c_int, i32> {
    let mut value: libc::c_int = 0;
    let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
    // SAFETY: `value` and `len` are valid for the call.
    let rc = unsafe {
        libc::getsockopt(
            fd.as_raw_fd(),
            libc::SOL_SOCKET,
            option,
            (&mut value as *mut libc::c_int).cast(),
            &mut len,
        )
    };
    if rc != 0 {
        return Err(last_errno());
    }
    Ok(value)
}

/// The `errno` of the last failed call.
fn last_errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO)
}

/// The `sendto(2)` flags the broker passes on: those that change neither
/// where nor how far the data goes. `MSG_DONTWAIT` and `MSG_NOSIGNAL` it
/// adds itself (see [`broker_call`]); `MSG_FASTOPEN` (a connection made by
/// `sendto(2)`, out of the `connect(2)` path) and `MSG_ZEROCOPY` (which
/// would send the broker's buffer after it is reused) fail with `EINVAL`.
const SENDTO_FLAGS: libc::c_int = libc::MSG_DONTWAIT
    | libc::MSG_NOSIGNAL
    | libc::MSG_MORE
    | libc::MSG_CONFIRM
    | libc::MSG_EOR
    | libc::MSG_OOB
    | libc::MSG_DONTROUTE;

/// Check and make one brokered call (see the module documentation).
fn broker_call(
    caller: &Caller<'_>,
    notif: &libc::seccomp_notif,
    call: Call,
    policy: &HostReachPolicy,
    payload: &mut [u8],
) -> std::result::Result<Answer, i32> {
    let args = notif.data.args;
    // `int fd`, `int flags` and `socklen_t addrlen`: the kernel reads the
    // low 32 bits.
    let fd = args[0] as u32 as i32;
    let (address, address_len) = match call {
        Call::Connect => (args[1], args[2] as u32),
        Call::SendTo => (args[4], args[5] as u32),
    };
    if address_len as usize > SOCKADDR_MAX {
        return Err(libc::EINVAL);
    }
    let flags = args[3] as u32 as libc::c_int;
    if call == Call::SendTo && flags & !SENDTO_FLAGS != 0 {
        return Err(libc::EINVAL);
    }
    let mut raw = [0u8; SOCKADDR_MAX];
    let raw = &mut raw[..address_len as usize];
    caller.read(address, raw)?;
    let destination = parse_destination(raw)?;
    // `AF_UNSPEC` only disconnects a socket in connect(2), but an IPv4 UDP
    // socket's sendto(2) reads it as `AF_INET`, as BSD did, and sends to the
    // address it carries (`udp_sendmsg`, net/ipv4/udp.c): refused, unchecked
    // as it would be. libslirp never sends one.
    if call == Call::SendTo && destination == Destination::Unspecified {
        debug!("slirp4netns's broker refuses a sendto(2) to AF_UNSPEC (SEC-464)");
        return Err(libc::EACCES);
    }
    let data_len = if call == Call::SendTo {
        let len = args[2] as usize;
        if len > payload.len() {
            return Err(libc::EMSGSIZE);
        }
        caller.read(args[1], &mut payload[..len])?;
        len
    } else {
        0
    };
    let socket = caller.descriptor(fd)?;
    let domain = socket_option(&socket, libc::SO_DOMAIN)?;
    if domain != libc::AF_INET && domain != libc::AF_INET6 {
        // The tap helper's Unix stream pair: nothing to connect or address.
        return Err(libc::EPERM);
    }
    if let Destination::Inet(destination) = destination {
        let transport = match socket_option(&socket, libc::SO_PROTOCOL)? {
            libc::IPPROTO_TCP => Transport::Tcp,
            libc::IPPROTO_UDP => Transport::Udp,
            _ => Transport::Other,
        };
        if let Err(refusal) = policy.check(destination, transport) {
            debug!(
                "slirp4netns's broker refuses {destination} ({transport:?}): {refusal:?} (SEC-464)"
            );
            return Err(libc::EACCES);
        }
    }
    // The call itself, on the caller's socket, with the broker's copies.
    let rc = match call {
        // SAFETY: `raw` is the copied address, valid for its length.
        Call::Connect => {
            // SAFETY: as above.
            let rc = unsafe { libc::connect(socket.as_raw_fd(), raw.as_ptr().cast(), address_len) };
            rc as isize
        }
        // SAFETY: `payload` holds `data_len` copied bytes and `raw` the
        // copied address. MSG_DONTWAIT keeps a full buffer from blocking the
        // broker (libslirp's sockets are non-blocking anyway); MSG_NOSIGNAL
        // keeps a broken pipe from signalling the launcher.
        Call::SendTo => unsafe {
            libc::sendto(
                socket.as_raw_fd(),
                payload.as_ptr().cast(),
                data_len,
                flags | libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL,
                raw.as_ptr().cast(),
                address_len,
            )
        },
    };
    if rc < 0 {
        return Err(last_errno());
    }
    Ok(Answer::Value(rc as i64))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::process::slirp4netns_confinement::SocketFilter;

    /// The raw convention of a system call's result: a value, or `-errno`.
    fn raw(rc: libc::c_long) -> i64 {
        if rc < 0 {
            -i64::from(std::io::Error::last_os_error().raw_os_error().unwrap_or(0))
        } else {
            rc
        }
    }

    /// Run `op` in a forked child under the socket filter, whose listener
    /// goes to a [`Broker`] with `policy`, as a launch runs slirp4netns, and
    /// return the raw results `op` records. `op` must not allocate (the test
    /// process is multithreaded).
    /// How many results an operation under [`brokered`] reports.
    const BROKERED_RESULTS: usize = 9;

    fn brokered<F: FnOnce(&mut [i64; BROKERED_RESULTS])>(
        policy: HostReachPolicy,
        op: F,
    ) -> [i64; BROKERED_RESULTS] {
        let filter = SocketFilter::new().expect("socket filter");
        let mut broker = Broker::start(policy).expect("broker");
        let child_end = broker.child_end();
        let (results_read, results_write) = nix::unistd::pipe().expect("pipe");
        // SAFETY: the child makes system calls only and ends with `_exit`.
        match unsafe { nix::unistd::fork() }.expect("fork") {
            nix::unistd::ForkResult::Child => {
                let Ok(listener) = filter.install_with_listener() else {
                    // SAFETY: ends the child.
                    unsafe { libc::_exit(100) };
                };
                if child_end.hand_over(listener).is_err() {
                    // SAFETY: ends the child.
                    unsafe { libc::_exit(101) };
                }
                let mut results = [0i64; BROKERED_RESULTS];
                op(&mut results);
                // SAFETY: `results` is valid for its size.
                unsafe {
                    libc::write(
                        results_write,
                        results.as_ptr().cast(),
                        std::mem::size_of_val(&results),
                    );
                    libc::_exit(0)
                };
            }
            nix::unistd::ForkResult::Parent { child } => {
                let _ = nix::unistd::close(results_write);
                broker.close_child_end();
                let mut bytes = [0u8; BROKERED_RESULTS * 8];
                let read = crate::process::read_with_deadline(
                    results_read,
                    &mut bytes,
                    Duration::from_secs(30),
                );
                let _ = nix::unistd::close(results_read);
                let status = nix::sys::wait::waitpid(child, None).expect("waitpid");
                assert_eq!(
                    status,
                    nix::sys::wait::WaitStatus::Exited(child, 0),
                    "the child ran its operations under the broker ({:?})",
                    broker.setup_failure()
                );
                assert_eq!(read.expect("the results"), bytes.len());
                let mut results = [0i64; BROKERED_RESULTS];
                for (i, chunk) in bytes.chunks_exact(8).enumerate() {
                    results[i] = i64::from_ne_bytes(chunk.try_into().expect("8 bytes"));
                }
                results
            }
        }
    }

    fn sockaddr_in(port: u16) -> libc::sockaddr_in {
        libc::sockaddr_in {
            sin_family: libc::AF_INET as libc::sa_family_t,
            sin_port: port.to_be(),
            sin_addr: libc::in_addr {
                s_addr: u32::from(Ipv4Addr::LOCALHOST).to_be(),
            },
            sin_zero: [0; 8],
        }
    }

    const SOCKADDR_IN_LEN: libc::socklen_t = std::mem::size_of::<libc::sockaddr_in>() as _;

    /// Under the filter and the broker: TCP to a host loopback port the launch
    /// names connects (the broker makes the connection, which arrives), to
    /// another fails with `EACCES` although something listens there, and so
    /// does UDP to the host's loopback; a datagram without an address is the
    /// kernel's to refuse; `sendmsg(2)` from slirp4netns itself, a source
    /// route, a raw socket and an SCTP socket are refused (SEC-464).
    #[test]
    fn slirp_host_reach_broker_makes_allowed_calls_and_refuses_the_rest() {
        let named = std::net::TcpListener::bind("127.0.0.1:0").expect("named port");
        let other = std::net::TcpListener::bind("127.0.0.1:0").expect("other port");
        let datagrams = std::net::UdpSocket::bind("127.0.0.1:0").expect("UDP port");
        for socket in [&named, &other] {
            socket.set_nonblocking(true).expect("non-blocking");
        }
        datagrams.set_nonblocking(true).expect("non-blocking");
        let named_port = named.local_addr().unwrap().port();
        let other_port = other.local_addr().unwrap().port();
        let udp_port = datagrams.local_addr().unwrap().port();
        let policy = HostReachPolicy::new(vec![], vec![], vec![named_port], vec![]);
        let results = brokered(policy, |out| {
            // SAFETY: plain system calls on stack data.
            unsafe {
                let tcp = |port: u16| {
                    let fd = libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0);
                    let addr = sockaddr_in(port);
                    raw(libc::connect(
                        fd,
                        (&addr as *const libc::sockaddr_in).cast(),
                        SOCKADDR_IN_LEN,
                    )
                    .into())
                };
                out[0] = tcp(named_port);
                out[1] = tcp(other_port);
                let udp = libc::socket(libc::AF_INET, libc::SOCK_DGRAM, 0);
                let addr = sockaddr_in(udp_port);
                out[2] = raw(libc::sendto(
                    udp,
                    b"x".as_ptr().cast(),
                    1,
                    0,
                    (&addr as *const libc::sockaddr_in).cast(),
                    SOCKADDR_IN_LEN,
                ) as libc::c_long);
                out[3] = raw(
                    libc::sendto(udp, b"x".as_ptr().cast(), 1, 0, std::ptr::null(), 0)
                        as libc::c_long,
                );
                let mut iov = libc::iovec {
                    iov_base: b"x".as_ptr().cast_mut().cast(),
                    iov_len: 1,
                };
                let mut msg: libc::msghdr = std::mem::zeroed();
                msg.msg_name = (&addr as *const libc::sockaddr_in).cast_mut().cast();
                msg.msg_namelen = SOCKADDR_IN_LEN;
                msg.msg_iov = &mut iov;
                msg.msg_iovlen = 1;
                out[4] = raw(libc::sendmsg(udp, &msg, 0) as libc::c_long);
                // A loose source route through 127.0.0.1 (RFC 791 LSRR).
                let lsrr: [u8; 8] = [131, 7, 4, 127, 0, 0, 1, 0];
                out[5] = raw(libc::setsockopt(
                    udp,
                    libc::IPPROTO_IP,
                    libc::IP_OPTIONS,
                    lsrr.as_ptr().cast(),
                    lsrr.len() as libc::socklen_t,
                )
                .into());
                out[6] =
                    raw(libc::socket(libc::AF_INET, libc::SOCK_RAW, libc::IPPROTO_ICMP).into());
                out[7] =
                    raw(libc::socket(libc::AF_INET, libc::SOCK_STREAM, libc::IPPROTO_SCTP).into());
                // An AF_UNSPEC address, which an IPv4 UDP socket's sendto(2)
                // reads as AF_INET.
                let mut unspecified = sockaddr_in(udp_port);
                unspecified.sin_family = libc::AF_UNSPEC as libc::sa_family_t;
                out[8] = raw(libc::sendto(
                    udp,
                    b"x".as_ptr().cast(),
                    1,
                    0,
                    (&unspecified as *const libc::sockaddr_in).cast(),
                    SOCKADDR_IN_LEN,
                ) as libc::c_long);
            }
        });
        assert_eq!(
            results[0], 0,
            "TCP to the named host loopback port connects"
        );
        assert_eq!(results[1], -i64::from(libc::EACCES), "TCP to another port");
        assert_eq!(
            results[2],
            -i64::from(libc::EACCES),
            "UDP to the host's loopback"
        );
        assert_eq!(
            results[3],
            -i64::from(libc::EDESTADDRREQ),
            "a datagram without address"
        );
        assert_eq!(
            results[4],
            -i64::from(libc::EPERM),
            "sendmsg(2) from slirp4netns"
        );
        assert_eq!(results[5], -i64::from(libc::EPERM), "a source route");
        assert_eq!(
            results[6],
            -i64::from(libc::ESOCKTNOSUPPORT),
            "a raw socket"
        );
        assert_eq!(
            results[7],
            -i64::from(libc::EPROTONOSUPPORT),
            "an SCTP socket"
        );
        assert_eq!(
            results[8],
            -i64::from(libc::EACCES),
            "a datagram to AF_UNSPEC (read as AF_INET)"
        );
        assert!(
            named.accept().is_ok(),
            "the named port's connection arrives"
        );
        assert!(other.accept().is_err(), "nothing arrives at the other port");
        let mut buf = [0u8; 8];
        assert!(
            datagrams.recv_from(&mut buf).is_err(),
            "no datagram arrives"
        );
    }

    /// A process that ends without handing its listener over leaves the
    /// broker nothing to serve: it says why.
    #[test]
    fn slirp_host_reach_broker_reports_a_missing_handover() {
        let mut broker =
            Broker::start(HostReachPolicy::new(vec![], vec![], vec![], vec![])).expect("broker");
        broker.close_child_end();
        let reason = broker.setup_failure().expect("a reason");
        assert!(reason.contains("did not hand over"), "{reason}");
    }

    /// This kernel runs the broker (the VMs the tests run on do).
    #[test]
    fn slirp_host_reach_kernel_support_is_detected() {
        check_kernel_support().expect("seccomp user notification and pidfd_getfd(2)");
    }

    /// Yama keeps the broker from slirp4netns under ptrace scope 3, and
    /// under scope 2 unless the launcher holds `CAP_SYS_PTRACE`; scopes 0
    /// and 1 (the launcher is slirp4netns's ancestor) and a kernel without
    /// Yama let it, and the refusal names the scope.
    #[test]
    fn slirp_host_reach_refuses_a_yama_scope_that_keeps_the_broker_out() {
        for holds_cap_sys_ptrace in [false, true] {
            let refusal = yama_refusal(Some("3\n"), holds_cap_sys_ptrace).expect("scope 3");
            assert!(refusal.contains("scope is 3"), "{refusal}");
            assert_eq!(yama_refusal(Some("1\n"), holds_cap_sys_ptrace), None);
            assert_eq!(yama_refusal(Some("0\n"), holds_cap_sys_ptrace), None);
            assert_eq!(yama_refusal(None, holds_cap_sys_ptrace), None);
        }
        let refusal = yama_refusal(Some("2\n"), false).expect("scope 2 without CAP_SYS_PTRACE");
        assert!(refusal.contains("scope is 2"), "{refusal}");
        assert_eq!(
            yama_refusal(Some("2\n"), true),
            None,
            "a root launcher under scope 2"
        );
    }

    fn v4(a: u8, b: u8, c: u8, d: u8) -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(a, b, c, d))
    }

    fn v6(text: &str) -> IpAddr {
        IpAddr::V6(text.parse().expect("IPv6 literal"))
    }

    /// The destinations the audit names, and their neighbours, are refused;
    /// public addresses are not.
    #[test]
    fn slirp_host_reach_policy_refuses_the_host_metadata_and_lan() {
        let cases: [(IpAddr, Option<Refusal>); 34] = [
            (v4(127, 0, 0, 1), Some(Refusal::Loopback)),
            (v4(127, 0, 0, 53), Some(Refusal::Loopback)),
            (v4(127, 255, 255, 254), Some(Refusal::Loopback)),
            (v4(0, 0, 0, 0), Some(Refusal::Unspecified)),
            (v4(0, 1, 2, 3), Some(Refusal::Unspecified)),
            (v4(169, 254, 169, 254), Some(Refusal::Metadata)),
            (v4(169, 254, 170, 2), Some(Refusal::Metadata)),
            (v4(100, 100, 100, 200), Some(Refusal::Metadata)),
            (v4(168, 63, 129, 16), Some(Refusal::Metadata)),
            (v4(169, 254, 1, 1), Some(Refusal::LinkLocal)),
            (v4(10, 0, 0, 1), Some(Refusal::Private)),
            (v4(172, 16, 0, 1), Some(Refusal::Private)),
            (v4(172, 31, 255, 254), Some(Refusal::Private)),
            (v4(192, 168, 1, 1), Some(Refusal::Private)),
            (v4(100, 64, 0, 1), Some(Refusal::Private)),
            (v4(100, 127, 255, 254), Some(Refusal::Private)),
            (v4(224, 0, 0, 251), Some(Refusal::Multicast)),
            (v4(255, 255, 255, 255), Some(Refusal::Reserved)),
            (v4(192, 0, 0, 192), Some(Refusal::Reserved)),
            (v4(198, 18, 0, 1), Some(Refusal::Reserved)),
            (v6("::1"), Some(Refusal::Loopback)),
            (v6("::"), Some(Refusal::Unspecified)),
            (v6("fd00:ec2::254"), Some(Refusal::Metadata)),
            (v6("fd12:3456::1"), Some(Refusal::Private)),
            (v6("fe80::1"), Some(Refusal::LinkLocal)),
            (v6("ff02::1"), Some(Refusal::Multicast)),
            (v6("::ffff:127.0.0.1"), Some(Refusal::Loopback)),
            (v6("::ffff:169.254.169.254"), Some(Refusal::Metadata)),
            (v6("64:ff9b::a9fe:a9fe"), Some(Refusal::Metadata)),
            (v6("::7f00:1"), Some(Refusal::Reserved)),
            // Public space stays open.
            (v4(1, 1, 1, 1), None),
            (v4(203, 0, 113, 2), None),
            (v6("2606:4700:4700::1111"), None),
            (v6("64:ff9b::101:101"), None),
        ];
        for (ip, expected) in cases {
            assert_eq!(classify(ip), expected, "{ip}");
            let policy = HostReachPolicy::new(vec![], vec![], vec![], vec![]);
            for transport in [Transport::Tcp, Transport::Udp, Transport::Other] {
                assert_eq!(
                    policy.check(SocketAddr::new(ip, 443), transport).err(),
                    expected,
                    "{ip} {transport:?}"
                );
            }
        }
        // The edges of the ranges.
        assert_eq!(classify(v4(172, 15, 255, 255)), None);
        assert_eq!(classify(v4(172, 32, 0, 0)), None);
        assert_eq!(classify(v4(100, 63, 255, 255)), None);
        assert_eq!(classify(v4(100, 128, 0, 0)), None);
        assert_eq!(classify(v4(169, 253, 255, 255)), None);
        assert_eq!(classify(v4(223, 255, 255, 255)), None);
        assert_eq!(classify(v4(198, 20, 0, 0)), None);
        assert_eq!(classify(v6("fbff::1")), None);
    }

    /// An address one of the host's interfaces holds is the host, whatever
    /// its range, also as an IPv4-mapped address.
    #[test]
    fn slirp_host_reach_policy_refuses_the_hosts_own_addresses() {
        let policy = HostReachPolicy::new(
            vec![v4(203, 0, 113, 7), v6("2001:db8::7")],
            vec![],
            vec![],
            vec![],
        );
        for ip in [
            v4(203, 0, 113, 7),
            v6("::ffff:203.0.113.7"),
            v6("2001:db8::7"),
        ] {
            assert_eq!(
                policy.check(SocketAddr::new(ip, 22), Transport::Tcp),
                Err(Refusal::HostAddress),
                "{ip}"
            );
        }
        assert_eq!(
            policy.check(SocketAddr::new(v4(203, 0, 113, 8), 22), Transport::Tcp),
            Ok(())
        );
    }

    /// The two host destinations slirp4netns is configured to use stay open,
    /// on exactly their port and transport.
    #[test]
    fn slirp_host_reach_policy_keeps_dns_and_named_loopback_ports() {
        let policy = HostReachPolicy::new(
            vec![],
            [v4(127, 0, 0, 53), v4(192, 168, 1, 1), v6("fe80::1")]
                .into_iter()
                .map(|ip| SocketAddr::new(ip, 53))
                .chain([SocketAddr::new(v4(10, 0, 0, 9), 5353)])
                .collect(),
            vec![8080],
            vec![],
        );
        let check = |ip: IpAddr, port: u16, transport: Transport| {
            policy.check(SocketAddr::new(ip, port), transport)
        };
        for resolver in [v4(127, 0, 0, 53), v4(192, 168, 1, 1), v6("fe80::1")] {
            assert_eq!(check(resolver, 53, Transport::Udp), Ok(()), "{resolver}");
            assert_eq!(check(resolver, 53, Transport::Tcp), Ok(()), "{resolver}");
            assert!(check(resolver, 54, Transport::Udp).is_err(), "{resolver}");
            assert!(check(resolver, 53, Transport::Other).is_err(), "{resolver}");
        }
        assert_eq!(
            check(v4(127, 0, 0, 1), 53, Transport::Udp),
            Err(Refusal::Loopback)
        );
        // The launch's own DNS upstream, at exactly its port.
        assert_eq!(check(v4(10, 0, 0, 9), 5353, Transport::Udp), Ok(()));
        assert_eq!(check(v4(10, 0, 0, 9), 5353, Transport::Tcp), Ok(()));
        assert_eq!(
            check(v4(10, 0, 0, 9), 53, Transport::Udp),
            Err(Refusal::Private)
        );
        assert_eq!(check(v4(127, 0, 0, 1), 8080, Transport::Tcp), Ok(()));
        assert_eq!(
            check(v4(127, 0, 0, 1), 8080, Transport::Udp),
            Err(Refusal::Loopback)
        );
        assert_eq!(
            check(v4(127, 0, 0, 1), 8081, Transport::Tcp),
            Err(Refusal::Loopback)
        );
        assert_eq!(
            check(v4(127, 0, 0, 2), 8080, Transport::Tcp),
            Err(Refusal::Loopback)
        );
        assert_eq!(
            check(v6("::1"), 8080, Transport::Tcp),
            Err(Refusal::Loopback)
        );
    }

    /// A range the launch admits its workload to by name stays reachable,
    /// the LAN and the host's own addresses alike, but never the host's
    /// loopback, a link-local address or a metadata service: an IP literal
    /// in an allowlist cannot open those, in whatever form it is written.
    #[test]
    fn slirp_host_reach_policy_keeps_what_the_launch_admits() {
        let policy = HostReachPolicy::new(
            vec![v4(10, 1, 2, 3), v4(203, 0, 113, 7)],
            vec![],
            vec![],
            vec![
                AdmittedRange::new(v4(10, 0, 0, 0), 8),
                AdmittedRange::new(v4(169, 254, 169, 254), 32),
                AdmittedRange::new(v4(169, 254, 0, 0), 16),
                AdmittedRange::new(v4(127, 0, 0, 0), 8),
                AdmittedRange::new(v4(0, 0, 0, 0), 8),
                AdmittedRange::new(v6("fd00::"), 8),
                AdmittedRange::new(v6("fe80::"), 10),
                AdmittedRange::new(v6("::ffff:169.254.169.254"), 128),
                AdmittedRange::new(v6("64:ff9b::a9fe:a9fe"), 128),
                AdmittedRange::at_port(v4(169, 254, 169, 254), 80),
                AdmittedRange::new(v4(100, 64, 0, 0), 10),
                AdmittedRange::new(v4(168, 63, 129, 16), 32),
            ],
        );
        for transport in [Transport::Tcp, Transport::Udp] {
            let check = |ip: IpAddr| policy.check(SocketAddr::new(ip, 80), transport);
            assert_eq!(check(v4(10, 9, 8, 7)), Ok(()), "{transport:?}");
            assert_eq!(check(v4(100, 64, 0, 7)), Ok(()), "{transport:?}");
            assert_eq!(check(v6("fd00::1")), Ok(()), "{transport:?}");
            for metadata in [
                v4(169, 254, 169, 254),
                v6("fd00:ec2::254"),
                v6("::ffff:169.254.169.254"),
                v6("64:ff9b::a9fe:a9fe"),
                v4(169, 254, 170, 2),
                v4(100, 100, 100, 200),
                v4(168, 63, 129, 16),
            ] {
                assert_eq!(
                    check(metadata),
                    Err(Refusal::Metadata),
                    "{metadata} {transport:?}: no admission opens a metadata service"
                );
            }
            assert_eq!(check(v4(169, 254, 1, 1)), Err(Refusal::LinkLocal));
            assert_eq!(check(v6("fe80::1")), Err(Refusal::LinkLocal));
            assert_eq!(check(v4(0, 0, 0, 0)), Err(Refusal::Unspecified));
            assert_eq!(check(v4(192, 168, 1, 1)), Err(Refusal::Private));
            assert_eq!(check(v4(127, 0, 0, 1)), Err(Refusal::Loopback));
            assert_eq!(
                check(v4(10, 1, 2, 3)),
                Ok(()),
                "a host address the launch names"
            );
            assert_eq!(
                check(v4(203, 0, 113, 7)),
                Err(Refusal::HostAddress),
                "one it does not name"
            );
        }
        assert!(IpPrefix::new(v4(0, 0, 0, 0), 0).contains(v4(192, 168, 1, 1)));
        assert!(!IpPrefix::new(v4(0, 0, 0, 0), 0).contains(v6("fd00::1")));
        assert!(IpPrefix::new(v6("::"), 0).contains(v6("fd00::1")));
        assert!(IpPrefix::new(v4(10, 0, 0, 1), 40).contains(v4(10, 0, 0, 1)));
        assert!(!IpPrefix::new(v4(10, 0, 0, 1), 32).contains(v4(10, 0, 0, 2)));
        assert!(IpPrefix::new(v6("::ffff:10.0.0.0"), 104).contains(v4(10, 0, 0, 2)));
        assert!(!IpPrefix::new(v6("::ffff:10.0.0.0"), 104).contains(v4(11, 0, 0, 2)));
        assert!(!IpPrefix::new(v6("::"), 0).contains(v4(10, 0, 0, 2)));
        assert_eq!(
            IpPrefix::new(v4(10, 1, 2, 3), 8),
            IpPrefix::new(v6("::ffff:10.0.0.0"), 104)
        );
        assert_eq!(
            IpPrefix::new(v6("2001:db8::7"), 64),
            IpPrefix::new(v6("2001:db8::"), 64)
        );
    }

    /// The host's LAN is refused in public space as much as in private, in
    /// both families: every on-link prefix of its interfaces and the far end
    /// (and the prefix around it) of each point-to-point link. An empty `/0`
    /// prefix names no LAN. An admission at one port opens that one service.
    #[test]
    fn slirp_host_reach_policy_refuses_the_hosts_lan_in_any_range() {
        let interfaces = [
            HostInterfaceAddress {
                address: v4(198, 51, 100, 10),
                prefix_len: 26,
                peer: None,
            },
            HostInterfaceAddress {
                address: v6("2001:db8:1::7"),
                prefix_len: 64,
                peer: None,
            },
            HostInterfaceAddress {
                address: v4(203, 0, 113, 77),
                prefix_len: 32,
                peer: Some(v4(192, 0, 2, 1)),
            },
            HostInterfaceAddress {
                address: v4(203, 0, 113, 200),
                prefix_len: 30,
                peer: Some(v4(198, 51, 100, 201)),
            },
            HostInterfaceAddress {
                address: v6("2001:db8:9::1"),
                prefix_len: 0,
                peer: None,
            },
        ];
        let policy = HostReachPolicy::new(
            interfaces.iter().map(|interface| interface.address).collect(),
            vec![],
            vec![],
            vec![AdmittedRange::at_port(v4(198, 51, 100, 30), 8443)],
        )
        .with_on_link(interfaces.iter().flat_map(HostInterfaceAddress::on_link).collect());
        for transport in [Transport::Tcp, Transport::Udp, Transport::Other] {
            let check = |ip: IpAddr| policy.check(SocketAddr::new(ip, 443), transport);
            for lan in [
                v4(198, 51, 100, 20),
                v4(198, 51, 100, 0),
                v4(198, 51, 100, 63),
                v6("::ffff:198.51.100.20"),
                v6("2001:db8:1::1"),
                v6("2001:db8:1:0:ffff:ffff:ffff:ffff"),
                v4(192, 0, 2, 1),
                v4(198, 51, 100, 202),
                v4(203, 0, 113, 201),
            ] {
                assert_eq!(check(lan), Err(Refusal::OnLink), "{lan} {transport:?}");
            }
            for address in [
                v4(198, 51, 100, 10),
                v6("2001:db8:1::7"),
                v6("2001:db8:9::1"),
            ] {
                assert_eq!(
                    check(address),
                    Err(Refusal::HostAddress),
                    "{address} {transport:?}"
                );
            }
            for public in [
                v4(198, 51, 100, 64),
                v4(203, 0, 113, 76),
                v4(192, 0, 2, 2),
                v6("2001:db8:2::1"),
                v6("2001:db8:9::2"),
            ] {
                assert_eq!(check(public), Ok(()), "{public} {transport:?}");
            }
        }
        let at = |ip: IpAddr, port: u16, transport: Transport| {
            policy.check(SocketAddr::new(ip, port), transport)
        };
        assert_eq!(at(v4(198, 51, 100, 30), 8443, Transport::Tcp), Ok(()));
        assert_eq!(at(v4(198, 51, 100, 30), 8443, Transport::Udp), Ok(()));
        assert_eq!(
            at(v4(198, 51, 100, 30), 443, Transport::Tcp),
            Err(Refusal::OnLink),
            "only the admitted port"
        );
        assert_eq!(
            at(v4(198, 51, 100, 31), 8443, Transport::Tcp),
            Err(Refusal::OnLink),
            "only the admitted address"
        );
    }

    /// The policy a launch builds from what it read of the host
    /// (`HostReachPolicy::from_host`, which `for_launch` feeds with
    /// `getifaddrs(3)` and `/etc/resolv.conf`) refuses the host's on-link
    /// prefixes and its own addresses, and keeps its nameservers' port 53,
    /// on-link or not.
    #[test]
    fn slirp_host_reach_policy_of_a_launch_refuses_what_the_host_has_on_link() {
        let interfaces = [
            HostInterfaceAddress {
                address: v4(127, 0, 0, 1),
                prefix_len: 8,
                peer: None,
            },
            HostInterfaceAddress {
                address: v4(198, 51, 100, 10),
                prefix_len: 24,
                peer: None,
            },
        ];
        let policy = HostReachPolicy::from_host(
            &interfaces,
            "nameserver 198.51.100.1\n",
            &[8080],
            vec![],
            None,
        );
        let check = |destination: &str, transport| {
            policy.check(destination.parse().expect("socket address"), transport)
        };
        assert_eq!(check("198.51.100.1:53", Transport::Udp), Ok(()));
        assert_eq!(check("198.51.100.1:53", Transport::Tcp), Ok(()));
        assert_eq!(
            check("198.51.100.1:80", Transport::Tcp),
            Err(Refusal::OnLink)
        );
        assert_eq!(
            check("198.51.100.200:443", Transport::Udp),
            Err(Refusal::OnLink)
        );
        assert_eq!(
            check("198.51.100.10:22", Transport::Tcp),
            Err(Refusal::HostAddress)
        );
        assert_eq!(check("127.0.0.1:8080", Transport::Tcp), Ok(()));
        assert_eq!(check("203.0.113.9:443", Transport::Tcp), Ok(()));
    }

    /// `getifaddrs(3)` is read with each address's prefix: the loopback
    /// interface holds `127.0.0.1/8` wherever it is up (skipped, and
    /// recorded, where it is not), and puts `127.0.0.0/8` on-link.
    #[test]
    fn slirp_host_reach_interfaces_are_listed_with_their_prefixes() {
        let interfaces = host_interfaces().expect("getifaddrs(3)");
        for interface in &interfaces {
            let bits = if interface.address.is_ipv4() { 32 } else { 128 };
            assert!(interface.prefix_len <= bits, "{interface:?}");
        }
        let Some(loopback) =
            interfaces.iter().find(|interface| interface.address == v4(127, 0, 0, 1))
        else {
            ci_skip_tracker::skip_void!(
                "the loopback interface holds no 127.0.0.1 here (a network namespace whose lo \
                 was never brought up), so its prefix cannot be checked"
            );
        };
        assert_eq!((loopback.prefix_len, loopback.peer), (8, None));
        assert_eq!(
            loopback.on_link().collect::<Vec<_>>(),
            vec![IpPrefix::new(v4(127, 0, 0, 0), 8)]
        );
    }

    #[test]
    fn slirp_host_reach_resolvers_are_read_as_libslirp_reads_them() {
        assert_eq!(
            resolv_conf_nameservers(
                "# generated\nnameserver 127.0.0.53\nnameserver\tfe80::1%eth0\n\
                 nameserverx 1.2.3.4\noptions edns0\nsearch example\nnameserver bogus\n"
            ),
            vec![v4(127, 0, 0, 53), v6("fe80::1")]
        );
        assert_eq!(
            resolv_conf_nameservers("search example\n"),
            vec![v4(127, 0, 0, 1), v6("::1")]
        );
    }

    #[test]
    fn slirp_host_reach_addresses_are_parsed_as_the_kernel_reads_them() {
        let mut sin = [0u8; 16];
        sin[..2].copy_from_slice(&(libc::AF_INET as u16).to_ne_bytes());
        sin[2..4].copy_from_slice(&443u16.to_be_bytes());
        sin[4..8].copy_from_slice(&[169, 254, 169, 254]);
        assert_eq!(
            parse_destination(&sin),
            Ok(Destination::Inet("169.254.169.254:443".parse().unwrap()))
        );
        assert_eq!(parse_destination(&sin[..15]), Err(libc::EINVAL));
        let mut sin6 = [0u8; 28];
        sin6[..2].copy_from_slice(&(libc::AF_INET6 as u16).to_ne_bytes());
        sin6[2..4].copy_from_slice(&80u16.to_be_bytes());
        sin6[8..24].copy_from_slice(&"fd00:ec2::254".parse::<Ipv6Addr>().unwrap().octets());
        assert_eq!(
            parse_destination(&sin6),
            Ok(Destination::Inet("[fd00:ec2::254]:80".parse().unwrap()))
        );
        assert_eq!(parse_destination(&sin6[..24]), parse_destination(&sin6));
        assert_eq!(parse_destination(&sin6[..23]), Err(libc::EINVAL));
        let unspec = (libc::AF_UNSPEC as u16).to_ne_bytes();
        assert_eq!(parse_destination(&unspec), Ok(Destination::Unspecified));
        let unix = (libc::AF_UNIX as u16).to_ne_bytes();
        assert_eq!(parse_destination(&unix), Err(libc::EAFNOSUPPORT));
        assert_eq!(parse_destination(&[]), Err(libc::EINVAL));
    }
}
