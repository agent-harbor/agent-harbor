// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! EX18 update evaluation at the **installed-artifact** level.
//!
//! [`crate::update_policy`] decides whether one abstract revision may replace
//! another. That is the right core, but on its own it lets a caller decide what
//! "installed" means. This module closes that: the installed side is rebuilt
//! from the durable record the install transaction committed
//! (`extensions.<name>.installed` plus the per-part rows under `extensions.<name>.parts`),
//! the candidate side is derived from the verified artifact's own bytes, and the
//! policies come from [`crate::grants::effective_update_policy`] so the owner's
//! delegation and the administrator ceiling both apply.
//!
//! # The Extension moves as one artifact or not at all
//!
//! An Extension is a single immutable signed artifact. If any changed subject is
//! refused — by policy, or by a hard check that outranks every policy — then the
//! whole Extension stays at the version it is on. [`apply_update`] performs **no**
//! filesystem or configuration work in that case: it refuses before the install
//! transaction is entered, so a blocked update cannot leave a staging directory,
//! a journal, or a partially written fragment behind, and cannot produce a tree
//! that mixes files from two versions.
//!
//! The refusal names the subject that caused it, so a caller can report *which*
//! part blocked the update and why rather than a bare "pending".
//!
//! # What this module does not do
//!
//! It does not verify a signature, establish version ordering, or run any hard
//! check: those are trusted inputs, and an omitted check is never a pass. It
//! does not launch a runtime. A [`PlannedUpdate`] is not an installation token —
//! [`apply_update`] revalidates the candidate identity and the installed record
//! immediately before committing, because both can move between planning and
//! applying.
//!
//! See [Extensions](https://github.com/agent-harbor/agent-harbor/blob/dev/specs/Public/Extensions.md#per-plugin-update-authorization).

use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::Value as J;

use crate::capability::{CapabilityAccess, CapabilityError, CapabilitySubject, PartType};
use crate::grants::{
    INSTALLED_KEY, PARTS_KEY, PartGrantState, TrustedGrants, effective_update_policy,
};
use crate::install::{FragmentDocument, InstallError, InstallOutcome, InstallRequest};
use crate::market::VerifiedArtifact;
use crate::revision::package_subject;
use crate::update_policy::{
    CheckStatus, ExtensionRevision, HardCheck, PartKey, PartRevision, ReleaseRelation,
    SubjectUpdateDecision, UpdateBlocker, UpdateDecision, UpdateInputError, UpdatePolicies,
    evaluate_update,
};

/// Rebuild the installed [`ExtensionRevision`] from what was actually committed.
///
/// `document` is an `extras`-rooted fragment document. The reconstruction is
/// strict in both directions:
///
/// - Every field is parsed with `deny_unknown_fields`, so a record written by a
///   build whose projection differs is surfaced instead of being reinterpreted
///   under today's rules and silently compared as a *different* artifact.
/// - Every part row must name the same revision as the `installed` record. A
///   record whose rows disagree describes a mixed-version tree, which the
///   install transaction cannot produce; reading one means the record was
///   edited or corrupted, and guessing which half to believe is exactly the
///   mistake that would let half an Extension be upgraded.
///
/// Absence is [`InstalledRecordError::NotInstalled`], never an empty revision:
/// an empty revision would compare "unchanged" against a candidate's package
/// subject and could let an unrelated artifact install itself as an update.
pub fn installed_revision(
    document: &J,
    extra: &str,
) -> Result<ExtensionRevision, InstalledRecordError> {
    let entry = document
        .get("extensions")
        .and_then(|extras| extras.get(extra))
        .and_then(J::as_object)
        .ok_or_else(|| InstalledRecordError::NotInstalled {
            extra: extra.to_string(),
        })?;
    let raw = entry.get(INSTALLED_KEY).ok_or_else(|| InstalledRecordError::NotInstalled {
        extra: extra.to_string(),
    })?;
    let installed: InstalledDocument = parse(raw, INSTALLED_KEY)?;

    let mut parts = Vec::new();
    if let Some(raw) = entry.get(PARTS_KEY) {
        for (key, raw) in typed_part_rows(raw, PARTS_KEY)? {
            let row: PartStateDocument = parse(raw, PARTS_KEY)?;
            if row.revision != installed.revision {
                return Err(InstalledRecordError::MixedRevisions {
                    part: key,
                    recorded: row.revision,
                    installed: installed.revision,
                });
            }
            let subject = CapabilitySubject::new(
                extra,
                key.part_type,
                &key.part_id,
                &installed.publisher,
                &installed.publisher_key,
            )?;
            parts.push(PartRevision::from_persisted(
                subject,
                &row.requests_digest,
                &row.content_digest,
            )?);
        }
    }

    Ok(ExtensionRevision::new(
        package_subject(extra, &installed.publisher, &installed.publisher_key).map_err(
            |error| InstalledRecordError::Malformed {
                key: INSTALLED_KEY.to_string(),
                detail: format!("{error:#}"),
            },
        )?,
        &installed.version,
        // The verified content hash of the whole artifact IS its digest; the
        // record does not carry a second, independently forgeable copy.
        &installed.revision,
        &installed.payload_digest,
        parts,
    )?)
}

