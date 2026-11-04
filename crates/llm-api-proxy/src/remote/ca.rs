// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The remote proxy's name-constrained CA.
//!
//! A remote proxy intercepts TLS for the provider hosts it injects credentials
//! for, so every device that uses it trusts its CA. A CA private key that
//! leaked from the proxy host could then impersonate *any* site to those
//! devices — unless the CA itself is restricted. This module generates the CA
//! with a **critical name-constraints extension** (RFC 5280 §4.2.1.10,
//! <https://www.rfc-editor.org/rfc/rfc5280#section-4.2.1.10>):
//!
//! - **Permitted DNS subtrees**: exactly the hosts the proxy intercepts
//!   ([`ah_domain_types::remote_proxy_intercept_hosts`], the same function the
//!   route table is built from, so the two cannot drift), plus the proxy's own
//!   public DNS names (`--public-name`), which its listener certificate needs.
//!   A DNS subtree also permits that host's subdomains (RFC 5280: "any DNS
//!   name that can be constructed by simply adding zero or more labels to the
//!   left-hand side of the name satisfies the name constraint").
//! - **Excluded iPAddress subtrees** `0.0.0.0/0` and `::/0`: permitted DNS
//!   subtrees constrain only DNS names, so without these a leaf for any IP
//!   address would still verify. When the proxy's public name is an IP
//!   address, that single address becomes a permitted subtree and the
//!   exclusion is kept only for the other address family; excluding the whole
//!   family would override the permit, because exclusions win.
//!
//! The constraint is enforced by every TLS stack the agents use (rustls via
//! webpki, OpenSSL for curl, Python and Node.js), which
//! `tests/remote_proxy_ca.rs` verifies with real handshakes.
//!
//! The CA **private key** is generated here and returned to the caller, which
//! keeps it on the proxy host. Nothing in this module logs or serialises it;
//! [`GeneratedCa`]'s `Debug` output redacts it.

use std::collections::BTreeSet;
use std::fmt;
use std::net::IpAddr;
use std::str::FromStr;

use chrono::{DateTime, Datelike, Utc};
use rcgen::{
    BasicConstraints, CertificateParams, CidrSubnet, DistinguishedName, DnType, GeneralSubtree,
    IsCa, KeyPair, KeyUsagePurpose, NameConstraints,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use x509_parser::extensions::GeneralName;

use crate::mitm::GeneratedCa;

/// Validity of a generated remote CA, in days. Rotation (`rotate-ca`) replaces
/// the CA long before this; the bound only limits how long a copy of the
/// certificate stays usable if rotation never happens.
pub const DEFAULT_CA_VALIDITY_DAYS: u32 = 3650;

/// Errors from generating, inspecting or checking a remote proxy CA.
#[derive(Debug, thiserror::Error)]
pub enum CaError {
    /// A `--public-name` value is neither an IP address nor a DNS name.
    #[error("invalid public name {name:?}: {reason}")]
    InvalidPublicName {
        /// The rejected input.
        name: String,
        /// Why it was rejected.
        reason: &'static str,
    },
    /// The requested validity does not fit a calendar date.
    #[error("CA validity of {0} days is out of range")]
    InvalidValidity(u32),
    /// Certificate generation failed.
    #[error("generate CA certificate: {0}")]
    Generate(#[from] rcgen::Error),
    /// The PEM input does not hold exactly one certificate.
    #[error("expected exactly one PEM certificate, found {0}")]
    CertificateCount(usize),
    /// The PEM input could not be read.
    #[error("read PEM certificate: {0}")]
    Pem(#[source] std::io::Error),
    /// The certificate could not be parsed.
    #[error("parse certificate: {0}")]
    Parse(String),
    /// The certificate is not a CA certificate.
    #[error("certificate is not a CA (basicConstraints cA is not set)")]
    NotCa,
    /// The CA has no name-constraints extension.
    #[error("CA has no name-constraints extension, so it could impersonate any host")]
    Unconstrained,
    /// The CA's name-constraints extension is not critical, so a verifier that
    /// does not understand it may ignore it (RFC 5280 §4.2.1.10: "Conforming
    /// CAs MUST mark this extension as critical").
    #[error("CA name-constraints extension is not marked critical")]
    NotCritical,
    /// No permitted DNS subtree: DNS names would be unconstrained.
    #[error("CA permits no DNS subtree, which leaves every DNS name unconstrained")]
    NoPermittedDns,
    /// A permitted DNS subtree is outside the intercepted hosts and public names.
    #[error("CA permits DNS subtree {0:?}, outside the intercepted hosts and public names")]
    DnsOutOfScope(String),
    /// A permitted IP subtree is not a single permitted public address.
    #[error("CA permits IP subtree {0}, which is not a single permitted public address")]
    IpOutOfScope(String),
    /// An address family is neither excluded nor restricted to public names.
    #[error("CA leaves the {0} address space unconstrained")]
    IpSpaceUnconstrained(&'static str),
    /// A permitted subtree of a kind this proxy never issues.
    #[error("CA permits a subtree of an unsupported kind: {0}")]
    UnsupportedPermittedSubtree(String),
    /// A permitted DNS subtree beyond the intercepted hosts and the proxy's
    /// own host has a single label, so it would cover a whole namespace
    /// (`internal`, `lan`, a top-level domain).
    #[error(
        "CA permits DNS subtree {0:?}, a single label that would cover a whole namespace; use a \
         fully qualified public name"
    )]
    PublicNameTooBroad(String),
    /// A permitted DNS subtree that is not an intercepted host is a parent
    /// domain of one (`openai.com` above `auth.openai.com`), so it would
    /// cover the provider's other hosts too. The intercepted hosts are
    /// permitted one by one; a proxy's own name is never such a parent.
    #[error(
        "CA permits DNS subtree {subtree:?}, a parent domain of the intercepted provider host \
         {provider:?}; a proxy's public name must not cover a provider's domain"
    )]
    CoversProviderDomain {
        /// The permitted subtree.
        subtree: String,
        /// The intercepted host it is a parent of.
        provider: String,
    },
    /// The CA does not permit the host the device reaches the proxy at.
    #[error("CA does not permit the proxy's own host {0:?}")]
    ProxyHostNotPermitted(String),
}

/// A name the proxy's own listener is reachable under (`--public-name`).
///
/// Its certificate is issued by the same CA, so the name must be permitted by
/// the CA's constraints.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum PublicName {
    /// A DNS name, lowercase, without a trailing dot.
    Dns(String),
    /// A literal IP address.
    Ip(IpAddr),
}

