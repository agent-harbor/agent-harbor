// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The sandbox network policy: the destinations a sandbox whose network is ON
//! may not reach, whatever its egress allowlist admits.
//!
//! # Why the sandbox refuses cloud metadata itself
//!
//! A network-ON sandbox reaches the outside through slirp4netns, which opens
//! each of the sandbox's connections from the host's own network stack. On a
//! cloud VM that stack reaches the instance-metadata service (IMDS), which
//! serves the VM's role or service-account credentials and its bootstrap user
//! data to any process on the VM. The IMDSv2 hop limit does not stop it: the
//! request leaves from the VM itself (slirp4netns is a process on the VM), so
//! no router decrements its TTL. The host's IMDS firewall
//! (`packaging/systemd/ah-imds-firewall.service`, which filters by UID)
//! protects only the images that install and enable it. So the sandbox
//! refuses these destinations by default, inside its own network namespace.
//!
//! # The destinations
//!
//! - all of IPv4 link-local, `169.254.0.0/16` ([RFC 3927]): `169.254.169.254`
//!   is the IMDS of AWS, Azure, GCP, OCI, OpenStack, DigitalOcean and
//!   Hetzner, and the block also holds AWS's ECS and EKS credential endpoints
//!   (`169.254.170.2`, `169.254.170.23`);
//! - the IPv6 metadata addresses (the IPv6 entries of
//!   [`CLOUD_METADATA_NETWORKS`]);
//! - the metadata host names ([`is_cloud_metadata_hostname`]), after
//!   resolution: [`NetworkPolicy::decide_resolved`] refuses a name that is one
//!   of them, or that resolved to a refused address.
//!
//! An IPv4-mapped IPv6 address (`::ffff:169.254.169.254`) is judged as the
//! IPv4 address it carries, which is how the kernel routes it.
//!
//! # The opt-out
//!
//! Only a file of the host's own can lift the refusal ([`HOST_POLICY_PATH`]):
//!
//! ```toml
//! # /etc/agent-harbor/sandbox-network.toml
//! allow-cloud-metadata = true
//! ```
//!
//! No task, project, repository or user configuration, environment variable
//! or command-line flag can, because a sandboxed workload, or the repository
//! it works on, can influence those. The file is not a layer of Agent
//! Harbor's configuration (`/etc/agent-harbor/config.toml` and the layers
//! above it), so nothing can set the key from another layer, and the
//! configuration's schema, which rejects unknown keys, never sees it.
//! [`NetworkPolicy::load_host`] reads it, and keeps the refusal (fail
//! closed) when the file cannot be read or parsed, names another key, or can
//! be written by its group or by others, as `sudo` treats `sudoers`.
//!
//! [RFC 3927]: https://www.rfc-editor.org/rfc/rfc3927

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::Path;

use serde::{Deserialize, Serialize};
use tracing::warn;

/// The host's sandbox network policy file, the only source of the opt-out.
pub const HOST_POLICY_PATH: &str = "/etc/agent-harbor/sandbox-network.toml";

/// The key of [`HOST_POLICY_PATH`] that opts out of the cloud-metadata
/// refusal when it is `true`, and the file's only key.
pub const ALLOW_CLOUD_METADATA_KEY: &str = "allow-cloud-metadata";

/// The permission bits that let a user other than a file's owner write it
/// (or, on a directory, replace the files in it).
const GROUP_OR_OTHER_WRITE: u32 = 0o022;

/// An address block: its first address and a prefix length ([RFC 4632]; [RFC
/// 4291] for IPv6). A single address is the full-length prefix.
///
/// [RFC 4632]: https://www.rfc-editor.org/rfc/rfc4632
/// [RFC 4291]: https://www.rfc-editor.org/rfc/rfc4291
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct IpNetwork {
    addr: IpAddr,
    prefix_len: u8,
}

impl IpNetwork {
    const fn v4(addr: Ipv4Addr, prefix_len: u8) -> Self {
        Self {
            addr: IpAddr::V4(addr),
            prefix_len,
        }
    }