/// One explainable decision about replacing what is installed with a candidate.
///
/// Holding the two snapshots as well as the decision is deliberate: a caller
/// reporting a blocked update needs to name the installed version it is staying
/// on, not just the reason it is staying.
#[derive(Clone, Debug)]
pub struct PlannedUpdate {
    /// Extension both snapshots belong to.
    pub extra: String,
    /// Rebuilt from the persisted install record, never from a caller's value.
    pub installed: ExtensionRevision,
    /// Derived from the candidate artifact's verified bytes.
    pub candidate: ExtensionRevision,
    /// Policies resolved through the owner layer and the administrator ceiling.
    pub policies: UpdatePolicies,
    /// The whole-artifact decision.
    pub decision: UpdateDecision,
}

impl PlannedUpdate {
    /// True only when every changed subject and every hard check permits it.
    pub fn permits_automatic_update(&self) -> bool {
        self.decision.permits_automatic_update()
    }

    /// Whether the candidate is byte-identical to what is installed.
    pub fn already_installed(&self) -> bool {
        self.decision.already_installed
    }

    /// Changed subjects that refuse the update, deterministically ordered.
    pub fn blocking_subjects(&self) -> Vec<&SubjectUpdateDecision> {
        self.decision.subjects.iter().filter(|s| !s.blockers.is_empty()).collect()
    }

    /// The typed parts that refuse the update. The package payload subject has
    /// no part key and is therefore absent here; use [`Self::blocking_subjects`]
    /// when the distinction matters.
    pub fn blocking_parts(&self) -> Vec<PartKey> {
        self.blocking_subjects().iter().filter_map(|s| s.part.clone()).collect()
    }

    /// An operator-facing explanation naming every subject and hard blocker.
    pub fn explain(&self) -> String {
        let mut lines = vec![format!(
            "'{}' stays at {} (candidate {})",
            self.extra,
            self.installed.version(),
            self.candidate.version()
        )];
        for blocker in &self.decision.blockers {
            lines.push(format!("  artifact: {blocker:?}"));
        }
        for subject in self.blocking_subjects() {
            let name = match &subject.part {
                Some(part) => format!("{:?}/{}", part.part_type, part.part_id),
                None => "package payload".to_string(),
            };
            lines.push(format!(
                "  {name}: policy {:?} refuses: {:?}",
                subject.policy, subject.blockers
            ));
        }
        lines.join("\n")
    }
}

/// Evaluate `candidate` against the Extension recorded as installed in `fragment`.
///
/// `relation` and `checks` are trusted inputs the management plane must have
/// established freshly; an omitted check is [`CheckStatus::Unchecked`], which is
/// never a pass. Nothing is written and nothing is installed.
pub fn plan_update(
    fragment: &FragmentDocument,
    extra: &str,
    candidate: &VerifiedArtifact,
    owner: &TrustedGrants,
    admin: &TrustedGrants,
    relation: ReleaseRelation,
    checks: &BTreeMap<HardCheck, CheckStatus>,
) -> Result<PlannedUpdate, UpdateError> {
    if candidate.identity().name != extra {
        return Err(UpdateError::ExtensionMismatch {
            planned: extra.to_string(),
            supplied: candidate.identity().name.clone(),
        });
    }
    let installed = installed_revision(&fragment.document, extra)?;
    // A candidate signed by a key no configured trust root pins verified only
    // against what its registry offered: that is a blocked signature check,
    // whatever the caller supplied for it, and the update stays pending.
    let untrusted = !candidate.publisher_trust().is_trusted();
    let candidate = candidate
        .revision_snapshot()
        .map_err(|error| UpdateError::Derivation(format!("{error:#}")))?;
    let policies = resolve_policies(&installed, &candidate, owner, admin);
    let mut decision = evaluate_update(&installed, &candidate, &policies, relation, checks);
    let signature_blocked = UpdateBlocker::HardCheck {
        check: HardCheck::SignatureAndContent,
        status: CheckStatus::Blocked,
    };
    if untrusted && !decision.blockers.contains(&signature_blocked) {
        decision.blockers.push(signature_blocked);
    }
    Ok(PlannedUpdate {
        extra: extra.to_string(),
        installed,
        candidate,
        policies,
        decision,
    })
}

