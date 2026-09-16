// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Pure, atomic EX18 update-policy decisions; this module never installs files.
//!
//! The management plane must authenticate policy delegation, verify the entire
//! artifact and supply complete part snapshots and fresh hard-block checks.
//! Constructing these types is not proof that those operations happened. No
//! decision here is an installation token: revalidate immediately before commit.
//! See [Extras](https://github.com/agent-harbor/agent-harbor/blob/dev/specs/Public/Extras.md#per-plugin-update-authorization).

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::capability::{CapabilityEnvelope, CapabilityError, CapabilitySubject, PartType};

/// Durable automation delegation, not an install grant or enablement flag.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum UpdatePolicy {
    /// Safe initial default: exact-candidate manual approval is required.
    #[default]
    #[serde(rename = "only-manual-update")]
    OnlyManualUpdate,
    /// Require exact semantic request equality; removal/narrowing is a change.
    #[serde(rename = "auto-update-only-with-the-same-capabilities")]
    AutoUpdateOnlyWithTheSameCapabilities,
    /// Explicit advance consent, limited to the same publisher and hard ceilings.
    #[serde(rename = "auto-update-always")]
    AutoUpdateAlways,
}

/// A part key independent of publisher/version; typed identity prevents aliasing.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct PartKey {
    /// Closed part discriminator.
    pub part_type: PartType,
    /// Exact part ID (validated by each revision's subject).
    pub part_id: String,
}

impl PartKey {
    fn of(subject: &CapabilitySubject) -> Self {
        Self {
            part_type: subject.part_type(),
            part_id: subject.part_id().into(),
        }
    }
}

/// Verified-input part description, including bytes and normalized requests.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PartRevision {
    requests: CapabilityEnvelope,
    content_digest: String,
}

impl PartRevision {
    /// Validate a digest for a complete part, including executable/manifest bytes.
    pub fn new(
        requests: CapabilityEnvelope,
        content_digest: &str,
    ) -> Result<Self, UpdateInputError> {
        Ok(Self {
            requests,
            content_digest: digest(content_digest)?,
        })
    }
    /// Canonical requests for this exact typed part and publisher.
    pub fn requests(&self) -> &CapabilityEnvelope {
        &self.requests
    }
}

/// A complete immutable Extra candidate, not a mix of independently chosen parts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtraRevision {
    identity: CapabilitySubject,
    version: String,
    artifact_digest: String,
    payload_digest: String,
    parts: BTreeMap<PartKey, PartRevision>,
}

impl ExtraRevision {
    /// Build a complete snapshot. `identity` must use `Payload` / `package`.
    ///
    /// `payload_digest` covers all non-part bytes (skills and package metadata
    /// excluding version/signature bookkeeping). The caller must derive the
    /// complete partition from a verified signed artifact; this is not a parser.
    /// Version ordering is supplied separately as a checked release relation.
    pub fn new(
        identity: CapabilitySubject,
        version: impl Into<String>,
        artifact_digest: &str,
        payload_digest: &str,
        parts: impl IntoIterator<Item = PartRevision>,
    ) -> Result<Self, UpdateInputError> {
        if identity.part_type() != PartType::Payload || identity.part_id() != "package" {
            return Err(UpdateInputError::PackageIdentity);
        }
        let version = version.into();
        if version.is_empty() || version.trim() != version || version.chars().any(char::is_control)
        {
            return Err(UpdateInputError::Version);
        }
        let mut indexed = BTreeMap::new();
        for part in parts {
            let subject = part.requests.subject();
            if subject.extra() != identity.extra()
                || subject.publisher() != identity.publisher()
                || subject.publisher_key() != identity.publisher_key()
            {
                return Err(UpdateInputError::Capability(
                    CapabilityError::SubjectMismatch,
                ));
            }
            if indexed.insert(PartKey::of(subject), part).is_some() {
                return Err(UpdateInputError::DuplicatePart);
            }
        }
        Ok(Self {
            identity,
            version,
            artifact_digest: digest(artifact_digest)?,
            payload_digest: digest(payload_digest)?,
            parts: indexed,
        })
    }
}