impl FromStr for PublicName {
    type Err = CaError;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        let invalid = |reason| CaError::InvalidPublicName {
            name: input.to_string(),
            reason,
        };
        let trimmed = input.trim();
        let unbracketed = trimmed
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
            .unwrap_or(trimmed);
        if let Ok(ip) = unbracketed.parse::<IpAddr>() {
            return Ok(PublicName::Ip(ip));
        }
        let name = trimmed.strip_suffix('.').unwrap_or(trimmed).to_ascii_lowercase();
        if name.is_empty() {
            return Err(invalid("empty name"));
        }
        if name.len() > 253 {
            return Err(invalid("longer than 253 characters"));
        }
        for label in name.split('.') {
            if label.is_empty() || label.len() > 63 {
                return Err(invalid("each label must have 1 to 63 characters"));
            }
            if !label.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-') {
                // This also rejects wildcards: a `*` public name would widen
                // the constraint to a whole domain.
                return Err(invalid("labels may contain only letters, digits and '-'"));
            }
            if label.starts_with('-') || label.ends_with('-') {
                return Err(invalid("labels may not start or end with '-'"));
            }
        }
        Ok(PublicName::Dns(name))
    }
}

impl TryFrom<String> for PublicName {
    type Error = CaError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        value.parse()
    }
}

impl fmt::Display for PublicName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PublicName::Dns(name) => f.write_str(name),
            PublicName::Ip(ip) => write!(f, "{ip}"),
        }
    }
}

impl From<PublicName> for String {
    fn from(value: PublicName) -> Self {
        value.to_string()
    }
}

/// An IP subnet in CIDR notation, as carried by an iPAddress name constraint
/// (address followed by a contiguous mask; RFC 5280 §4.2.1.10).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct IpSubnet {
    /// The network address.
    pub network: IpAddr,
    /// The number of leading one bits in the mask.
    pub prefix_len: u8,
}

impl IpSubnet {
    /// `0.0.0.0/0`: every IPv4 address.
    pub const ALL_V4: IpSubnet = IpSubnet {
        network: IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED),
        prefix_len: 0,
    };
    /// `::/0`: every IPv6 address.
    pub const ALL_V6: IpSubnet = IpSubnet {
        network: IpAddr::V6(std::net::Ipv6Addr::UNSPECIFIED),
        prefix_len: 0,
    };

    /// The subnet holding exactly `ip` (`/32` or `/128`).
    pub fn host(ip: IpAddr) -> Self {
        Self {
            network: ip,
            prefix_len: if ip.is_ipv4() { 32 } else { 128 },
        }
    }

    /// Whether this subnet holds exactly one address.
    pub fn is_single_host(&self) -> bool {
        self.prefix_len == if self.network.is_ipv4() { 32 } else { 128 }
    }

    /// Decode the iPAddress constraint encoding: the address octets followed
    /// by the mask octets (8 bytes for IPv4, 32 for IPv6). A non-contiguous
    /// mask has no CIDR form and yields `None`.
    fn from_constraint_bytes(bytes: &[u8]) -> Option<Self> {
        let (network, mask): (IpAddr, &[u8]) = match bytes.len() {
            8 => {
                let octets: [u8; 4] = bytes[..4].try_into().ok()?;
                (IpAddr::from(octets), &bytes[4..])
            }
            32 => {
                let octets: [u8; 16] = bytes[..16].try_into().ok()?;
                (IpAddr::from(octets), &bytes[16..])
            }
            _ => return None,
        };
        let mut prefix_len: u32 = 0;
        let mut seen_zero = false;
        for byte in mask {
            for bit in (0..8).rev() {
                if byte & (1 << bit) != 0 {
                    if seen_zero {
                        return None;
                    }
                    prefix_len += 1;
                } else {
                    seen_zero = true;
                }
            }
        }
        Some(Self {
            network,
            prefix_len: u8::try_from(prefix_len).ok()?,
        })
    }

    fn to_rcgen(self) -> CidrSubnet {
        CidrSubnet::from_addr_prefix(self.network, self.prefix_len)
    }
}

impl fmt::Display for IpSubnet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.network, self.prefix_len)
    }
}

impl FromStr for IpSubnet {
    type Err = String;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        let (address, prefix) = input
            .split_once('/')
            .ok_or_else(|| format!("{input:?} is not in CIDR notation"))?;
        let network: IpAddr =
            address.parse().map_err(|_| format!("{address:?} is not an IP address"))?;
        let prefix_len: u8 =
            prefix.parse().map_err(|_| format!("{prefix:?} is not a prefix length"))?;
        let max = if network.is_ipv4() { 32 } else { 128 };
        if prefix_len > max {
            return Err(format!("prefix length {prefix_len} exceeds {max}"));
        }
        Ok(Self {
            network,
            prefix_len,
        })
    }
}

impl TryFrom<String> for IpSubnet {
    type Error = String;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        value.parse()
    }
}

impl From<IpSubnet> for String {
    fn from(value: IpSubnet) -> Self {
        value.to_string()
    }
}

/// The DNS and iPAddress subtrees of a name-constraints extension.
///
/// This is also the `name_constraints` value the proxy reports in
/// `proxy-ca.json` and to the server (`specs/Remote-LLM-Proxy-Trust.md`
/// § Certificate distribution).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NameConstraintSet {
    /// Permitted DNS subtrees, in extension order.
    pub permitted_dns: Vec<String>,
    /// Permitted iPAddress subtrees, in extension order.
    pub permitted_ip: Vec<IpSubnet>,
    /// Excluded DNS subtrees, in extension order.
    pub excluded_dns: Vec<String>,
    /// Excluded iPAddress subtrees, in extension order.
    pub excluded_ip: Vec<IpSubnet>,
}

/// The name constraints a remote proxy CA carries for `public_names`.
///
/// Permitted DNS subtrees are [`ah_domain_types::remote_proxy_intercept_hosts`]
/// followed by the DNS public names not already in it. Each IP public name is
/// permitted as a single-address subtree, and each address family without a
/// permitted address is excluded as a whole.
pub fn name_constraints_for(public_names: &[PublicName]) -> NameConstraintSet {
    name_constraints_for_hosts(
        &ah_domain_types::remote_proxy_intercept_hosts(),
        public_names,
    )
}

/// [`name_constraints_for`], generalized to an explicit `hosts` set instead of
/// the fleet's [`ah_domain_types::remote_proxy_intercept_hosts`].
///
/// This is what lets a **second, narrowly-scoped CA** exist beside the fleet
/// CA (decision Q113, `specs/Remote-LLM-Proxy-Trust.md` § Per-host CA
/// selection): a CA generated with `hosts` set to just agy's Unleash host
/// ([`ah_domain_types::remote_proxy_second_ca_hosts`]) can sign a leaf for
/// that host alone, and a leaked copy of its key impersonates nothing the
/// fleet CA covers, and vice versa. Permitted DNS subtrees are `hosts`
/// followed by the DNS public names not already in it; everything else is as
/// [`name_constraints_for`].
pub fn name_constraints_for_hosts(
    hosts: &[&str],
    public_names: &[PublicName],
) -> NameConstraintSet {
    let mut permitted_dns: Vec<String> = hosts.iter().map(|host| host.to_string()).collect();
    let mut permitted_ip: Vec<IpSubnet> = Vec::new();
    for name in public_names {
        match name {
            PublicName::Dns(host) => {
                if !permitted_dns.contains(host) {
                    permitted_dns.push(host.clone());
                }
            }
            PublicName::Ip(ip) => {
                let subnet = IpSubnet::host(*ip);
                if !permitted_ip.contains(&subnet) {
                    permitted_ip.push(subnet);
                }
            }
        }
    }
    let mut excluded_ip = Vec::new();
    if !permitted_ip.iter().any(|subnet| subnet.network.is_ipv4()) {
        excluded_ip.push(IpSubnet::ALL_V4);
    }
    if !permitted_ip.iter().any(|subnet| subnet.network.is_ipv6()) {
        excluded_ip.push(IpSubnet::ALL_V6);
    }
    NameConstraintSet {
        permitted_dns,
        permitted_ip,
        excluded_dns: Vec::new(),
        excluded_ip,
    }
}