/// Resolve the package default and every applicable per-plugin override.
///
/// The keys are taken from the union of the installed and candidate parts, so
/// an override is only ever resolved for a plugin one of the two snapshots
/// actually contains — a stale override naming neither is reported by
/// [`evaluate_update`] as [`UpdateBlocker::InvalidPluginOverride`] rather than
/// being fabricated here.
fn resolve_policies(
    installed: &ExtensionRevision,
    candidate: &ExtensionRevision,
    owner: &TrustedGrants,
    admin: &TrustedGrants,
) -> UpdatePolicies {
    let mut plugins = BTreeMap::new();
    for key in installed.parts().keys().chain(candidate.parts().keys()) {
        if key.part_type.is_plugin() {
            plugins.insert(
                key.clone(),
                effective_update_policy(Some(key), owner, admin),
            );
        }
    }
    UpdatePolicies {
        package_default: effective_update_policy(None, owner, admin),
        plugins,
    }
}

/// Install the planned candidate, or refuse without touching anything.
///
/// The order of the guards below is the guarantee: every refusal happens before
/// the install transaction ([`crate::install::install_verified_extension`]) is
/// entered, so a refused update reserves no transaction, writes no journal,
/// materializes no staging tree and commits no fragment. The Extension stays
/// exactly at the version the record already names.
///
/// Both identities are revalidated here rather than trusted from the plan,
/// because a plan is a description of a moment: another install may have moved
/// the record, and the artifact handed to this call is not necessarily the one
/// that was evaluated.
pub fn apply_update(
    plan: &PlannedUpdate,
    request: InstallRequest<'_>,
) -> Result<InstallOutcome, UpdateError> {
    let supplied = request
        .artifact
        .revision_snapshot()
        .map_err(|error| UpdateError::Derivation(format!("{error:#}")))?;
    if supplied != plan.candidate {
        return Err(UpdateError::CandidateMismatch {
            planned: plan.candidate.artifact_digest().to_string(),
            supplied: supplied.artifact_digest().to_string(),
        });
    }
    let current = installed_revision(&request.fragment.load()?.fragment.document, &plan.extra)?;
    if current != plan.installed {
        return Err(UpdateError::Stale {
            planned: plan.installed.artifact_digest().to_string(),
            current: current.artifact_digest().to_string(),
        });
    }
    if plan.already_installed() {
        return Err(UpdateError::AlreadyInstalled {
            extra: plan.extra.clone(),
        });
    }
    if !plan.permits_automatic_update() {
        return Err(UpdateError::Blocked {
            extra: plan.extra.clone(),
            version: plan.installed.version().to_string(),
            parts: plan.blocking_parts(),
            blockers: plan.decision.blockers.clone(),
            detail: plan.explain(),
        });
    }
    // The plan applied the package's update policy to this candidate's
    // publisher and release order against this record (`evaluate_update`).
    Ok(crate::install::install_verified(request, None)?)
}

