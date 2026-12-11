// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The resolved sandbox domain type, [`SandboxSpec`].
//!
//! Normative text: `specs/Sandboxing/Sandbox-Spec.md` (§ The type, § Crossing
//! process boundaries, § Dependency boundary). A `SandboxSpec` is the fully
//! resolved, validated description of how one execution is isolated. Every
//! launch surface reduces its inputs (flags, environment, layered configuration,
//! a selected sandbox profile, the policy floor) to one `SandboxSpec` at the
//! edge; sandbox backends and the execution core consume only this type.
//!
//! # Why this lives here
//!
//! `ah-domain-types` has no dependency on the configuration system
//! (`config-core`, `ah-config-types`), and neither do the sandbox crates. The
//! configuration-to-spec reduction lives in `ah-config-types`, which depends on
//! this crate — never the other way round. A workspace test
//! (`tests/dependency_boundary.rs`) enforces that from `cargo metadata`.
//!
//! # Parsed, never stringly typed
//!
//! Every leaf is a parsed value: sizes are [`ByteSize`], host names are
//! [`HostPattern`], CPU limits are [`CpuQuota`], and so on. Each has a parsing
//! constructor that returns a [`SandboxValueError`] naming the validation rule
//! it broke. The one cross-field rule (`memory_high <= memory_max`) is enforced
//! by [`ResourceLimits::new`], whose fields are private; the backend-specific
//! fields (`image`, `orchestrator`, `guest_os`) are representable only on the
//! backend that uses them. So a `SandboxSpec` that exists is well formed.
//!
//! # Serialization
//!
//! The JSON form carries `schema_version` ([`SANDBOX_SPEC_SCHEMA_VERSION`]).
//! Object keys are `snake_case`; enumerated values use the configuration
//! spellings (`deny-with-allowlist`, `devcontainer`). Parsing JSON
//! ([`SandboxSpec::from_json_value`]) re-validates every field and reports
//! **every** error, each naming its field as a dotted path into the document.
//! [`SandboxSpec::digest`] is SHA-256 over the RFC 8785 canonical form
//! ([`crate::canonical_json`]).

use std::fmt;
use std::net::IpAddr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value, json};

use crate::canonical_json;

/// The version of the JSON form [`SandboxSpec::to_json_value`] writes and
/// [`SandboxSpec::from_json_value`] accepts.
pub const SANDBOX_SPEC_SCHEMA_VERSION: u64 = 1;

/// The largest byte count a [`ByteSize`] holds: 2^53 − 1, so every size has an
/// exact RFC 8785 canonical form (see [`crate::canonical_json`]).
pub const MAX_BYTE_SIZE: u64 = canonical_json::MAX_EXACT_INTEGER - 1;

/// Maximum length of a DNS name in its textual form (RFC 1035 §2.3.4).
const MAX_HOST_NAME_LEN: usize = 253;
/// Maximum length of a single DNS label (RFC 1035 §2.3.4).
const MAX_HOST_LABEL_LEN: usize = 63;
/// Upper bound on an image reference; generous for OCI references with digests.
const MAX_IMAGE_REF_LEN: usize = 1024;
/// Upper bound on a host path (Linux `PATH_MAX`).
const MAX_HOST_PATH_LEN: usize = 4096;
/// Upper bound on a profile name.
const MAX_PROFILE_NAME_LEN: usize = 64;

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// The validation rule a value broke.
///
/// [`Self::SANDBOX_SPEC_RULES`] are the rules `Sandbox-Spec.md` § The type lists
/// by name; the remaining variants cover the value domains and the document
/// shape, which the spec states through the types themselves.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, PartialOrd, Ord)]
pub enum ValidationRule {
    /// Host patterns are RFC 1123 host names with an optional single leading `*.`.
    HostPattern,
    /// CIDRs follow RFC 4632.
    Cidr,
    /// `ByteSize` accepts a number with an optional `k`/`m`/`g` suffix.
    ByteSize,
    /// `CpuQuota` requires `0 < quota_us` and `0 < period_us`.
    CpuQuota,
    /// `memory_high <= memory_max` when both are set.
    MemoryHighNotAboveMax,
    /// `image`, `orchestrator` and `guest_os` only on the backend that uses them.
    BackendSpecificField,
    /// A host path is non-empty and free of control characters.
    HostPath,
    /// An image reference is non-empty and free of whitespace and control characters.
    ImageRef,
    /// A profile name is 1–64 of `[A-Za-z0-9_-]`, starting with a letter or digit.
    ProfileName,
    /// A digest is `sha256:` followed by 64 lowercase hex digits.
    Digest,
    /// A confinement profile version is a semantic version.
    ProfileVersion,
    /// An I/O throttle is `MAJ:MIN` followed by `rbps`/`wbps`/`riops`/`wiops` limits.
    IoThrottle,
    /// An enumerated value is one of its documented spellings.
    Enumeration,
    /// The document has the expected shape: required keys present, no unknown
    /// keys, each value of the expected JSON type, a supported `schema_version`.
    Shape,
}

impl ValidationRule {
    /// The rules `Sandbox-Spec.md` § The type lists by name, in its order.
    pub const SANDBOX_SPEC_RULES: &'static [Self] = &[
        Self::HostPattern,
        Self::Cidr,
        Self::ByteSize,
        Self::CpuQuota,
        Self::MemoryHighNotAboveMax,
        Self::BackendSpecificField,
    ];

    /// A stable, greppable identifier.
    pub const fn id(self) -> &'static str {
        match self {
            Self::HostPattern => "host_pattern",
            Self::Cidr => "cidr",
            Self::ByteSize => "byte_size",
            Self::CpuQuota => "cpu_quota",
            Self::MemoryHighNotAboveMax => "memory_high_not_above_max",
            Self::BackendSpecificField => "backend_specific_field",
            Self::HostPath => "host_path",
            Self::ImageRef => "image_ref",
            Self::ProfileName => "profile_name",
            Self::Digest => "digest",
            Self::ProfileVersion => "profile_version",
            Self::IoThrottle => "io_throttle",
            Self::Enumeration => "enumeration",
            Self::Shape => "shape",
        }
    }
}

impl fmt::Display for ValidationRule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.id())
    }
}

/// A value that failed its parsing constructor.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SandboxValueError {
    /// The rule it broke.
    pub rule: ValidationRule,
    /// Why, in words.
    pub message: String,
}

impl SandboxValueError {
    fn new(rule: ValidationRule, message: impl Into<String>) -> Self {
        Self {
            rule,
            message: message.into(),
        }
    }

    /// Attach the field this value was read from.
    pub fn at(self, field: impl Into<String>) -> SandboxFieldError {
        SandboxFieldError {
            field: field.into(),
            rule: self.rule,
            message: self.message,
        }
    }
}

impl fmt::Display for SandboxValueError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({})", self.message, self.rule)
    }
}

impl std::error::Error for SandboxValueError {}

/// A validation error naming the field it belongs to.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SandboxFieldError {
    /// The dotted path of the field in the JSON form (`limits.memory_high`,
    /// `network.hosts.2`). The configuration resolver reports configuration
    /// keys instead (see `ah_config_types::sandbox_profiles`).
    pub field: String,
    /// The rule it broke.
    pub rule: ValidationRule,
    /// Why, in words.
    pub message: String,
}

impl fmt::Display for SandboxFieldError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {} ({})", self.field, self.message, self.rule)
    }
}

/// Every validation error of one document. Never empty.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SandboxSpecErrors {
    /// The errors, in document order.
    pub errors: Vec<SandboxFieldError>,
}

impl SandboxSpecErrors {
    /// The error for `field`, if there is one.
    pub fn for_field(&self, field: &str) -> Option<&SandboxFieldError> {
        self.errors.iter().find(|e| e.field == field)
    }
}

impl fmt::Display for SandboxSpecErrors {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("invalid sandbox spec: ")?;
        for (index, error) in self.errors.iter().enumerate() {
            if index > 0 {
                f.write_str("; ")?;
            }
            write!(f, "{error}")?;
        }
        Ok(())
    }
}

impl std::error::Error for SandboxSpecErrors {}

// ---------------------------------------------------------------------------
// Leaf value types
// ---------------------------------------------------------------------------