    const fn v6(addr: Ipv6Addr, prefix_len: u8) -> Self {
        Self {
            addr: IpAddr::V6(addr),
            prefix_len,
        }
    }

    /// The block's first address.
    pub fn addr(&self) -> IpAddr {
        self.addr
    }

    /// The prefix length.
    pub fn prefix_len(&self) -> u8 {
        self.prefix_len
    }

    /// Whether `ip` lies in this block. An IPv4-mapped IPv6 address is judged
    /// as the IPv4 address it carries.
    pub fn contains(&self, ip: IpAddr) -> bool {
        match (self.addr, ip.to_canonical()) {
            (IpAddr::V4(network), IpAddr::V4(ip)) => {
                let mask = u32::MAX.checked_shl(32 - u32::from(self.prefix_len)).unwrap_or(0);
                u32::from(network) & mask == u32::from(ip) & mask
            }
            (IpAddr::V6(network), IpAddr::V6(ip)) => {
                let mask = u128::MAX.checked_shl(128 - u32::from(self.prefix_len)).unwrap_or(0);
                u128::from(network) & mask == u128::from(ip) & mask
            }
            _ => false,
        }
    }

    /// The `ip(8)` arguments that make the kernel of the network namespace
    /// they run in refuse every packet to this block: a `prohibit` route,
    /// which fails `connect(2)` and `sendto(2)` with `EACCES` before any
    /// packet leaves (`ip-route(8)`,
    /// <https://man7.org/linux/man-pages/man8/ip-route.8.html>). For
    /// example `["-4", "route", "add", "prohibit", "169.254.0.0/16"]`.
    pub fn prohibit_route_args(&self) -> [String; 5] {
        let family = if self.addr.is_ipv4() { "-4" } else { "-6" };
        [
            family.to_string(),
            "route".to_string(),
            "add".to_string(),
            "prohibit".to_string(),
            self.to_string(),
        ]
    }
}

impl std::fmt::Display for IpNetwork {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.addr, self.prefix_len)
    }
}

/// The cloud instance-metadata blocks a sandbox may not reach by default.
pub const CLOUD_METADATA_NETWORKS: &[IpNetwork] = &[
    // IPv4 link-local (RFC 3927), the home of every cloud's IMDS
    // (169.254.169.254) and of AWS's ECS and EKS credential endpoints.
    IpNetwork::v4(Ipv4Addr::new(169, 254, 0, 0), 16),
    // AWS IMDS over IPv6 (Nitro instances):
    // https://docs.aws.amazon.com/AWSEC2/latest/UserGuide/instancedata-data-retrieval.html
    IpNetwork::v6(Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254), 128),
    // AWS EKS Pod Identity Agent over IPv6, a credential endpoint:
    // https://docs.aws.amazon.com/eks/latest/userguide/pod-id-agent-config-ipv6.html
    IpNetwork::v6(Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0023), 128),
    // GCP metadata server of IPv6-only instances:
    // https://cloud.google.com/compute/docs/metadata/querying-metadata
    IpNetwork::v6(Ipv6Addr::new(0xfd20, 0x00ce, 0, 0, 0, 0, 0, 0x0254), 128),
    // OCI IMDS over IPv6, as cloud-init's Oracle datasource reaches it:
    // https://github.com/canonical/cloud-init/blob/main/cloudinit/sources/DataSourceOracle.py
    IpNetwork::v6(
        Ipv6Addr::new(0xfd00, 0x00c1, 0, 0, 0, 0, 0xa9fe, 0xa9fe),
        128,
    ),
];

/// The host names the clouds give their metadata services. AWS's
/// `instance-data.<region>.compute.internal` names are matched by
/// [`is_cloud_metadata_hostname`] besides.
pub const CLOUD_METADATA_HOSTNAMES: &[&str] = &[
    // GCP: https://cloud.google.com/compute/docs/metadata/querying-metadata
    "metadata.google.internal",
    "metadata.goog",
    // AWS: `instance-data` under the VPC's DNS search domain, which is
    // `ec2.internal` in us-east-1 and `<region>.compute.internal` elsewhere.
    "instance-data.ec2.internal",
];

