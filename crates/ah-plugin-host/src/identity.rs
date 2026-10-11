// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Identities, protocol versions and digests carried by a [`HostPlan`].
//!
//! Every identifier is validated on construction so it can be used verbatim in
//! log fields, health correlation keys and file names without escaping. None
//! of these types carries plugin payload.
//!
//! [`HostPlan`]: crate::HostPlan

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// Maximum length of any identifier accepted by this crate.
pub const MAX_IDENTIFIER_LEN: usize = 128;

/// Why an identifier, version or digest string was rejected.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum IdentityError {
    /// The value was empty.
    #[error("{kind} must not be empty")]
    Empty {
        /// Which identifier kind was rejected.
        kind: &'static str,
    },
    /// The value exceeded [`MAX_IDENTIFIER_LEN`].
    #[error("{kind} exceeds {MAX_IDENTIFIER_LEN} bytes")]
    TooLong {
        /// Which identifier kind was rejected.
        kind: &'static str,
    },
    /// The value contained a character outside the permitted set.
    #[error(
        "{kind} contains a character outside [A-Za-z0-9{extra}] or does not start alphanumerically"
    )]
    InvalidCharacter {
        /// Which identifier kind was rejected.
        kind: &'static str,
        /// The punctuation permitted for this kind, for the message.
        extra: &'static str,
    },
    /// A protocol version was not `major[.minor]`.
    #[error("protocol version must be `major[.minor]` with decimal components")]
    InvalidProtocolVersion,
    /// A protocol range had `min > max`.
    #[error("protocol range minimum exceeds its maximum")]
    InvertedProtocolRange,
    /// A digest was not 64 lowercase hexadecimal characters.
    #[error("digest must be 64 lowercase hexadecimal characters (BLAKE3-256)")]
    InvalidDigest,
}

/// Validate an identifier: non-empty, at most [`MAX_IDENTIFIER_LEN`] bytes,
/// starting with an ASCII alphanumeric, otherwise alphanumerics plus `extra`.
fn validate(kind: &'static str, value: &str, extra: &'static str) -> Result<(), IdentityError> {
    if value.is_empty() {
        return Err(IdentityError::Empty { kind });
    }
    if value.len() > MAX_IDENTIFIER_LEN {
        return Err(IdentityError::TooLong { kind });
    }
    let mut chars = value.chars();
    let first_ok = chars.next().is_some_and(|c| c.is_ascii_alphanumeric());
    if !first_ok || !chars.all(|c| c.is_ascii_alphanumeric() || extra.contains(c)) {
        return Err(IdentityError::InvalidCharacter { kind, extra });
    }
    Ok(())
}

macro_rules! identifier {
    ($(#[$meta:meta])* $name:ident, $kind:literal, $extra:literal) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(try_from = "String", into = "String")]
        pub struct $name(String);

        impl $name {
            /// Validate and wrap an identifier.
            pub fn new(value: impl Into<String>) -> Result<Self, IdentityError> {
                let value = value.into();
                validate($kind, &value, $extra)?;
                Ok(Self(value))
            }

            /// The identifier text.
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl TryFrom<String> for $name {
            type Error = IdentityError;
            fn try_from(value: String) -> Result<Self, Self::Error> {
                Self::new(value)
            }
        }

        impl From<$name> for String {
            fn from(value: $name) -> Self {
                value.0
            }
        }

        impl FromStr for $name {
            type Err = IdentityError;
            fn from_str(value: &str) -> Result<Self, Self::Err> {
                Self::new(value)
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
    };
}

identifier!(
    /// An installed plugin (part) identifier, e.g. `repo-stats` or
    /// `direnv-enforcer`. ASCII alphanumerics plus `-`, `_` and `.`.
    PluginId,
    "plugin id",
    "-_."
);

identifier!(
    /// The isolation scope a child runs in, e.g. `shared`, `tenant:t1` or
    /// `session:7f3a`. One OS process exists per `(plugin, isolation scope)`.
    /// ASCII alphanumerics plus `-`, `_`, `.` and `:`.
    IsolationScope,
    "isolation scope",
    "-_.:"
);

identifier!(
    /// The owner role embedding a host, e.g. `daemon-ui` or `active-proxy`.
    OwnerRole,
    "owner role",
    "-_."
);

identifier!(
    /// A stable owner instance identity (never a PID), e.g. a daemon instance
    /// id or an Active Proxy session id.
    OwnerInstanceId,
    "owner instance",
    "-_.:"
);

identifier!(
    /// A package (Extension) identifier.
    PackageId,
    "package id",
    "-_."
);

identifier!(
    /// A package version string (validated as an identifier; semantic
    /// ordering is the manager's concern, not the host's).
    PackageVersion,
    "package version",
    "-_.+"
);

/// The `(plugin, isolation scope)` pair that names exactly one child slot.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ChildKey {
    /// The plugin this child runs.
    pub plugin: PluginId,
    /// The isolation scope this child serves.
    pub scope: IsolationScope,
}

impl ChildKey {
    /// Construct a key.
    pub fn new(plugin: PluginId, scope: IsolationScope) -> Self {
        Self { plugin, scope }
    }
}

impl fmt::Display for ChildKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}@{}", self.plugin, self.scope)
    }
}

/// The owner that embeds a [`PluginHost`](crate::PluginHost): a role plus a
/// stable instance identity. Two owners with different identities never share
/// a child, stream, queue or circuit.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct OwnerInstance {
    /// The owner role (`daemon-ui`, `active-proxy`, …).
    pub role: OwnerRole,
    /// The stable instance id.
    pub instance: OwnerInstanceId,
}

