// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Pure EX18 capability comparison and grant resolution.
//!
//! These values describe authority; they do not authenticate an approver, verify
//! a signature, confine a process, or authorize repository configuration. Trusted
//! adapters must supply the four inputs and enforce the result on every use.
//! See [Extras](https://github.com/agent-harbor/agent-harbor/blob/dev/specs/Public/Extras.md#capability-bearing-parts-and-grants).

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

/// The closed part registry. A type change is an identity change, not a rename.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PartType {
    /// A named vault credential.
    Credential,
    /// An MCP server.
    McpServer,
    /// A third-party agent's native plugin.
    AgentNative,
    /// A UI/service plugin.
    UiPlugin,
    /// A response-processing proxy plugin.
    ActiveProxy,
    /// Skills and other non-plugin package payload.
    Payload,
}

impl PartType {
    /// Whether a per-plugin update-policy override applies to this part.
    pub fn is_plugin(self) -> bool {
        matches!(self, Self::AgentNative | Self::UiPlugin | Self::ActiveProxy)
    }
}

/// Stable grant identity, including both publisher account and signing key.
///
/// The key is a 32-byte Ed25519 public key in hexadecimal, not a display name.
/// Validation establishes syntax only; a trusted verifier must establish origin.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "SubjectDocument")]
pub struct CapabilitySubject {
    extra: String,
    part_type: PartType,
    part_id: String,
    publisher: String,
    publisher_key: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SubjectDocument {
    extra: String,
    part_type: PartType,
    part_id: String,
    publisher: String,
    publisher_key: String,
}

impl TryFrom<SubjectDocument> for CapabilitySubject {
    type Error = CapabilityError;

    fn try_from(value: SubjectDocument) -> Result<Self, Self::Error> {
        Self::new(
            value.extra,
            value.part_type,
            value.part_id,
            value.publisher,
            value.publisher_key,
        )
    }
}

impl CapabilitySubject {
    /// Validate a subject. Identifiers are exact, case-sensitive ASCII tokens.
    pub fn new(
        extra: impl Into<String>,
        part_type: PartType,
        part_id: impl Into<String>,
        publisher: impl Into<String>,
        publisher_key: impl Into<String>,
    ) -> Result<Self, CapabilityError> {
        let subject = Self {
            extra: extra.into(),
            part_type,
            part_id: part_id.into(),
            publisher: publisher.into(),
            publisher_key: canonical_digest(&publisher_key.into())?,
        };
        for id in [&subject.extra, &subject.part_id, &subject.publisher] {
            validate_identifier(id)?;
        }
        Ok(subject)
    }

    /// Extra name, without version (version selection is a separate decision).
    pub fn extra(&self) -> &str {
        &self.extra
    }
    /// Closed runtime/part discriminator.
    pub fn part_type(&self) -> PartType {
        self.part_type
    }
    /// Exact part identifier within this type.
    pub fn part_id(&self) -> &str {
        &self.part_id
    }
    /// Exact publisher account identity.
    pub fn publisher(&self) -> &str {
        &self.publisher
    }
    /// Canonical publisher public key.
    pub fn publisher_key(&self) -> &str {
        &self.publisher_key
    }
}

/// Registry version 1 capability names. Read and write are unrelated authorities.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum CapabilityName {
    /// Read project-relative subtrees.
    #[serde(rename = "project.files.read")]
    ProjectRead,
    /// Write project-relative subtrees.
    #[serde(rename = "project.files.write")]
    ProjectWrite,
    /// Connect to explicit DNS host/port pairs.
    #[serde(rename = "network.connect")]
    NetworkConnect,
    /// Use named secrets through a broker.
    #[serde(rename = "secret.use")]
    SecretUse,
    /// Execute a verified executable identified by digest.
    #[serde(rename = "process.execute")]
    ProcessExecute,
    /// Read named UI data views.
    #[serde(rename = "ui.view.read")]
    UiViewRead,
    /// Inspect an exact tool argument field.
    #[serde(rename = "response.read.tool_arguments")]
    ToolArgumentsRead,
    /// Rewrite an exact tool argument field.
    #[serde(rename = "response.write.tool_arguments")]
    ToolArgumentsWrite,
    /// Inspect provider text.
    #[serde(rename = "response.read.text")]
    ResponseTextRead,
    /// Rewrite provider text.
    #[serde(rename = "response.write.text")]
    ResponseTextWrite,
}