/// Whether `name` (any case, with or without the trailing dot of a fully
/// qualified name) is a cloud metadata service's host name.
///
/// Single-label names (`metadata`, `instance-data`) are not matched here:
/// they become a metadata name only through the resolver's search domain,
/// and they are refused after resolution, by the address they resolve to.
pub fn is_cloud_metadata_hostname(name: &str) -> bool {
    let name = name.trim();
    let name = name.strip_suffix('.').unwrap_or(name).to_ascii_lowercase();
    CLOUD_METADATA_HOSTNAMES.contains(&name.as_str())
        || name
            .strip_prefix("instance-data.")
            .and_then(|rest| rest.strip_suffix(".compute.internal"))
            .is_some_and(|region| !region.is_empty() && !region.contains('.'))
}

/// Whether a sandbox may reach the cloud metadata destinations. No
/// `Default`: the default is [`NetworkPolicy::new`]'s, decided there once.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CloudMetadataAccess {
    /// Refused: the default ([`NetworkPolicy::new`]).
    Deny,
    /// Reachable like any other destination: the host's system
    /// configuration opted out ([`NetworkPolicy::load_host`]).
    Allow,
}

/// Why [`NetworkPolicy`] refused a destination.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DenyReason {
    /// The address lies in this cloud-metadata block.
    CloudMetadataAddress(IpNetwork),
    /// The host name is a cloud metadata service's
    /// ([`is_cloud_metadata_hostname`]).
    CloudMetadataHostname,
}

impl std::fmt::Display for DenyReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::CloudMetadataAddress(network) => {
                write!(f, "a cloud instance-metadata address ({network})")
            }
            Self::CloudMetadataHostname => f.write_str("a cloud instance-metadata host name"),
        }
    }
}

/// What [`NetworkPolicy`] decided about a destination.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EgressDecision {
    /// Not refused by this policy (an egress allowlist may still refuse it).
    Allow,
    /// Refused.
    Deny(DenyReason),
}

impl EgressDecision {
    /// Whether the destination is refused.
    pub fn is_denied(&self) -> bool {
        matches!(self, Self::Deny(_))
    }
}

/// A malformed or untrusted host policy file ([`HOST_POLICY_PATH`]). Its
/// message names the file, a line or a key, never a value of the file.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct HostConfigError(String);

/// The sandbox network policy: what a network-ON sandbox may never reach.
/// The default refuses the cloud metadata destinations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkPolicy {
    cloud_metadata: CloudMetadataAccess,
}

impl NetworkPolicy {
    /// The default policy: the cloud metadata destinations are refused. The
    /// one place the default deny is decided; [`Default`], a payload that
    /// lacks the policy, and a host file without the opt-out all take it
    /// from here.
    pub const fn new() -> Self {
        Self {
            cloud_metadata: CloudMetadataAccess::Deny,
        }
    }

    /// A policy with this cloud-metadata access. `Allow` is what the host's
    /// opt-out produces ([`Self::load_host`]); launchers take the policy from
    /// there, never from task or user input.
    pub const fn with_cloud_metadata(cloud_metadata: CloudMetadataAccess) -> Self {
        Self { cloud_metadata }
    }

    /// Whether the cloud metadata destinations are refused.
    pub const fn cloud_metadata(&self) -> CloudMetadataAccess {
        self.cloud_metadata
    }

