// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Pure EX18 capability comparison and grant resolution.
//!
//! These values describe authority; they do not authenticate an approver, verify
//! a signature, confine a process, or authorize repository configuration. Trusted
//! adapters must supply the four inputs and enforce the result on every use.
//! See [Extensions](https://github.com/agent-harbor/agent-harbor/blob/dev/specs/Public/Extensions.md#capability-bearing-parts-and-grants).

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

pub use ah_domain_types::extra_capability::{
    CapabilityName, CapabilityRequest, CapabilityScope, IntentSessionReach, PartType,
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

    /// Extension name, without version (version selection is a separate decision).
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
                // `any` session reaches every session `viewed` does
                // (`specs/Intents.md` § The first intent forms).
                (
                    CapabilityScope::IntentSessions {
                        sessions: IntentSessionReach::Any,
                    },
                    CapabilityScope::IntentSessions { .. },
                ) => true,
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
        // The intent forms (`specs/Intents.md` § Capabilities). A multi-valued
        // manifest scope (`targets`, `commands`) becomes one atom per value, so
        // a widened request is a new atom and the set lattice compares it.
        (N::IntentOpenPage, S::Named { id }) => {
            if !INTENT_PAGE_TARGETS.contains(&id.as_str()) {
                return Err(CapabilityError::InvalidScope(format!(
                    "intent.open-page target {id:?} is not one of {INTENT_PAGE_TARGETS:?}"
                )));
            }
            Ok(S::Named { id })
        }
        (N::IntentInputCommandPrepare, S::Named { id }) => {
            let valid = !id.is_empty()
                && id.len() <= 64
                && id.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
                && id.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-');
            if !valid {
                return Err(CapabilityError::InvalidScope(
                    "an input command id is lowercase letters, digits and '-'".into(),
                ));
            }
            Ok(S::Named { id })
        }
        (N::IntentSessionOpenPopup | N::IntentAccountSwitch, S::IntentSessions { sessions }) => {
            Ok(S::IntentSessions { sessions })
        }
        _ => Err(CapabilityError::InvalidScope(
            "scope kind is not registered for this capability".into(),
        )),
    }
}

/// The targets `intent.open-page` may be scoped to (`specs/Intents.md` §
/// Open a page).
pub const INTENT_PAGE_TARGETS: [&str; 4] = ["task", "account-limits", "shared", "portal"];

// ---------------------------------------------------------------------------
// Connector Tool Gateway: the three-tier tool policy (Department SaaS
// Connectors M3)
// ---------------------------------------------------------------------------
//
// `specs/Department-SaaS-Connectors.md` §"Read-Only Default vs. Write-Gated
// Tool Policies" classifies every tool a Department SaaS connector exposes
// into exactly one of three tiers (`[connector_policy]`, validated by
// `ConnectorPolicy::validate`):
//
// - `read_only_tools`: run immediately;
// - `write_gated_tools`: never run directly, held as an Approval Proposal;
// - `forbidden_tools`: refused regardless of any grant.
//
// What follows is the PURE decision for one tool name
// ([`evaluate_connector_tool`]). It performs no I/O. The production gateway
// applies it in two places: the stdio interceptor (`ah extensions
// connector-gateway`, `crates/ah-cli/src/extras/gateway.rs`) decides on it
// whether a `tools/call` is forwarded to the connector, held or refused, and
// the server's `POST /api/v1/proposals` re-evaluates it before holding a call
// (`crate::proposal::hold_write_gated_call`). The proof that a refused or held
// call never reaches the connector is the interceptor's own test,
// `test_connector_gateway_allows_read_only_and_rejects_forbidden_tools`, which
// drives that proxy against a recording connector.
//
// The decision FAILS CLOSED. A name that no tier lists is refused: the three
// tiers are the consent boundary, so a tool the manifest does not mention has
// no consent rule and must not run (a connector that is updated to expose a
// new write tool is therefore blocked, not silently open, until its policy
// classifies it).

use std::collections::BTreeMap;

use serde_json::Value;