/// A non-negative byte count, at most [`MAX_BYTE_SIZE`].
///
/// Parsed from the size strings documented for `sandbox.limits` and
/// `sandbox.tmpfs-size` in `specs/Configuration.md`: a decimal number with an
/// optional, case-insensitive `k`, `m` or `g` suffix (binary multiples: 1024,
/// 1024², 1024³). `"0"` is zero.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, PartialOrd, Ord)]
pub struct ByteSize(u64);

impl ByteSize {
    /// A byte count, refused above [`MAX_BYTE_SIZE`].
    pub fn from_bytes(bytes: u64) -> Result<Self, SandboxValueError> {
        if bytes > MAX_BYTE_SIZE {
            return Err(SandboxValueError::new(
                ValidationRule::ByteSize,
                format!("{bytes} bytes exceeds the maximum of {MAX_BYTE_SIZE}"),
            ));
        }
        Ok(Self(bytes))
    }

    /// Parse `"256m"`, `"2G"`, `"1024"`, `"0"`.
    pub fn parse(text: &str) -> Result<Self, SandboxValueError> {
        let err = |why: &str| {
            SandboxValueError::new(
                ValidationRule::ByteSize,
                format!("{text:?} is not a size: {why}"),
            )
        };
        if text.is_empty() {
            return Err(err("empty"));
        }
        let (digits, multiplier) = match text.as_bytes()[text.len() - 1] {
            b'k' | b'K' => (&text[..text.len() - 1], 1u64 << 10),
            b'm' | b'M' => (&text[..text.len() - 1], 1u64 << 20),
            b'g' | b'G' => (&text[..text.len() - 1], 1u64 << 30),
            b'0'..=b'9' => (text, 1),
            _ => return Err(err("unknown size suffix (use k, m or g)")),
        };
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return Err(err(
                "expected a decimal number with an optional k, m or g suffix",
            ));
        }
        let number: u64 = digits.parse().map_err(|_| err("number too large"))?;
        let bytes = number.checked_mul(multiplier).ok_or_else(|| err("number too large"))?;
        Self::from_bytes(bytes).map_err(|_| err("number too large"))
    }

    /// The byte count.
    pub const fn bytes(self) -> u64 {
        self.0
    }
}

impl fmt::Display for ByteSize {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// A CPU bandwidth limit: at most `quota_us` microseconds of CPU time in each
/// `period_us` (cgroup v2 `cpu.max`, <https://docs.kernel.org/admin-guide/cgroup-v2.html#cpu-interface-files>).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct CpuQuota {
    quota_us: u64,
    period_us: u64,
}

impl CpuQuota {
    /// Both parts must be positive and at most 2^53 − 1.
    pub fn new(quota_us: u64, period_us: u64) -> Result<Self, SandboxValueError> {
        if quota_us == 0 || period_us == 0 {
            return Err(SandboxValueError::new(
                ValidationRule::CpuQuota,
                format!(
                    "cpu quota {quota_us}/{period_us}: both quota and period must be greater than zero"
                ),
            ));
        }
        if quota_us > MAX_BYTE_SIZE || period_us > MAX_BYTE_SIZE {
            return Err(SandboxValueError::new(
                ValidationRule::CpuQuota,
                format!("cpu quota {quota_us}/{period_us}: out of range"),
            ));
        }
        Ok(Self {
            quota_us,
            period_us,
        })
    }

    /// Parse the `cpu.max` spelling `"<quota> <period>"`.
    pub fn parse(text: &str) -> Result<Self, SandboxValueError> {
        let parts: Vec<&str> = text.split_whitespace().collect();
        let parsed = match parts.as_slice() {
            [quota, period] => quota.parse::<u64>().ok().zip(period.parse::<u64>().ok()),
            _ => None,
        };
        match parsed {
            Some((quota, period)) => Self::new(quota, period),
            None => Err(SandboxValueError::new(
                ValidationRule::CpuQuota,
                format!("{text:?} is not \"<quota_us> <period_us>\" (e.g. \"80000 100000\")"),
            )),
        }
    }

    /// Microseconds of CPU time per period.
    pub const fn quota_us(self) -> u64 {
        self.quota_us
    }

    /// The period, in microseconds.
    pub const fn period_us(self) -> u64 {
        self.period_us
    }

    /// Whether `self` allows at most as much CPU bandwidth as `other`
    /// (`quota/period <= other.quota/other.period`, compared exactly).
    pub fn is_at_most(self, other: Self) -> bool {
        u128::from(self.quota_us) * u128::from(other.period_us)
            <= u128::from(other.quota_us) * u128::from(self.period_us)
    }
}

/// An egress host pattern: an RFC 1123 host name
/// (<https://www.rfc-editor.org/rfc/rfc1123#page-13>) with an optional single
/// leading `*.` label, stored lowercase (DNS names are case-insensitive).
///
/// The host-name rules are those of `sandbox_core::process::hosts_only::
/// validate_hostname` (labels of 1–63 letters, digits or inner hyphens; at most
/// 253 characters), restated here because this crate does not depend on
/// sandbox-core. The unit tests replay sandbox-core's own accept/reject table
/// (`hosts_only.rs`), so a divergence shows up as a failing row here.
#[derive(Clone, Debug, Eq, PartialEq, Hash, PartialOrd, Ord)]
pub struct HostPattern(String);

impl HostPattern {
    /// Parse `api.github.com` or `*.githubusercontent.com`.
    pub fn parse(text: &str) -> Result<Self, SandboxValueError> {
        let err = |why: &str| {
            SandboxValueError::new(
                ValidationRule::HostPattern,
                format!("{text:?} is not a host pattern: {why}"),
            )
        };
        let name = text.strip_prefix("*.").unwrap_or(text);
        if name.is_empty() {
            return Err(err("empty host name"));
        }
        if name.contains('*') {
            return Err(err(
                "only a single leading \"*.\" wildcard label is allowed",
            ));
        }
        if name.len() > MAX_HOST_NAME_LEN {
            return Err(err("longer than 253 characters"));
        }
        if !name.split('.').all(is_rfc1123_label) {
            return Err(err("labels must be 1-63 letters, digits or inner hyphens"));
        }
        Ok(Self(text.to_ascii_lowercase()))
    }

    /// The pattern as written (lowercased).
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether this is a `*.suffix` pattern.
    pub fn is_wildcard(&self) -> bool {
        self.0.starts_with("*.")
    }
}

/// One RFC 1123 label.
fn is_rfc1123_label(label: &str) -> bool {
    !label.is_empty()
        && label.len() <= MAX_HOST_LABEL_LEN
        && !label.starts_with('-')
        && !label.ends_with('-')
        && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

impl fmt::Display for HostPattern {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// An IPv4 or IPv6 network in CIDR notation (RFC 4632,
/// <https://www.rfc-editor.org/rfc/rfc4632>; RFC 4291 §2.3 for IPv6). Host bits
/// must be zero, so each network has exactly one spelling.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, PartialOrd, Ord)]
pub struct Cidr {
    address: IpAddr,
    prefix_len: u8,
}

impl Cidr {
    /// Parse `10.0.0.0/8` or `2001:db8::/32`.
    pub fn parse(text: &str) -> Result<Self, SandboxValueError> {
        let err = |why: String| {
            SandboxValueError::new(
                ValidationRule::Cidr,
                format!("{text:?} is not a CIDR: {why}"),
            )
        };
        let (address, prefix) = text
            .split_once('/')
            .ok_or_else(|| err("expected <address>/<prefix-length>".into()))?;
        let address: IpAddr =
            address.parse().map_err(|_| err(format!("{address:?} is not an IP address")))?;
        let max = if address.is_ipv4() { 32 } else { 128 };
        let prefix_len: u8 = match prefix.parse::<u8>() {
            Ok(len) if len <= max && !prefix.starts_with('+') => len,
            _ => return Err(err(format!("prefix length must be 0-{max}"))),
        };
        let bits: u128 = match address {
            IpAddr::V4(v4) => u128::from(u32::from(v4)),
            IpAddr::V6(v6) => u128::from(v6),
        };
        let host_bits = u32::from(max - prefix_len);
        // `checked_shl` is `None` for a 128-bit shift (`::/0`), whose host
        // part is the whole address.
        let host_mask = 1u128.checked_shl(host_bits).map_or(u128::MAX, |bit| bit - 1);
        if bits & host_mask != 0 {
            return Err(err(format!(
                "host bits are set below the /{prefix_len} prefix"
            )));
        }
        Ok(Self {
            address,
            prefix_len,
        })
    }

    /// The network address.
    pub const fn address(self) -> IpAddr {
        self.address
    }

    /// The prefix length.
    pub const fn prefix_len(self) -> u8 {
        self.prefix_len
    }
}

impl fmt::Display for Cidr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.address, self.prefix_len)
    }
}