    /// The blocks this policy refuses: [`CLOUD_METADATA_NETWORKS`], or none
    /// once the host opted out. A launcher refuses each of them inside the
    /// sandbox's network namespace ([`IpNetwork::prohibit_route_args`]).
    pub fn denied_networks(&self) -> &'static [IpNetwork] {
        match self.cloud_metadata {
            CloudMetadataAccess::Deny => CLOUD_METADATA_NETWORKS,
            CloudMetadataAccess::Allow => &[],
        }
    }

    /// Decide a connection to `ip`, on any port and over any protocol.
    pub fn decide_ip(&self, ip: IpAddr) -> EgressDecision {
        match self.denied_networks().iter().find(|network| network.contains(ip)) {
            Some(network) => EgressDecision::Deny(DenyReason::CloudMetadataAddress(*network)),
            None => EgressDecision::Allow,
        }
    }

    /// Decide a connection to `destination`. The refusal covers every port.
    pub fn decide(&self, destination: SocketAddr) -> EgressDecision {
        self.decide_ip(destination.ip())
    }

    /// Decide a connection to `host` after it resolved to `addresses`: refused
    /// when the name is a cloud metadata service's, or when any address it
    /// resolved to is refused (one refused answer taints the name, so a
    /// client cannot be steered to it by answer order or rotation).
    pub fn decide_resolved(&self, host: &str, addresses: &[IpAddr]) -> EgressDecision {
        if self.cloud_metadata == CloudMetadataAccess::Deny && is_cloud_metadata_hostname(host) {
            return EgressDecision::Deny(DenyReason::CloudMetadataHostname);
        }
        addresses
            .iter()
            .map(|address| self.decide_ip(*address))
            .find(EgressDecision::is_denied)
            .unwrap_or(EgressDecision::Allow)
    }

    /// The policy the text of the host policy file ([`HOST_POLICY_PATH`])
    /// selects: `allow-cloud-metadata = true` opts out; without the key, or
    /// with `false`, the default stands.
    ///
    /// # Errors
    ///
    /// [`HostConfigError`] when the text is not TOML, names a key other than
    /// [`ALLOW_CLOUD_METADATA_KEY`] (a misspelled opt-out is reported, not
    /// ignored), or the key is not a boolean.
    pub fn from_host_policy(text: &str) -> Result<Self, HostConfigError> {
        let table: toml::Table = text.parse().map_err(|e: toml::de::Error| {
            // Not the error's `Display`, which quotes the offending line of
            // the file: the line and the parser's message only.
            let offset = e.span().map_or(0, |span| span.start).min(text.len());
            let line = text.as_bytes()[..offset].iter().filter(|b| **b == b'\n').count() + 1;
            HostConfigError(format!(
                "{HOST_POLICY_PATH}, line {line}: not valid TOML: {}",
                e.message()
            ))
        })?;
        let mut policy = Self::new();
        for (key, value) in &table {
            match (key.as_str(), value) {
                (ALLOW_CLOUD_METADATA_KEY, toml::Value::Boolean(true)) => {
                    policy = Self::with_cloud_metadata(CloudMetadataAccess::Allow);
                }
                (ALLOW_CLOUD_METADATA_KEY, toml::Value::Boolean(false)) => {}
                (ALLOW_CLOUD_METADATA_KEY, other) => {
                    return Err(HostConfigError(format!(
                        "{ALLOW_CLOUD_METADATA_KEY} in {HOST_POLICY_PATH} must be true or \
                         false, not a {}",
                        other.type_str()
                    )));
                }
                (unknown, _) => {
                    return Err(HostConfigError(format!(
                        "{HOST_POLICY_PATH} has no key `{unknown}`; its only key is \
                         {ALLOW_CLOUD_METADATA_KEY}"
                    )));
                }
            }
        }
        Ok(policy)
    }

    /// The host's policy, from [`HOST_POLICY_PATH`]. A missing file is the
    /// default policy. A file that cannot be read, that its group or others
    /// can write, or that is malformed keeps the default too (fail closed),
    /// with a warning naming the problem.
    pub fn load_host() -> Self {
        Self::load_host_from(Path::new(HOST_POLICY_PATH))
    }

    /// [`Self::load_host`] with the file at `path`: for tests, which cannot
    /// write the host's real file. Launchers call [`Self::load_host`].
    pub fn load_host_from(path: &Path) -> Self {
        match read_host_policy(path) {
            Ok(None) => Self::new(),
            Ok(Some(text)) => Self::from_host_policy(&text).unwrap_or_else(|e| {
                warn!(
                    path = %path.display(),
                    error = %e,
                    "malformed sandbox network policy; sandboxes keep refusing cloud metadata"
                );
                Self::new()
            }),
            Err(e) => {
                warn!(
                    path = %path.display(),
                    error = %e,
                    "untrusted sandbox network policy; sandboxes keep refusing cloud metadata"
                );
                Self::new()
            }
        }
    }
}