/// One structured scope atom, never a glob, shell command, or arbitrary JSON.
///
/// Project paths use portable, case-sensitive `/` components. Absolute paths,
/// dot components, backslashes, device names, and platform-ambiguous characters
/// are rejected instead of being rewritten into a potentially broader grant.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum CapabilityScope {
    /// A project-root-relative subtree, including all descendants.
    ProjectSubtree {
        /// Non-empty portable path; the project root itself is not expressible.
        path: String,
    },
    /// An exact ASCII DNS host and TCP port (no wildcards/IP/URL syntax).
    NetworkEndpoint {
        /// Case-insensitive DNS name, canonicalized to lowercase.
        host: String,
        /// Explicit non-zero TCP port.
        port: u16,
    },
    /// An exact registry identifier, for a secret or UI view.
    Named {
        /// Case-sensitive identifier.
        id: String,
    },
    /// An exact content digest, not a path resolved through PATH.
    ExecutableDigest {
        /// 32-byte hexadecimal digest, canonicalized to lowercase.
        digest: String,
    },
    /// An exact field. Parent pointers do not imply descendant field authority.
    ToolField {
        /// Exact tool name.
        tool: String,
        /// Non-root RFC 6901 pointer, with valid `~0`/`~1` escapes only.
        pointer: String,
    },
    /// Provider text as a whole; does not include credentials or tool arguments.
    // Keep this a struct variant: Serde's internally tagged unit variants ignore
    // additional map keys, even with enum-level deny_unknown_fields.
    ResponseText {},
}

/// A version-1 manifest request. Display reasons do not affect authorization.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CapabilityRequest {
    /// Exact registered capability.
    pub name: CapabilityName,
    /// Structured scope compatible with that capability.
    pub scope: CapabilityScope,
    /// A part cannot run unless the entire required scope is effective.
    pub required: bool,
    /// Human-facing explanation only, excluded from semantic equality.
    pub reason: String,
}

/// Validated atomic authority. Fields are private to prevent unchecked grants.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct CapabilityAccess {
    name: CapabilityName,
    scope: CapabilityScope,
}

impl CapabilityAccess {
    /// Validate and canonicalize a registered name/scope pair.
    pub fn new(name: CapabilityName, scope: CapabilityScope) -> Result<Self, CapabilityError> {
        Ok(Self {
            name,
            scope: normalize_scope(name, scope)?,
        })
    }
    /// Capability whose authority this atom represents.
    pub fn name(&self) -> CapabilityName {
        self.name
    }
    /// Canonical structured scope.
    pub fn scope(&self) -> &CapabilityScope {
        &self.scope
    }

    fn covers(&self, other: &Self) -> bool {
        self.name == other.name
            && match (&self.scope, &other.scope) {
                (
                    CapabilityScope::ProjectSubtree { path: parent },
                    CapabilityScope::ProjectSubtree { path: child },
                ) => {
                    child == parent
                        || child.strip_prefix(parent).is_some_and(|tail| tail.starts_with('/'))
                }
                _ => self.scope == other.scope,
            }
    }
}