// The names of the connector and tool capabilities a manifest's top-level
// capability derives (`specs/Department-SaaS-Connectors.md` § "Capability
// sets"), which the spec names under this module.
pub use crate::capability_set::{
    connector_segment, connector_set_capability, operation_capability, tool_segment,
};
use crate::connector_capability::{ConnectorCapability, ConnectorTier};
use crate::schema::{
    CapabilityEscalation, ConnectorPolicy, FORBID_ALL_TOOLS, ReadOnlyToolEntry, WriteGatedToolRule,
};

/// Why the gateway refuses a tool outright.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ForbiddenReason {
    /// The tool is named in `forbidden_tools`.
    Listed,
    /// The connector forbids every tool it does not list in `read_only_tools`
    /// (`forbidden_tools = ["*"]`) and this tool is not read-only.
    CatchAll,
    /// No tier lists the tool. Fail closed: an unclassified tool has no
    /// consent rule.
    Unlisted,
}

impl ForbiddenReason {
    /// A stable machine token, for error bodies and audit lines.
    pub fn token(self) -> &'static str {
        match self {
            Self::Listed => "forbidden",
            Self::CatchAll => "forbidden_catch_all",
            Self::Unlisted => "unclassified",
        }
    }

    /// The sentence an agent or operator reads.
    pub fn describe(self, tool: &str) -> String {
        match self {
            Self::Listed => format!(
                "tool '{tool}' is forbidden by the connector policy: it is refused regardless \
                 of any role grant"
            ),
            Self::CatchAll => format!(
                "tool '{tool}' is refused: the connector forbids every tool that is not \
                 read-only"
            ),
            Self::Unlisted => format!(
                "tool '{tool}' is refused: the connector policy does not classify it as \
                 read-only, write-gated or forbidden, and an unclassified tool fails closed"
            ),
        }
    }
}

/// The gateway's decision for one tool name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectorToolDecision<'p> {
    /// The read tier: run in the session's connector server, under this
    /// entry.
    ReadOnly(&'p ReadOnlyToolEntry),
    /// Hold as an Approval Proposal under this rule; never run directly.
    WriteGated(&'p WriteGatedToolRule),
    /// Refuse.
    Forbidden(ForbiddenReason),
}

impl ConnectorToolDecision<'_> {
    /// The operation's tier (`specs/Department-SaaS-Connectors.md` § "The
    /// tier attribute"). A forbidden or unclassified tool has none.
    pub fn tier(&self) -> Option<ConnectorTier> {
        match self {
            Self::ReadOnly(_) => Some(ConnectorTier::ReadOnly),
            Self::WriteGated(_) => Some(ConnectorTier::WriteGated),
            Self::Forbidden(_) => None,
        }
    }

    /// The capability the tool's entry or rule names. For a write-gated
    /// rule with `escalate` conditions this is the rule's own capability;
    /// the one a given call runs under is [`select_capability`]'s. A
    /// forbidden or unclassified tool has none, and so does an entry naming
    /// an unregistered capability (which validation refuses).
    pub fn capability(&self) -> Option<&'static ConnectorCapability> {
        match self {
            Self::ReadOnly(entry) => entry.capability_entry(),
            Self::WriteGated(rule) => rule.capability_entry(),
            Self::Forbidden(_) => None,
        }
    }
}

/// Classify `tool` under `policy`.
///
/// The tool name is compared whole (the manifest rule: "nothing is matched by
/// prefix or glob"), so `stripe.refunds.create ` or `Stripe.refunds.create`
/// match nothing and fail closed. An explicit `forbidden_tools` entry wins
/// over every other tier (validation already makes the tiers disjoint; the
/// order only matters for a policy that was not validated, and then it errs
/// toward refusal), then the read-only and write-gated tiers, then the
/// `"*"` catch-all, and finally the unclassified default.
pub fn evaluate_connector_tool<'p>(
    policy: &'p ConnectorPolicy,
    tool: &str,
) -> ConnectorToolDecision<'p> {
    if policy
        .forbidden_tools
        .iter()
        .any(|forbidden| forbidden != FORBID_ALL_TOOLS && forbidden == tool)
    {
        return ConnectorToolDecision::Forbidden(ForbiddenReason::Listed);
    }
    if let Some(entry) = policy.read_only_entry(tool) {
        return ConnectorToolDecision::ReadOnly(entry);
    }
    if let Some(rule) = policy.write_gated_tools.iter().find(|rule| rule.tool == tool) {
        return ConnectorToolDecision::WriteGated(rule);
    }
    if policy.forbidden_tools.iter().any(|forbidden| forbidden == FORBID_ALL_TOOLS) {
        return ConnectorToolDecision::Forbidden(ForbiddenReason::CatchAll);
    }
    ConnectorToolDecision::Forbidden(ForbiddenReason::Unlisted)
}