/// The text of the host policy file at `path`, or `None` when there is none.
///
/// # Errors
///
/// [`HostConfigError`] when the file cannot be read, or when a user other
/// than its owner can write it or replace it: its own mode, or its
/// directory's, grants write to its group or to others. Such a file cannot
/// speak for the host.
fn read_host_policy(path: &Path) -> Result<Option<String>, HostConfigError> {
    use std::io::Read;
    use std::os::unix::fs::PermissionsExt;

    let untrusted = |what: String| HostConfigError(format!("{}: {what}", path.display()));
    let mut file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(untrusted(format!("cannot open it: {e}"))),
    };
    // The mode of the file just opened, not of the path again (no race).
    let mode = file
        .metadata()
        .map_err(|e| untrusted(format!("cannot inspect it: {e}")))?
        .permissions()
        .mode();
    if mode & GROUP_OR_OTHER_WRITE != 0 {
        return Err(untrusted(format!(
            "its group or others can write it (mode {:o})",
            mode & 0o7777
        )));
    }
    let dir = path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let dir_mode = std::fs::metadata(dir)
        .map_err(|e| untrusted(format!("cannot inspect its directory: {e}")))?
        .permissions()
        .mode();
    if dir_mode & GROUP_OR_OTHER_WRITE != 0 {
        return Err(untrusted(format!(
            "its group or others can replace it: {} has mode {:o}",
            dir.display(),
            dir_mode & 0o7777
        )));
    }
    let mut text = String::new();
    file.read_to_string(&mut text)
        .map_err(|e| untrusted(format!("cannot read it: {e}")))?;
    Ok(Some(text))
}

impl Default for NetworkPolicy {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(text: &str) -> IpAddr {
        text.parse().expect("test address")
    }

    /// The control: an ordinary host is not refused, by address or by name.
    #[test]
    fn default_policy_allows_ordinary_hosts() {
        let policy = NetworkPolicy::new();
        for allowed in [
            "93.184.215.14",
            "10.0.2.2",
            "10.0.2.3",
            "192.0.2.10",
            "169.253.255.255",
            "169.255.0.0",
            "2001:db8::1",
            "fd00::2",
            "fd00:ec2::255",
            "::1",
            "127.0.0.1",
        ] {
            assert_eq!(
                policy.decide_ip(ip(allowed)),
                EgressDecision::Allow,
                "{allowed}"
            );
        }
        assert_eq!(
            policy.decide_resolved("example.com", &[ip("93.184.215.14"), ip("2001:db8::1")]),
            EgressDecision::Allow
        );
    }

    /// Every address of the IPv4 link-local block is refused, not only
    /// `169.254.169.254`: the ECS and EKS credential endpoints, AWS's DNS and
    /// time servers, and the block's edges.
    #[test]
    fn the_whole_ipv4_link_local_block_is_refused() {
        let policy = NetworkPolicy::new();
        for denied in [
            "169.254.0.0",
            "169.254.169.254",
            "169.254.169.253",
            "169.254.169.123",
            "169.254.170.2",
            "169.254.170.23",
            "169.254.255.255",
        ] {
            assert!(policy.decide_ip(ip(denied)).is_denied(), "{denied}");
        }
    }

    /// The IPv6 metadata addresses, spelled as the clouds document them, are
    /// exactly the IPv6 entries of the list (a typo in a hex segment would
    /// refuse some other address).
    #[test]
    fn the_ipv6_metadata_addresses_match_their_documented_spelling() {
        let documented = [
            "fd00:ec2::254",
            "fd00:ec2::23",
            "fd20:ce::254",
            "fd00:c1::a9fe:a9fe",
        ];
        let listed: Vec<String> = CLOUD_METADATA_NETWORKS
            .iter()
            .filter(|network| !network.addr().is_ipv4())
            .map(|network| {
                assert_eq!(network.prefix_len(), 128, "{network}");
                network.addr().to_string()
            })
            .collect();
        assert_eq!(listed, documented);
        let policy = NetworkPolicy::new();
        for address in documented {
            assert!(policy.decide_ip(ip(address)).is_denied(), "{address}");
        }
    }