/// The destinations an `allowlist` network policy admits: host patterns and
/// CIDRs, each sorted and de-duplicated so equal allowlists are equal values.
#[derive(Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct EgressAllowlist {
    hosts: Vec<HostPattern>,
    cidrs: Vec<Cidr>,
}

impl EgressAllowlist {
    /// An allowlist from already-parsed parts.
    pub fn new(mut hosts: Vec<HostPattern>, mut cidrs: Vec<Cidr>) -> Self {
        hosts.sort();
        hosts.dedup();
        cidrs.sort();
        cidrs.dedup();
        Self { hosts, cidrs }
    }

    /// Parse configuration entries (`egress-allowlist`): an entry containing
    /// `/` is a CIDR, any other entry a host pattern. Every bad entry is
    /// reported, with its index.
    pub fn parse_entries<S: AsRef<str>>(
        entries: &[S],
    ) -> Result<Self, Vec<(usize, SandboxValueError)>> {
        let mut hosts = Vec::new();
        let mut cidrs = Vec::new();
        let mut errors = Vec::new();
        for (index, entry) in entries.iter().enumerate() {
            let entry = entry.as_ref();
            if entry.contains('/') {
                match Cidr::parse(entry) {
                    Ok(cidr) => cidrs.push(cidr),
                    Err(e) => errors.push((index, e)),
                }
            } else {
                match HostPattern::parse(entry) {
                    Ok(host) => hosts.push(host),
                    Err(e) => errors.push((index, e)),
                }
            }
        }
        if errors.is_empty() {
            Ok(Self::new(hosts, cidrs))
        } else {
            Err(errors)
        }
    }

    /// The host patterns, sorted.
    pub fn hosts(&self) -> &[HostPattern] {
        &self.hosts
    }

    /// The CIDRs, sorted.
    pub fn cidrs(&self) -> &[Cidr] {
        &self.cidrs
    }

    /// The entries in configuration spelling (hosts, then CIDRs).
    pub fn entries(&self) -> Vec<String> {
        self.hosts
            .iter()
            .map(ToString::to_string)
            .chain(self.cidrs.iter().map(ToString::to_string))
            .collect()
    }
}

/// A host filesystem path as configured (`~/…`, relative or absolute). It is
/// expanded by the backend's lowering, not here; this type guarantees only that
/// it is a single, non-empty path string free of control characters.
#[derive(Clone, Debug, Eq, PartialEq, Hash, PartialOrd, Ord)]
pub struct HostPath(String);

impl HostPath {
    /// Parse one path.
    pub fn parse(text: &str) -> Result<Self, SandboxValueError> {
        if text.is_empty() {
            return Err(SandboxValueError::new(
                ValidationRule::HostPath,
                "empty path",
            ));
        }
        if text.len() > MAX_HOST_PATH_LEN {
            return Err(SandboxValueError::new(
                ValidationRule::HostPath,
                format!("path longer than {MAX_HOST_PATH_LEN} bytes"),
            ));
        }
        if text.chars().any(char::is_control) {
            return Err(SandboxValueError::new(
                ValidationRule::HostPath,
                format!("{text:?} contains a control character"),
            ));
        }
        Ok(Self(text.to_string()))
    }

    /// The path as configured.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether the path is absolute on some supported platform (`/…`, `\\…`, or
    /// a Windows drive path `C:\…` / `C:/…`). A spec is host-independent, so
    /// this does not consult the running platform.
    pub fn is_absolute(&self) -> bool {
        let bytes = self.0.as_bytes();
        bytes.first() == Some(&b'/')
            || self.0.starts_with("\\\\")
            || (bytes.len() >= 3
                && bytes[0].is_ascii_alphabetic()
                && bytes[1] == b':'
                && (bytes[2] == b'\\' || bytes[2] == b'/'))
    }
}