/// The capability one write-gated call runs under, and the `escalate`
/// condition that selected it (`None` when the rule's own capability
/// applies). This is the proposal record's `capability_selection`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CapabilitySelection<'r> {
    /// The selected capability's name.
    pub capability: &'r str,
    /// The condition that matched, if any.
    pub matched: Option<&'r CapabilityEscalation>,
}

/// Select the capability of one call of `rule` with `arguments`
/// (`specs/Department-SaaS-Connectors.md` § "The manifest rule",
/// "Argument-conditioned selection").
///
/// The `escalate` entries are evaluated in order and the first that matches
/// selects its capability; if none matches, the rule's applies. An entry
/// matches when the argument at its `field` is a string in the option's list,
/// or an array of strings any of which is in it. Because a condition may only
/// make a call stricter, it also matches whenever the server cannot read the
/// argument or cannot trust the list:
///
/// - the field is missing, `null`, or neither a string nor an array of
///   strings (an empty array included: it names no target the list could
///   clear);
/// - `options` holds no value for `in_option`, or one that is not an array
///   of strings.
///
/// `options` must hold **only** the values the caller resolved from scopes
/// the agent cannot write: the user or organization scope, or the team scope
/// of a hosted deployment. The caller must not pass a workspace or
/// repository value, since the agent could then clear its own call from a
/// stricter capability. An option the caller has no trusted value for is
/// simply absent from the map.
///
/// The function is pure. The server alone calls it (the gateway never
/// evaluates it, so no second evaluation can disagree).
pub fn select_capability<'r>(
    rule: &'r WriteGatedToolRule,
    arguments: &Value,
    options: &BTreeMap<String, Value>,
) -> CapabilitySelection<'r> {
    for condition in &rule.escalate {
        if escalation_matches(condition, arguments, options) {
            return CapabilitySelection {
                capability: &condition.capability,
                matched: Some(condition),
            };
        }
    }
    CapabilitySelection {
        capability: &rule.capability,
        matched: None,
    }
}

/// Whether one `escalate` condition matches. Anything the server cannot read
/// or trust matches, so that it selects the stricter capability.
fn escalation_matches(
    condition: &CapabilityEscalation,
    arguments: &Value,
    options: &BTreeMap<String, Value>,
) -> bool {
    let Some(listed) = options.get(&condition.in_option).and_then(string_array) else {
        return true;
    };
    match argument_at(arguments, &condition.field) {
        Some(Value::String(target)) => listed.contains(&target.as_str()),
        Some(value @ Value::Array(_)) => match string_array(value) {
            Some(targets) if !targets.is_empty() => {
                targets.iter().any(|target| listed.contains(target))
            }
            _ => true,
        },
        _ => true,
    }
}

/// The strings of `value` when it is an array of strings and nothing else.
fn string_array(value: &Value) -> Option<Vec<&str>> {
    value.as_array()?.iter().map(Value::as_str).collect()
}

/// The value at a restricted field path (`$.<key>[.<key>…]`, the grammar of
/// `amount_field`) in `arguments`, or `None` when the path is malformed or a
/// key is missing or crosses a value that is not an object.
fn argument_at<'a>(arguments: &'a Value, path: &str) -> Option<&'a Value> {
    if !crate::schema::is_amount_field_path(path) {
        return None;
    }
    path.strip_prefix("$.")?
        .split('.')
        .try_fold(arguments, |value, key| value.as_object()?.get(key))
}

#[cfg(test)]
mod connector_gateway_tests {
    //! Tests for the Connector Tool Gateway's pure policy decision. That a
    //! refused or held call never reaches the connector is the interceptor's
    //! claim, tested where the interceptor lives
    //! (`crates/ah-cli/src/extras/gateway.rs`). No test double is used here.

    use super::*;
    use crate::test_support::{
        CMS_PUBLISHER_TOML, MERCURY_TREASURY_TOML, STRIPE_FINANCE_TOML, connector_policy,
    };