    /// An IPv4-mapped IPv6 address reaches the IPv4 address it carries, so it
    /// is judged as that address.
    #[test]
    fn ipv4_mapped_ipv6_addresses_are_judged_as_ipv4() {
        let policy = NetworkPolicy::new();
        assert!(policy.decide_ip(ip("::ffff:169.254.169.254")).is_denied());
        assert!(policy.decide("[::ffff:a9fe:a9fe]:80".parse().unwrap()).is_denied());
        assert_eq!(
            policy.decide_ip(ip("::ffff:192.0.2.10")),
            EgressDecision::Allow
        );
    }

    /// The metadata names are refused after resolution: by name, and by any
    /// refused address a name resolved to, whatever its position.
    #[test]
    fn names_are_refused_by_name_or_by_resolved_address() {
        let policy = NetworkPolicy::new();
        for name in [
            "metadata.google.internal",
            "METADATA.Google.Internal.",
            "metadata.goog",
            "instance-data.ec2.internal",
            "instance-data.eu-west-1.compute.internal",
        ] {
            assert!(is_cloud_metadata_hostname(name), "{name}");
            assert_eq!(
                policy.decide_resolved(name, &[ip("192.0.2.10")]),
                EgressDecision::Deny(DenyReason::CloudMetadataHostname),
                "{name}"
            );
        }
        for name in [
            "metadata",
            "instance-data",
            "metadata.google.internal.example.com",
            "notmetadata.google.internal",
            "instance-data..compute.internal",
            "instance-data.a.b.compute.internal",
        ] {
            assert!(!is_cloud_metadata_hostname(name), "{name}");
        }
        // A search-domain name, or any name, that resolved into the block.
        assert!(policy.decide_resolved("metadata", &[ip("169.254.169.254")]).is_denied());
        assert!(
            policy
                .decide_resolved("rebind.example", &[ip("192.0.2.10"), ip("fd00:ec2::254")])
                .is_denied()
        );
    }

    /// Whether `policy` refuses the cloud metadata destinations. Asserted
    /// directly, not by comparison with `NetworkPolicy::new()`, so that it
    /// holds whatever the constructor says.
    fn refuses(policy: NetworkPolicy) -> bool {
        policy.cloud_metadata() == CloudMetadataAccess::Deny
            && policy.decide("169.254.169.254:80".parse().unwrap()).is_denied()
    }

    /// The opt-out lifts every refusal, and only `true` opts out.
    #[test]
    fn the_host_opt_out_lifts_the_refusal() {
        let opted_out = NetworkPolicy::from_host_policy(
            "# The host's own decision.\nallow-cloud-metadata = true\n",
        )
        .unwrap();
        assert_eq!(opted_out.cloud_metadata(), CloudMetadataAccess::Allow);
        assert!(opted_out.denied_networks().is_empty());
        assert_eq!(
            opted_out.decide("169.254.169.254:80".parse().unwrap()),
            EgressDecision::Allow
        );
        assert_eq!(
            opted_out.decide_resolved("metadata.google.internal", &[ip("169.254.169.254")]),
            EgressDecision::Allow
        );

        for text in ["", "# nothing\n", "allow-cloud-metadata = false\n"] {
            let policy = NetworkPolicy::from_host_policy(text).unwrap();
            assert!(refuses(policy), "{text:?}");
        }
    }