/// Normalized manifest envelope. Equality ignores order, duplication, and reason.
/// Requiredness remains semantic, including a required child of an optional tree.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "EnvelopeDocument", into = "EnvelopeDocument")]
pub struct CapabilityEnvelope {
    subject: CapabilitySubject,
    requested: BTreeSet<CapabilityAccess>,
    required: BTreeSet<CapabilityAccess>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct EnvelopeDocument {
    schema_version: u32,
    subject: CapabilitySubject,
    requests: Vec<CapabilityRequest>,
}

impl TryFrom<EnvelopeDocument> for CapabilityEnvelope {
    type Error = CapabilityError;
    fn try_from(value: EnvelopeDocument) -> Result<Self, Self::Error> {
        if value.schema_version != 1 {
            return Err(CapabilityError::UnsupportedVersion(value.schema_version));
        }
        Self::new(value.subject, value.requests)
    }
}

impl From<CapabilityEnvelope> for EnvelopeDocument {
    fn from(value: CapabilityEnvelope) -> Self {
        let mut requests: Vec<_> = value
            .requested
            .iter()
            .map(|access| CapabilityRequest {
                name: access.name,
                scope: access.scope.clone(),
                required: value.required.contains(access),
                reason: String::new(),
            })
            .collect();
        // Required children covered by an optional parent must survive a round-trip.
        requests.extend(value.required.difference(&value.requested).map(|access| {
            CapabilityRequest {
                name: access.name,
                scope: access.scope.clone(),
                required: true,
                reason: String::new(),
            }
        }));
        Self {
            schema_version: 1,
            subject: value.subject,
            requests,
        }
    }
}

impl CapabilityEnvelope {
    /// Normalize requests using registry-v1 semantics, rejecting unknown scopes.
    pub fn new(
        subject: CapabilitySubject,
        requests: impl IntoIterator<Item = CapabilityRequest>,
    ) -> Result<Self, CapabilityError> {
        let mut requested = BTreeSet::new();
        let mut required = BTreeSet::new();
        for request in requests {
            let access = CapabilityAccess::new(request.name, request.scope)?;
            if request.required {
                required.insert(access.clone());
            }
            requested.insert(access);
        }
        Ok(Self {
            subject,
            requested: minimize(requested),
            required: minimize(required),
        })
    }
    /// Identity to which every request and grant belongs.
    pub fn subject(&self) -> &CapabilitySubject {
        &self.subject
    }
    /// Canonical set of requested access, without display or requiredness fields.
    pub fn requested(&self) -> &BTreeSet<CapabilityAccess> {
        &self.requested
    }
    /// Canonical set of mandatory access.
    pub fn required(&self) -> &BTreeSet<CapabilityAccess> {
        &self.required
    }
}

/// One trusted ceiling/approval input. Empty means deny all, never unrestricted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CapabilityAuthority {
    subject: CapabilitySubject,
    access: BTreeSet<CapabilityAccess>,
}

impl CapabilityAuthority {
    /// Construct an authority for one exact subject from validated access atoms.
    /// This does not prove the caller is entitled to issue the authority.
    pub fn new(
        subject: CapabilitySubject,
        access: impl IntoIterator<Item = CapabilityAccess>,
    ) -> Self {
        Self {
            subject,
            access: minimize(access.into_iter().collect()),
        }
    }
    /// Identity for this approval/ceiling.
    pub fn subject(&self) -> &CapabilitySubject {
        &self.subject
    }
    /// Canonical authorities supplied by this input.
    pub fn access(&self) -> &BTreeSet<CapabilityAccess> {
        &self.access
    }
}

/// Resolution result; even a blocked part exposes the effective subset for UI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedCapabilities {
    /// Requested ∩ approved ∩ administrator ceiling ∩ runtime-supported access.
    pub effective: CapabilityAuthority,
    /// Required scopes not fully present in the effective envelope.
    pub missing_required: BTreeSet<CapabilityAccess>,
}

impl ResolvedCapabilities {
    /// Whether the part must remain installed but not loaded (`grant-blocked`).
    pub fn grant_blocked(&self) -> bool {
        !self.missing_required.is_empty()
    }
}

/// Resolve all four independently supplied authority terms, failing on identity drift.
/// There is deliberately no `privileged` boolean that can authorize any access.
pub fn resolve_capabilities(
    requested: &CapabilityEnvelope,
    approved: &CapabilityAuthority,
    admin_ceiling: &CapabilityAuthority,
    runtime_supported: &CapabilityAuthority,
) -> Result<ResolvedCapabilities, CapabilityError> {
    let mut effective = requested.requested.clone();
    for authority in [approved, admin_ceiling, runtime_supported] {
        if authority.subject != requested.subject {
            return Err(CapabilityError::SubjectMismatch);
        }
        effective = intersection(&effective, &authority.access);
    }
    let missing_required = requested
        .required
        .iter()
        .filter(|required| !effective.iter().any(|access| access.covers(required)))
        .cloned()
        .collect();
    Ok(ResolvedCapabilities {
        effective: CapabilityAuthority::new(requested.subject.clone(), effective),
        missing_required,
    })
}

/// Fail-closed syntax/identity failures, distinct from an honestly empty grant.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CapabilityError {
    /// A future schema must be handled by a newer trusted registry.
    #[error("unsupported capability schema version {0}")]
    UnsupportedVersion(u32),
    /// The scope is malformed or incompatible with the capability.
    #[error("invalid capability scope: {0}")]
    InvalidScope(String),
    /// Identity components are empty or ambiguous.
    #[error("invalid capability identity")]
    InvalidIdentity,
    /// Cross-part, publisher, or package authority must never be borrowed.
    #[error("capability authority belongs to a different subject")]
    SubjectMismatch,
}

