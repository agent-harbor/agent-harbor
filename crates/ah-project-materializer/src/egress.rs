// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **egress guard** of a confined fetch: a `resolve` or `materialize`
//! granted the network cannot reach the cloud instance-metadata service, or
//! any other link-local destination, through the tools it fetches with.
//!
//! A fetch granted `network.fetch` reaches the network through the host the
//! client runs on ([`crate::client::FetchSandbox::network`]), and the host
//! reaches the instance-metadata service of the cloud machine it runs on
//! (`169.254.169.254`, `fd00:ec2::254`), which hands the machine's
//! credentials to any local HTTP client. The preparer does not
//! choose the URLs a fetch connects to: the project definition (the
//! membership the materializer reads), a submodule, or an HTTP redirect from
//! any server the fetch reaches names them. A registered materializer is
//! trusted code; these URLs are not.
//!
//! The guard is a SOCKS5 proxy (RFC 1928,
//! <https://www.rfc-editor.org/rfc/rfc1928>) the client runs on the host
//! loopback for the length of one fetch. The fetch's tools are pointed at it
//! ([`GuardedEgress::environment`], [`GuardedEgress::git_config`]): Git
//! through `http.proxy`
//! (<https://git-scm.com/docs/git-config#Documentation/git-config.txt-httpproxy>),
//! which its submodule fetches inherit, and libcurl-based tools through
//! `all_proxy`, `https_proxy` and `http_proxy`
//! (<https://curl.se/libcurl/c/CURLOPT_PROXY.html>). The `socks5h` scheme
//! makes the client hand the host *name* to the proxy, so the guard resolves
//! it itself:
//!
//! 1. a host name is resolved once, through the guard's [`HostResolver`]; an
//!    address literal is taken as is;
//! 2. every address of the answer is judged ([`blocked_destination`]); a
//!    single link-local or metadata address refuses the whole name, since the
//!    connection could use any of them;
//! 3. the guard connects to the addresses it judged and to nothing else (the
//!    connection is *pinned*), through its [`EgressConnector`], trying them
//!    as the fetch's own client would have (RFC 8305), so an address that
//!    never answers does not stall the fetch.
//!
//! The check is thus made on the final resolved address, at connect time: an
//! answer that changes between some earlier lookup and the connection (DNS
//! rebinding) cannot move the connection, because the guard looks up once
//! and connects to what it judged. An HTTP redirect is a new connection the
//! client opens through the proxy and is judged the same way, so a redirect
//! to a metadata address is refused too.
//!
//! Git's other ways out, its `git://` and `ssh://` transports and its remote
//! helpers (`<helper>::<address>`, which run an installed
//! `git-remote-<helper>`), do not use the HTTP proxy, so the Git
//! configuration the guard passes refuses them: a guarded fetch speaks
//! HTTP(S), through the guard, and reads local repositories
//! ([`GuardedEgress::git_config`]).
//!
//! A program that ignores the proxy configuration and opens sockets itself
//! is not asked to cooperate: the fetch runs in a network namespace of its
//! own whose only way out is the guard's port
//! ([`crate::client::FetchSandbox::network`]), so such a connection reaches
//! nothing, and every connection that leaves the fetch is one the guard
//! judged. In that namespace the host loopback the guard listens on has
//! another address ([`GuardedEgress::reached_at`]).

use ah_outbound_address::{HostResolver, SystemResolver};
use std::collections::VecDeque;
use std::fmt;
use std::future::Future;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// IPv4 destinations a confined fetch never reaches, with the reason a
/// refusal quotes.
///
/// - `169.254.0.0/16` is link-local (RFC 3927); every cloud's
///   instance-metadata service listens there (`169.254.169.254`: AWS, Google
///   Cloud, Azure, Oracle Cloud, OpenStack, DigitalOcean, Hetzner), as do the
///   AWS ECS task metadata and EKS Pod Identity credential endpoints
///   (`169.254.170.2`, `169.254.170.23`).
/// - `100.100.100.200` is the Alibaba Cloud ECS metadata service
///   (<https://www.alibabacloud.com/help/en/ecs/user-guide/view-instance-metadata>).
/// - `168.63.129.16` is the Azure host endpoint (WireServer), which serves
///   the VM agent its goal state and extension settings
///   (<https://learn.microsoft.com/en-us/azure/virtual-network/what-is-ip-address-168-63-129-16>).
/// - `192.0.0.192` is the Oracle Cloud Infrastructure Classic metadata
///   service.
const BLOCKED_V4: &[(Ipv4Addr, u32, &str)] = &[
    (
        Ipv4Addr::new(169, 254, 0, 0),
        16,
        "a link-local address (169.254.0.0/16), where cloud instance-metadata services listen",
    ),
    (
        Ipv4Addr::new(100, 100, 100, 200),
        32,
        "the Alibaba Cloud instance-metadata address",
    ),
    (
        Ipv4Addr::new(168, 63, 129, 16),
        32,
        "the Azure host endpoint (WireServer)",
    ),
    (
        Ipv4Addr::new(192, 0, 0, 192),
        32,
        "the Oracle Cloud Classic instance-metadata address",
    ),
];

/// IPv6 destinations a confined fetch never reaches (see [`BLOCKED_V4`]).
///
/// - `fe80::/10` is link-local (RFC 4291 §2.5.6).
/// - `fd00:ec2::/32` holds the AWS instance services reachable over IPv6:
///   the instance-metadata service `fd00:ec2::254`, the DNS resolver
///   `fd00:ec2::253`, the time service `fd00:ec2::123` and the EKS Pod
///   Identity credential endpoint `fd00:ec2::23`
///   (<https://docs.aws.amazon.com/AWSEC2/latest/UserGuide/instancedata-data-retrieval.html>).
/// - `fd20:ce::254` is the Google Cloud metadata server's IPv6 address
///   (<https://cloud.google.com/compute/docs/metadata/querying-metadata>).
/// - `fd00:c1::a9fe:a9fe` is the Oracle Cloud Infrastructure
///   instance-metadata service's IPv6 address, as cloud-init's Oracle
///   datasource reaches it
///   (<https://sources.debian.org/src/cloud-init/25.3-2/cloudinit/sources/DataSourceOracle.py>).
/// - `fd00:a9fe:a9fe::1` is the Akamai (Linode) metadata service's IPv6
///   address (<https://techdocs.akamai.com/cloud-computing/docs/metadata-service-api>).
/// - `fd00:42::42` is the Scaleway instance-metadata service's IPv6 address
///   (<https://docs.cloud-init.io/en/26.1/reference/datasources/scaleway.html>).
/// - `fd00::fe` is refused because the security requirements for materializer
///   fetches name it with the instance-metadata addresses; no provider's
///   documentation for it was found, so only that one address is refused.
const BLOCKED_V6: &[(Ipv6Addr, u32, &str)] = &[
    (
        Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 0),
        10,
        "a link-local address (fe80::/10)",
    ),
    (
        Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0),
        32,
        "an AWS instance-services address (fd00:ec2::/32), where the instance-metadata service listens",
    ),
    (
        Ipv6Addr::new(0xfd20, 0x00ce, 0, 0, 0, 0, 0, 0x0254),
        128,
        "the Google Cloud instance-metadata address",
    ),
    (
        Ipv6Addr::new(0xfd00, 0x00c1, 0, 0, 0, 0, 0xa9fe, 0xa9fe),
        128,
        "the Oracle Cloud instance-metadata address",
    ),
    (
        Ipv6Addr::new(0xfd00, 0xa9fe, 0xa9fe, 0, 0, 0, 0, 0x0001),
        128,
        "the Akamai (Linode) instance-metadata address",
    ),
    (
        Ipv6Addr::new(0xfd00, 0x0042, 0, 0, 0, 0, 0, 0x0042),
        128,
        "the Scaleway instance-metadata address",
    ),
    (
        Ipv6Addr::new(0xfd00, 0, 0, 0, 0, 0, 0, 0x00fe),
        128,
        "an IPv6 instance-metadata address (fd00::fe)",
    ),
];