impl fmt::Display for HostPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A container or VM image reference (`ah-build-linux`,
/// `ghcr.io/org/image:tag@sha256:…`).
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct ImageRef(String);

impl ImageRef {
    /// Parse one image reference.
    pub fn parse(text: &str) -> Result<Self, SandboxValueError> {
        if text.is_empty()
            || text.len() > MAX_IMAGE_REF_LEN
            || text.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            return Err(SandboxValueError::new(
                ValidationRule::ImageRef,
                format!(
                    "{text:?} is not an image reference (1-{MAX_IMAGE_REF_LEN} characters, no whitespace)"
                ),
            ));
        }
        Ok(Self(text.to_string()))
    }

    /// The reference as written.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A sandbox profile name: 1–64 of `[A-Za-z0-9_-]`, starting with a letter or
/// digit. No `.`, because a profile is addressed as the dotted configuration key
/// `sandbox-profiles.<name>.<field>`.
#[derive(Clone, Debug, Eq, PartialEq, Hash, PartialOrd, Ord)]
pub struct ProfileName(String);

impl ProfileName {
    /// Parse one profile name.
    pub fn parse(text: &str) -> Result<Self, SandboxValueError> {
        let ok = !text.is_empty()
            && text.len() <= MAX_PROFILE_NAME_LEN
            && text.as_bytes()[0].is_ascii_alphanumeric()
            && text.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
        if ok {
            Ok(Self(text.to_string()))
        } else {
            Err(SandboxValueError::new(
                ValidationRule::ProfileName,
                format!(
                    "{text:?} is not a profile name (1-{MAX_PROFILE_NAME_LEN} letters, digits, '-' or '_', starting with a letter or digit)"
                ),
            ))
        }
    }

    /// The name.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ProfileName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A content digest, `sha256:<64 lowercase hex digits>`.
#[derive(Clone, Debug, Eq, PartialEq, Hash, PartialOrd, Ord)]
pub struct Digest(String);

impl Digest {
    /// Parse one digest.
    pub fn parse(text: &str) -> Result<Self, SandboxValueError> {
        let ok = text.strip_prefix("sha256:").is_some_and(|hex| {
            hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        });
        if ok {
            Ok(Self(text.to_string()))
        } else {
            Err(SandboxValueError::new(
                ValidationRule::Digest,
                format!("{text:?} is not \"sha256:\" followed by 64 lowercase hex digits"),
            ))
        }
    }

    /// The SHA-256 digest of `bytes`.
    pub fn sha256_of(bytes: &[u8]) -> Self {
        Self(canonical_json::sha256_address(bytes))
    }

    /// The digest as written.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The version of a named confinement profile: a semantic version
/// (<https://semver.org>), matched exactly against conformance artifacts.
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct ProfileVersion(String);

impl ProfileVersion {
    /// Parse one version.
    pub fn parse(text: &str) -> Result<Self, SandboxValueError> {
        semver::Version::parse(text).map(|_| Self(text.to_string())).map_err(|e| {
            SandboxValueError::new(
                ValidationRule::ProfileVersion,
                format!("{text:?} is not a semantic version: {e}"),
            )
        })
    }

    /// The version as written.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// One device's I/O limits (cgroup v2 `io.max`,
/// <https://docs.kernel.org/admin-guide/cgroup-v2.html#io-interface-files>).
/// `None` is unlimited (`max`).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct IoThrottle {
    /// Device major number.
    pub major: u32,
    /// Device minor number.
    pub minor: u32,
    /// Read bytes per second.
    pub rbps: Option<u64>,
    /// Write bytes per second.
    pub wbps: Option<u64>,
    /// Read operations per second.
    pub riops: Option<u64>,
    /// Write operations per second.
    pub wiops: Option<u64>,
}

impl IoThrottle {
    /// Parse one `io.max` line: `MAJ:MIN key=value…`, keys `rbps`, `wbps`,
    /// `riops`, `wiops`, values a number or `max`; at least one key.
    pub fn parse_line(text: &str) -> Result<Self, SandboxValueError> {
        let err = |why: &str| {
            SandboxValueError::new(
                ValidationRule::IoThrottle,
                format!("{text:?} is not an io.max line: {why}"),
            )
        };
        let mut tokens = text.split_whitespace();
        let device = tokens.next().ok_or_else(|| err("empty"))?;
        let (major, minor) = device
            .split_once(':')
            .and_then(|(maj, min)| Some((maj.parse::<u32>().ok()?, min.parse::<u32>().ok()?)))
            .ok_or_else(|| err("the device must be MAJ:MIN"))?;
        let mut throttle = Self {
            major,
            minor,
            rbps: None,
            wbps: None,
            riops: None,
            wiops: None,
        };
        let mut seen_any = false;
        for token in tokens {
            let (key, value) = token.split_once('=').ok_or_else(|| err("expected key=value"))?;
            let value = if value == "max" {
                None
            } else {
                match value.parse::<u64>() {
                    Ok(v) if v <= MAX_BYTE_SIZE => Some(v),
                    _ => return Err(err("values must be a number or \"max\"")),
                }
            };
            let slot = match key {
                "rbps" => &mut throttle.rbps,
                "wbps" => &mut throttle.wbps,
                "riops" => &mut throttle.riops,
                "wiops" => &mut throttle.wiops,
                _ => return Err(err("keys are rbps, wbps, riops and wiops")),
            };
            *slot = value;
            seen_any = true;
        }
        if !seen_any {
            return Err(err("no limit given"));
        }
        Ok(throttle)
    }

    /// Parse the configuration spelling of `sandbox.limits.io-max`: one or more
    /// `io.max` lines separated by newlines or `;`. Blank entries are skipped,
    /// and a blank string is no throttle at all.
    pub fn parse_list(text: &str) -> Result<Vec<Self>, SandboxValueError> {
        let mut out = Vec::new();
        for line in text.split(['\n', ';']) {
            let line = line.trim();
            if !line.is_empty() {
                out.push(Self::parse_line(line)?);
            }
        }
        out.sort_by_key(|t| (t.major, t.minor));
        if out.windows(2).any(|w| (w[0].major, w[0].minor) == (w[1].major, w[1].minor)) {
            return Err(SandboxValueError::new(
                ValidationRule::IoThrottle,
                format!("{text:?} lists a device more than once"),
            ));
        }
        Ok(out)
    }
}

// ---------------------------------------------------------------------------
// Enumerations
// ---------------------------------------------------------------------------

/// Declare a closed enumeration with its configuration spellings, an `ALL`
/// list, `as_str` and `parse` from one table, so the spellings cannot drift.
macro_rules! spelled_enum {
    (
        $(#[$meta:meta])*
        pub enum $name:ident { $( $(#[$vmeta:meta])* $variant:ident => $spelling:literal, )+ }
    ) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, PartialOrd, Ord)]
        pub enum $name { $( $(#[$vmeta])* $variant, )+ }

        impl $name {
            /// Every value, in declaration order.
            pub const ALL: &'static [Self] = &[ $( Self::$variant, )+ ];

            /// The configuration spelling.
            pub const fn as_str(self) -> &'static str {
                match self { $( Self::$variant => $spelling, )+ }
            }

            /// Parse a configuration spelling (exact match).
            pub fn parse(text: &str) -> Result<Self, SandboxValueError> {
                match text {
                    $( $spelling => Ok(Self::$variant), )+
                    _ => Err(SandboxValueError::new(
                        ValidationRule::Enumeration,
                        format!(
                            "{text:?} is not one of {}",
                            Self::ALL.iter().map(|v| v.as_str()).collect::<Vec<_>>().join(", ")
                        ),
                    )),
                }
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }
    };
}

spelled_enum! {
    /// The sandbox kind: which backend hosts an execution
    /// (`specs/Sandbox-Profiles.md` § Sandbox kinds). The kind of a
    /// [`SandboxBackend`], without its kind-specific fields.
    pub enum SandboxKind {
        /// Runs on the host; policy-gated.
        Disabled => "disabled",
        /// The platform's native sandbox.
        Local => "local",
        /// An OCI dev container.
        Devcontainer => "devcontainer",
        /// A virtual machine.
        Vm => "vm",
    }
}

spelled_enum! {
    /// The VM orchestrator, as `ah agent start --vm-orchestrator` spells it.
    pub enum VmOrchestrator {
        /// Pick the natural backend for the host.
        Auto => "auto",
        /// Tart (macOS hosts).
        Tart => "tart",
        /// Lima (macOS hosts, Linux guests).
        Lima => "lima",
        /// QEMU/KVM (Linux hosts).
        Qemu => "qemu",
        /// Hyper-V (Windows hosts).
        Hyperv => "hyperv",
        /// VirtualBox.
        Virtualbox => "virtualbox",
    }
}

spelled_enum! {
    /// The VM guest OS, as `ah agent start --vm-guest-os` spells it.
    pub enum GuestOs {
        /// The natural guest for the host.
        Auto => "auto",
        /// A Linux guest.
        Linux => "linux",
        /// A macOS guest.
        Macos => "macos",
    }
}

spelled_enum! {
    /// How file access outside the declared paths is decided
    /// (`sandbox.mode`).
    pub enum FsAccessMode {
        /// The first access to a non-allowed path blocks and is approval-gated
        /// (seccomp user notification on Linux).
        Dynamic => "dynamic",
        /// A read-only view with hidden paths and no interactive gating.
        Static => "static",
    }
}

spelled_enum! {
    /// How much of the host tree is visible besides the workspace
    /// (`Sandbox-Spec.md` § The type).
    pub enum HostView {
        /// The host tree, read-only or approval-gated.
        Full => "full",
        /// The system runtime read view only.
        System => "system",
        /// The workspace, a fresh scratch area, and the program runtime (the
        /// system's binaries and shared libraries) read-only.
        None => "none",
    }
}

spelled_enum! {
    /// Executable memory-mapping policy (`sandbox.mmap-exec-policy`).
    pub enum MmapExecPolicy {
        /// Executable mappings are allowed.
        Allow => "allow",
        /// Denied except for the allowlisted executables.
        DenyWithAllowlist => "deny-with-allowlist",
        /// Denied.
        Deny => "deny",
    }
}

spelled_enum! {
    /// Whether the supervisor-mediated escape hatch is available
    /// (`sandbox.allow-escape`).
    pub enum EscapePolicy {
        /// Escape requests are possible (each authenticated and audited).
        Allowed => "allowed",
        /// Every escape request is denied.
        Denied => "denied",
    }
}

spelled_enum! {
    /// Whether a process of the sandbox may register with the user's daemon
    /// as a session viewer or a dashboard, and so receive the popups, account
    /// switches and intents delivered to them (`agent-harbor-ui`;
    /// `specs/Sandbox-Profiles.md` SBP-AREQ7). `refused` is the default and
    /// the stricter value.
    pub enum AgentHarborUi {
        /// Its processes may register.
        Allowed => "allowed",
        /// Its processes are refused `not-authorized`.
        Refused => "refused",
    }
}

spelled_enum! {
    /// The network policy's mode, without its allowlist.
    pub enum NetworkMode {
        /// Loopback only.
        None => "none",
        /// Only the allowlisted destinations.
        Allowlist => "allowlist",
        /// Only through the egress broker.
        Brokered => "brokered",
        /// Unrestricted egress.
        Host => "host",
    }
}

// ---------------------------------------------------------------------------
// The spec
// ---------------------------------------------------------------------------

/// Which profile produced a spec, and the digest of that profile's normalized
/// revision (`Sandbox-Profile-Catalog.md` § Resolution).
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct SpecOrigin {
    /// The selected profile.
    pub profile: ProfileName,
    /// The digest of its normalized revision.
    pub revision: Digest,
}

/// The backend that hosts the execution, with its backend-specific fields.
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub enum SandboxBackend {
    /// Runs on the host; policy-gated.
    Disabled,
    /// The platform's native sandbox.
    Local,
    /// An OCI dev container.
    Devcontainer {
        /// The image; `None` is the backend default.
        image: Option<ImageRef>,
    },
    /// A virtual machine.
    Vm {
        /// The orchestrator.
        orchestrator: VmOrchestrator,
        /// The guest OS.
        guest_os: GuestOs,
        /// The image; `None` is the backend default.
        image: Option<ImageRef>,
    },
}

impl SandboxBackend {
    /// This backend's kind.
    pub const fn kind(&self) -> SandboxKind {
        match self {
            Self::Disabled => SandboxKind::Disabled,
            Self::Local => SandboxKind::Local,
            Self::Devcontainer { .. } => SandboxKind::Devcontainer,
            Self::Vm { .. } => SandboxKind::Vm,
        }
    }
}

/// The state of one cell of the Sandbox Spec's backend admission matrix
/// (`specs/Sandboxing/Sandbox-Spec.md` § "Backend admission").
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum MatrixCell {
    /// Enforcement observed from inside the sandbox by an end-to-end test.
    Measured,
    /// "☐ measure": not yet observed; the backend refuses a spec that relies
    /// on the field.
    Unmeasured,
}

/// The `filesystem` path-class row (`rw_paths`, `overlay_paths`,
/// `hidden_paths`) of the backend admission matrix for `kind` hosted on
/// `host_os` (`std::env::consts::OS` spelling).
///
/// Measured: the `local` backend on Linux, macOS and Windows
/// (`crates/ah-cli/tests/sandbox_path_classes.rs`). Unmeasured, so refused
/// for any non-default value: `devcontainer` and `vm` (no end-to-end test has
/// observed the path classes inside them; `ah_sandbox::spec_admission`
/// refuses them the same way). `disabled` enforces nothing, and a `local`
/// backend on another OS has no measured cell. Changing a cell here must
/// follow the spec's matrix, which it mirrors.
pub fn path_class_cell(kind: SandboxKind, host_os: &str) -> MatrixCell {
    match (kind, host_os) {
        (SandboxKind::Local, "linux" | "macos" | "windows") => MatrixCell::Measured,
        _ => MatrixCell::Unmeasured,
    }
}

/// What of the host filesystem the sandbox sees and may write.
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct FilesystemPolicy {
    /// Dynamic (approval-gated) or static access.
    pub access: FsAccessMode,
    /// How much of the host tree is visible.
    pub host_view: HostView,
    /// Read-write host carve-outs (`rw-paths`).
    pub rw_paths: Vec<HostPath>,
    /// Overlay-backed paths whose writes are session-local (`overlay-paths`).
    pub overlay_paths: Vec<HostPath>,
    /// Hidden paths (config key `blacklist-paths`).
    pub hidden_paths: Vec<HostPath>,
    /// Size of the private `/tmp`; zero disables `/tmp` isolation.
    pub tmpfs_size: ByteSize,
}

/// Where the sandbox may connect.
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub enum NetworkPolicy {
    /// Loopback only.
    None,
    /// Only the listed destinations.
    Allowlist(EgressAllowlist),
    /// Only through the egress broker.
    Brokered,
    /// Unrestricted egress.
    Host,
}

impl NetworkPolicy {
    /// The mode, without the allowlist.
    pub const fn mode(&self) -> NetworkMode {
        match self {
            Self::None => NetworkMode::None,
            Self::Allowlist(_) => NetworkMode::Allowlist,
            Self::Brokered => NetworkMode::Brokered,
            Self::Host => NetworkMode::Host,
        }
    }
}

/// Whether nested isolation is available inside the sandbox.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct NestingPolicy {
    /// Rootless containers (`sandbox.containers`).
    pub containers: bool,
    /// VMs (`sandbox.vm`).
    pub vms: bool,
    /// `/dev/kvm` (`sandbox.allow-kvm`).
    pub kvm: bool,
}

/// Executable-mapping policy and its allowlist.
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct MmapExec {
    /// The policy.
    pub policy: MmapExecPolicy,
    /// Absolute paths of executables exempt under `deny-with-allowlist`.
    pub allowlist: Vec<HostPath>,
}

/// Process-level controls. (Seccomp-based dynamic file access is
/// [`FilesystemPolicy::access`] = `dynamic`, not a separate switch.)
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct ProcessPolicy {
    /// Debugging (`ptrace`) inside the sandbox (`sandbox.debug`).
    pub debug: bool,
    /// Executable memory mappings.
    pub mmap_exec: MmapExec,
}

/// Resource limits (cgroups v2 on Linux, Job Objects on Windows). `None` is
/// unlimited.
///
/// Fields are private: [`ResourceLimits::new`] enforces
/// `memory_high <= memory_max`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct ResourceLimits {
    pids_max: Option<u32>,
    memory_max: Option<ByteSize>,
    memory_high: Option<ByteSize>,
    cpu_max: Option<CpuQuota>,
    io_max: Vec<IoThrottle>,
}

impl ResourceLimits {
    /// Limits, refused when `memory_high > memory_max`. `io_max` is sorted by
    /// device and must name each device once.
    pub fn new(
        pids_max: Option<u32>,
        memory_max: Option<ByteSize>,
        memory_high: Option<ByteSize>,
        cpu_max: Option<CpuQuota>,
        mut io_max: Vec<IoThrottle>,
    ) -> Result<Self, SandboxValueError> {
        if let (Some(high), Some(max)) = (memory_high, memory_max) {
            if high > max {
                return Err(SandboxValueError::new(
                    ValidationRule::MemoryHighNotAboveMax,
                    format!(
                        "memory_high ({} bytes) is above memory_max ({} bytes)",
                        high.bytes(),
                        max.bytes()
                    ),
                ));
            }
        }
        io_max.sort_by_key(|t| (t.major, t.minor));
        if io_max.windows(2).any(|w| (w[0].major, w[0].minor) == (w[1].major, w[1].minor)) {
            return Err(SandboxValueError::new(
                ValidationRule::IoThrottle,
                "io_max lists a device more than once",
            ));
        }
        Ok(Self {
            pids_max,
            memory_max,
            memory_high,
            cpu_max,
            io_max,
        })
    }

    /// Maximum number of processes.
    pub const fn pids_max(&self) -> Option<u32> {
        self.pids_max
    }

    /// Hard memory limit.
    pub const fn memory_max(&self) -> Option<ByteSize> {
        self.memory_max
    }

    /// Memory reclaim threshold.
    pub const fn memory_high(&self) -> Option<ByteSize> {
        self.memory_high
    }

    /// CPU bandwidth limit.
    pub const fn cpu_max(&self) -> Option<CpuQuota> {
        self.cpu_max
    }

    /// Per-device I/O limits, sorted by device.
    pub fn io_max(&self) -> &[IoThrottle] {
        &self.io_max
    }
}

/// A named, versioned, conformance-gated confinement profile
/// (`specs/Sandbox-Profiles.md` § Named, versioned confinement profiles).
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub enum ConfinementProfile {
    /// `third_party_native_minimal_v1` and its revisions.
    ThirdPartyNativeMinimal {
        /// The profile version, matched exactly against conformance artifacts.
        version: ProfileVersion,
    },
}

/// The wire name of [`ConfinementProfile::ThirdPartyNativeMinimal`].
const THIRD_PARTY_NATIVE_MINIMAL: &str = "third_party_native_minimal";

/// The fully resolved, validated description of how one execution is isolated.
/// See the [module documentation](self).
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct SandboxSpec {
    /// The profile that produced it and that profile's revision digest.
    pub origin: SpecOrigin,
    /// The hosting backend.
    pub backend: SandboxBackend,
    /// Filesystem view and write access.
    pub filesystem: FilesystemPolicy,
    /// Network egress.
    pub network: NetworkPolicy,
    /// Nested isolation.
    pub nesting: NestingPolicy,
    /// Process-level controls.
    pub process: ProcessPolicy,
    /// The escape hatch.
    pub escape: EscapePolicy,
    /// Resource limits.
    pub limits: ResourceLimits,
    /// A named confinement profile, when one applies.
    pub confinement: Option<ConfinementProfile>,
    /// Whether its processes may use Agent Harbor's viewer and dashboard
    /// surfaces (SBP-AREQ7). In the JSON form only when `allowed`, so the
    /// digest of every spec that refuses, as all did before, is unchanged.
    pub agent_harbor_ui: AgentHarborUi,
}

impl SandboxSpec {
    /// The JSON form, with `schema_version`. Optional fields that are unset are
    /// omitted, so each spec has exactly one JSON form up to key order.
    pub fn to_json_value(&self) -> Value {
        let paths = |list: &[HostPath]| -> Value {
            Value::Array(list.iter().map(|p| Value::String(p.0.clone())).collect())
        };

        let mut backend = Map::new();
        backend.insert("kind".into(), json!(self.backend.kind().as_str()));
        match &self.backend {
            SandboxBackend::Disabled | SandboxBackend::Local => {}
            SandboxBackend::Devcontainer { image } => {
                if let Some(image) = image {
                    backend.insert("image".into(), json!(image.0));
                }
            }
            SandboxBackend::Vm {
                orchestrator,
                guest_os,
                image,
            } => {
                backend.insert("orchestrator".into(), json!(orchestrator.as_str()));
                backend.insert("guest_os".into(), json!(guest_os.as_str()));
                if let Some(image) = image {
                    backend.insert("image".into(), json!(image.0));
                }
            }
        }

        let mut network = Map::new();
        network.insert("mode".into(), json!(self.network.mode().as_str()));
        if let NetworkPolicy::Allowlist(list) = &self.network {
            network.insert(
                "hosts".into(),
                Value::Array(list.hosts.iter().map(|h| json!(h.0)).collect()),
            );
            network.insert(
                "cidrs".into(),
                Value::Array(list.cidrs.iter().map(|c| json!(c.to_string())).collect()),
            );
        }

        let mut limits = Map::new();
        if let Some(pids) = self.limits.pids_max {
            limits.insert("pids_max".into(), json!(pids));
        }
        if let Some(max) = self.limits.memory_max {
            limits.insert("memory_max".into(), json!(max.bytes()));
        }
        if let Some(high) = self.limits.memory_high {
            limits.insert("memory_high".into(), json!(high.bytes()));
        }
        if let Some(cpu) = self.limits.cpu_max {
            limits.insert(
                "cpu_max".into(),
                json!({ "quota_us": cpu.quota_us, "period_us": cpu.period_us }),
            );
        }
        limits.insert(
            "io_max".into(),
            Value::Array(
                self.limits
                    .io_max
                    .iter()
                    .map(|t| {
                        let mut entry = Map::new();
                        entry.insert("major".into(), json!(t.major));
                        entry.insert("minor".into(), json!(t.minor));
                        for (key, value) in [
                            ("rbps", t.rbps),
                            ("wbps", t.wbps),
                            ("riops", t.riops),
                            ("wiops", t.wiops),
                        ] {
                            if let Some(value) = value {
                                entry.insert(key.into(), json!(value));
                            }
                        }
                        Value::Object(entry)
                    })
                    .collect(),
            ),
        );

        let mut document = Map::new();
        document.insert("schema_version".into(), json!(SANDBOX_SPEC_SCHEMA_VERSION));
        document.insert(
            "origin".into(),
            json!({ "profile": self.origin.profile.0, "revision": self.origin.revision.0 }),
        );
        document.insert("backend".into(), Value::Object(backend));
        document.insert(
            "filesystem".into(),
            json!({
                "access": self.filesystem.access.as_str(),
                "host_view": self.filesystem.host_view.as_str(),
                "rw_paths": paths(&self.filesystem.rw_paths),
                "overlay_paths": paths(&self.filesystem.overlay_paths),
                "hidden_paths": paths(&self.filesystem.hidden_paths),
                "tmpfs_size": self.filesystem.tmpfs_size.bytes(),
            }),
        );
        document.insert("network".into(), Value::Object(network));
        document.insert(
            "nesting".into(),
            json!({
                "containers": self.nesting.containers,
                "vms": self.nesting.vms,
                "kvm": self.nesting.kvm,
            }),
        );
        document.insert(
            "process".into(),
            json!({
                "debug": self.process.debug,
                "mmap_exec": {
                    "policy": self.process.mmap_exec.policy.as_str(),
                    "allowlist": paths(&self.process.mmap_exec.allowlist),
                },
            }),
        );
        document.insert("escape".into(), json!(self.escape.as_str()));
        document.insert("limits".into(), Value::Object(limits));
        if let Some(ConfinementProfile::ThirdPartyNativeMinimal { version }) = &self.confinement {
            document.insert(
                "confinement".into(),
                json!({ "name": THIRD_PARTY_NATIVE_MINIMAL, "version": version.0 }),
            );
        }
        if self.agent_harbor_ui == AgentHarborUi::Allowed {
            document.insert(
                "agent_harbor_ui".into(),
                json!(self.agent_harbor_ui.as_str()),
            );
        }
        Value::Object(document)
    }

    /// The RFC 8785 canonical form of [`Self::to_json_value`].
    pub fn canonical_json(&self) -> String {
        // Every integer in the JSON form is bounded by 2^53 − 1 (sizes, CPU
        // quotas, io limits) or by u32 (pids, device numbers), so the
        // canonical form always exists.
        canonical_json::canonicalize(&self.to_json_value())
            .expect("every integer in a SandboxSpec is within 2^53")
    }

    /// SHA-256 over [`Self::canonical_json`]
    /// (`Sandbox-Spec.md` § Crossing process boundaries).
    pub fn digest(&self) -> Digest {
        Digest::sha256_of(self.canonical_json().as_bytes())
    }

    /// Parse and validate the JSON form, reporting every error.
    pub fn from_json_value(value: &Value) -> Result<Self, SandboxSpecErrors> {
        let mut errors = Vec::new();
        let spec = parse::spec(value, &mut errors);
        match spec {
            Some(spec) if errors.is_empty() => Ok(spec),
            _ => {
                if errors.is_empty() {
                    // `spec` returns None only after recording an error; keep
                    // the invariant that an Err is never empty regardless.
                    errors.push(SandboxFieldError {
                        field: "(document)".into(),
                        rule: ValidationRule::Shape,
                        message: "not a sandbox spec".into(),
                    });
                }
                Err(SandboxSpecErrors { errors })
            }
        }
    }

    /// Parse and validate JSON text.
    pub fn from_json_str(text: &str) -> Result<Self, SandboxSpecErrors> {
        let value: Value = serde_json::from_str(text).map_err(|e| SandboxSpecErrors {
            errors: vec![SandboxFieldError {
                field: "(document)".into(),
                rule: ValidationRule::Shape,
                message: format!("not JSON: {e}"),
            }],
        })?;
        Self::from_json_value(&value)
    }
}

impl Serialize for SandboxSpec {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.to_json_value().serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for SandboxSpec {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        Self::from_json_value(&value).map_err(serde::de::Error::custom)
    }
}

/// The JSON-form parser. Every function records its errors with a dotted field
/// path and returns `None` for a value it could not produce, so one pass
/// reports every problem in the document.
mod parse {
    use super::*;

    type Errors = Vec<SandboxFieldError>;

    fn join(path: &str, key: &str) -> String {
        if path.is_empty() {
            key.to_string()
        } else {
            format!("{path}.{key}")
        }
    }

    fn shape(errors: &mut Errors, field: String, message: impl Into<String>) {
        errors.push(SandboxFieldError {
            field,
            rule: ValidationRule::Shape,
            message: message.into(),
        });
    }

    /// An object whose keys are checked against `allowed`.
    fn object<'v>(
        value: &'v Value,
        path: &str,
        allowed: &[&str],
        errors: &mut Errors,
    ) -> Option<&'v Map<String, Value>> {
        let Some(map) = value.as_object() else {
            shape(errors, display_path(path), "expected an object");
            return None;
        };
        for key in map.keys() {
            if !allowed.contains(&key.as_str()) {
                shape(errors, join(path, key), "unknown key");
            }
        }
        Some(map)
    }

    fn display_path(path: &str) -> String {
        if path.is_empty() {
            "(document)".to_string()
        } else {
            path.to_string()
        }
    }

    fn required<'v>(
        map: &'v Map<String, Value>,
        path: &str,
        key: &str,
        errors: &mut Errors,
    ) -> Option<&'v Value> {
        let value = map.get(key);
        if value.is_none() {
            shape(errors, join(path, key), "missing required key");
        }
        value
    }

    /// An optional key; JSON `null` is the same as absent.
    fn optional<'v>(map: &'v Map<String, Value>, key: &str) -> Option<&'v Value> {
        map.get(key).filter(|v| !v.is_null())
    }

    fn string<'v>(value: &'v Value, field: &str, errors: &mut Errors) -> Option<&'v str> {
        let text = value.as_str();
        if text.is_none() {
            shape(errors, field.to_string(), "expected a string");
        }
        text
    }

    fn boolean(value: &Value, field: &str, errors: &mut Errors) -> Option<bool> {
        let b = value.as_bool();
        if b.is_none() {
            shape(errors, field.to_string(), "expected a boolean");
        }
        b
    }

    fn unsigned(value: &Value, field: &str, errors: &mut Errors) -> Option<u64> {
        let n = value.as_u64();
        if n.is_none() {
            shape(errors, field.to_string(), "expected a non-negative integer");
        }
        n
    }

    fn with<T>(
        result: Result<T, SandboxValueError>,
        field: &str,
        errors: &mut Errors,
    ) -> Option<T> {
        result.map_err(|e| errors.push(e.at(field))).ok()
    }

    fn enumerated<T>(
        map: &Map<String, Value>,
        path: &str,
        key: &str,
        parse: fn(&str) -> Result<T, SandboxValueError>,
        errors: &mut Errors,
    ) -> Option<T> {
        let field = join(path, key);
        let text = string(required(map, path, key, errors)?, &field, errors)?;
        with(parse(text), &field, errors)
    }

    fn path_list(value: &Value, field: &str, errors: &mut Errors) -> Option<Vec<HostPath>> {
        let Some(items) = value.as_array() else {
            shape(errors, field.to_string(), "expected an array of paths");
            return None;
        };
        let mut out = Vec::with_capacity(items.len());
        let mut ok = true;
        for (index, item) in items.iter().enumerate() {
            let item_field = format!("{field}.{index}");
            match string(item, &item_field, errors).map(HostPath::parse) {
                Some(Ok(path)) => out.push(path),
                Some(Err(e)) => {
                    errors.push(e.at(item_field));
                    ok = false;
                }
                None => ok = false,
            }
        }
        ok.then_some(out)
    }

    /// A size, as a byte count or a suffixed size string.
    fn byte_size(value: &Value, field: &str, errors: &mut Errors) -> Option<ByteSize> {
        match value {
            Value::String(text) => with(ByteSize::parse(text), field, errors),
            Value::Number(_) => {
                let bytes = unsigned(value, field, errors)?;
                with(ByteSize::from_bytes(bytes), field, errors)
            }
            _ => {
                shape(
                    errors,
                    field.to_string(),
                    "expected a byte count or a size string",
                );
                None
            }
        }
    }

    pub(super) fn spec(value: &Value, errors: &mut Errors) -> Option<SandboxSpec> {
        let map = object(
            value,
            "",
            &[
                "schema_version",
                "origin",
                "backend",
                "filesystem",
                "network",
                "nesting",
                "process",
                "escape",
                "limits",
                "confinement",
                "agent_harbor_ui",
            ],
            errors,
        )?;
        if let Some(version) = required(map, "", "schema_version", errors) {
            if version.as_u64() != Some(SANDBOX_SPEC_SCHEMA_VERSION) {
                shape(
                    errors,
                    "schema_version".into(),
                    format!(
                        "unsupported schema_version (this build reads {SANDBOX_SPEC_SCHEMA_VERSION})"
                    ),
                );
            }
        }
        let origin = required(map, "", "origin", errors).and_then(|v| origin(v, errors));
        let backend = required(map, "", "backend", errors).and_then(|v| backend(v, errors));
        let filesystem =
            required(map, "", "filesystem", errors).and_then(|v| filesystem(v, errors));
        let network = required(map, "", "network", errors).and_then(|v| network(v, errors));
        let nesting = required(map, "", "nesting", errors).and_then(|v| nesting(v, errors));
        let process = required(map, "", "process", errors).and_then(|v| process(v, errors));
        let escape = enumerated(map, "", "escape", EscapePolicy::parse, errors);
        let limits = required(map, "", "limits", errors).and_then(|v| limits(v, errors));
        let confinement = match optional(map, "confinement") {
            None => Some(None),
            Some(v) => confinement(v, errors).map(Some),
        };
        // SBP-AREQ7: absent means refused, the value of every spec written
        // before the field existed.
        let agent_harbor_ui = match optional(map, "agent_harbor_ui") {
            None => Some(AgentHarborUi::Refused),
            Some(_) => enumerated(map, "", "agent_harbor_ui", AgentHarborUi::parse, errors),
        };
        Some(SandboxSpec {
            origin: origin?,
            backend: backend?,
            filesystem: filesystem?,
            network: network?,
            nesting: nesting?,
            process: process?,
            escape: escape?,
            limits: limits?,
            confinement: confinement?,
            agent_harbor_ui: agent_harbor_ui?,
        })
    }

    fn origin(value: &Value, errors: &mut Errors) -> Option<SpecOrigin> {
        let map = object(value, "origin", &["profile", "revision"], errors)?;
        let profile = enumerated(map, "origin", "profile", ProfileName::parse, errors);
        let revision = enumerated(map, "origin", "revision", Digest::parse, errors);
        Some(SpecOrigin {
            profile: profile?,
            revision: revision?,
        })
    }

    fn backend(value: &Value, errors: &mut Errors) -> Option<SandboxBackend> {
        const P: &str = "backend";
        let map = object(
            value,
            P,
            &["kind", "image", "orchestrator", "guest_os"],
            errors,
        )?;
        let kind = enumerated(map, P, "kind", SandboxKind::parse, errors)?;
        // Backend-specific fields on a backend that does not use them.
        let uses = |key: &str| match kind {
            SandboxKind::Disabled | SandboxKind::Local => false,
            SandboxKind::Devcontainer => key == "image",
            SandboxKind::Vm => true,
        };
        let mut misplaced = false;
        for key in ["image", "orchestrator", "guest_os"] {
            if optional(map, key).is_some() && !uses(key) {
                errors.push(SandboxFieldError {
                    field: join(P, key),
                    rule: ValidationRule::BackendSpecificField,
                    message: format!("{key} is not a field of the {kind} backend"),
                });
                misplaced = true;
            }
        }
        let image = match optional(map, "image").filter(|_| uses("image")) {
            None => Some(None),
            Some(v) => {
                let field = join(P, "image");
                string(v, &field, errors)
                    .and_then(|t| with(ImageRef::parse(t), &field, errors))
                    .map(Some)
            }
        };
        let backend = match kind {
            SandboxKind::Disabled => SandboxBackend::Disabled,
            SandboxKind::Local => SandboxBackend::Local,
            SandboxKind::Devcontainer => SandboxBackend::Devcontainer { image: image? },
            SandboxKind::Vm => {
                let orchestrator =
                    enumerated(map, P, "orchestrator", VmOrchestrator::parse, errors);
                let guest_os = enumerated(map, P, "guest_os", GuestOs::parse, errors);
                SandboxBackend::Vm {
                    orchestrator: orchestrator?,
                    guest_os: guest_os?,
                    image: image?,
                }
            }
        };
        (!misplaced).then_some(backend)
    }

    fn filesystem(value: &Value, errors: &mut Errors) -> Option<FilesystemPolicy> {
        const P: &str = "filesystem";
        let map = object(
            value,
            P,
            &[
                "access",
                "host_view",
                "rw_paths",
                "overlay_paths",
                "hidden_paths",
                "tmpfs_size",
            ],
            errors,
        )?;
        let access = enumerated(map, P, "access", FsAccessMode::parse, errors);
        let host_view = enumerated(map, P, "host_view", HostView::parse, errors);
        let list = |key: &str, errors: &mut Errors| {
            let field = join(P, key);
            required(map, P, key, errors).and_then(|v| path_list(v, &field, errors))
        };
        let rw_paths = list("rw_paths", errors);
        let overlay_paths = list("overlay_paths", errors);
        let hidden_paths = list("hidden_paths", errors);
        let tmpfs_size = required(map, P, "tmpfs_size", errors)
            .and_then(|v| byte_size(v, &join(P, "tmpfs_size"), errors));
        Some(FilesystemPolicy {
            access: access?,
            host_view: host_view?,
            rw_paths: rw_paths?,
            overlay_paths: overlay_paths?,
            hidden_paths: hidden_paths?,
            tmpfs_size: tmpfs_size?,
        })
    }

    fn network(value: &Value, errors: &mut Errors) -> Option<NetworkPolicy> {
        const P: &str = "network";
        let map = object(value, P, &["mode", "hosts", "cidrs"], errors)?;
        let mode = enumerated(map, P, "mode", NetworkMode::parse, errors)?;
        if mode != NetworkMode::Allowlist {
            for key in ["hosts", "cidrs"] {
                if map.contains_key(key) {
                    shape(
                        errors,
                        join(P, key),
                        format!("only an allowlist network has {key}"),
                    );
                }
            }
        }
        Some(match mode {
            NetworkMode::None => NetworkPolicy::None,
            NetworkMode::Brokered => NetworkPolicy::Brokered,
            NetworkMode::Host => NetworkPolicy::Host,
            NetworkMode::Allowlist => {
                let hosts = entries(map, "hosts", HostPattern::parse, errors);
                let cidrs = entries(map, "cidrs", Cidr::parse, errors);
                NetworkPolicy::Allowlist(EgressAllowlist::new(hosts?, cidrs?))
            }
        })
    }

    fn entries<T>(
        map: &Map<String, Value>,
        key: &str,
        parse: fn(&str) -> Result<T, SandboxValueError>,
        errors: &mut Errors,
    ) -> Option<Vec<T>> {
        let field = join("network", key);
        let items = required(map, "network", key, errors)?;
        let Some(items) = items.as_array() else {
            shape(errors, field, "expected an array of strings");
            return None;
        };
        let mut out = Vec::new();
        let mut ok = true;
        for (index, item) in items.iter().enumerate() {
            let item_field = format!("{field}.{index}");
            match string(item, &item_field, errors).map(parse) {
                Some(Ok(v)) => out.push(v),
                Some(Err(e)) => {
                    errors.push(e.at(item_field));
                    ok = false;
                }
                None => ok = false,
            }
        }
        ok.then_some(out)
    }

    fn nesting(value: &Value, errors: &mut Errors) -> Option<NestingPolicy> {
        const P: &str = "nesting";
        let map = object(value, P, &["containers", "vms", "kvm"], errors)?;
        let flag = |key: &str, errors: &mut Errors| {
            required(map, P, key, errors).and_then(|v| boolean(v, &join(P, key), errors))
        };
        let containers = flag("containers", errors);
        let vms = flag("vms", errors);
        let kvm = flag("kvm", errors);
        Some(NestingPolicy {
            containers: containers?,
            vms: vms?,
            kvm: kvm?,
        })
    }

    fn process(value: &Value, errors: &mut Errors) -> Option<ProcessPolicy> {
        const P: &str = "process";
        let map = object(value, P, &["debug", "mmap_exec"], errors)?;
        let debug =
            required(map, P, "debug", errors).and_then(|v| boolean(v, "process.debug", errors));
        let mmap = required(map, P, "mmap_exec", errors).and_then(|v| {
            const M: &str = "process.mmap_exec";
            let m = object(v, M, &["policy", "allowlist"], errors)?;
            let policy = enumerated(m, M, "policy", MmapExecPolicy::parse, errors);
            let allowlist = required(m, M, "allowlist", errors)
                .and_then(|v| path_list(v, "process.mmap_exec.allowlist", errors))
                .and_then(|list| {
                    let mut ok = true;
                    for (index, path) in list.iter().enumerate() {
                        if !path.is_absolute() {
                            errors.push(SandboxFieldError {
                                field: format!("process.mmap_exec.allowlist.{index}"),
                                rule: ValidationRule::HostPath,
                                message: format!("{:?} must be an absolute path", path.as_str()),
                            });
                            ok = false;
                        }
                    }
                    ok.then_some(list)
                });
            Some(MmapExec {
                policy: policy?,
                allowlist: allowlist?,
            })
        });
        Some(ProcessPolicy {
            debug: debug?,
            mmap_exec: mmap?,
        })
    }

    fn limits(value: &Value, errors: &mut Errors) -> Option<ResourceLimits> {
        const P: &str = "limits";
        let map = object(
            value,
            P,
            &["pids_max", "memory_max", "memory_high", "cpu_max", "io_max"],
            errors,
        )?;
        let mut ok = true;
        let pids_max = match optional(map, "pids_max") {
            None => None,
            Some(v) => match unsigned(v, "limits.pids_max", errors).map(u32::try_from) {
                Some(Ok(n)) => Some(n),
                Some(Err(_)) => {
                    shape(errors, "limits.pids_max".into(), "out of range");
                    ok = false;
                    None
                }
                None => {
                    ok = false;
                    None
                }
            },
        };
        let size = |key: &str, errors: &mut Errors, ok: &mut bool| match optional(map, key) {
            None => None,
            Some(v) => {
                let parsed = byte_size(v, &join(P, key), errors);
                *ok &= parsed.is_some();
                parsed
            }
        };
        let memory_max = size("memory_max", errors, &mut ok);
        let memory_high = size("memory_high", errors, &mut ok);
        let cpu_max = match optional(map, "cpu_max") {
            None => None,
            Some(Value::String(text)) => {
                let parsed = with(CpuQuota::parse(text), "limits.cpu_max", errors);
                ok &= parsed.is_some();
                parsed
            }
            Some(v) => {
                const C: &str = "limits.cpu_max";
                let parsed = object(v, C, &["quota_us", "period_us"], errors).and_then(|m| {
                    let quota = required(m, C, "quota_us", errors)
                        .and_then(|v| unsigned(v, "limits.cpu_max.quota_us", errors));
                    let period = required(m, C, "period_us", errors)
                        .and_then(|v| unsigned(v, "limits.cpu_max.period_us", errors));
                    with(CpuQuota::new(quota?, period?), C, errors)
                });
                ok &= parsed.is_some();
                parsed
            }
        };
        let io_max = match optional(map, "io_max") {
            None => Vec::new(),
            Some(Value::String(text)) => {
                with(IoThrottle::parse_list(text), "limits.io_max", errors).unwrap_or_else(|| {
                    ok = false;
                    Vec::new()
                })
            }
            Some(Value::Array(items)) => {
                let mut out = Vec::new();
                for (index, item) in items.iter().enumerate() {
                    match io_throttle(item, &format!("limits.io_max.{index}"), errors) {
                        Some(t) => out.push(t),
                        None => ok = false,
                    }
                }
                out
            }
            Some(_) => {
                shape(
                    errors,
                    "limits.io_max".into(),
                    "expected an array of device limits",
                );
                ok = false;
                Vec::new()
            }
        };
        if !ok {
            return None;
        }
        match ResourceLimits::new(pids_max, memory_max, memory_high, cpu_max, io_max) {
            Ok(limits) => Some(limits),
            Err(e) => {
                let field = if e.rule == ValidationRule::MemoryHighNotAboveMax {
                    "limits.memory_high"
                } else {
                    "limits.io_max"
                };
                errors.push(e.at(field));
                None
            }
        }
    }

    fn io_throttle(value: &Value, path: &str, errors: &mut Errors) -> Option<IoThrottle> {
        let map = object(
            value,
            path,
            &["major", "minor", "rbps", "wbps", "riops", "wiops"],
            errors,
        )?;
        let device = |key: &str, errors: &mut Errors| {
            let field = join(path, key);
            let n = required(map, path, key, errors).and_then(|v| unsigned(v, &field, errors))?;
            u32::try_from(n).map_err(|_| shape(errors, field, "out of range")).ok()
        };
        let major = device("major", errors);
        let minor = device("minor", errors);
        let rate = |key: &str, errors: &mut Errors| -> Option<Option<u64>> {
            match optional(map, key) {
                None => Some(None),
                Some(v) => {
                    let field = join(path, key);
                    let n = unsigned(v, &field, errors)?;
                    if n > MAX_BYTE_SIZE {
                        errors.push(SandboxFieldError {
                            field,
                            rule: ValidationRule::IoThrottle,
                            message: "out of range".into(),
                        });
                        return None;
                    }
                    Some(Some(n))
                }
            }
        };
        let rbps = rate("rbps", errors);
        let wbps = rate("wbps", errors);
        let riops = rate("riops", errors);
        let wiops = rate("wiops", errors);
        // An entry with no limit key is accepted: in the JSON form an absent key
        // is `max`, so `IoThrottle::parse_line("8:0 rbps=max")` (a valid io.max
        // line) serializes to exactly this, and must read back.
        Some(IoThrottle {
            major: major?,
            minor: minor?,
            rbps: rbps?,
            wbps: wbps?,
            riops: riops?,
            wiops: wiops?,
        })
    }

    fn confinement(value: &Value, errors: &mut Errors) -> Option<ConfinementProfile> {
        const P: &str = "confinement";
        let map = object(value, P, &["name", "version"], errors)?;
        let name =
            required(map, P, "name", errors).and_then(|v| string(v, "confinement.name", errors));
        let version = enumerated(map, P, "version", ProfileVersion::parse, errors);
        match name? {
            THIRD_PARTY_NATIVE_MINIMAL => {
                Some(ConfinementProfile::ThirdPartyNativeMinimal { version: version? })
            }
            other => {
                errors.push(SandboxFieldError {
                    field: "confinement.name".into(),
                    rule: ValidationRule::Enumeration,
                    message: format!("{other:?} is not a known confinement profile"),
                });
                None
            }
        }
    }
}

#[cfg(test)]
mod tests;