/// Generate a remote proxy CA constrained by [`name_constraints_for`], valid
/// for [`DEFAULT_CA_VALIDITY_DAYS`].
pub fn generate(common_name: &str, public_names: &[PublicName]) -> Result<GeneratedCa, CaError> {
    generate_with_validity(common_name, public_names, DEFAULT_CA_VALIDITY_DAYS)
}

/// [`generate`] with an explicit validity in days.
///
/// `notBefore` is the start of the previous UTC day, so a device whose clock
/// runs slightly behind the proxy host still accepts a freshly generated CA.
pub fn generate_with_validity(
    common_name: &str,
    public_names: &[PublicName],
    validity_days: u32,
) -> Result<GeneratedCa, CaError> {
    generate_with_constraints(
        common_name,
        &name_constraints_for(public_names),
        validity_days,
    )
}

/// [`generate_with_validity`], scoped to an explicit `hosts` set instead of
/// the fleet's intercepted hosts (decision Q113; see
/// [`name_constraints_for_hosts`]). What a second CA generates.
pub fn generate_scoped(
    common_name: &str,
    hosts: &[&str],
    public_names: &[PublicName],
    validity_days: u32,
) -> Result<GeneratedCa, CaError> {
    generate_with_constraints(
        common_name,
        &name_constraints_for_hosts(hosts, public_names),
        validity_days,
    )
}

/// Generate a CA carrying exactly `constraints` (critical), valid for
/// `validity_days`.
///
/// [`generate`] is the only way the proxy itself makes a CA; this is for
/// reproducing a CA another version made, such as one whose constraints
/// predate a host that joined the intercepted set (decision Q26).
pub fn generate_with_constraints(
    common_name: &str,
    constraints: &NameConstraintSet,
    validity_days: u32,
) -> Result<GeneratedCa, CaError> {
    let to_subtrees = |dns: &[String], ip: &[IpSubnet]| {
        dns.iter()
            .cloned()
            .map(GeneralSubtree::DnsName)
            .chain(ip.iter().map(|subnet| GeneralSubtree::IpAddress(subnet.to_rcgen())))
            .collect::<Vec<_>>()
    };

    let mut params = CertificateParams::default();
    // pathLenConstraint 0: this CA signs leaf certificates only, never an
    // intermediate that could carry different constraints.
    params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    params.distinguished_name = DistinguishedName::new();
    params.distinguished_name.push(DnType::CommonName, common_name);
    params.distinguished_name.push(DnType::OrganizationName, "Agent Harbor");
    // rcgen always marks the name-constraints extension critical.
    params.name_constraints = Some(NameConstraints {
        permitted_subtrees: to_subtrees(&constraints.permitted_dns, &constraints.permitted_ip),
        excluded_subtrees: to_subtrees(&constraints.excluded_dns, &constraints.excluded_ip),
    });

    let today = Utc::now().date_naive();
    let not_before = today.pred_opt().ok_or(CaError::InvalidValidity(validity_days))?;
    let not_after = today
        .checked_add_days(chrono::Days::new(u64::from(validity_days)))
        .ok_or(CaError::InvalidValidity(validity_days))?;
    let to_rcgen_date = |date: chrono::NaiveDate| {
        let month =
            u8::try_from(date.month()).map_err(|_| CaError::InvalidValidity(validity_days))?;
        let day = u8::try_from(date.day()).map_err(|_| CaError::InvalidValidity(validity_days))?;
        Ok::<_, CaError>(rcgen::date_time_ymd(date.year(), month, day))
    };
    params.not_before = to_rcgen_date(not_before)?;
    params.not_after = to_rcgen_date(not_after)?;

    let key_pair = KeyPair::generate()?;
    let cert = params.self_signed(&key_pair)?;
    Ok(GeneratedCa {
        cert_pem: cert.pem(),
        key_pem: key_pair.serialize_pem(),
        cert_der: cert.der().to_vec(),
        key_der: key_pair.serialize_der(),
    })
}

/// SHA-256 fingerprint of a DER certificate, as lowercase hex.
///
/// This is the value devices pin and the server reports; it is computed over
/// the DER encoding, never the PEM text, so line endings cannot change it.
pub fn fingerprint(cert_der: &[u8]) -> String {
    hex::encode(Sha256::digest(cert_der))
}

/// What a device learns from a fetched CA certificate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InspectedCa {
    /// [`fingerprint`] of the certificate.
    pub sha256: String,
    /// Start of the validity period.
    pub not_before: DateTime<Utc>,
    /// End of the validity period.
    pub not_after: DateTime<Utc>,
    /// Whether basicConstraints marks the certificate as a CA.
    pub is_ca: bool,
    /// The name-constraints extension, if present.
    pub name_constraints: Option<InspectedNameConstraints>,
    /// The DER certificate.
    pub cert_der: Vec<u8>,
}

/// A parsed name-constraints extension.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InspectedNameConstraints {
    /// Whether the extension is marked critical.
    pub critical: bool,
    /// The DNS and iPAddress subtrees.
    pub constraints: NameConstraintSet,
    /// Permitted subtrees of any other kind (or an undecodable iPAddress),
    /// rendered for diagnostics.
    pub other_permitted: Vec<String>,
    /// Excluded subtrees of any other kind, rendered for diagnostics.
    pub other_excluded: Vec<String>,
}

/// Parse a PEM holding exactly one certificate.
pub fn inspect(pem: &str) -> Result<InspectedCa, CaError> {
    let certs = rustls_pemfile::certs(&mut pem.as_bytes())
        .collect::<Result<Vec<_>, _>>()
        .map_err(CaError::Pem)?;
    match certs.as_slice() {
        [cert] => inspect_der(cert.as_ref()),
        other => Err(CaError::CertificateCount(other.len())),
    }
}