impl OwnerInstance {
    /// Construct an owner identity.
    pub fn new(role: OwnerRole, instance: OwnerInstanceId) -> Self {
        Self { role, instance }
    }
}

impl fmt::Display for OwnerInstance {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.role, self.instance)
    }
}

/// The verified package a child's executable comes from.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct PackageIdentity {
    /// Package id.
    pub id: PackageId,
    /// Exact installed version.
    pub version: PackageVersion,
}

impl fmt::Display for PackageIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}@{}", self.id, self.version)
    }
}

/// A BLAKE3-256 digest, rendered as 64 lowercase hex characters.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Digest([u8; 32]);

impl Digest {
    /// Digest a byte slice.
    pub fn of_bytes(bytes: &[u8]) -> Self {
        Self(*blake3::hash(bytes).as_bytes())
    }

    /// Wrap raw digest bytes (for example a finished `blake3::Hasher`).
    pub(crate) fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// Digest a file's complete contents, streaming it.
    pub fn of_file(path: &std::path::Path) -> std::io::Result<Self> {
        let mut hasher = blake3::Hasher::new();
        let mut file = std::fs::File::open(path)?;
        std::io::copy(&mut file, &mut hasher)?;
        Ok(Self(*hasher.finalize().as_bytes()))
    }

    /// Parse 64 lowercase hex characters.
    pub fn from_hex(text: &str) -> Result<Self, IdentityError> {
        let bytes = text.as_bytes();
        if bytes.len() != 64 {
            return Err(IdentityError::InvalidDigest);
        }
        let mut out = [0u8; 32];
        for (index, pair) in bytes.chunks_exact(2).enumerate() {
            let nibble = |b: u8| match b {
                b'0'..=b'9' => Some(b - b'0'),
                b'a'..=b'f' => Some(b - b'a' + 10),
                _ => None,
            };
            match (nibble(pair[0]), nibble(pair[1])) {
                (Some(high), Some(low)) => out[index] = (high << 4) | low,
                _ => return Err(IdentityError::InvalidDigest),
            }
        }
        Ok(Self(out))
    }

    /// The raw digest bytes.
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// Lowercase hex rendering.
    pub fn to_hex(&self) -> String {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut out = String::with_capacity(64);
        for byte in self.0 {
            out.push(HEX[usize::from(byte >> 4)] as char);
            out.push(HEX[usize::from(byte & 0x0f)] as char);
        }
        out
    }
}

impl fmt::Debug for Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Digest({})", self.to_hex())
    }
}

impl fmt::Display for Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

impl TryFrom<String> for Digest {
    type Error = IdentityError;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::from_hex(&value)
    }
}

impl From<Digest> for String {
    fn from(value: Digest) -> Self {
        value.to_hex()
    }
}

impl FromStr for Digest {
    type Err = IdentityError;
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::from_hex(value)
    }
}

/// A `major.minor` protocol version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ProtocolVersion {
    /// Major version: different majors are incompatible.
    pub major: u32,
    /// Minor version.
    pub minor: u32,
}

impl ProtocolVersion {
    /// Construct a version.
    pub const fn new(major: u32, minor: u32) -> Self {
        Self { major, minor }
    }

    /// Parse `major[.minor]` (a missing minor is `0`).
    pub fn parse(text: &str) -> Result<Self, IdentityError> {
        let mut parts = text.split('.');
        let number = |part: Option<&str>| -> Result<u32, IdentityError> {
            let part = part.ok_or(IdentityError::InvalidProtocolVersion)?;
            if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
                return Err(IdentityError::InvalidProtocolVersion);
            }
            part.parse().map_err(|_| IdentityError::InvalidProtocolVersion)
        };
        let major = number(parts.next())?;
        let minor = match parts.next() {
            Some(part) => number(Some(part))?,
            None => 0,
        };
        if parts.next().is_some() {
            return Err(IdentityError::InvalidProtocolVersion);
        }
        Ok(Self { major, minor })
    }
}

impl fmt::Display for ProtocolVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.major, self.minor)
    }
}

impl TryFrom<String> for ProtocolVersion {
    type Error = IdentityError;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

impl From<ProtocolVersion> for String {
    fn from(value: ProtocolVersion) -> Self {
        value.to_string()
    }
}

/// An inclusive range of protocol versions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ProtocolRange {
    min: ProtocolVersion,
    max: ProtocolVersion,
}

impl ProtocolRange {
    /// Construct `[min, max]`; rejects `min > max`.
    pub fn new(min: ProtocolVersion, max: ProtocolVersion) -> Result<Self, IdentityError> {
        if min > max {
            return Err(IdentityError::InvertedProtocolRange);
        }
        Ok(Self { min, max })
    }

    /// The single-version range `[version, version]`.
    pub const fn exactly(version: ProtocolVersion) -> Self {
        Self {
            min: version,
            max: version,
        }
    }

    /// Inclusive lower bound.
    pub fn min(&self) -> ProtocolVersion {
        self.min
    }

    /// Inclusive upper bound.
    pub fn max(&self) -> ProtocolVersion {
        self.max
    }

    /// Whether `version` lies within the range.
    pub fn contains(&self, version: ProtocolVersion) -> bool {
        self.min <= version && version <= self.max
    }

    /// The overlap of two ranges, if any.
    pub fn intersect(&self, other: &ProtocolRange) -> Option<ProtocolRange> {
        let min = self.min.max(other.min);
        let max = self.max.min(other.max);
        (min <= max).then_some(ProtocolRange { min, max })
    }
}

impl fmt::Display for ProtocolRange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{}, {}]", self.min, self.max)
    }
}