/// Why a confined fetch must not connect to `ip`, or `None` when it may.
///
/// Link-local addresses and the known instance-metadata endpoints are
/// refused ([`BLOCKED_V4`], [`BLOCKED_V6`]). An IPv6 address that embeds an
/// IPv4 one is judged by the address it embeds, since that is what the
/// connection reaches: IPv4-mapped (`::ffff:a.b.c.d`, how a dual-stack socket
/// spells an IPv4 destination), IPv4-compatible (`::a.b.c.d`),
/// IPv4-translated (`::ffff:0:a.b.c.d`, RFC 2765), NAT64 (`64:ff9b::/96`,
/// RFC 6052, and the local-use `64:ff9b:1::/48`, RFC 8215, read as a `/96`)
/// and 6to4 (`2002::/16`, RFC 3056).
///
/// Loopback and private addresses are not refused: a developer machine's
/// local mirror is a legitimate source. (A multi-tenant server's rule for
/// tenant-supplied destinations is wider: `ah_outbound_address`.)
pub fn blocked_destination(ip: IpAddr) -> Option<&'static str> {
    match ip {
        IpAddr::V4(v4) => blocked_v4(v4),
        IpAddr::V6(v6) => match embedded_ipv4(v6) {
            Some(v4) => blocked_v4(v4),
            None => BLOCKED_V6
                .iter()
                .find(|(network, prefix, _)| v6_in(v6, *network, *prefix))
                .map(|(_, _, reason)| *reason),
        },
    }
}

fn blocked_v4(ip: Ipv4Addr) -> Option<&'static str> {
    BLOCKED_V4
        .iter()
        .find(|(network, prefix, _)| v4_in(ip, *network, *prefix))
        .map(|(_, _, reason)| *reason)
}

/// The IPv4 address an IPv6 address embeds, for the forms that reach it
/// (see [`blocked_destination`]).
fn embedded_ipv4(ip: Ipv6Addr) -> Option<Ipv4Addr> {
    let s = ip.segments();
    let v4 = |high: u16, low: u16| {
        let [a, b] = high.to_be_bytes();
        let [c, d] = low.to_be_bytes();
        Ipv4Addr::new(a, b, c, d)
    };
    match s {
        // IPv4-mapped `::ffff:0:0/96` and IPv4-compatible `::/96` (which
        // includes `::` and `::1`, read as 0.0.0.0 and 0.0.0.1: neither is
        // refused, as no rule names them).
        [0, 0, 0, 0, 0, 0xffff | 0, high, low] => Some(v4(high, low)),
        // IPv4-translated `::ffff:0:0:0/96`.
        [0, 0, 0, 0, 0xffff, 0, high, low] => Some(v4(high, low)),
        // NAT64, well-known `64:ff9b::/96` and local-use `64:ff9b:1::/48`.
        [0x64, 0xff9b, 0, 0, 0, 0, high, low] | [0x64, 0xff9b, 1, _, _, _, high, low] => {
            Some(v4(high, low))
        }
        // 6to4 `2002::/16`: the IPv4 address is in bits 16..48.
        [0x2002, high, low, ..] => Some(v4(high, low)),
        _ => None,
    }
}

fn v4_in(ip: Ipv4Addr, network: Ipv4Addr, prefix: u32) -> bool {
    let mask = u32::MAX.checked_shl(32 - prefix).unwrap_or(0);
    (u32::from(ip) & mask) == (u32::from(network) & mask)
}

fn v6_in(ip: Ipv6Addr, network: Ipv6Addr, prefix: u32) -> bool {
    let mask = u128::MAX.checked_shl(128 - prefix).unwrap_or(0);
    (u128::from(ip) & mask) == (u128::from(network) & mask)
}

/// A connection the guard refused because its destination is blocked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EgressRefusal {
    /// The destination as the client named it (a host name or an address)
    /// and its port.
    pub destination: String,
    /// The blocked address it named or resolved to.
    pub address: IpAddr,
    /// Why the address is blocked ([`blocked_destination`]).
    pub reason: &'static str,
}

impl fmt::Display for EgressRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let host = self
            .destination
            .rsplit_once(':')
            .map_or(self.destination.as_str(), |(host, _)| host);
        if parse_address_literal(host) == Some(self.address) {
            write!(f, "{} is {}", self.destination, self.reason)
        } else {
            write!(
                f,
                "{} resolves to {}, {}",
                self.destination, self.address, self.reason
            )
        }
    }
}

/// The future an [`EgressConnector`] returns.
pub type ConnectFuture = Pin<Box<dyn Future<Output = io::Result<TcpStream>> + Send>>;

/// How the guard opens the connection to a vetted address. The guard only
/// ever asks for addresses it judged; injectable so a test can see which
/// addresses those were and route them to a local server.
pub trait EgressConnector: Send + Sync {
    /// Open a TCP connection to exactly `address`.
    fn connect(&self, address: SocketAddr) -> ConnectFuture;
}

/// Plain TCP connections ([`TcpStream::connect`]).
#[derive(Clone, Copy, Debug, Default)]
pub struct TcpConnector;

impl EgressConnector for TcpConnector {
    fn connect(&self, address: SocketAddr) -> ConnectFuture {
        Box::pin(TcpStream::connect(address))
    }
}

/// At most this many refusals are kept for [`EgressGuard::refusals`]; each is
/// logged whatever the count.
const MAX_RECORDED_REFUSALS: usize = 256;
/// A client that has not finished the SOCKS handshake by then is dropped.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);
/// A host name that has not resolved by then is unreachable.
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(30);
/// Each vetted address gets this long to accept the connection, and so do
/// all of a destination's addresses together.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// While a connection attempt is pending, the next address is tried after
/// this long: RFC 8305's recommended Connection Attempt Delay
/// (<https://www.rfc-editor.org/rfc/rfc8305#section-5>).
const ATTEMPT_DELAY: Duration = Duration::from_millis(250);
/// The most connections one guard holds at once. Each costs the client two
/// descriptors (the fetch's end and the destination's), so without a bound a
/// fetch could run the client out of them. A fetch that opens more waits, in
/// the listener's backlog, for one to end. Git holds one or two at a time,
/// a few more when it fetches submodules in parallel.
const MAX_CONNECTIONS: usize = 64;

/// The egress policy of confined fetches, and the resolver and connector it
/// works through. See the [module documentation](self).
///
/// Cheap to clone; the clones share the record of refusals.
#[derive(Clone)]
pub struct EgressGuard {
    resolver: Arc<dyn HostResolver>,
    connector: Arc<dyn EgressConnector>,
    refusals: Arc<Mutex<Vec<EgressRefusal>>>,
}