/// Parse a DER certificate.
pub fn inspect_der(cert_der: &[u8]) -> Result<InspectedCa, CaError> {
    let (rest, cert) = x509_parser::parse_x509_certificate(cert_der)
        .map_err(|error| CaError::Parse(error.to_string()))?;
    if !rest.is_empty() {
        return Err(CaError::Parse(
            "trailing data after the certificate".to_string(),
        ));
    }
    let to_utc = |time: x509_parser::time::ASN1Time| {
        DateTime::<Utc>::from_timestamp(time.timestamp(), 0)
            .ok_or_else(|| CaError::Parse("validity time out of range".to_string()))
    };
    let validity = cert.validity();
    let is_ca = cert
        .basic_constraints()
        .map_err(|error| CaError::Parse(error.to_string()))?
        .is_some_and(|extension| extension.value.ca);
    let name_constraints = cert
        .name_constraints()
        .map_err(|error| CaError::Parse(error.to_string()))?
        .map(|extension| {
            let mut constraints = NameConstraintSet::default();
            let mut other_permitted = Vec::new();
            let mut other_excluded = Vec::new();
            for subtree in extension.value.permitted_subtrees.iter().flatten() {
                sort_subtree(
                    &subtree.base,
                    &mut constraints.permitted_dns,
                    &mut constraints.permitted_ip,
                    &mut other_permitted,
                );
            }
            for subtree in extension.value.excluded_subtrees.iter().flatten() {
                sort_subtree(
                    &subtree.base,
                    &mut constraints.excluded_dns,
                    &mut constraints.excluded_ip,
                    &mut other_excluded,
                );
            }
            InspectedNameConstraints {
                critical: extension.critical,
                constraints,
                other_permitted,
                other_excluded,
            }
        });
    Ok(InspectedCa {
        sha256: fingerprint(cert_der),
        not_before: to_utc(validity.not_before)?,
        not_after: to_utc(validity.not_after)?,
        is_ca,
        name_constraints,
        cert_der: cert_der.to_vec(),
    })
}

fn sort_subtree(
    base: &GeneralName<'_>,
    dns: &mut Vec<String>,
    ip: &mut Vec<IpSubnet>,
    other: &mut Vec<String>,
) {
    match base {
        GeneralName::DNSName(name) => dns.push((*name).to_string()),
        GeneralName::IPAddress(bytes) => match IpSubnet::from_constraint_bytes(bytes) {
            Some(subnet) => ip.push(subnet),
            None => other.push(format!("iPAddress {}", hex::encode(bytes))),
        },
        other_name => other.push(other_name.to_string()),
    }
}

/// Refuse a CA a device must not trust for a remote proxy.
///
/// The CA must be a CA certificate with a **critical** name-constraints
/// extension whose permitted subtrees are no wider than what
/// [`name_constraints_for`] grants for `public_names`:
///
/// - at least one permitted DNS subtree (with none, RFC 5280 leaves DNS names
///   unconstrained), each equal to an intercepted host or DNS public name, or
///   a subdomain of one (a narrower subtree);
/// - each permitted iPAddress subtree a single address that is an IP public
///   name;
/// - each address family either excluded as a whole (`0.0.0.0/0`, `::/0`) or
///   restricted by a permitted address of that family;
/// - no permitted subtree of another kind.
///
/// A CA that permits *fewer* names than the proxy intercepts is accepted:
/// that can only make interception fail, never widen what the CA can
/// impersonate.
pub fn require_name_constrained(
    ca: &InspectedCa,
    public_names: &[PublicName],
) -> Result<(), CaError> {
    require_name_constrained_against(ca, &name_constraints_for(public_names))
}

/// [`require_name_constrained`], scoped to an explicit `hosts` set instead of
/// the fleet's intercepted hosts (decision Q113; see
/// [`name_constraints_for_hosts`]). What loading a second CA checks.
pub fn require_name_constrained_scoped(
    ca: &InspectedCa,
    hosts: &[&str],
    public_names: &[PublicName],
) -> Result<(), CaError> {
    require_name_constrained_against(ca, &name_constraints_for_hosts(hosts, public_names))
}

/// The shared check of [`require_name_constrained`] and
/// [`require_name_constrained_scoped`], against an already-built `allowed`
/// set of constraints.
fn require_name_constrained_against(
    ca: &InspectedCa,
    allowed: &NameConstraintSet,
) -> Result<(), CaError> {
    if !ca.is_ca {
        return Err(CaError::NotCa);
    }
    let extension = ca.name_constraints.as_ref().ok_or(CaError::Unconstrained)?;
    if !extension.critical {
        return Err(CaError::NotCritical);
    }
    if let Some(other) = extension.other_permitted.first() {
        return Err(CaError::UnsupportedPermittedSubtree(other.clone()));
    }
    let constraints = &extension.constraints;
    if constraints.permitted_dns.is_empty() {
        return Err(CaError::NoPermittedDns);
    }

    let allowed_dns: BTreeSet<&str> = allowed.permitted_dns.iter().map(String::as_str).collect();
    for subtree in &constraints.permitted_dns {
        let normalised = normalise_dns_subtree(subtree);
        let in_scope = !normalised.is_empty()
            && allowed_dns.iter().any(|allowed_host| is_at_or_under(&normalised, allowed_host));
        if !in_scope {
            return Err(CaError::DnsOutOfScope(subtree.clone()));
        }
    }

    for subnet in &constraints.permitted_ip {
        if !subnet.is_single_host() || !allowed.permitted_ip.contains(subnet) {
            return Err(CaError::IpOutOfScope(subnet.to_string()));
        }
    }
    for (family, all, is_family) in [
        (
            "IPv4",
            IpSubnet::ALL_V4,
            IpAddr::is_ipv4 as fn(&IpAddr) -> bool,
        ),
        (
            "IPv6",
            IpSubnet::ALL_V6,
            IpAddr::is_ipv6 as fn(&IpAddr) -> bool,
        ),
    ] {
        let restricted = constraints.permitted_ip.iter().any(|subnet| is_family(&subnet.network));
        let excluded = constraints.excluded_ip.contains(&all);
        if !restricted && !excluded {
            return Err(CaError::IpSpaceUnconstrained(family));
        }
    }
    Ok(())
}

/// A permitted DNS subtree in comparable form: a leading dot ("subdomains
/// only") is a narrower form of the same subtree and a trailing dot the
/// absolute form of the same name, so both are dropped, and the name is
/// lowercased.
fn normalise_dns_subtree(subtree: &str) -> String {
    subtree.trim_start_matches('.').trim_end_matches('.').to_ascii_lowercase()
}

/// Whether DNS name `name` equals `base` or is a subdomain of it (both
/// normalised).
fn is_at_or_under(name: &str, base: &str) -> bool {
    name == base || name.strip_suffix(base).is_some_and(|prefix| prefix.ends_with('.'))
}

