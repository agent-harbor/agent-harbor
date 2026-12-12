// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Pure, atomic EX18 update-policy decisions; this module never installs files.
//!
//! The management plane must authenticate policy delegation, verify the entire
//! artifact and supply complete part snapshots and fresh hard-block checks.
//! Constructing these types is not proof that those operations happened. No
//! decision here is an installation token: revalidate immediately before commit.
//! See [Extensions](https://github.com/agent-harbor/agent-harbor/blob/dev/specs/Public/Extensions.md#per-plugin-update-authorization).

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::capability::{CapabilityEnvelope, CapabilityError, CapabilitySubject, PartType};
use crate::replacement::{
    ContinuityBreak, InstallScope, InstallerRole, ReplacementError, ReplacementRequest,
    check_replacement,
};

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

/// Verified-input part description: the typed subject plus canonical digests of
/// the part's signed capability requests and of its bytes.
///
/// # Why the requests are held as a digest
///
/// This type is what an *installed* Extension is reconstructed from, and the
/// installed record lives in the machine owner's own `extensions` fragment. Copying
/// the publisher's full request envelope there would write the publisher's
/// **optional** requests — including ones the owner deliberately withheld — into
/// the owner's approval document, where a later reader could mistake a request
/// for a grant. A digest avoids that while losing nothing the comparator needs:
/// [`envelope_digest`] is taken over the envelope's canonical serialization,
/// which round-trips an envelope exactly, so two envelopes share a digest if and
/// only if they are equal under [`CapabilityEnvelope`]'s own semantics
/// (order, duplication and reason already normalized away, requiredness kept).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PartRevision {
    subject: CapabilitySubject,
    requests_digest: String,
    content_digest: String,
}

impl PartRevision {
    /// Validate a digest for a complete part, including executable/manifest bytes.
    pub fn new(
        requests: CapabilityEnvelope,
        content_digest: &str,
    ) -> Result<Self, UpdateInputError> {
        Ok(Self {
            subject: requests.subject().clone(),
            requests_digest: envelope_digest(&requests)?,
            content_digest: digest(content_digest)?,
        })
    }

    /// Rebuild a part from an installed record's persisted digests.
    ///
    /// The caller must have read `subject`, `requests_digest` and
    /// `content_digest` out of the same durable record; this constructor
    /// validates their shape and nothing else. It is not a claim that the bytes
    /// those digests describe are still on disk.
    pub fn from_persisted(
        subject: CapabilitySubject,
        requests_digest: &str,
        content_digest: &str,
    ) -> Result<Self, UpdateInputError> {
        Ok(Self {
            subject,
            requests_digest: digest(requests_digest)?,
            content_digest: digest(content_digest)?,
        })
    }

    /// Typed identity this part belongs to, including publisher account and key.
    pub fn subject(&self) -> &CapabilitySubject {
        &self.subject
    }

    /// Canonical digest of this part's signed request envelope.
    pub fn requests_digest(&self) -> &str {
        &self.requests_digest
    }

    /// Canonical digest of this part's declaration and bytes.
    pub fn content_digest(&self) -> &str {
        &self.content_digest
    }
}

/// Canonical digest of a request envelope, used wherever an envelope must be
/// compared or persisted without retaining the requests themselves.
///
/// Domain-separated so the value can never be confused with a payload, artifact
/// or revision hash computed elsewhere in this crate.
pub fn envelope_digest(envelope: &CapabilityEnvelope) -> Result<String, UpdateInputError> {
    let canonical = serde_json::to_vec(envelope).map_err(|_| UpdateInputError::Canonicalization)?;
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"ah.extra.capability-envelope.v1");
    hasher.update(&(canonical.len() as u64).to_le_bytes());
    hasher.update(&canonical);
    Ok(hasher.finalize().to_hex().to_string())
}

/// A complete immutable Extension candidate, not a mix of independently chosen parts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtensionRevision {
    identity: CapabilitySubject,
    version: String,
    artifact_digest: String,
    payload_digest: String,
    parts: BTreeMap<PartKey, PartRevision>,
}

impl ExtensionRevision {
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
            let subject = &part.subject;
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

    /// The reserved `payload` / `package` subject this snapshot is rooted at.
    pub fn identity(&self) -> &CapabilitySubject {
        &self.identity
    }

    /// Declared release version.
    pub fn version(&self) -> &str {
        &self.version
    }

    /// Verified content hash of the whole signed artifact.
    pub fn artifact_digest(&self) -> &str {
        &self.artifact_digest
    }

    /// Digest of every byte and every metadata field no part owns.
    pub fn payload_digest(&self) -> &str {
        &self.payload_digest
    }

