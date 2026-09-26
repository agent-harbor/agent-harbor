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

pub use ah_domain_types::extra_capability::{
    CapabilityName, CapabilityRequest, CapabilityScope, PartType,
};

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

/// Validated atomic authority. Fields are private to prevent unchecked grants.
///
/// Deserialization routes through [`CapabilityAccess::new`], so an atom read
/// back from a persisted grant is normalized by exactly the same registry rules
/// that validated it when it was written; a hand-edited configuration file
/// cannot smuggle in an unregistered or non-canonical scope.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "AccessDocument")]
pub struct CapabilityAccess {
    name: CapabilityName,
    scope: CapabilityScope,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AccessDocument {
    name: CapabilityName,
    scope: CapabilityScope,
}

impl TryFrom<AccessDocument> for CapabilityAccess {
    type Error = CapabilityError;

    fn try_from(value: AccessDocument) -> Result<Self, Self::Error> {
        Self::new(value.name, value.scope)
    }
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

    /// Whether this atom's authority already includes `other`'s.
    ///
    /// This is the single ordering used by canonicalization, intersection and
    /// the required-scope check, exposed so narrowing callers (for example a
    /// repository deny list) subtract with exactly the same lattice instead of
    /// re-deriving a second, possibly divergent comparison.
    pub fn covers(&self, other: &Self) -> bool {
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
    resolve_capabilities_with(requested, &[approved, admin_ceiling, runtime_supported])
}

/// Resolve an arbitrary number of independently supplied authority terms.
///
/// Every term is intersected, so adding a term can only ever *remove* access:
/// this is how an untrusted narrowing input (a repository selection/deny list)
/// participates without gaining any way to approve or widen. The four-term
/// [`resolve_capabilities`] is this function with the three trusted terms, so
/// both entry points share one comparison implementation.
pub fn resolve_capabilities_with(
    requested: &CapabilityEnvelope,
    terms: &[&CapabilityAuthority],
) -> Result<ResolvedCapabilities, CapabilityError> {
    narrow_capabilities(
        &requested.subject,
        &requested.requested,
        &requested.required,
        terms,
    )
}

/// Narrow an **already-established** base set by further authority terms.
///
/// [`resolve_capabilities_with`] starts from a publisher's signed request, which
/// is correct at install time because that is the moment the request is being
/// judged. It is the wrong starting point once the part is installed: what a
/// running part may do is bounded by what the owner approved and the install
/// transaction *persisted*, never by what the manifest asked for. The runtime
/// projection therefore starts from the persisted set and narrows it here.
///
/// Both entry points are this one implementation, so the install-time decision
/// and the use-time re-check cannot drift onto two different lattices. `base`
/// and `required` are independent: a required scope that is not in `base` is
/// reported as missing rather than being quietly introduced, which is what lets
/// a persisted `grant-blocked` part stay blocked.
pub fn narrow_capabilities(
    subject: &CapabilitySubject,
    base: &BTreeSet<CapabilityAccess>,
    required: &BTreeSet<CapabilityAccess>,
    terms: &[&CapabilityAuthority],
) -> Result<ResolvedCapabilities, CapabilityError> {
    let mut effective = base.clone();
    for authority in terms {
        if authority.subject != *subject {
            return Err(CapabilityError::SubjectMismatch);
        }
        effective = intersection(&effective, &authority.access);
    }
    let missing_required = required
        .iter()
        .filter(|required| !effective.iter().any(|access| access.covers(required)))
        .cloned()
        .collect();
    Ok(ResolvedCapabilities {
        effective: CapabilityAuthority::new(subject.clone(), effective),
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

pub(crate) fn validate_identifier(value: &str) -> Result<(), CapabilityError> {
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
        (N::SecretUse | N::UiViewRead | N::PlaintextRead, S::Named { id }) => {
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
        (N::PackagedCodeExecute, S::PackagedCode {}) => Ok(S::PackagedCode {}),
        (N::ItemRead, S::ItemKind { item }) => Ok(S::ItemKind { item }),
        (N::ProcessAmbient, S::Ambient { facility }) => Ok(S::Ambient { facility }),
        (N::CatalogRead, S::CatalogDigest { id, digest }) => {
            validate_identifier(&id)?;
            Ok(S::CatalogDigest {
                id,
                digest: canonical_digest(&digest)?,
            })
        }
        (
            N::RuleApply,
            S::Rule {
                id,
                role,
                mut applicability,
                mut read_set,
                mut write_set,
                mut composes_after,
                mut policy,
            },
        ) => {
            validate_identifier(&id)?;
            for filter in [
                &mut applicability.providers,
                &mut applicability.clients,
                &mut applicability.tools,
            ] {
                for id in filter.iter() {
                    validate_identifier(id)?;
                }
                filter.sort();
                filter.dedup();
            }
            for (targets, write) in [(&mut read_set, false), (&mut write_set, true)] {
                for target in targets.iter() {
                    use ah_domain_types::active_proxy::ResponseTarget;
                    match target {
                        ResponseTarget::ToolField { tool, pointer } => {
                            normalize_scope(
                                if write {
                                    N::ToolArgumentsWrite
                                } else {
                                    N::ToolArgumentsRead
                                },
                                S::ToolField {
                                    tool: tool.clone(),
                                    pointer: pointer.clone(),
                                },
                            )?;
                        }
                        ResponseTarget::Text {} => {}
                    }
                }
                targets.sort();
                targets.dedup();
            }
            for predecessor in &composes_after {
                validate_identifier(predecessor)?;
            }
            composes_after.sort();
            composes_after.dedup();
            policy.item_kinds.sort();
            policy.item_kinds.dedup();
            for path in &policy.required_project_evidence {
                normalize_scope(N::ProjectRead, S::ProjectSubtree { path: path.clone() })?;
            }
            policy.required_project_evidence.sort();
            policy.required_project_evidence.dedup();
            for executable in &mut policy.required_executables {
                validate_identifier(&executable.catalog_id)?;
                executable.digest = canonical_digest(&executable.digest)?;
                executable.version_range =
                    executable.canonical_version_range().map_err(CapabilityError::InvalidScope)?;
            }
            policy.required_executables.sort();
            policy.required_executables.dedup();
            normalize_scope(
                N::PluginResources,
                S::ResourceBudget {
                    limits: policy.limits.clone(),
                    concurrency: ah_domain_types::active_proxy::Concurrency {
                        max_in_flight: 1,
                        order_independent: true,
                    },
                },
            )?;
            Ok(S::Rule {
                id,
                role,
                applicability,
                read_set,
                write_set,
                composes_after,
                policy,
            })
        }
        (
            N::PluginResources,
            S::ResourceBudget {
                limits,
                concurrency,
            },
        ) => {
            // Structural maximums only: owner ceilings and runtime confinement
            // remain independent hard checks, not implied by these requests.
            if limits.deadline_ms == 0
                || limits.deadline_ms > 300_000
                || limits.memory_bytes == 0
                || limits.memory_bytes > 16 * 1024 * 1024 * 1024
                || limits.max_message_bytes == 0
                || limits.max_message_bytes > 32 * 1024 * 1024
                || limits.queue_capacity == 0
                || limits.queue_capacity > 4096
                || limits.stderr_bytes == 0
                || limits.stderr_bytes > 32 * 1024 * 1024
                || limits.restart_budget > 100
                || concurrency.max_in_flight == 0
                || concurrency.max_in_flight > 1024
            {
                return Err(CapabilityError::InvalidScope(
                    "unsupported process resource ceiling".into(),
                ));
            }
            Ok(S::ResourceBudget {
                limits,
                concurrency,
            })
        }
        _ => Err(CapabilityError::InvalidScope(
            "scope kind is not registered for this capability".into(),
        )),
    }
}