/// The public names a set of name constraints declares beyond the
/// intercepted hosts: each permitted DNS subtree that is not an intercepted
/// host (or a name under one) and parses as a [`PublicName`], and each
/// single-address permitted iPAddress subtree.
///
/// A device takes these from the server's fingerprint report
/// (`specs/Remote-LLM-Proxy-Trust.md` § Certificate distribution, decision Q30);
/// the device relay, which receives an already verified certificate pinned by
/// fingerprint, takes them from the certificate itself. Subtrees that do not
/// qualify are left out, so a CA that permits them fails
/// [`require_proxy_ca`].
pub fn declared_public_names(constraints: &NameConstraintSet) -> Vec<PublicName> {
    let intercepted = ah_domain_types::remote_proxy_intercept_hosts();
    let mut names: Vec<PublicName> = Vec::new();
    for subtree in &constraints.permitted_dns {
        let normalised = normalise_dns_subtree(subtree);
        if intercepted.iter().any(|host| is_at_or_under(&normalised, host)) {
            continue;
        }
        if let Ok(name) = normalised.parse::<PublicName>() {
            if !names.contains(&name) {
                names.push(name);
            }
        }
    }
    for subnet in constraints.permitted_ip.iter().filter(|subnet| subnet.is_single_host()) {
        let name = PublicName::Ip(subnet.network);
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

/// Refuse a CA a device must not trust for the remote proxy it reaches at
/// `proxy_host` (decision Q30, `specs/Remote-LLM-Proxy-Trust.md` § Certificate
/// distribution).
///
/// `declared` are the proxy's other public names as the server reports them
/// ([`declared_public_names`] of the report). The CA must pass
/// [`require_name_constrained`] for `proxy_host` and `declared`, and
/// additionally:
///
/// - permit `proxy_host` itself (a DNS host equal to or under a permitted DNS
///   subtree; an IP host as a single-address permitted subtree), so the
///   device can authenticate the proxy's listener with it;
/// - permit no DNS subtree beyond the intercepted hosts and `proxy_host` that
///   has a single label (other than `localhost`): a subtree such as
///   `internal` or `lan` would let a leaked CA key impersonate every name in
///   that namespace, not just the proxy;
/// - permit no DNS subtree beyond the intercepted hosts that is a parent
///   domain of an intercepted host (`openai.com`): it would cover the
///   provider's other hosts, which the proxy never intercepts.
///
/// Every iPAddress subtree is still a single declared address (or
/// `proxy_host`), so a leaked key can impersonate exactly the provider hosts
/// and the proxy's own names.
pub fn require_proxy_ca(
    ca: &InspectedCa,
    proxy_host: &PublicName,
    declared: &[PublicName],
) -> Result<(), CaError> {
    let mut public_names = vec![proxy_host.clone()];
    for name in declared {
        if !public_names.contains(name) {
            public_names.push(name.clone());
        }
    }
    require_name_constrained(ca, &public_names)?;
    let constraints = &ca.name_constraints.as_ref().ok_or(CaError::Unconstrained)?.constraints;

    let intercepted = ah_domain_types::remote_proxy_intercept_hosts();
    for subtree in &constraints.permitted_dns {
        let normalised = normalise_dns_subtree(subtree);
        let provider = intercepted.iter().any(|host| is_at_or_under(&normalised, host));
        let own_host =
            matches!(proxy_host, PublicName::Dns(host) if is_at_or_under(&normalised, host));
        if !provider && !own_host && normalised != "localhost" && !normalised.contains('.') {
            return Err(CaError::PublicNameTooBroad(subtree.clone()));
        }
        // A server could otherwise declare `openai.com` as a "public name"
        // and widen what a leaked key impersonates from the intercepted hosts
        // to the provider's whole domain (API consoles, OAuth pages, ...).
        if !provider {
            if let Some(covered) = intercepted.iter().find(|host| is_at_or_under(host, &normalised))
            {
                return Err(CaError::CoversProviderDomain {
                    subtree: subtree.clone(),
                    provider: (*covered).to_string(),
                });
            }
        }
    }

    let permitted = match proxy_host {
        PublicName::Dns(host) => constraints.permitted_dns.iter().any(|subtree| {
            let normalised = normalise_dns_subtree(subtree);
            if subtree.starts_with('.') {
                // "Subdomains only": the base name itself is not permitted.
                host != &normalised && is_at_or_under(host, &normalised)
            } else {
                is_at_or_under(host, &normalised)
            }
        }),
        PublicName::Ip(ip) => constraints.permitted_ip.contains(&IpSubnet::host(*ip)),
    };
    if !permitted {
        return Err(CaError::ProxyHostNotPermitted(proxy_host.to_string()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    //! No mocks: real certificates are generated and verified by rustls's
    //! webpki verifier (the verifier the Rust-based agents use).

    use super::*;
    use crate::mitm::{generate_ca, issue_server_certificate};
    use ah_domain_types::{AgentSoftware, remote_proxy_intercept_hosts};
    use std::sync::Arc;
    use tokio_rustls::rustls::{
        CertificateError, Error as TlsError, RootCertStore,
        client::{WebPkiServerVerifier, danger::ServerCertVerifier},
        crypto::aws_lc_rs,
        pki_types::{CertificateDer, ServerName, UnixTime},
    };

    /// Verify a leaf for `name` under `ca` with rustls's webpki verifier.
    fn verify_leaf(ca: &GeneratedCa, name: &str) -> Result<(), TlsError> {
        let leaf = issue_server_certificate(&ca.cert_pem, &ca.key_pem, &[name.to_string()])
            .expect("issue leaf");
        let mut roots = RootCertStore::empty();
        roots.add(CertificateDer::from(ca.cert_der.clone())).expect("add root");
        let verifier = WebPkiServerVerifier::builder_with_provider(
            Arc::new(roots),
            Arc::new(aws_lc_rs::default_provider()),
        )
        .build()
        .expect("verifier");
        let server_name = ServerName::try_from(name.to_string()).expect("server name");
        verifier
            .verify_server_cert(
                &CertificateDer::from(leaf.cert_der),
                &[],
                &server_name,
                &[],
                UnixTime::now(),
            )
            .map(|_| ())
    }

    fn assert_name_constraint_violation(result: Result<(), TlsError>, what: &str) {
        match result {
            Err(TlsError::InvalidCertificate(CertificateError::Other(other)))
                if format!("{other:?}").contains("NameConstraintViolation") => {}
            other => panic!("{what}: expected a name-constraint violation, got {other:?}"),
        }
    }

    /// Decision Q113 ("per-host CA selection"): a second CA scoped to
    /// [`ah_domain_types::remote_proxy_second_ca_hosts`] (agy's Unleash host)
    /// signs a leaf for exactly that host and no other — in particular not a
    /// fleet-covered host — and the fleet CA, unchanged, still cannot sign
    /// for it (no regression, no fleet-wide widening). Real rustls
    /// verification throughout, as the module's other tests.
    #[test]
    fn second_ca_is_scoped_to_agy_unleash_host_and_nothing_else() {
        let second_hosts: Vec<&str> = ah_domain_types::remote_proxy_second_ca_hosts().collect();
        assert_eq!(
            second_hosts,
            vec![ah_domain_types::REMOTE_PROXY_AGY_UNLEASH_HOST]
        );

        let second_ca = generate_scoped(
            "agy-unleash-ca-test",
            &second_hosts,
            &[],
            DEFAULT_CA_VALIDITY_DAYS,
        )
        .expect("generate second CA");
        let inspected = inspect(&second_ca.cert_pem).expect("inspect second CA");
        let nc = inspected.name_constraints.as_ref().expect("name constraints present");
        assert!(nc.critical, "name constraints must be critical");
        assert_eq!(
            nc.constraints.permitted_dns,
            vec![ah_domain_types::REMOTE_PROXY_AGY_UNLEASH_HOST.to_string()]
        );
        require_name_constrained_scoped(&inspected, &second_hosts, &[])
            .expect("second CA passes its own scoped check");

        // It signs for agy's Unleash host...
        assert!(verify_leaf(&second_ca, ah_domain_types::REMOTE_PROXY_AGY_UNLEASH_HOST).is_ok());
        // ...and for nothing else: not an unrelated host, and not a host the
        // fleet CA covers (the whole point: a leaked second-CA key must not
        // impersonate the fleet's providers).
        assert_name_constraint_violation(
            verify_leaf(&second_ca, "api.anthropic.com"),
            "second CA must not sign for a fleet-covered host",
        );
        assert_name_constraint_violation(
            verify_leaf(&second_ca, "unrelated.example.test"),
            "second CA must not sign for an unrelated host",
        );

        // The fleet-scoped check refuses the second CA outright: its one
        // permitted host is outside the fleet's intercepted set, so a second
        // CA can never be mistaken for (or substituted as) the fleet CA.
        assert!(matches!(
            require_name_constrained(&inspected, &[]),
            Err(CaError::DnsOutOfScope(name))
                if name == ah_domain_types::REMOTE_PROXY_AGY_UNLEASH_HOST
        ));

        // And, symmetrically and without regression: the ordinary fleet CA,
        // built exactly as before, still refuses to sign for agy's Unleash
        // host (unchanged behavior; the fleet CA's own constraints never
        // grew to cover it).
        let fleet_ca = generate("fleet-ca-test", &[]).expect("generate fleet CA");
        assert!(
            verify_leaf(&fleet_ca, "api.anthropic.com").is_ok(),
            "fleet CA still works"
        );
        assert_name_constraint_violation(
            verify_leaf(&fleet_ca, ah_domain_types::REMOTE_PROXY_AGY_UNLEASH_HOST),
            "fleet CA must not sign for agy's Unleash host",
        );

        // A third, truly unrelated host is refused by both CAs (fail closed
        // rather than falling through to either): this is what the proxy's
        // per-host CA selection relies on when it looks for a CA that
        // permits a given host and finds none.
        for ca in [&second_ca, &fleet_ca] {
            assert_name_constraint_violation(
                verify_leaf(ca, "unrelated.example.test"),
                "neither CA signs for an unrelated host",
            );
        }
    }

    #[test]
    fn remote_proxy_intercept_hosts_equal_ca_name_constraints() {
        let hosts: Vec<String> =
            remote_proxy_intercept_hosts().into_iter().map(str::to_string).collect();

        // Vacuity guard: the set is non-empty and every agent that routes a
        // backend-serviced host in production contributes at least one host.
        assert!(!hosts.is_empty(), "intercepted host set must not be empty");
        let mut families = 0;
        for agent in AgentSoftware::all() {
            let own: Vec<&str> = agent
                .provider_model()
                .production_redirect_hosts()
                .filter(|host| !host.forward_only)
                .map(|host| host.host)
                .collect();
            if own.is_empty() {
                continue;
            }
            families += 1;
            assert!(
                own.iter().any(|host| hosts.iter().any(|h| h == host)),
                "{agent:?} has no host in the intercepted set"
            );
        }
        assert!(
            families >= 5,
            "expected several provider families, saw {families}"
        );

        // Without public names the permitted DNS subtrees are exactly the set.
        let ca = generate("remote-proxy-ca-test", &[]).expect("generate CA");
        let inspected = inspect(&ca.cert_pem).expect("inspect CA");
        let nc = inspected.name_constraints.as_ref().expect("name constraints present");
        assert!(nc.critical, "name constraints must be critical");
        assert_eq!(nc.constraints.permitted_dns, hosts);
        assert!(nc.constraints.permitted_ip.is_empty());
        assert!(nc.constraints.excluded_dns.is_empty());
        assert!(nc.other_permitted.is_empty() && nc.other_excluded.is_empty());
        assert_eq!(nc.constraints, name_constraints_for(&[]));
        require_name_constrained(&inspected, &[]).expect("generated CA passes the check");

        // With a public name, the set plus that name.
        let public: PublicName = "Proxy.Example.COM.".parse().expect("public name");
        assert_eq!(public, PublicName::Dns("proxy.example.com".to_string()));
        let ca = generate("remote-proxy-ca-test", std::slice::from_ref(&public)).expect("CA");
        let inspected = inspect(&ca.cert_pem).expect("inspect CA");
        let nc = inspected.name_constraints.as_ref().expect("name constraints present");
        let mut expected = hosts.clone();
        expected.push("proxy.example.com".to_string());
        assert_eq!(nc.constraints.permitted_dns, expected);
        require_name_constrained(&inspected, std::slice::from_ref(&public))
            .expect("CA passes with its public name");
        // ...and a device that does not expect that public name refuses it.
        assert!(matches!(
            require_name_constrained(&inspected, &[]),
            Err(CaError::DnsOutOfScope(name)) if name == "proxy.example.com"
        ));

        // Negative control: forward-only hosts other than the token endpoint
        // hosts (decision Q26) and agy's identity host (Q32) are in neither
        // the set nor the constraints.
        let forward_only: BTreeSet<&str> = AgentSoftware::all()
            .iter()
            .flat_map(|agent| agent.provider_model().production_redirect_hosts())
            .filter(|host| host.forward_only)
            .map(|host| host.host)
            .filter(|host| !ah_domain_types::remote_proxy_optional_ca_hosts().any(|h| h == *host))
            .collect();
        assert!(!forward_only.is_empty(), "the table has forward-only hosts");
        for host in forward_only {
            assert!(
                !hosts.iter().any(|h| h == host),
                "{host} must not be intercepted"
            );
            assert!(
                !nc.constraints.permitted_dns.iter().any(|h| h == host),
                "{host} must not be permitted by the CA"
            );
        }

        // The constraint reaches the verifier: in-scope verifies (the auth
        // hosts included), another forward-only host does not.
        assert!(verify_leaf(&ca, "api.anthropic.com").is_ok());
        assert!(verify_leaf(&ca, "auth.x.ai").is_ok());
        assert!(verify_leaf(&ca, "auth.openai.com").is_ok());
        assert!(verify_leaf(&ca, "oauth2.googleapis.com").is_ok());
        assert!(verify_leaf(&ca, "www.googleapis.com").is_ok());
        assert_name_constraint_violation(
            verify_leaf(&ca, "play.googleapis.com"),
            "play.googleapis.com leaf",
        );
        assert_name_constraint_violation(
            verify_leaf(&ca, "antigravity-unleash.goog"),
            "antigravity-unleash.goog leaf",
        );
    }

    #[test]
    fn name_constrained_ca_excludes_ip_space_unless_permitted() {
        // Default: both address families excluded, nothing IP permitted.
        let ca = generate("remote-proxy-ca-ip-test", &[]).expect("generate CA");
        let inspected = inspect(&ca.cert_pem).expect("inspect CA");
        let constraints = &inspected.name_constraints.as_ref().expect("constraints").constraints;
        assert_eq!(
            constraints.excluded_ip,
            vec![IpSubnet::ALL_V4, IpSubnet::ALL_V6]
        );
        assert_eq!(constraints.excluded_ip.len(), 2);
        assert!(constraints.permitted_ip.is_empty());
        assert_eq!(
            constraints.excluded_ip.iter().map(ToString::to_string).collect::<Vec<_>>(),
            vec!["0.0.0.0/0", "::/0"]
        );
        // Positive control under the same CA, then IP leaves refused.
        assert!(verify_leaf(&ca, "api.openai.com").is_ok());
        assert_name_constraint_violation(verify_leaf(&ca, "192.0.2.11"), "default CA, 192.0.2.11");
        assert_name_constraint_violation(
            verify_leaf(&ca, "2001:db8::1"),
            "default CA, 2001:db8::1",
        );

        // An IPv4 public name: that address permitted, IPv6 still excluded.
        let public: PublicName = "192.0.2.10".parse().expect("public IP");
        let ca = generate("remote-proxy-ca-ip-test", std::slice::from_ref(&public)).expect("CA");
        let inspected = inspect(&ca.cert_pem).expect("inspect CA");
        let constraints = &inspected.name_constraints.as_ref().expect("constraints").constraints;
        assert_eq!(
            constraints.permitted_ip,
            vec![IpSubnet::host("192.0.2.10".parse().unwrap())]
        );
        assert_eq!(constraints.excluded_ip, vec![IpSubnet::ALL_V6]);
        assert!(
            verify_leaf(&ca, "192.0.2.10").is_ok(),
            "the permitted address verifies"
        );
        assert_name_constraint_violation(verify_leaf(&ca, "192.0.2.11"), "IP CA, 192.0.2.11");
        assert_name_constraint_violation(verify_leaf(&ca, "2001:db8::1"), "IP CA, 2001:db8::1");
        require_name_constrained(&inspected, std::slice::from_ref(&public))
            .expect("IP CA passes with its public name");
        assert!(matches!(
            require_name_constrained(&inspected, &[]),
            Err(CaError::IpOutOfScope(subnet)) if subnet == "192.0.2.10/32"
        ));

        // require_name_constrained refuses an unconstrained CA, whose
        // out-of-scope and IP leaves verify (the reason the check exists).
        let unconstrained = generate_ca("remote-proxy-ca-unconstrained-test").expect("CA");
        assert!(verify_leaf(&unconstrained, "192.0.2.11").is_ok());
        let inspected = inspect(&unconstrained.cert_pem).expect("inspect");
        assert!(matches!(
            require_name_constrained(&inspected, &[]),
            Err(CaError::Unconstrained)
        ));
    }

    fn names(values: &[&str]) -> Vec<PublicName> {
        values.iter().map(|value| value.parse().expect("public name")).collect()
    }

    fn declared_of(inspected: &InspectedCa) -> Vec<PublicName> {
        declared_public_names(
            &inspected.name_constraints.as_ref().expect("constraints").constraints,
        )
    }

    /// Decision Q30: a proxy with several public names (two DNS names, a DNS
    /// name and addresses) is accepted when the URL host is one of them and
    /// the report declares the others; it is refused when the URL host is
    /// not permitted, when the report does not declare an extra name, for a
    /// one-label extra name, and (as before) when the CA is unconstrained.
    #[test]
    fn proxy_ca_with_several_public_names() {
        // ---- two DNS names ----
        let public = names(&["proxy.example", "proxy.internal.example"]);
        let ca = generate("remote-proxy-ca-multi-dns-test", &public).expect("CA");
        let inspected = inspect(&ca.cert_pem).expect("inspect");
        let declared = declared_of(&inspected);
        assert_eq!(declared, public, "the declared names are the public names");
        for host in &public {
            require_proxy_ca(&inspected, host, &declared)
                .unwrap_or_else(|error| panic!("{host} is accepted: {error}"));
        }
        // The narrower pre-Q30 check refuses the same CA (the reported gap).
        assert!(matches!(
            require_name_constrained(&inspected, &public[..1]),
            Err(CaError::DnsOutOfScope(name)) if name == "proxy.internal.example"
        ));
        // The URL host must be permitted.
        let other: PublicName = "other.example".parse().expect("name");
        assert!(matches!(
            require_proxy_ca(&inspected, &other, &declared),
            Err(CaError::ProxyHostNotPermitted(host)) if host == "other.example"
        ));
        // An extra name the report does not declare is refused.
        assert!(matches!(
            require_proxy_ca(&inspected, &public[0], &[]),
            Err(CaError::DnsOutOfScope(name)) if name == "proxy.internal.example"
        ));
        // The constraint still reaches the verifier: the proxy's names, the
        // LLM hosts and the auth hosts verify, anything else does not.
        for name in [
            "proxy.example",
            "proxy.internal.example",
            "api.anthropic.com",
            "auth.openai.com",
            "auth.x.ai",
        ] {
            assert!(verify_leaf(&ca, name).is_ok(), "{name} verifies");
        }
        assert_name_constraint_violation(verify_leaf(&ca, "other.example"), "other.example");

        // ---- a DNS name and addresses of both families ----
        let public = names(&["proxy.example", "198.51.100.7", "2001:db8::7"]);
        let ca = generate("remote-proxy-ca-multi-ip-test", &public).expect("CA");
        let inspected = inspect(&ca.cert_pem).expect("inspect");
        let declared = declared_of(&inspected);
        assert_eq!(declared, public);
        for host in &public {
            require_proxy_ca(&inspected, host, &declared)
                .unwrap_or_else(|error| panic!("{host} is accepted: {error}"));
        }
        let unlisted: PublicName = "198.51.100.8".parse().expect("address");
        assert!(matches!(
            require_proxy_ca(&inspected, &unlisted, &declared),
            Err(CaError::ProxyHostNotPermitted(host)) if host == "198.51.100.8"
        ));
        // An address the report does not declare is refused.
        assert!(matches!(
            require_proxy_ca(&inspected, &public[0], &public[..2]),
            Err(CaError::IpOutOfScope(subnet)) if subnet == "2001:db8::7/128"
        ));
        assert!(verify_leaf(&ca, "198.51.100.7").is_ok());
        assert!(verify_leaf(&ca, "auth.openai.com").is_ok());
        assert_name_constraint_violation(verify_leaf(&ca, "198.51.100.8"), "198.51.100.8");

        // ---- a one-label extra name is refused, as the URL host it is not ----
        let public = names(&["proxy.example", "internal"]);
        let ca = generate("remote-proxy-ca-one-label-test", &public).expect("CA");
        let inspected = inspect(&ca.cert_pem).expect("inspect");
        let declared = declared_of(&inspected);
        assert!(matches!(
            require_proxy_ca(&inspected, &public[0], &declared),
            Err(CaError::PublicNameTooBroad(name)) if name == "internal"
        ));
        require_proxy_ca(&inspected, &public[1], &declared)
            .expect("the device's own one-label proxy host is its choice");
        let localhost = names(&["proxy.example", "localhost"]);
        let ca = generate("remote-proxy-ca-localhost-test", &localhost).expect("CA");
        let inspected = inspect(&ca.cert_pem).expect("inspect");
        require_proxy_ca(&inspected, &localhost[0], &declared_of(&inspected))
            .expect("localhost is not a namespace");

        // ---- a declared name that is a provider's parent domain is refused ----
        // A server cannot widen the CA to `openai.com` (or `anthropic.com`)
        // by reporting it as a public name of the proxy; a name under an
        // intercepted host is covered by that host already.
        for parent in ["openai.com", "anthropic.com"] {
            let wide = names(&["proxy.example", parent]);
            let ca = generate("remote-proxy-ca-provider-parent-test", &wide).expect("CA");
            let inspected = inspect(&ca.cert_pem).expect("inspect");
            let declared = declared_of(&inspected);
            assert!(declared.contains(&wide[1]), "{parent} is declared");
            assert!(
                matches!(
                    require_proxy_ca(&inspected, &wide[0], &declared),
                    Err(CaError::CoversProviderDomain { subtree, provider })
                        if subtree == parent && provider.ends_with(parent)
                ),
                "{parent} is refused"
            );
        }

        // ---- an unconstrained CA is still refused ----
        let unconstrained = generate_ca("remote-proxy-ca-multi-unconstrained").expect("CA");
        let inspected = inspect(&unconstrained.cert_pem).expect("inspect");
        assert!(matches!(
            require_proxy_ca(&inspected, &public[0], &public),
            Err(CaError::Unconstrained)
        ));
    }

    #[test]
    fn require_name_constrained_rejects_non_ca_and_malformed_input() {
        let ca = generate("remote-proxy-ca-shape-test", &[]).expect("CA");
        let leaf = issue_server_certificate(&ca.cert_pem, &ca.key_pem, &["api.openai.com".into()])
            .expect("leaf");
        let inspected_leaf = inspect(&leaf.cert_pem).expect("inspect leaf");
        assert!(matches!(
            require_name_constrained(&inspected_leaf, &[]),
            Err(CaError::NotCa)
        ));
        assert!(matches!(inspect(""), Err(CaError::CertificateCount(0))));
        let two = format!("{}{}", ca.cert_pem, leaf.cert_pem);
        assert!(matches!(inspect(&two), Err(CaError::CertificateCount(2))));
    }

    #[test]
    fn fingerprint_is_sha256_of_der_and_inspect_reports_it() {
        let ca = generate("remote-proxy-ca-fingerprint-test", &[]).expect("CA");
        let inspected = inspect(&ca.cert_pem).expect("inspect");
        assert_eq!(inspected.sha256, fingerprint(&ca.cert_der));
        assert_eq!(inspected.sha256.len(), 64);
        assert!(
            inspected
                .sha256
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        );
        // CRLF line endings change the PEM text but not the fingerprint.
        let crlf = ca.cert_pem.replace('\n', "\r\n");
        assert_eq!(
            inspect(&crlf).expect("inspect CRLF").sha256,
            inspected.sha256
        );
        // A different CA has a different fingerprint.
        let other = generate("remote-proxy-ca-fingerprint-test", &[]).expect("CA");
        assert_ne!(fingerprint(&other.cert_der), inspected.sha256);
        // Validity: started before now, ends about DEFAULT_CA_VALIDITY_DAYS out.
        let now = Utc::now();
        assert!(inspected.not_before <= now && now < inspected.not_after);
        let days = (inspected.not_after - now).num_days();
        assert!(
            (i64::from(DEFAULT_CA_VALIDITY_DAYS) - 1..=i64::from(DEFAULT_CA_VALIDITY_DAYS))
                .contains(&days)
        );
    }

    /// The CA signing key never leaves the proxy host, so formatting a
    /// generated CA (as a stray `{:?}` in a log line would) must not print it.
    #[test]
    fn generated_ca_debug_redacts_private_key() {
        let ca = generate("remote-proxy-ca-debug-test", &[]).expect("CA");
        let rendered = format!("{ca:?}");
        // Vacuity guard: the output is the struct's and carries the
        // certificate, so the absence checks below are about the key.
        assert!(rendered.contains("GeneratedCa"), "{rendered}");
        assert!(rendered.contains("BEGIN CERTIFICATE"), "{rendered}");
        assert!(rendered.contains("<redacted>"), "{rendered}");
        assert!(
            !rendered.contains("PRIVATE KEY"),
            "key PEM leaked: {rendered}"
        );
        let key_body: String =
            ca.key_pem.lines().filter(|line| !line.starts_with("-----")).collect();
        assert!(!key_body.is_empty());
        assert!(!rendered.contains(&key_body[..32]), "key PEM body leaked");
        assert!(
            !rendered.contains(&format!("{:?}", ca.key_der)),
            "key DER leaked"
        );
    }

    #[test]
    fn public_name_parsing_rejects_wildcards_and_accepts_ips() {
        assert_eq!(
            "[2001:db8::5]".parse::<PublicName>().expect("bracketed IPv6"),
            PublicName::Ip("2001:db8::5".parse().unwrap())
        );
        for bad in [
            "",
            "*.example.com",
            "-bad.example.com",
            "a..b",
            "exa mple.com",
        ] {
            assert!(
                bad.parse::<PublicName>().is_err(),
                "{bad:?} must be rejected"
            );
        }
        let json = serde_json::to_string(&name_constraints_for(&["192.0.2.10".parse().unwrap()]))
            .expect("serialise");
        assert!(
            json.contains("\"192.0.2.10/32\"") && json.contains("\"::/0\""),
            "{json}"
        );
        let back: NameConstraintSet = serde_json::from_str(&json).expect("deserialise");
        assert_eq!(back, name_constraints_for(&["192.0.2.10".parse().unwrap()]));
    }
}