/// A required fresh trust/compatibility check. Omission is never a pass.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CheckStatus {
    /// The trusted adapter has established this check succeeds.
    Passed,
    /// The adapter found a concrete blocker.
    Blocked,
    /// No reliable check result exists; automatic installation is forbidden.
    #[default]
    Unchecked,
}

/// Hard constraints which no update policy can bypass.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum HardCheck {
    /// Publisher signature and complete artifact content verification.
    SignatureAndContent,
    /// Immutable version identity has not been reused for different bytes.
    ImmutableVersion,
    /// No publisher/artifact/part revocation is active.
    Revocation,
    /// Current installation has the required entitlement.
    Entitlement,
    /// Administrator deny pins and grant/update ceilings permit the candidate.
    AdministratorCeiling,
    /// Supported plugin protocol.
    Protocol,
    /// Supported operating system/architecture.
    Platform,
    /// Every requested delegated facility can actually be confined by the host.
    RuntimeConfinement,
}

impl HardCheck {
    /// Complete required registry; every entry must have a fresh `Passed` value.
    pub const ALL: [Self; 8] = [
        Self::SignatureAndContent,
        Self::ImmutableVersion,
        Self::Revocation,
        Self::Entitlement,
        Self::AdministratorCeiling,
        Self::Protocol,
        Self::Platform,
        Self::RuntimeConfinement,
    ];
}

/// Checked release ordering from the trusted version-selection implementation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ReleaseRelation {
    /// Strictly newer version under the package's established version scheme.
    Upgrade,
    /// Older versions require separately audited rollback approval.
    Downgrade,
    /// Ordering was not established; no automated update may proceed.
    #[default]
    Unknown,
}

/// Effective policies resolved by the shared configuration fragment and pins.
/// A caller must authenticate any `AutoUpdateAlways` delegation before supplying it.
#[derive(Clone, Debug, Default)]
pub struct UpdatePolicies {
    /// Package default and policy for non-plugin payload.
    pub package_default: UpdatePolicy,
    /// Overrides apply only to registered plugin types, never credentials/MCP.
    pub plugins: BTreeMap<PartKey, UpdatePolicy>,
}

/// Explainable reasons why the whole candidate must remain pending.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateBlocker {
    /// This is not an update to the installed Extra name.
    ExtraChanged,
    /// Account or key changed; an existing delegation cannot follow it.
    PublisherChanged,
    /// Different artifact bytes reused the installed version.
    ImmutableVersionChanged,
    /// Candidate is older or release ordering was not checked.
    ReleaseOrdering(ReleaseRelation),
    /// A hard check failed or was omitted.
    HardCheck {
        /// Required check.
        check: HardCheck,
        /// Explicit failure versus unknown check state.
        status: CheckStatus,
    },
    /// Override targets an unknown/non-plugin part, suggesting stale/invalid input.
    InvalidPluginOverride(PartKey),
    /// This changed subject requires exact-candidate manual approval.
    ManualPolicy,
    /// Added/removed part or changed capability envelope requires review.
    CapabilitiesChanged,
}

/// Policy evaluation of one changed subject (`None` denotes package payload).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubjectUpdateDecision {
    /// Changed typed part, or the package's non-part payload.
    pub part: Option<PartKey>,
    /// Applicable resolved delegation.
    pub policy: UpdatePolicy,
    /// Subject-local blockers (global hard blockers are on `UpdateDecision`).
    pub blockers: Vec<UpdateBlocker>,
}

/// One decision for the entire signed artifact; there is no per-file install result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateDecision {
    /// Global trust/identity/compatibility blockers.
    pub blockers: Vec<UpdateBlocker>,
    /// Only changed subjects, deterministically ordered.
    pub subjects: Vec<SubjectUpdateDecision>,
    /// Whether the supplied candidate is byte-identical to the installed version.
    pub already_installed: bool,
}

impl UpdateDecision {
    /// True only when every changed subject and all hard checks permit the update.
    /// Callers must atomically install/revalidate; this method performs no writes.
    pub fn permits_automatic_update(&self) -> bool {
        !self.already_installed
            && self.blockers.is_empty()
            && self.subjects.iter().all(|subject| subject.blockers.is_empty())
    }
}