fn minimize(values: BTreeSet<CapabilityAccess>) -> BTreeSet<CapabilityAccess> {
    values
        .iter()
        .filter(|item| !values.iter().any(|other| other != *item && other.covers(item)))
        .cloned()
        .collect()
}

fn intersection(
    left: &BTreeSet<CapabilityAccess>,
    right: &BTreeSet<CapabilityAccess>,
) -> BTreeSet<CapabilityAccess> {
    minimize(
        left.iter()
            .flat_map(|a| {
                right.iter().filter_map(move |b| {
                    if a.covers(b) {
                        Some(b.clone())
                    } else if b.covers(a) {
                        Some(a.clone())
                    } else {
                        None
                    }
                })
            })
            .collect(),
    )
}

fn validate_identifier(value: &str) -> Result<(), CapabilityError> {
    if value.is_empty()
        || value.len() > 128
        || !value.bytes().all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
        || !value.as_bytes()[0].is_ascii_alphanumeric()
    {
        return Err(CapabilityError::InvalidIdentity);
    }
    Ok(())
}

fn canonical_digest(value: &str) -> Result<String, CapabilityError> {
    if value.len() != 64 || !value.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err(CapabilityError::InvalidScope(
            "expected a 32-byte hexadecimal digest".into(),
        ));
    }
    Ok(value.to_ascii_lowercase())
}

fn normalize_scope(
    name: CapabilityName,
    scope: CapabilityScope,
) -> Result<CapabilityScope, CapabilityError> {
    use CapabilityName as N;
    use CapabilityScope as S;
    match (name, scope) {
        (N::ProjectRead | N::ProjectWrite, S::ProjectSubtree { path }) => {
            if path.is_empty() || path.len() > 4096 {
                return Err(CapabilityError::InvalidScope(
                    "empty or oversized project path".into(),
                ));
            }
            for part in path.split('/') {
                let base = part.split('.').next().unwrap_or_default().to_ascii_uppercase();
                let device = matches!(base.as_str(), "CON" | "PRN" | "AUX" | "NUL")
                    || ["COM", "LPT"].iter().any(|prefix| {
                        base.strip_prefix(prefix).is_some_and(|suffix| {
                            matches!(suffix, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9")
                        })
                    });
                if part.is_empty()
                    || part == "."
                    || part == ".."
                    || part.ends_with('.')
                    || device
                    || !part.bytes().all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
                {
                    return Err(CapabilityError::InvalidScope(
                        "project paths require unambiguous portable components".into(),
                    ));
                }
            }
            Ok(S::ProjectSubtree { path })
        }
        (N::NetworkConnect, S::NetworkEndpoint { host, port }) => {
            if port == 0
                || host.len() > 253
                || host.parse::<std::net::IpAddr>().is_ok()
                || host.split('.').any(|label| {
                    label.is_empty()
                        || label.len() > 63
                        || !label.as_bytes()[0].is_ascii_alphanumeric()
                        || !label.as_bytes()[label.len() - 1].is_ascii_alphanumeric()
                        || !label.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
                })
            {
                return Err(CapabilityError::InvalidScope(
                    "expected an exact DNS host and non-zero port".into(),
                ));
            }
            Ok(S::NetworkEndpoint {
                host: host.to_ascii_lowercase(),
                port,
            })
        }
        (N::SecretUse | N::UiViewRead, S::Named { id }) => {
            validate_identifier(&id)?;
            Ok(S::Named { id })
        }
        (N::ProcessExecute, S::ExecutableDigest { digest }) => Ok(S::ExecutableDigest {
            digest: canonical_digest(&digest)?,
        }),
        (N::ToolArgumentsRead | N::ToolArgumentsWrite, S::ToolField { tool, pointer }) => {
            validate_identifier(&tool)?;
            let mut chars = pointer.chars();
            if chars.next() != Some('/') {
                return Err(CapabilityError::InvalidScope(
                    "tool field must be a non-root JSON pointer".into(),
                ));
            }
            while let Some(c) = chars.next() {
                if c.is_control() || (c == '~' && !matches!(chars.next(), Some('0' | '1'))) {
                    return Err(CapabilityError::InvalidScope(
                        "invalid JSON pointer escape or control character".into(),
                    ));
                }
            }
            Ok(S::ToolField { tool, pointer })
        }
        (N::ResponseTextRead | N::ResponseTextWrite, S::ResponseText {}) => Ok(S::ResponseText {}),
        _ => Err(CapabilityError::InvalidScope(
            "scope kind is not registered for this capability".into(),
        )),
    }
}