    /// Each tier decides as the manifest says, a write-gated tool carries its
    /// rule, and anything a tier does not list by its exact name is refused.
    #[test]
    fn each_tool_name_is_decided_by_its_tier_and_unlisted_names_fail_closed() {
        let stripe = connector_policy(STRIPE_FINANCE_TOML);
        for tool in [
            "stripe.balance.get",
            "stripe.invoices.list",
            "stripe.customers.get",
        ] {
            assert_eq!(
                evaluate_connector_tool(&stripe, tool).tier(),
                Some(ConnectorTier::ReadOnly),
                "{tool}"
            );
        }
        for tool in [
            "stripe.payouts.create",
            "stripe.transfers.create",
            "stripe.accounts.delete",
        ] {
            assert_eq!(
                evaluate_connector_tool(&stripe, tool),
                ConnectorToolDecision::Forbidden(ForbiddenReason::Listed),
                "{tool}"
            );
        }
        for tool in [
            "stripe.customers.delete",
            "stripe.balance.get.extra",
            "stripe.balance",
            "Stripe.balance.get",
            "stripe.balance.get ",
            "stripe.*",
            "*",
            "",
        ] {
            assert_eq!(
                evaluate_connector_tool(&stripe, tool),
                ConnectorToolDecision::Forbidden(ForbiddenReason::Unlisted),
                "{tool:?}"
            );
        }
        match evaluate_connector_tool(&stripe, "stripe.refunds.create") {
            ConnectorToolDecision::WriteGated(rule) => {
                assert_eq!(rule.approval_category(), Some("spend.approve"));
                assert_eq!(rule.capability, "payments.refund");
                assert_eq!(rule.amount_field.as_deref(), Some("$.amount_usd"));
            }
            other => panic!("stripe.refunds.create is write-gated, got {other:?}"),
        }
        let mercury = connector_policy(MERCURY_TREASURY_TOML);
        assert_eq!(
            evaluate_connector_tool(&mercury, "mercury.wires.create"),
            ConnectorToolDecision::Forbidden(ForbiddenReason::CatchAll)
        );
        assert_eq!(
            evaluate_connector_tool(&mercury, "mercury.accounts.list").tier(),
            Some(ConnectorTier::ReadOnly),
        );
        let cms = connector_policy(CMS_PUBLISHER_TOML);
        match evaluate_connector_tool(&cms, "cms.publish_post") {
            ConnectorToolDecision::WriteGated(rule) => {
                assert_eq!(rule.approval_category(), Some("publication.approve"));
                assert_eq!(rule.capability, "cms.publish.public");
                assert_eq!(rule.amount_field, None);
            }
            other => panic!("cms.publish_post is write-gated, got {other:?}"),
        }
        assert_eq!(
            evaluate_connector_tool(&cms, "cms.site.delete"),
            ConnectorToolDecision::Forbidden(ForbiddenReason::Listed)
        );
    }

    /// The decision is the same for an unvalidated policy that lists a tool in
    /// two tiers: it errs toward refusal (forbidden wins), and a `"*"` entry
    /// never makes the literal tool name `*` forbidden-listed.
    #[test]
    fn an_overlapping_policy_errs_toward_refusal() {
        let mut policy = connector_policy(STRIPE_FINANCE_TOML);
        policy.forbidden_tools.push("stripe.balance.get".to_string());
        assert_eq!(
            evaluate_connector_tool(&policy, "stripe.balance.get"),
            ConnectorToolDecision::Forbidden(ForbiddenReason::Listed)
        );
        policy.forbidden_tools.push(FORBID_ALL_TOOLS.to_string());
        assert_eq!(
            evaluate_connector_tool(&policy, "stripe.invoices.list").tier(),
            Some(ConnectorTier::ReadOnly),
            "the catch-all does not forbid a listed read-only tool"
        );
        assert_eq!(
            evaluate_connector_tool(&policy, "stripe.customers.delete"),
            ConnectorToolDecision::Forbidden(ForbiddenReason::CatchAll)
        );
    }