impl EgressGuard {
    /// The system resolver and plain TCP connections.
    pub fn new() -> Self {
        Self {
            resolver: Arc::new(SystemResolver),
            connector: Arc::new(TcpConnector),
            refusals: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// The same guard resolving host names through `resolver`.
    pub fn with_resolver(mut self, resolver: Arc<dyn HostResolver>) -> Self {
        self.resolver = resolver;
        self
    }

    /// The same guard connecting through `connector`.
    pub fn with_connector(mut self, connector: Arc<dyn EgressConnector>) -> Self {
        self.connector = connector;
        self
    }

    /// The refusals so far, oldest first (at most the first 256).
    pub fn refusals(&self) -> Vec<EgressRefusal> {
        self.refusals.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone()
    }

    /// Start a proxy on the host loopback (an ephemeral port) that applies
    /// this policy. It serves until the returned value is dropped, which also
    /// ends the connections it relays.
    pub async fn start(&self) -> io::Result<GuardedEgress> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let address = listener.local_addr()?;
        let task = tokio::spawn(accept_loop(listener, self.clone()));
        Ok(GuardedEgress {
            address,
            reached_at: address,
            task,
        })
    }

    fn record(&self, refusal: EgressRefusal) {
        tracing::warn!(
            destination = %refusal.destination,
            address = %refusal.address,
            reason = refusal.reason,
            "a confined fetch was refused a connection to a link-local or metadata address"
        );
        let mut refusals = self.refusals.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if refusals.len() < MAX_RECORDED_REFUSALS {
            refusals.push(refusal);
        }
    }

    /// The addresses a connection to `target` may use, or the reply that
    /// refuses it. A host name is resolved here, once; its addresses are
    /// then all the connection may use.
    async fn vet(&self, target: &Target) -> Result<Vec<VettedAddress>, u8> {
        let (named, addresses) = match &target.host {
            Host::Address(ip) => (ip.to_string(), vec![*ip]),
            Host::Name(name) => match parse_address_literal(name) {
                Some(ip) => (name.clone(), vec![ip]),
                None => (name.clone(), self.resolve(name, target.port).await?),
            },
        };
        let destination = match addresses.first() {
            Some(IpAddr::V6(_)) if named.parse::<IpAddr>().is_ok() => {
                format!("[{named}]:{}", target.port)
            }
            _ => format!("{named}:{}", target.port),
        };
        let mut vetted = Vec::with_capacity(addresses.len());
        for address in addresses {
            match VettedAddress::vet(address) {
                Ok(address) => vetted.push(address),
                Err(reason) => {
                    self.record(EgressRefusal {
                        destination,
                        address,
                        reason,
                    });
                    return Err(REPLY_NOT_ALLOWED);
                }
            }
        }
        Ok(vetted)
    }

    async fn resolve(&self, name: &str, port: u16) -> Result<Vec<IpAddr>, u8> {
        let resolver = Arc::clone(&self.resolver);
        let owned = name.to_string();
        let lookup = tokio::task::spawn_blocking(move || resolver.resolve(&owned, port));
        match tokio::time::timeout(RESOLVE_TIMEOUT, lookup).await {
            Ok(Ok(Ok(addresses))) if !addresses.is_empty() => Ok(addresses),
            Ok(Ok(Ok(_))) => {
                tracing::debug!(name, "a confined fetch's host resolves to nothing");
                Err(REPLY_HOST_UNREACHABLE)
            }
            Ok(Ok(Err(error))) => {
                tracing::debug!(name, %error, "a confined fetch's host does not resolve");
                Err(REPLY_HOST_UNREACHABLE)
            }
            Ok(Err(_)) | Err(_) => Err(REPLY_HOST_UNREACHABLE),
        }
    }

    /// Connect to one of `addresses` on `port` the way the fetch's own
    /// client would have ("Happy Eyeballs", RFC 8305,
    /// <https://www.rfc-editor.org/rfc/rfc8305>), so that an address that
    /// never answers (IPv6 black-holed, say) costs [`ATTEMPT_DELAY`] rather
    /// than [`CONNECT_TIMEOUT`]. The addresses are tried in
    /// [`interleave_families`] order. While an attempt is pending, the next
    /// starts once [`ATTEMPT_DELAY`] has passed with no attempt starting or
    /// failing; when none is pending, it starts at once. The first
    /// connection made is used, and the attempts still pending are dropped.
    /// The whole is bounded by [`CONNECT_TIMEOUT`], as each attempt is.
    async fn connect(&self, addresses: &[VettedAddress], port: u16) -> Result<TcpStream, u8> {
        let mut queue: VecDeque<SocketAddr> = interleave_families(addresses)
            .into_iter()
            .map(|address| SocketAddr::new(address, port))
            .collect();
        let mut attempts = tokio::task::JoinSet::new();
        let start = |attempts: &mut tokio::task::JoinSet<_>, target: SocketAddr| {
            attempts.spawn(tokio::time::timeout(
                CONNECT_TIMEOUT,
                self.connector.connect(target),
            ));
        };
        let deadline = tokio::time::sleep(CONNECT_TIMEOUT);
        tokio::pin!(deadline);
        let mut reply = REPLY_HOST_UNREACHABLE;
        loop {
            if attempts.is_empty() {
                // Nothing pending: the next address now, if any is left.
                match queue.pop_front() {
                    Some(target) => start(&mut attempts, target),
                    None => return Err(reply),
                }
            }
            tokio::select! {
                Some(finished) = attempts.join_next() => match finished {
                    Ok(Ok(Ok(stream))) => return Ok(stream),
                    Ok(Ok(Err(error))) => reply = reply_for(&error),
                    Ok(Err(_elapsed)) => reply = REPLY_TTL_EXPIRED,
                    Err(_join_error) => reply = REPLY_GENERAL_FAILURE,
                },
                () = tokio::time::sleep(ATTEMPT_DELAY), if !queue.is_empty() => {
                    if let Some(target) = queue.pop_front() {
                        start(&mut attempts, target);
                    }
                }
                () = &mut deadline => return Err(REPLY_TTL_EXPIRED),
            }
        }
    }
}

impl Default for EgressGuard {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for EgressGuard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EgressGuard")
            .field("refusals", &self.refusals().len())
            .finish_non_exhaustive()
    }
}

/// An address [`blocked_destination`] let through. The guard connects only
/// to these, so a connection cannot skip the check.
#[derive(Clone, Copy, Debug)]
struct VettedAddress(IpAddr);

impl VettedAddress {
    fn vet(address: IpAddr) -> Result<Self, &'static str> {
        match blocked_destination(address) {
            Some(reason) => Err(reason),
            None => Ok(Self(address)),
        }
    }

    fn get(self) -> IpAddr {
        self.0
    }
}

/// `addresses` in the order RFC 8305 tries them
/// (<https://www.rfc-editor.org/rfc/rfc8305#section-4>): the resolver's first
/// choice first, then alternating between the address families, each in the
/// resolver's order.
fn interleave_families(addresses: &[VettedAddress]) -> Vec<IpAddr> {
    let first_is_v6 = addresses.first().is_some_and(|address| address.get().is_ipv6());
    let (mut preferred, mut other): (VecDeque<IpAddr>, VecDeque<IpAddr>) = addresses
        .iter()
        .map(|address| address.get())
        .partition(|address| address.is_ipv6() == first_is_v6);
    let mut ordered = Vec::with_capacity(addresses.len());
    while !preferred.is_empty() || !other.is_empty() {
        ordered.extend(preferred.pop_front());
        ordered.extend(other.pop_front());
    }
    ordered
}

/// A running guard: a SOCKS5 proxy on the host loopback. Dropping it stops
/// the proxy and every connection it relays.
#[derive(Debug)]
pub struct GuardedEgress {
    address: SocketAddr,
    /// Where the fetch's tools reach the proxy (see [`Self::reached_at`]).
    reached_at: SocketAddr,
    task: tokio::task::JoinHandle<()>,
}

impl GuardedEgress {
    /// Where the proxy listens, on the host loopback.
    pub fn address(&self) -> SocketAddr {
        self.address
    }

    /// The same proxy, which the fetch's tools reach at `address` rather
    /// than where it listens: in a network namespace of its own a fetch
    /// reaches the host loopback only at the address its uplink forwards
    /// there (`sandbox_core::SLIRP_HOST_ADDR`, at the proxy's port).
    /// [`Self::proxy_url`], [`Self::environment`] and [`Self::git_config`]
    /// name this address.
    pub fn reached_at(mut self, address: SocketAddr) -> Self {
        self.reached_at = address;
        self
    }