    /// Every capability-bearing part, in typed registry order.
    pub fn parts(&self) -> &BTreeMap<PartKey, PartRevision> {
        &self.parts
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

impl ReleaseRelation {
    /// How `candidate` orders against `installed` under the dotted numeric
    /// scheme Extension versions use (`1.0.0`, `1.10.2`).
    ///
    /// Segments compare as numbers, left to right, and a missing segment
    /// counts as zero: `1.10.0` is newer than `1.9.0`, which a string
    /// comparison gets backwards. Anything else is
    /// [`ReleaseRelation::Unknown`], which no install or update proceeds over:
    ///
    /// - a version with a segment that is not one or more ASCII digits (a
    ///   pre-release or build suffix, a sign, an empty segment);
    /// - a segment that does not fit in 64 bits;
    /// - two spellings of the same release (`1.0` and `1.0.0`, `1.01` and
    ///   `1.1`), since neither is newer.
    pub fn between(installed: &str, candidate: &str) -> Self {
        match (dotted_release(installed), dotted_release(candidate)) {
            (Some(installed), Some(candidate)) => match candidate.cmp(&installed) {
                std::cmp::Ordering::Greater => Self::Upgrade,
                std::cmp::Ordering::Less => Self::Downgrade,
                std::cmp::Ordering::Equal => Self::Unknown,
            },
            _ => Self::Unknown,
        }
    }
}

/// The numeric segments of a dotted release with trailing zero segments
/// removed, so two spellings of one release compare equal; `None` when any
/// segment is not plain ASCII digits that fit in 64 bits.
fn dotted_release(version: &str) -> Option<Vec<u64>> {
    let mut segments = version
        .split('.')
        .map(|segment| {
            if segment.is_empty() || !segment.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            segment.parse::<u64>().ok()
        })
        .collect::<Option<Vec<u64>>>()?;
    while segments.len() > 1 && segments.last() == Some(&0) {
        segments.pop();
    }
    Some(segments)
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
    /// This is not an update to the installed Extension name.
    ExtensionChanged,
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

/// Publisher continuity: a release continues an installed Extension only when
/// the same publisher account signed it with the same key. Any other pair is a
/// publisher change, which no update policy, approval of an ordinary update,
/// or reinstall may carry out silently (an install needs the person's explicit
/// approval of the new key; an update is blocked with
/// [`UpdateBlocker::PublisherChanged`]). Keys compare as hex, ignoring case.
pub fn publisher_continues(
    installed_publisher: &str,
    installed_key: &str,
    candidate_publisher: &str,
    candidate_key: &str,
) -> bool {
    installed_publisher == candidate_publisher && installed_key.eq_ignore_ascii_case(candidate_key)
}

/// Evaluate a whole candidate with no installation, persistence, or process effects.
///
/// All policies remain subject to publisher continuity and every hard check.
/// `AutoUpdateAlways` permits future grant extension only within those validated
/// checks; the trusted grant writer must still perform that extension atomically.
///
/// The Extension identity, publisher continuity, immutable version and release
/// order are [`check_replacement`]'s decision, the one every install path
/// shares, reported here as [`UpdateBlocker`]s. This comparator judges one
/// installation's own record, so it asks with the platform's authority; a
/// caller acting for one tenant decides that tenant's authority with
/// [`check_replacement`] itself before it plans an update.
pub fn evaluate_update(
    installed: &ExtensionRevision,
    candidate: &ExtensionRevision,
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
        decision.blockers.push(UpdateBlocker::ExtensionChanged);
    }
    if !publisher_continues(
        installed.identity.publisher(),
        installed.identity.publisher_key(),
        candidate.identity.publisher(),
        candidate.identity.publisher_key(),
    ) {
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
        let same_capabilities = matches!(
            (before, after),
            (Some(a), Some(b)) if a.requests_digest == b.requests_digest
        );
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

/// The update blockers a refused replacement stands for, in the refusal's
/// order.
fn replacement_blockers(refusal: ReplacementError) -> Vec<UpdateBlocker> {
    match refusal {
        ReplacementError::Discontinuous { breaks, .. } => breaks
            .into_iter()
            .map(|broken| match broken {
                ContinuityBreak::ExtensionChanged { .. } => UpdateBlocker::ExtensionChanged,
                ContinuityBreak::PublisherChanged { .. } => UpdateBlocker::PublisherChanged,
                ContinuityBreak::ImmutableVersionChanged { .. } => {
                    UpdateBlocker::ImmutableVersionChanged
                }
                ContinuityBreak::ReleaseOrdering(relation) => {
                    UpdateBlocker::ReleaseOrdering(relation)
                }
            })
            .collect(),
        // The platform's authority is never refused, so this arm is not
        // reached today. Should that ever change, a refused authority still
        // blocks the update, as the administrator ceiling would, rather than
        // vanishing from the decision.
        ReplacementError::Forbidden { .. } => vec![UpdateBlocker::HardCheck {
            check: HardCheck::AdministratorCeiling,
            status: CheckStatus::Blocked,
        }],
    }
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
    /// A capability envelope could not be canonically serialized, so no
    /// comparable digest exists for it. Refused rather than substituting an
    /// arbitrary value that would compare equal to some other envelope.
    #[error("capability envelope could not be canonically serialized")]
    Canonicalization,
}

fn digest(value: &str) -> Result<String, UpdateInputError> {
    if value.len() != 64 || !value.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err(UpdateInputError::Digest);
    }
    Ok(value.to_ascii_lowercase())
}