/// Why an installed record could not be read back as a comparable artifact.
///
/// Every variant is a refusal. None of them yields a partial or defaulted
/// revision, because a revision that compared "equal enough" to a candidate is
/// the one failure mode that could let an unreviewed artifact install itself.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum InstalledRecordError {
    /// No install record exists for this Extension.
    #[error("no installed record for Extension '{extra}'")]
    NotInstalled {
        /// Extension that was looked up.
        extra: String,
    },
    /// A persisted value does not parse under the strict projection.
    #[error("malformed '{key}' in the extras fragment: {detail}")]
    Malformed {
        /// Offending key.
        key: String,
        /// Strict-parser diagnostic.
        detail: String,
    },
    /// A part row names a different revision than the install record. The
    /// record describes a tree that the atomic install transaction cannot
    /// produce, so it is refused rather than half believed.
    #[error(
        "installed record for part {part:?} names revision {recorded}, but the Extension is recorded \
         as installed at {installed}; a mixed-revision record is refused"
    )]
    MixedRevisions {
        /// Part whose row disagrees.
        part: PartKey,
        /// Revision the part row names.
        recorded: String,
        /// Revision the install record names.
        installed: String,
    },
    /// The record's typed identity is not valid.
    #[error(transparent)]
    Capability(#[from] CapabilityError),
    /// The record's digests or version are not valid snapshot inputs.
    #[error(transparent)]
    Revision(#[from] UpdateInputError),
}

/// Update failures. None of these can be confused with an applied update.
#[derive(Debug, thiserror::Error)]
pub enum UpdateError {
    /// The installed record could not be read back.
    #[error(transparent)]
    Record(#[from] InstalledRecordError),
    /// The candidate snapshot could not be derived from the verified artifact.
    #[error("{0}")]
    Derivation(String),
    /// The candidate artifact is a different Extension entirely.
    #[error("cannot plan an update of '{planned}' from an artifact named '{supplied}'")]
    ExtensionMismatch {
        /// Extension being updated.
        planned: String,
        /// Extension the supplied artifact names.
        supplied: String,
    },
    /// The artifact handed to [`apply_update`] is not the one that was planned.
    #[error(
        "the evaluated candidate was artifact {planned}, but {supplied} was supplied to apply; \
         nothing was installed"
    )]
    CandidateMismatch {
        /// Artifact digest the decision was made about.
        planned: String,
        /// Artifact digest actually supplied.
        supplied: String,
    },
    /// The installed record moved between planning and applying.
    #[error(
        "the installed record moved from {planned} to {current} after this update was evaluated; \
         nothing was installed and the decision must be made again"
    )]
    Stale {
        /// Artifact digest the plan was made against.
        planned: String,
        /// Artifact digest the record names now.
        current: String,
    },
    /// The candidate is byte-identical to what is already installed.
    #[error("'{extra}' is already installed at the candidate artifact")]
    AlreadyInstalled {
        /// Extension in question.
        extra: String,
    },
    /// At least one subject or hard check refuses. The WHOLE Extension stays where
    /// it is; no part of the candidate was installed.
    #[error("{detail}")]
    Blocked {
        /// Extension that stays where it is.
        extra: String,
        /// Version it remains at.
        version: String,
        /// Typed parts that refused, if any.
        parts: Vec<PartKey>,
        /// Whole-artifact blockers (trust, identity, ordering, hard checks).
        blockers: Vec<UpdateBlocker>,
        /// Operator-facing explanation.
        detail: String,
    },
    /// The atomic install transaction itself failed.
    #[error(transparent)]
    Install(#[from] InstallError),
}

/// Strict on-disk shape of `extensions.<name>.installed`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct InstalledDocument {
    version: String,
    revision: String,
    publisher: String,
    publisher_key: String,
    #[allow(
        dead_code,
        reason = "recorded for operators; identity comes from the fields above"
    )]
    version_identity: String,
    payload_digest: String,
    /// Each UI plugin's `ah-plugin.json` id and its part (the plugin host's
    /// link), absent from records written before the link existed.
    #[serde(default)]
    #[allow(
        dead_code,
        reason = "the link is read by `ui_plugin_link`; identity comes from the parts"
    )]
    ui_plugins: std::collections::BTreeMap<String, String>,
}

/// Strict on-disk shape of one row under `extensions.<name>.parts`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct PartStateDocument {
    #[allow(
        dead_code,
        reason = "grant state is resolution output, not artifact identity"
    )]
    state: PartGrantState,
    revision: String,
    requests_digest: String,
    content_digest: String,
    #[allow(
        dead_code,
        reason = "effective authority is not part of the artifact snapshot"
    )]
    effective: Vec<CapabilityAccess>,
    #[allow(
        dead_code,
        reason = "requiredness is resolution input for the runtime projection, not artifact identity"
    )]
    required: Vec<CapabilityAccess>,
    #[allow(
        dead_code,
        reason = "missing scopes are resolution output, not artifact identity"
    )]
    missing_required: Vec<CapabilityAccess>,
}

fn parse<T: serde::de::DeserializeOwned>(value: &J, key: &str) -> Result<T, InstalledRecordError> {
    serde_json::from_value(value.clone()).map_err(|error| InstalledRecordError::Malformed {
        key: key.to_string(),
        detail: error.to_string(),
    })
}

/// Flatten a `<part-type>.<part-id>` two-level object into typed part keys.
fn typed_part_rows<'a>(
    value: &'a J,
    key: &str,
) -> Result<Vec<(PartKey, &'a J)>, InstalledRecordError> {
    let malformed = |detail: String| InstalledRecordError::Malformed {
        key: key.to_string(),
        detail,
    };
    let outer = value
        .as_object()
        .ok_or_else(|| malformed("expected a part-type keyed object".into()))?;
    let mut rows = Vec::new();
    for (part_type, inner) in outer {
        let part_type: PartType = serde_json::from_value(J::String(part_type.clone()))
            .map_err(|error| malformed(error.to_string()))?;
        let inner = inner
            .as_object()
            .ok_or_else(|| malformed("expected a part-id keyed object".into()))?;
        for (part_id, row) in inner {
            rows.push((
                PartKey {
                    part_type,
                    part_id: part_id.clone(),
                },
                row,
            ));
        }
    }
    Ok(rows)
}