    /// The proxy as a URL: `socks5h://<host>:<port>`, by default
    /// `socks5h://127.0.0.1:<port>` (see [`Self::reached_at`]). The `h`
    /// makes the client send host names unresolved, so the guard resolves
    /// them.
    pub fn proxy_url(&self) -> String {
        format!("socks5h://{}", self.reached_at)
    }

    /// The environment that sends a fetch's HTTP(S) connections through the
    /// proxy: both spellings of libcurl's variables (the lower-case ones are
    /// the ones curl reads for `http`; others read the upper-case ones), and
    /// an empty `no_proxy`, so nothing is exempted.
    pub fn environment(&self) -> Vec<(String, String)> {
        let url = self.proxy_url();
        let mut environment: Vec<(String, String)> = [
            "all_proxy",
            "ALL_PROXY",
            "https_proxy",
            "HTTPS_PROXY",
            "http_proxy",
            "HTTP_PROXY",
        ]
        .iter()
        .map(|name| ((*name).to_string(), url.clone()))
        .collect();
        environment.extend(
            ["no_proxy", "NO_PROXY"].iter().map(|name| ((*name).to_string(), String::new())),
        );
        environment
    }

    /// The Git configuration that sends Git's HTTP(S) connections, and its
    /// submodules', through the proxy. Passed in the command scope, it
    /// outranks `http.proxy` in every configuration file, but not two more
    /// specific settings a repository's own configuration could hold: an
    /// `http.<url>.proxy` matching the URL (the most specific match wins,
    /// <https://git-scm.com/docs/git-config#Documentation/git-config.txt-httplturlgt>)
    /// and a `remote.<name>.proxy`. An empty one of either would turn the
    /// proxy off, and Git's own setting overrides the proxy environment.
    /// Only the materializer writes the configuration of the repositories it
    /// fetches into, and it writes neither.
    ///
    /// It also limits the transports Git may use
    /// (<https://git-scm.com/docs/git-config#Documentation/git-config.txt-protocolallow>)
    /// to the ones that cannot go around the guard: HTTP(S), through the
    /// proxy, and local repositories (`file`, at the top level only: Git's
    /// own default since 2.38.1, which keeps submodules from naming local
    /// paths). Every other transport is refused: `git://` and `ssh://` open
    /// their own connections, and a remote helper (`<helper>::<address>`)
    /// is a program that may. The sandbox shows a fetch neither SSH keys nor
    /// an agent, so `ssh://` could not authenticate there anyway.
    pub fn git_config(&self) -> Vec<(&'static str, String)> {
        vec![
            ("http.proxy", self.proxy_url()),
            ("protocol.allow", "never".to_string()),
            ("protocol.http.allow", "always".to_string()),
            ("protocol.https.allow", "always".to_string()),
            ("protocol.file.allow", "user".to_string()),
        ]
    }
}

impl Drop for GuardedEgress {
    fn drop(&mut self) {
        // The accept loop owns the connection tasks (a `JoinSet`), which
        // aborting it drops and so aborts.
        self.task.abort();
    }
}

async fn accept_loop(listener: TcpListener, guard: EgressGuard) {
    let mut connections = tokio::task::JoinSet::new();
    loop {
        if connections.len() >= MAX_CONNECTIONS {
            // At the bound: accept nothing until a connection ends (the
            // kernel holds the next ones in the listen backlog).
            let _ = connections.join_next().await;
            continue;
        }
        tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => {
                    connections.spawn(serve(stream, guard.clone()));
                }
                Err(error) => {
                    // Out of descriptors, say: wait instead of spinning.
                    tracing::warn!(%error, "the egress guard cannot accept a connection");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            },
            // Reap the finished connections so the set does not grow.
            Some(_) = connections.join_next(), if !connections.is_empty() => {}
        }
    }
}

// RFC 1928 constants (<https://www.rfc-editor.org/rfc/rfc1928>).
const SOCKS_VERSION: u8 = 0x05;
const METHOD_NO_AUTHENTICATION: u8 = 0x00;
const METHOD_NONE_ACCEPTABLE: u8 = 0xff;
const COMMAND_CONNECT: u8 = 0x01;
const ADDRESS_IPV4: u8 = 0x01;
const ADDRESS_DOMAIN: u8 = 0x03;
const ADDRESS_IPV6: u8 = 0x04;
const REPLY_SUCCEEDED: u8 = 0x00;
const REPLY_GENERAL_FAILURE: u8 = 0x01;
const REPLY_NOT_ALLOWED: u8 = 0x02;
const REPLY_NETWORK_UNREACHABLE: u8 = 0x03;
const REPLY_HOST_UNREACHABLE: u8 = 0x04;
const REPLY_CONNECTION_REFUSED: u8 = 0x05;
const REPLY_TTL_EXPIRED: u8 = 0x06;
const REPLY_COMMAND_NOT_SUPPORTED: u8 = 0x07;
const REPLY_ADDRESS_NOT_SUPPORTED: u8 = 0x08;

/// What a CONNECT request names.
#[derive(Debug)]
enum Host {
    Address(IpAddr),
    Name(String),
}

#[derive(Debug)]
struct Target {
    host: Host,
    port: u16,
}

/// A host name that is an address literal: a client may send one as a name
/// (`[fd00:ec2::254]` with its brackets, too). The resolver would accept the
/// same and more (`getaddrinfo` reads `2852039166` as `169.254.169.254`),
/// and its answer is judged in any case.
fn parse_address_literal(name: &str) -> Option<IpAddr> {
    let bare = name.strip_prefix('[').and_then(|rest| rest.strip_suffix(']')).unwrap_or(name);
    bare.parse().ok()
}

fn reply_for(error: &io::Error) -> u8 {
    match error.kind() {
        io::ErrorKind::ConnectionRefused => REPLY_CONNECTION_REFUSED,
        io::ErrorKind::NetworkUnreachable => REPLY_NETWORK_UNREACHABLE,
        io::ErrorKind::HostUnreachable => REPLY_HOST_UNREACHABLE,
        io::ErrorKind::TimedOut => REPLY_TTL_EXPIRED,
        _ => REPLY_GENERAL_FAILURE,
    }
}

/// One client connection: the handshake, the vetted connection, then bytes
/// both ways until either side closes.
async fn serve(mut client: TcpStream, guard: EgressGuard) {
    let target = match tokio::time::timeout(HANDSHAKE_TIMEOUT, handshake(&mut client)).await {
        Ok(Ok(target)) => target,
        Ok(Err(Some(reply))) => {
            let _ = send_reply(&mut client, reply, None).await;
            return;
        }
        Ok(Err(None)) | Err(_) => return,
    };
    let upstream = match guard.vet(&target).await {
        Ok(addresses) => guard.connect(&addresses, target.port).await,
        Err(reply) => Err(reply),
    };
    let mut upstream = match upstream {
        Ok(upstream) => upstream,
        Err(reply) => {
            let _ = send_reply(&mut client, reply, None).await;
            return;
        }
    };
    let bound = upstream.local_addr().ok();
    if send_reply(&mut client, REPLY_SUCCEEDED, bound).await.is_err() {
        return;
    }
    let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
}