/// Evaluate a whole candidate with no installation, persistence, or process effects.
///
/// All policies remain subject to publisher continuity and every hard check.
/// `AutoUpdateAlways` permits future grant extension only within those validated
/// checks; the trusted grant writer must still perform that extension atomically.
pub fn evaluate_update(
    installed: &ExtraRevision,
    candidate: &ExtraRevision,
    policies: &UpdatePolicies,
    relation: ReleaseRelation,
    checks: &BTreeMap<HardCheck, CheckStatus>,
) -> UpdateDecision {
    let mut decision = UpdateDecision {
        blockers: Vec::new(),
        subjects: Vec::new(),
        already_installed: installed == candidate,
    };
    if installed.identity.extra() != candidate.identity.extra() {
        decision.blockers.push(UpdateBlocker::ExtraChanged);
    }
    if installed.identity.publisher() != candidate.identity.publisher()
        || installed.identity.publisher_key() != candidate.identity.publisher_key()
    {
        decision.blockers.push(UpdateBlocker::PublisherChanged);
    }
    if installed.version == candidate.version && installed != candidate {
        decision.blockers.push(UpdateBlocker::ImmutableVersionChanged);
    }
    if !decision.already_installed && relation != ReleaseRelation::Upgrade {
        decision.blockers.push(UpdateBlocker::ReleaseOrdering(relation));
    }
    for check in HardCheck::ALL {
        let status = checks.get(&check).copied().unwrap_or_default();
        if status != CheckStatus::Passed {
            decision.blockers.push(UpdateBlocker::HardCheck { check, status });
        }
    }
    let keys: BTreeSet<_> = installed.parts.keys().chain(candidate.parts.keys()).cloned().collect();
    for key in policies.plugins.keys() {
        if !key.part_type.is_plugin() || !keys.contains(key) {
            decision.blockers.push(UpdateBlocker::InvalidPluginOverride(key.clone()));
        }
    }
    for key in keys {
        let before = installed.parts.get(&key);
        let after = candidate.parts.get(&key);
        if before == after {
            continue;
        }
        let policy = if key.part_type.is_plugin() {
            policies.plugins.get(&key).copied().unwrap_or(policies.package_default)
        } else {
            policies.package_default
        };
        let same_capabilities =
            matches!((before, after), (Some(a), Some(b)) if a.requests == b.requests);
        decision.subjects.push(subject_decision(Some(key), policy, same_capabilities));
    }
    if installed.payload_digest != candidate.payload_digest {
        // Non-part payload has no plugin capability requests, but is still governed
        // by the package policy. Changed code-bearing parts must appear above.
        decision.subjects.push(subject_decision(None, policies.package_default, true));
    }
    // A release with no changed payload still needs package consent: it cannot
    // bypass the default merely by changing version/artifact bookkeeping.
    if decision.subjects.is_empty() && !decision.already_installed {
        decision.subjects.push(subject_decision(None, policies.package_default, true));
    }
    decision
}

fn subject_decision(
    part: Option<PartKey>,
    policy: UpdatePolicy,
    same_capabilities: bool,
) -> SubjectUpdateDecision {
    let blockers = match policy {
        UpdatePolicy::OnlyManualUpdate => vec![UpdateBlocker::ManualPolicy],
        UpdatePolicy::AutoUpdateOnlyWithTheSameCapabilities if !same_capabilities => {
            vec![UpdateBlocker::CapabilitiesChanged]
        }
        _ => Vec::new(),
    };
    SubjectUpdateDecision {
        part,
        policy,
        blockers,
    }
}

/// Invalid input cannot be confused with an approved automatic update.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum UpdateInputError {
    /// Bad typed capability identity.
    #[error(transparent)]
    Capability(#[from] CapabilityError),
    /// Package identity is not the reserved payload/package subject.
    #[error("update package identity must use payload/package")]
    PackageIdentity,
    /// Missing/ambiguous release version.
    #[error("invalid update version")]
    Version,
    /// Malformed content digest.
    #[error("expected a 32-byte hexadecimal content digest")]
    Digest,
    /// Two different entries claim the same typed part identity.
    #[error("duplicate update part identity")]
    DuplicatePart,
}

fn digest(value: &str) -> Result<String, UpdateInputError> {
    if value.len() != 64 || !value.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err(UpdateInputError::Digest);
    }
    Ok(value.to_ascii_lowercase())
}