    /// A malformed file is an error: not TOML, another key (a misspelled
    /// opt-out, or the `[sandbox]` table of `config.toml`), or a value that is
    /// not a boolean. The error never quotes a value of the file.
    #[test]
    fn a_malformed_host_policy_is_an_error() {
        for text in [
            "allow-cloud-metadata = \"yes\"\n",
            "allow-cloud-metadata = 1\n",
            "allow-cloud-metdata = true\n",
            "[sandbox]\nallow-cloud-metadata = true\n",
            "allow-cloud-metadata = tru\n",
            "allow-cloud-metadata = true\nallow-cloud-metadata = true\n",
        ] {
            assert!(NetworkPolicy::from_host_policy(text).is_err(), "{text:?}");
        }
        // A syntax error is reported by line, without the line itself.
        let error = NetworkPolicy::from_host_policy(
            "allow-cloud-metadata = false\ntoken = \"s3cr3t-value\n",
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("line 2"), "{error}");
        assert!(
            !error.contains("s3cr3t"),
            "the error quotes the file: {error}"
        );
        let error = NetworkPolicy::from_host_policy("allow-cloud-metadata = \"s3cr3t\"\n")
            .unwrap_err()
            .to_string();
        assert!(
            !error.contains("s3cr3t"),
            "the error quotes the file: {error}"
        );
    }

    /// Loading the host's file keeps the refusal when the file is missing,
    /// unreadable, malformed, or writable by a user other than its owner
    /// (through its own mode or its directory's), and honours an opt-out
    /// that only its owner can write.
    #[test]
    fn loading_the_host_policy_fails_closed() {
        use std::os::unix::fs::PermissionsExt;
        let chmod = |path: &std::path::Path, mode: u32| {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        };

        let dir = tempfile::tempdir().unwrap();
        chmod(dir.path(), 0o755);
        let path = dir.path().join("sandbox-network.toml");
        assert!(
            refuses(NetworkPolicy::load_host_from(&path)),
            "missing file"
        );
        // A directory where the file should be cannot be read as one.
        assert!(
            refuses(NetworkPolicy::load_host_from(dir.path())),
            "unreadable file"
        );

        std::fs::write(&path, "allow-cloud-metadata = \"yes\"\n").unwrap();
        chmod(&path, 0o644);
        assert!(
            refuses(NetworkPolicy::load_host_from(&path)),
            "malformed opt-out"
        );

        std::fs::write(&path, "allow-cloud-metadata = true\n").unwrap();
        chmod(&path, 0o644);
        assert_eq!(
            NetworkPolicy::load_host_from(&path).cloud_metadata(),
            CloudMetadataAccess::Allow,
            "an opt-out only its owner can write"
        );
        for mode in [0o664, 0o646, 0o666] {
            chmod(&path, mode);
            assert!(
                refuses(NetworkPolicy::load_host_from(&path)),
                "file mode {mode:o}"
            );
        }
        chmod(&path, 0o644);
        for mode in [0o775, 0o757, 0o1777] {
            chmod(dir.path(), mode);
            assert!(
                refuses(NetworkPolicy::load_host_from(&path)),
                "directory mode {mode:o}"
            );
        }
        chmod(dir.path(), 0o755);
        assert_eq!(
            NetworkPolicy::load_host_from(&path).cloud_metadata(),
            CloudMetadataAccess::Allow
        );
    }

    /// The enforcement routes name each refused block, by family.
    #[test]
    fn prohibit_routes_cover_every_refused_block() {
        let routes: Vec<[String; 5]> = NetworkPolicy::new()
            .denied_networks()
            .iter()
            .map(IpNetwork::prohibit_route_args)
            .collect();
        assert_eq!(routes.len(), CLOUD_METADATA_NETWORKS.len());
        assert_eq!(
            routes[0],
            ["-4", "route", "add", "prohibit", "169.254.0.0/16"]
        );
        assert_eq!(
            routes[1],
            ["-6", "route", "add", "prohibit", "fd00:ec2::254/128"]
        );
    }

    /// The policy crosses the setup helper's serialized payload intact.
    #[test]
    fn the_policy_round_trips_through_serde() {
        for policy in [
            NetworkPolicy::new(),
            NetworkPolicy::with_cloud_metadata(CloudMetadataAccess::Allow),
        ] {
            let json = serde_json::to_string(&policy).unwrap();
            assert_eq!(
                serde_json::from_str::<NetworkPolicy>(&json).unwrap(),
                policy
            );
        }
    }
}