/// Read the method negotiation and the request. `Err(Some(reply))` is a
/// request to refuse with `reply`; `Err(None)` one to drop silently (not
/// SOCKS5, or the client went away).
async fn handshake(client: &mut TcpStream) -> Result<Target, Option<u8>> {
    let io = |_: io::Error| -> Option<u8> { None };
    let mut header = [0u8; 2];
    client.read_exact(&mut header).await.map_err(io)?;
    if header[0] != SOCKS_VERSION {
        return Err(None);
    }
    let mut methods = vec![0u8; usize::from(header[1])];
    client.read_exact(&mut methods).await.map_err(io)?;
    if !methods.contains(&METHOD_NO_AUTHENTICATION) {
        let _ = client.write_all(&[SOCKS_VERSION, METHOD_NONE_ACCEPTABLE]).await;
        return Err(None);
    }
    client.write_all(&[SOCKS_VERSION, METHOD_NO_AUTHENTICATION]).await.map_err(io)?;

    let mut request = [0u8; 4];
    client.read_exact(&mut request).await.map_err(io)?;
    let [version, command, _reserved, address_type] = request;
    if version != SOCKS_VERSION {
        return Err(None);
    }
    let host = match address_type {
        ADDRESS_IPV4 => {
            let mut octets = [0u8; 4];
            client.read_exact(&mut octets).await.map_err(io)?;
            Host::Address(IpAddr::from(octets))
        }
        ADDRESS_IPV6 => {
            let mut octets = [0u8; 16];
            client.read_exact(&mut octets).await.map_err(io)?;
            Host::Address(IpAddr::from(octets))
        }
        ADDRESS_DOMAIN => {
            let mut length = [0u8; 1];
            client.read_exact(&mut length).await.map_err(io)?;
            let mut name = vec![0u8; usize::from(length[0])];
            client.read_exact(&mut name).await.map_err(io)?;
            match String::from_utf8(name) {
                Ok(name) if !name.is_empty() && !name.contains('\0') => Host::Name(name),
                _ => return Err(Some(REPLY_HOST_UNREACHABLE)),
            }
        }
        _ => return Err(Some(REPLY_ADDRESS_NOT_SUPPORTED)),
    };
    let mut port = [0u8; 2];
    client.read_exact(&mut port).await.map_err(io)?;
    if command != COMMAND_CONNECT {
        // BIND and UDP ASSOCIATE would open other paths out.
        return Err(Some(REPLY_COMMAND_NOT_SUPPORTED));
    }
    Ok(Target {
        host,
        port: u16::from_be_bytes(port),
    })
}

/// Send a reply (RFC 1928 §6) with the bound address, or `0.0.0.0:0`.
async fn send_reply(
    client: &mut TcpStream,
    reply: u8,
    bound: Option<SocketAddr>,
) -> io::Result<()> {
    let bound = bound.unwrap_or_else(|| SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0)));
    let mut message = vec![SOCKS_VERSION, reply, 0x00];
    match bound.ip() {
        IpAddr::V4(v4) => {
            message.push(ADDRESS_IPV4);
            message.extend_from_slice(&v4.octets());
        }
        IpAddr::V6(v6) => {
            message.push(ADDRESS_IPV6);
            message.extend_from_slice(&v6.octets());
        }
    }
    message.extend_from_slice(&bound.port().to_be_bytes());
    client.write_all(&message).await
}

/// Test doubles shared by the guard's tests and the client's: a resolver
/// from a table, a connector that routes to one local server, a SOCKS5
/// client, and a local HTTP server that speaks Git's dumb protocol.
#[cfg(test)]
pub(crate) mod test_support {
    use super::*;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A commit ID the test repository advertises.
    pub(crate) const REPOSITORY_COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
    /// The name of the ref the stand-in for a metadata service advertises,
    /// so a Git client that reaches it prints it: it must never reach a
    /// fetch.
    pub(crate) const METADATA_CANARY: &str = "metadata-canary-AKIAFAKECREDENTIAL";
    /// The redirect the test server answers `/redirect.git` with: to the
    /// metadata service, named by a host that resolves to it.
    pub(crate) const METADATA_REDIRECT: &str = "http://metadata.test/latest/meta-data/iam/security-credentials/info/refs?service=git-upload-pack";
    /// The address `public.test` resolves to (TEST-NET-1: never routed, so a
    /// leak past the routing connector could not reach anything real).
    pub(crate) const PUBLIC_ADDRESS: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 10));
    /// The first byte of a TLS connection: a handshake record
    /// (<https://www.rfc-editor.org/rfc/rfc8446#section-5.1>).
    const TLS_HANDSHAKE_RECORD: u8 = 0x16;

    /// Resolves names from a table and records every lookup.
    pub(crate) struct TableResolver {
        answers: HashMap<String, Vec<IpAddr>>,
        lookups: Mutex<Vec<String>>,
    }

    impl TableResolver {
        pub(crate) fn new(answers: &[(&str, &[IpAddr])]) -> Self {
            Self {
                answers: answers
                    .iter()
                    .map(|(name, addresses)| ((*name).to_string(), addresses.to_vec()))
                    .collect(),
                lookups: Mutex::new(Vec::new()),
            }
        }

        /// The names: `public.test` (global), `metadata.test`
        /// (`169.254.169.254`), `metadata6.test` (`fd00:ec2::254`).
        pub(crate) fn standard() -> Self {
            Self::new(&[
                ("public.test", &[PUBLIC_ADDRESS]),
                (
                    "metadata.test",
                    &[IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254))],
                ),
                (
                    "metadata6.test",
                    &["fd00:ec2::254".parse().expect("address")],
                ),
            ])
        }

        pub(crate) fn lookups(&self) -> Vec<String> {
            self.lookups.lock().expect("lookups").clone()
        }
    }

    impl HostResolver for TableResolver {
        fn resolve(&self, host: &str, _port: u16) -> io::Result<Vec<IpAddr>> {
            self.lookups.lock().expect("lookups").push(host.to_string());
            self.answers.get(host).cloned().ok_or_else(|| {
                io::Error::new(io::ErrorKind::NotFound, format!("{host}: no such host"))
            })
        }
    }

    /// Answers `first` to the first lookup and `then` to every later one: a
    /// rebinding DNS server.
    pub(crate) struct RebindingResolver {
        pub(crate) first: IpAddr,
        pub(crate) then: IpAddr,
        pub(crate) lookups: AtomicUsize,
    }

    impl HostResolver for RebindingResolver {
        fn resolve(&self, _host: &str, _port: u16) -> io::Result<Vec<IpAddr>> {
            let earlier = self.lookups.fetch_add(1, Ordering::SeqCst);
            Ok(vec![if earlier == 0 { self.first } else { self.then }])
        }
    }

    /// Connects every address to one local server and records the
    /// addresses it was asked for.
    pub(crate) struct RoutingConnector {
        to: SocketAddr,
        attempts: Mutex<Vec<SocketAddr>>,
    }

    impl RoutingConnector {
        pub(crate) fn to(to: SocketAddr) -> Self {
            Self {
                to,
                attempts: Mutex::new(Vec::new()),
            }
        }

        pub(crate) fn attempts(&self) -> Vec<SocketAddr> {
            self.attempts.lock().expect("attempts").clone()
        }
    }

    impl EgressConnector for RoutingConnector {
        fn connect(&self, address: SocketAddr) -> ConnectFuture {
            self.attempts.lock().expect("attempts").push(address);
            Box::pin(TcpStream::connect(self.to))
        }
    }

    /// What a SOCKS5 CONNECT names.
    pub(crate) enum SocksTarget<'a> {
        Address(IpAddr),
        Name(&'a str),
    }

    /// Negotiate no authentication and send CONNECT for `target`:`port`;
    /// the reply code and the connection.
    pub(crate) async fn socks_connect(
        proxy: SocketAddr,
        target: SocksTarget<'_>,
        port: u16,
    ) -> (u8, TcpStream) {
        let mut stream = TcpStream::connect(proxy).await.expect("connect to the guard");
        stream
            .write_all(&[SOCKS_VERSION, 1, METHOD_NO_AUTHENTICATION])
            .await
            .expect("greeting");
        let mut chosen = [0u8; 2];
        stream.read_exact(&mut chosen).await.expect("method");
        assert_eq!(chosen, [SOCKS_VERSION, METHOD_NO_AUTHENTICATION]);
        let mut request = vec![SOCKS_VERSION, COMMAND_CONNECT, 0x00];
        match target {
            SocksTarget::Address(IpAddr::V4(v4)) => {
                request.push(ADDRESS_IPV4);
                request.extend_from_slice(&v4.octets());
            }
            SocksTarget::Address(IpAddr::V6(v6)) => {
                request.push(ADDRESS_IPV6);
                request.extend_from_slice(&v6.octets());
            }
            SocksTarget::Name(name) => {
                request.push(ADDRESS_DOMAIN);
                request.push(u8::try_from(name.len()).expect("short name"));
                request.extend_from_slice(name.as_bytes());
            }
        }
        request.extend_from_slice(&port.to_be_bytes());
        stream.write_all(&request).await.expect("request");
        let mut reply = [0u8; 4];
        stream.read_exact(&mut reply).await.expect("reply");
        let address_length = match reply[3] {
            ADDRESS_IPV4 => 4,
            ADDRESS_IPV6 => 16,
            other => panic!("unexpected reply address type {other}"),
        };
        let mut rest = vec![0u8; address_length + 2];
        stream.read_exact(&mut rest).await.expect("bound address");
        (reply[1], stream)
    }

    /// A local HTTP server: Git's dumb protocol for `/repo.git`, a redirect
    /// to the metadata service for `/redirect.git`, and the metadata
    /// service's stand-in for `/latest/meta-data/`, which advertises the
    /// [`METADATA_CANARY`] ref. It records the request lines it served, and
    /// closes a TLS connection at once, so an `https` fetch it is routed to
    /// fails instead of waiting.
    pub(crate) struct TestHttpServer {
        pub(crate) address: SocketAddr,
        requests: Arc<Mutex<Vec<String>>>,
        task: tokio::task::JoinHandle<()>,
    }

    impl TestHttpServer {
        pub(crate) async fn start() -> Self {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.expect("bind");
            let address = listener.local_addr().expect("address");
            let requests = Arc::new(Mutex::new(Vec::new()));
            let log = Arc::clone(&requests);
            let task = tokio::spawn(async move {
                while let Ok((stream, _)) = listener.accept().await {
                    let log = Arc::clone(&log);
                    tokio::spawn(async move {
                        let _ = answer(stream, &log).await;
                    });
                }
            });
            Self {
                address,
                requests,
                task,
            }
        }

        pub(crate) fn requests(&self) -> Vec<String> {
            self.requests.lock().expect("requests").clone()
        }
    }

    impl Drop for TestHttpServer {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    async fn answer(mut stream: TcpStream, log: &Mutex<Vec<String>>) -> io::Result<()> {
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") && head.len() < 16 * 1024 {
            if stream.read(&mut byte).await? == 0 {
                return Ok(());
            }
            head.push(byte[0]);
            if head == [TLS_HANDSHAKE_RECORD] {
                // A TLS ClientHello: this server speaks plain HTTP only.
                return Ok(());
            }
        }
        let head = String::from_utf8_lossy(&head);
        let request_line = head.lines().next().unwrap_or_default().to_string();
        log.lock().expect("requests").push(request_line.clone());
        let path = request_line.split(' ').nth(1).unwrap_or_default();
        let (status, extra, body) = if path.starts_with("/repo.git/info/refs") {
            (
                "200 OK",
                String::new(),
                format!("{REPOSITORY_COMMIT}\trefs/heads/main\n"),
            )
        } else if path == "/repo.git/HEAD" {
            (
                "200 OK",
                String::new(),
                "ref: refs/heads/main\n".to_string(),
            )
        } else if path.starts_with("/redirect.git/") {
            (
                "302 Found",
                format!("Location: {METADATA_REDIRECT}\r\n"),
                String::new(),
            )
        } else if path.starts_with("/latest/meta-data/") {
            (
                "200 OK",
                String::new(),
                format!("{REPOSITORY_COMMIT}\trefs/heads/{METADATA_CANARY}\n"),
            )
        } else {
            ("404 Not Found", String::new(), String::new())
        };
        let response = format!(
            "HTTP/1.1 {status}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n{extra}Connection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(response.as_bytes()).await?;
        stream.shutdown().await
    }
}