    /// A read-only and a write-gated decision each carry the tool's
    /// capability and tier; a refused tool has neither.
    #[test]
    fn a_decision_yields_the_capability_and_tier_of_its_operation() {
        let stripe = connector_policy(STRIPE_FINANCE_TOML);
        let read = evaluate_connector_tool(&stripe, "stripe.balance.get");
        assert!(
            matches!(read, ConnectorToolDecision::ReadOnly(entry) if entry.tool == "stripe.balance.get")
        );
        assert_eq!(read.tier(), Some(ConnectorTier::ReadOnly));
        assert_eq!(read.capability().map(|c| c.name), Some("payments.read"));
        let write = evaluate_connector_tool(&stripe, "stripe.refunds.create");
        assert_eq!(write.tier(), Some(ConnectorTier::WriteGated));
        assert_eq!(write.capability().map(|c| c.name), Some("payments.refund"));
        for refused in ["stripe.payouts.create", "stripe.unknown.tool"] {
            let decision = evaluate_connector_tool(&stripe, refused);
            assert_eq!(decision.tier(), None, "{refused}");
            assert_eq!(decision.capability(), None, "{refused}");
        }
        let mercury = connector_policy(MERCURY_TREASURY_TOML);
        let catch_all = evaluate_connector_tool(&mercury, "mercury.wires.create");
        assert_eq!((catch_all.tier(), catch_all.capability()), (None, None));
    }
}

#[cfg(test)]
mod select_capability_tests {
    //! Table tests for the pure capability selection of decision O. The rule
    //! is parsed from a manifest so the tests exercise the real schema
    //! types; no test double is used.

    use std::collections::BTreeMap;

    use serde_json::{Value, json};

    use super::select_capability;
    use crate::schema::WriteGatedToolRule;

    const SUGGEST: &str = r#"
name = "docs-test"
version = "1.0.0"
description = "d"
categories = ["saas-connector"]

[[options]]
key = "legal_folder_ids"
type = "json"
schema = { type = "array", items = { type = "string" } }

[[options]]
key = "contract_folder_ids"
type = "json"
schema = { type = "array", items = { type = "string" } }

[connector_policy]
department = "legal"
allowed_egress_hosts = ["docs.googleapis.com"]
write_gated_tools = [
  { tool = "gdocs.suggestions.create", capability = "docs.suggest", artifact_dir = "departments/legal/outbox/suggestions", escalate = [
    { field = "$.folder_id", in_option = "legal_folder_ids", capability = "docs.suggest.legal" },
    { field = "$.target.folder_ids", in_option = "contract_folder_ids", capability = "docs.suggest.legal" },
  ] },
  { tool = "gdocs.comments.reply", capability = "docs.suggest", artifact_dir = "departments/legal/outbox/suggestions" },
]
"#;

    fn rules() -> Vec<WriteGatedToolRule> {
        crate::test_support::connector_policy(SUGGEST).write_gated_tools
    }

    fn trusted(entries: &[(&str, Value)]) -> BTreeMap<String, Value> {
        entries.iter().map(|(k, v)| (k.to_string(), v.clone())).collect()
    }

    /// `(arguments, options, expected capability, expected matched field)`.
    #[test]
    fn selection_table() {
        let rules = rules();
        let rule = &rules[0];
        let both = trusted(&[
            ("legal_folder_ids", json!(["legal-1", "legal-2"])),
            ("contract_folder_ids", json!(["contracts-1"])),
        ]);
        type Case<'a> = (
            &'a str,
            Value,
            BTreeMap<String, Value>,
            &'a str,
            Option<&'a str>,
        );
        let cases: Vec<Case<'_>> = vec![
            // A target outside every list keeps the rule's capability.
            (
                "folder outside both lists",
                json!({"folder_id": "marketing", "target": {"folder_ids": ["shared"]}}),
                both.clone(),
                "docs.suggest",
                None,
            ),
            // A string in the list matches.
            (
                "folder in the legal list",
                json!({"folder_id": "legal-2", "target": {"folder_ids": ["shared"]}}),
                both.clone(),
                "docs.suggest.legal",
                Some("$.folder_id"),
            ),
            // An array any of whose strings is in the list matches.
            (
                "array with one listed folder",
                json!({"folder_id": "marketing", "target": {"folder_ids": ["shared", "contracts-1"]}}),
                both.clone(),
                "docs.suggest.legal",
                Some("$.target.folder_ids"),
            ),
            // The first matching entry wins.
            (
                "both entries match",
                json!({"folder_id": "legal-1", "target": {"folder_ids": ["contracts-1"]}}),
                both.clone(),
                "docs.suggest.legal",
                Some("$.folder_id"),
            ),
            // An unreadable argument selects the stricter capability.
            (
                "field missing",
                json!({"target": {"folder_ids": ["shared"]}}),
                both.clone(),
                "docs.suggest.legal",
                Some("$.folder_id"),
            ),
            (
                "field null",
                json!({"folder_id": null, "target": {"folder_ids": ["shared"]}}),
                both.clone(),
                "docs.suggest.legal",
                Some("$.folder_id"),
            ),
            (
                "field a number",
                json!({"folder_id": 7, "target": {"folder_ids": ["shared"]}}),
                both.clone(),
                "docs.suggest.legal",
                Some("$.folder_id"),
            ),
            (
                "field an object",
                json!({"folder_id": {"id": "marketing"}, "target": {"folder_ids": ["shared"]}}),
                both.clone(),
                "docs.suggest.legal",
                Some("$.folder_id"),
            ),
            (
                "array with a non-string",
                json!({"folder_id": "marketing", "target": {"folder_ids": ["shared", 3]}}),
                both.clone(),
                "docs.suggest.legal",
                Some("$.target.folder_ids"),
            ),
            (
                "empty array",
                json!({"folder_id": "marketing", "target": {"folder_ids": []}}),
                both.clone(),
                "docs.suggest.legal",
                Some("$.target.folder_ids"),
            ),
            (
                "intermediate key not an object",
                json!({"folder_id": "marketing", "target": "shared"}),
                both.clone(),
                "docs.suggest.legal",
                Some("$.target.folder_ids"),
            ),
            (
                "arguments not an object",
                json!(["legal-1"]),
                both.clone(),
                "docs.suggest.legal",
                Some("$.folder_id"),
            ),
            // An untrusted (absent) or malformed list selects the stricter
            // capability: decision O's option (c).
            (
                "no trusted legal list",
                json!({"folder_id": "marketing", "target": {"folder_ids": ["shared"]}}),
                trusted(&[("contract_folder_ids", json!(["contracts-1"]))]),
                "docs.suggest.legal",
                Some("$.folder_id"),
            ),
            (
                "legal list not an array",
                json!({"folder_id": "marketing", "target": {"folder_ids": ["shared"]}}),
                trusted(&[
                    ("legal_folder_ids", json!("legal-1")),
                    ("contract_folder_ids", json!(["contracts-1"])),
                ]),
                "docs.suggest.legal",
                Some("$.folder_id"),
            ),
            (
                "legal list with a non-string",
                json!({"folder_id": "marketing", "target": {"folder_ids": ["shared"]}}),
                trusted(&[
                    ("legal_folder_ids", json!(["legal-1", 2])),
                    ("contract_folder_ids", json!(["contracts-1"])),
                ]),
                "docs.suggest.legal",
                Some("$.folder_id"),
            ),
            (
                "no trusted options at all",
                json!({"folder_id": "marketing"}),
                BTreeMap::new(),
                "docs.suggest.legal",
                Some("$.folder_id"),
            ),
            // Matching is exact: no case folding, prefix or trimming.
            (
                "near miss",
                json!({"folder_id": "Legal-1", "target": {"folder_ids": ["legal-1 "]}}),
                both.clone(),
                "docs.suggest",
                None,
            ),
        ];
        for (name, arguments, options, capability, field) in cases {
            let selection = select_capability(rule, &arguments, &options);
            assert_eq!(selection.capability, capability, "{name}");
            assert_eq!(
                selection.matched.map(|entry| entry.field.as_str()),
                field,
                "{name}"
            );
            if let Some(entry) = selection.matched {
                assert_eq!(entry.capability, selection.capability, "{name}");
            }
        }
    }

    /// A rule with no `escalate` entry always runs under its own
    /// capability, whatever the arguments.
    #[test]
    fn a_rule_without_conditions_selects_its_own_capability() {
        let rules = rules();
        for arguments in [json!({}), json!(null), json!({"folder_id": "legal-1"})] {
            let selection = select_capability(&rules[1], &arguments, &BTreeMap::new());
            assert_eq!(selection.capability, "docs.suggest");
            assert!(selection.matched.is_none());
        }
    }
}