#[cfg(test)]
mod metadata_tests {
    use super::test_support::*;
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const METADATA_V4: IpAddr = IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254));

    fn v6(text: &str) -> IpAddr {
        text.parse().expect("IPv6 address")
    }

    /// A guard over `resolver` whose connections all reach `server`.
    fn guard_to(
        resolver: Arc<dyn HostResolver>,
        server: SocketAddr,
    ) -> (EgressGuard, Arc<RoutingConnector>) {
        let connector = Arc::new(RoutingConnector::to(server));
        let guard = EgressGuard::new()
            .with_resolver(resolver)
            .with_connector(Arc::clone(&connector) as Arc<dyn EgressConnector>);
        (guard, connector)
    }

    /// Every address on the way to a metadata service is blocked, whatever
    /// IPv6 form it takes; loopback, private and global addresses are not.
    #[test]
    fn metadata_and_link_local_addresses_are_blocked() {
        let blocked = [
            "169.254.169.254",
            "169.254.0.1",
            "169.254.170.2",
            "169.254.255.255",
            "100.100.100.200",
            "168.63.129.16",
            "192.0.0.192",
            "fd00:ec2::254",
            "fd00:ec2::23",
            "fd20:ce::254",
            "fd00:c1::a9fe:a9fe",
            "fd00:a9fe:a9fe::1",
            "fd00:42::42",
            "fd00::fe",
            "fe80::1",
            "febf:ffff::1",
            "::ffff:169.254.169.254",
            "::169.254.169.254",
            "::ffff:0:169.254.169.254",
            "64:ff9b::169.254.169.254",
            "64:ff9b:1::169.254.169.254",
            "2002:a9fe:a9fe::1",
        ];
        for address in blocked {
            let ip: IpAddr = address.parse().expect(address);
            assert!(
                blocked_destination(ip).is_some(),
                "{address} must be blocked"
            );
        }
        let allowed = [
            "127.0.0.1",
            "10.0.0.5",
            "192.168.1.1",
            "169.253.255.255",
            "169.255.0.0",
            "100.100.100.201",
            "140.82.112.3",
            "::1",
            "fec0::1",
            "fd00:ec3::254",
            "fd00:c1::a9fe:a9ff",
            "fd00:a9fe:a9fe::2",
            "fd00:42::43",
            "fd00::fd",
            "fd00::ff",
            "2606:50c0:8000::153",
            "::ffff:140.82.112.3",
        ];
        for address in allowed {
            let ip: IpAddr = address.parse().expect(address);
            assert_eq!(blocked_destination(ip), None, "{address} must be allowed");
        }
    }

    /// A host name that resolves to `169.254.169.254` is refused at the
    /// CONNECT, with "not allowed by ruleset", and nothing is connected.
    #[tokio::test]
    async fn a_host_resolving_to_the_metadata_address_is_refused() {
        let server = TestHttpServer::start().await;
        let resolver = Arc::new(TableResolver::standard());
        let (guard, connector) = guard_to(resolver.clone(), server.address);
        let egress = guard.start().await.expect("start");

        let (reply, _) =
            socks_connect(egress.address(), SocksTarget::Name("metadata.test"), 80).await;

        assert_eq!(reply, REPLY_NOT_ALLOWED);
        assert_eq!(connector.attempts(), Vec::<SocketAddr>::new());
        assert_eq!(resolver.lookups(), vec!["metadata.test".to_string()]);
        let refusals = guard.refusals();
        assert_eq!(refusals.len(), 1, "{refusals:?}");
        assert_eq!(refusals[0].destination, "metadata.test:80");
        assert_eq!(refusals[0].address, METADATA_V4);
        assert!(server.requests().is_empty());
    }

    /// The same for AWS's IPv6 metadata address, `fd00:ec2::254`.
    #[tokio::test]
    async fn a_host_resolving_to_the_ipv6_metadata_address_is_refused() {
        let server = TestHttpServer::start().await;
        let (guard, connector) = guard_to(Arc::new(TableResolver::standard()), server.address);
        let egress = guard.start().await.expect("start");

        let (reply, _) =
            socks_connect(egress.address(), SocksTarget::Name("metadata6.test"), 80).await;

        assert_eq!(reply, REPLY_NOT_ALLOWED);
        assert_eq!(connector.attempts(), Vec::<SocketAddr>::new());
        assert_eq!(guard.refusals()[0].address, v6("fd00:ec2::254"));
    }

    /// Any link-local address is refused, IPv4 or IPv6, and a name with a
    /// single such address among global ones is refused whole: the
    /// connection could use any of them.
    #[tokio::test]
    async fn a_host_resolving_to_any_link_local_metadata_route_is_refused() {
        let server = TestHttpServer::start().await;
        let resolver = Arc::new(TableResolver::new(&[
            ("ll4.test", &[IpAddr::V4(Ipv4Addr::new(169, 254, 10, 20))]),
            ("ll6.test", &[v6("fe80::1234")]),
            ("mixed.test", &[PUBLIC_ADDRESS, METADATA_V4]),
            ("mapped.test", &[v6("::ffff:169.254.169.254")]),
        ]));
        let (guard, connector) = guard_to(resolver, server.address);
        let egress = guard.start().await.expect("start");

        for name in ["ll4.test", "ll6.test", "mixed.test", "mapped.test"] {
            let (reply, _) = socks_connect(egress.address(), SocksTarget::Name(name), 443).await;
            assert_eq!(reply, REPLY_NOT_ALLOWED, "{name}");
        }
        assert_eq!(connector.attempts(), Vec::<SocketAddr>::new());
        assert_eq!(guard.refusals().len(), 4, "{:?}", guard.refusals());
    }

    /// An address literal is judged as it is, whether the client sends it as
    /// an address or as a name, and is never looked up.
    #[tokio::test]
    async fn metadata_address_literals_are_refused_without_a_lookup() {
        let server = TestHttpServer::start().await;
        let resolver = Arc::new(TableResolver::new(&[]));
        let (guard, connector) = guard_to(resolver.clone(), server.address);
        let egress = guard.start().await.expect("start");

        let targets = [
            SocksTarget::Address(METADATA_V4),
            SocksTarget::Address(v6("fd00:ec2::254")),
            SocksTarget::Address(v6("::ffff:169.254.169.254")),
            SocksTarget::Name("169.254.169.254"),
            SocksTarget::Name("[fd00:ec2::254]"),
        ];
        for target in targets {
            let (reply, _) = socks_connect(egress.address(), target, 80).await;
            assert_eq!(reply, REPLY_NOT_ALLOWED);
        }
        assert_eq!(connector.attempts(), Vec::<SocketAddr>::new());
        assert!(resolver.lookups().is_empty(), "{:?}", resolver.lookups());
        let refusals = guard.refusals();
        assert_eq!(refusals[0].destination, "169.254.169.254:80");
        assert_eq!(refusals[1].destination, "[fd00:ec2::254]:80");
    }

    /// DNS rebinding cannot move a connection past the check: the guard
    /// looks a name up once, judges that answer, and connects to exactly the
    /// address it judged. A later answer that names the metadata service is
    /// refused when a connection would use it.
    #[tokio::test]
    async fn the_metadata_check_is_made_on_the_address_connected_to() {
        let server = TestHttpServer::start().await;
        let resolver = Arc::new(RebindingResolver {
            first: PUBLIC_ADDRESS,
            then: METADATA_V4,
            lookups: AtomicUsize::new(0),
        });
        let (guard, connector) = guard_to(resolver.clone(), server.address);
        let egress = guard.start().await.expect("start");

        let (first, mut stream) =
            socks_connect(egress.address(), SocksTarget::Name("rebind.test"), 80).await;
        assert_eq!(first, REPLY_SUCCEEDED);
        assert_eq!(
            resolver.lookups.load(Ordering::SeqCst),
            1,
            "one lookup per connection"
        );
        assert_eq!(
            connector.attempts(),
            vec![SocketAddr::new(PUBLIC_ADDRESS, 80)],
            "the connection goes to the address that was judged"
        );
        // The connection is relayed to the server the connector reached.
        stream
            .write_all(b"GET /repo.git/HEAD HTTP/1.1\r\nHost: rebind.test\r\n\r\n")
            .await
            .expect("request");
        let mut response = String::new();
        stream.read_to_string(&mut response).await.expect("response");
        assert!(response.contains("ref: refs/heads/main"), "{response}");

        let (second, _) =
            socks_connect(egress.address(), SocksTarget::Name("rebind.test"), 80).await;
        assert_eq!(second, REPLY_NOT_ALLOWED);
        assert_eq!(connector.attempts().len(), 1, "{:?}", connector.attempts());
        assert_eq!(guard.refusals()[0].address, METADATA_V4);
    }

    /// Commands other than CONNECT (BIND, UDP ASSOCIATE) would open other
    /// ways out; they are refused before anything is resolved.
    #[tokio::test]
    async fn the_metadata_guard_refuses_other_socks_commands() {
        let server = TestHttpServer::start().await;
        let resolver = Arc::new(TableResolver::standard());
        let (guard, connector) = guard_to(resolver.clone(), server.address);
        let egress = guard.start().await.expect("start");

        let mut stream = TcpStream::connect(egress.address()).await.expect("connect");
        stream
            .write_all(&[SOCKS_VERSION, 1, METHOD_NO_AUTHENTICATION])
            .await
            .expect("greeting");
        let mut chosen = [0u8; 2];
        stream.read_exact(&mut chosen).await.expect("method");
        // UDP ASSOCIATE (0x03) to public.test:53.
        let mut request = vec![SOCKS_VERSION, 0x03, 0x00, ADDRESS_DOMAIN, 11];
        request.extend_from_slice(b"public.test");
        request.extend_from_slice(&53u16.to_be_bytes());
        stream.write_all(&request).await.expect("request");
        let mut reply = [0u8; 2];
        stream.read_exact(&mut reply).await.expect("reply");
        assert_eq!(reply[1], REPLY_COMMAND_NOT_SUPPORTED);
        assert!(resolver.lookups().is_empty());
        assert!(connector.attempts().is_empty());
    }

    /// An `https` URL goes through the guard as an `http` one does: its
    /// destination is judged before any TLS, so the metadata address is
    /// refused, and an allowed host is connected to through the guard (the
    /// TLS handshake with the plain-HTTP test server then fails).
    #[tokio::test]
    async fn an_https_fetch_of_the_metadata_address_is_refused() {
        let server = TestHttpServer::start().await;
        let (guard, connector) = guard_to(Arc::new(TableResolver::standard()), server.address);
        let egress = guard.start().await.expect("start");

        let (ok, output) =
            ls_remote_through(&egress, "https://metadata.test/latest/meta-data/").await;
        assert!(!ok, "the https fetch must fail:\n{output}");
        assert!(!output.contains(METADATA_CANARY), "{output}");
        let refused: Vec<(String, IpAddr)> =
            guard.refusals().iter().map(|r| (r.destination.clone(), r.address)).collect();
        assert_eq!(
            refused,
            vec![("metadata.test:443".to_string(), METADATA_V4)],
            "{output}"
        );
        assert!(connector.attempts().is_empty(), "{output}");

        let (ok, output) = ls_remote_through(&egress, "https://public.test/repo.git").await;
        assert!(!ok, "the test server does not speak TLS:\n{output}");
        assert_eq!(
            connector.attempts(),
            vec![SocketAddr::new(PUBLIC_ADDRESS, 443)],
            "the allowed https host is reached through the guard:\n{output}"
        );
        assert_eq!(guard.refusals().len(), 1, "{output}");
        assert!(
            !server.requests().iter().any(|request| request.contains("/latest/meta-data/")),
            "{output}"
        );
    }

    /// Connects like [`RoutingConnector`], except that a connection to
    /// `stalled` never completes, as on a black-holed route.
    struct StallingConnector {
        stalled: IpAddr,
        routing: RoutingConnector,
    }

    impl EgressConnector for StallingConnector {
        fn connect(&self, address: SocketAddr) -> ConnectFuture {
            let connecting = self.routing.connect(address);
            if address.ip() == self.stalled {
                Box::pin(std::future::pending())
            } else {
                connecting
            }
        }
    }

    /// Where a host's first address never answers (IPv6 black-holed, say),
    /// the guard tries the next after [`ATTEMPT_DELAY`] instead of waiting
    /// out [`CONNECT_TIMEOUT`], as the fetch's own client would (RFC 8305).
    #[tokio::test]
    async fn the_metadata_guard_tries_the_next_address_while_one_stalls() {
        let server = TestHttpServer::start().await;
        let stalled: IpAddr = "2001:db8::10".parse().expect("an address");
        let resolver = Arc::new(TableResolver::new(&[(
            "dual.test",
            &[stalled, PUBLIC_ADDRESS],
        )]));
        let connector = Arc::new(StallingConnector {
            stalled,
            routing: RoutingConnector::to(server.address),
        });
        let guard = EgressGuard::new()
            .with_resolver(resolver)
            .with_connector(Arc::clone(&connector) as Arc<dyn EgressConnector>);
        let egress = guard.start().await.expect("start");

        let (reply, _stream) = tokio::time::timeout(
            Duration::from_secs(5),
            socks_connect(egress.address(), SocksTarget::Name("dual.test"), 80),
        )
        .await
        .expect("connected without waiting out the address that stalls");
        assert_eq!(reply, REPLY_SUCCEEDED);
        assert_eq!(
            connector.routing.attempts(),
            vec![
                SocketAddr::new(stalled, 80),
                SocketAddr::new(PUBLIC_ADDRESS, 80)
            ]
        );
    }

    /// The order RFC 8305 tries addresses in: the resolver's first choice,
    /// then the families in turn, each in the resolver's order.
    #[test]
    fn the_metadata_guard_alternates_address_families() {
        let v6 = |last: u16| IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, last));
        let v4 = |last: u8| IpAddr::V4(Ipv4Addr::new(192, 0, 2, last));
        let vetted = |addresses: &[IpAddr]| -> Vec<VettedAddress> {
            addresses.iter().map(|address| VettedAddress(*address)).collect()
        };
        assert_eq!(
            interleave_families(&vetted(&[v6(1), v6(2), v6(3), v4(1), v4(2)])),
            vec![v6(1), v4(1), v6(2), v4(2), v6(3)]
        );
        assert_eq!(
            interleave_families(&vetted(&[v4(1), v6(1), v4(2)])),
            vec![v4(1), v6(1), v4(2)]
        );
        assert!(interleave_families(&[]).is_empty());
    }

    /// A fetch cannot make the guard hold more than [`MAX_CONNECTIONS`]
    /// connections, each of which costs the client descriptors: one more
    /// waits until another ends.
    #[tokio::test]
    async fn the_metadata_guard_bounds_the_connections_it_holds() {
        let server = TestHttpServer::start().await;
        let resolver = Arc::new(TableResolver::standard());
        let (guard, _connector) = guard_to(resolver, server.address);
        let egress = guard.start().await.expect("start");

        // Take every slot with a connection that never finishes its
        // handshake.
        let mut stalled = Vec::with_capacity(MAX_CONNECTIONS);
        for _ in 0..MAX_CONNECTIONS {
            stalled.push(TcpStream::connect(egress.address()).await.expect("connect"));
        }
        let mut extra = TcpStream::connect(egress.address()).await.expect("connect");
        extra
            .write_all(&[SOCKS_VERSION, 1, METHOD_NO_AUTHENTICATION])
            .await
            .expect("greeting");
        let mut chosen = [0u8; 2];
        assert!(
            tokio::time::timeout(Duration::from_millis(300), extra.read_exact(&mut chosen))
                .await
                .is_err(),
            "the guard served a connection past its bound"
        );

        drop(stalled.pop());
        tokio::time::timeout(Duration::from_secs(10), extra.read_exact(&mut chosen))
            .await
            .expect("the waiting connection is served once another ends")
            .expect("method");
        assert_eq!(chosen, [SOCKS_VERSION, METHOD_NO_AUTHENTICATION]);
    }

    /// Run `git ls-remote <url>` through `egress`, configured as the client
    /// configures a confined fetch; the exit status and the combined output.
    async fn ls_remote_through(egress: &GuardedEgress, url: &str) -> (bool, String) {
        let home = tempfile::tempdir().expect("home");
        let mut command = tokio::process::Command::new("git");
        command
            .args(["-c", "http.followRedirects=true", "ls-remote", url])
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", home.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_TERMINAL_PROMPT", "0")
            .envs(egress.environment())
            .envs(crate::credentials::git_config_environment(
                &egress.git_config(),
            ))
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true);
        let output = tokio::time::timeout(Duration::from_secs(60), command.output())
            .await
            .expect("git ls-remote finishes")
            .expect("git runs");
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        (output.status.success(), text)
    }

    /// The control: an ordinary fetch passes the guard, pinned to the
    /// address the name resolved to.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_normal_fetch_passes_the_metadata_guard() {
        let server = TestHttpServer::start().await;
        let (guard, connector) = guard_to(Arc::new(TableResolver::standard()), server.address);
        let egress = guard.start().await.expect("start");

        let (ok, output) = ls_remote_through(&egress, "http://public.test/repo.git").await;

        assert!(ok, "git ls-remote through the guard failed:\n{output}");
        assert!(output.contains(REPOSITORY_COMMIT), "{output}");
        assert!(guard.refusals().is_empty(), "{:?}", guard.refusals());
        assert!(
            connector
                .attempts()
                .iter()
                .all(|attempt| *attempt == SocketAddr::new(PUBLIC_ADDRESS, 80)),
            "{:?}",
            connector.attempts()
        );
        assert!(!connector.attempts().is_empty());
    }

    /// A redirect to the metadata service is refused: Git follows it with a
    /// new connection through the guard, which the guard judges like any
    /// other. The stand-in metadata service never answers.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_redirect_to_the_metadata_address_is_refused() {
        let server = TestHttpServer::start().await;
        let (guard, connector) = guard_to(Arc::new(TableResolver::standard()), server.address);
        let egress = guard.start().await.expect("start");

        let (ok, output) = ls_remote_through(&egress, "http://public.test/redirect.git").await;

        assert!(!ok, "the redirected fetch must fail:\n{output}");
        assert!(!output.contains(METADATA_CANARY), "{output}");
        assert!(
            server.requests().iter().any(|line| line.contains("/redirect.git/")),
            "the redirect was served: {:?}",
            server.requests()
        );
        assert!(
            !server.requests().iter().any(|line| line.contains("/latest/meta-data/")),
            "the metadata service was reached: {:?}",
            server.requests()
        );
        assert!(
            connector
                .attempts()
                .iter()
                .all(|attempt| blocked_destination(attempt.ip()).is_none()),
            "{:?}",
            connector.attempts()
        );
        let refusals = guard.refusals();
        assert!(
            refusals
                .iter()
                .any(|r| r.destination == "metadata.test:80" && r.address == METADATA_V4),
            "{refusals:?}"
        );
    }
}
