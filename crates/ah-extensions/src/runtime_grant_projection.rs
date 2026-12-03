// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! EX18 **runtime grant projection and use-time broker re-check**.
//!
//! Slice 1 persisted per-part approvals; slice 2 made update decisions read the
//! persisted install record instead of a caller's idea of what is installed.
//! Both are install-time. This module is the other half: what a *running* part
//! may actually do, and the choke point every brokered call goes through.
//!
//! # The projection starts from the record, not from the manifest
//!
//! [`crate::grants::resolve_part`] starts from the publisher's signed request,
//! which is correct while that request is being judged. Starting there again at
//! runtime would be a hole: it would make a live part's authority a function of
//! what the publisher *asked for*, recovered from bytes the publisher controls.
//! [`RuntimeGrantProjection::project`] instead starts from the `effective` set
//! the install transaction committed into the owner's own fragment, and narrows
//! it further:
//!
//! ```text
//! runtime effective = persisted effective
//!                   ∩ owner approval (current)
//!                   ∩ administrator ceiling (current)
//!                   ∩ runtime support (current)
//!                   ∩ repository narrowing (current)
//! ```
//!
//! Every term is intersected, so each one can only ever *remove* authority —
//! there is no input to this function that can add an atom the install did not
//! already record. The signed artifact is not a parameter at all: it is
//! structurally impossible for this projection to consult it.
//!
//! # Use time, not install time
//!
//! The four narrowing terms are re-read on **every** brokered use
//! ([`RuntimeGrantBroker::authorize`]) rather than captured once. That is the
//! whole point: an approval revoked, an approval narrowed, or an administrator
//! ceiling lowered *after* the install must take effect the next time the part
//! tries to use the capability, without waiting for a reinstall or a restart.
//! A revoked approval is [`ApprovalStatus::Absent`], and an absent owner
//! approval denies — so revocation is refusal, not a smaller grant.
//!
//! Every decision, allow or deny, is offered to a [`GrantAuditSink`], so an
//! unauthorized attempt leaves a trail exactly as an authorized one does.
//!
//! # Why the choke point is here
//!
//! [`RuntimeGrantBroker`] *is* the broker for EX18 capability grants; it is not
//! a second opinion layered over one that already existed. As of this slice no
//! code outside this crate consumes a [`CapabilityAccess`] at all, so there is
//! no other place a revision-bound envelope could be re-checked.
//!
//! The two brokers that do exist in the workspace deliberately stay out of it:
//!
//! - `ah-sudo-broker` brokers *sudo invocations* — an allowlist of argv globs
//!   with a shell-injection guard. It has no per-part, per-publisher grant to
//!   re-check, and nothing in registry v1 addresses a command line.
//! - `ah-plugin-protocol`'s X2 `CapabilityBroker` brokers UI-plugin calls in its
//!   own frozen vocabulary (`data.read`, `timeseries`, `secrets:<name>`,
//!   `network:<host>`, `webhook`, `poll`). Projecting registry v1 into it is not
//!   currently faithful in the safe direction: this module's
//!   `network.connect` names an exact host **and port**, while an X2 `network`
//!   grant names a host only, so a mapping would *widen* every endpoint grant to
//!   all ports. Teaching X2 about ports is an API change that reaches
//!   `ah-rest-server`, `ah-tui` and the X5 egress transport, and a widening
//!   mapping would be a security regression — so neither is done here. Bridging
//!   the two vocabularies belongs with the runtime adapters in a later slice,
//!   which is recorded as an outstanding EX18 task.
//!
//! # What this module does not do
//!
//! It does not load, launch, sandbox or confine anything, and a [`GrantReceipt`]
//! is a statement about authority at the instant it was issued, not a handle a
//! runtime may keep. It does not authenticate the caller claiming to be a part:
//! the trusted host is responsible for binding a call to the right
//! [`PartKey`]. And there is deliberately no `privileged` parameter anywhere in
//! this API — the coarse flag has no representation here, so it cannot
//! authorize a brokered call even by accident.
//!
//! See [Extensions](https://github.com/agent-harbor/agent-harbor/blob/dev/specs/Public/Extensions.md#capability-bearing-parts-and-grants).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use config_core::Scope;
use serde::Deserialize;
use serde_json::Value as J;

use crate::capability::{
    CapabilityAccess, CapabilityAuthority, CapabilityError, CapabilitySubject,
    ResolvedCapabilities, narrow_capabilities,
};
use crate::grants::{
    ApprovalStatus, GrantBinding, GrantError, GrantLayer, GrantRole, PARTS_KEY, PartGrantState,
    RepositoryNarrowing, RuntimeSupport, TrustedGrants, TrustedScope, applicable,
};
use crate::install::{FragmentStore, InstallError};
use crate::update::{InstalledRecordError, installed_revision};
use crate::update_policy::{ExtensionRevision, PartKey};

/// One installed part's authority as a runtime may actually exercise it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuntimeGrant {
    part: PartKey,
    subject: CapabilitySubject,
    revision: String,
    recorded_state: PartGrantState,
    state: PartGrantState,
    effective: CapabilityAuthority,
    required: BTreeSet<CapabilityAccess>,
    missing_required: BTreeSet<CapabilityAccess>,
    owner_approval: ApprovalStatus,
    admin_ceiling: ApprovalStatus,
}

impl RuntimeGrant {
    /// Typed part identity.
    pub fn part(&self) -> &PartKey {
        &self.part
    }

    /// Full subject, rebuilt from the persisted install record.
    pub fn subject(&self) -> &CapabilitySubject {
        &self.subject
    }

    /// The revision every term of this projection is bound to.
    pub fn revision(&self) -> &str {
        &self.revision
    }

    /// State the install transaction committed.
    pub fn recorded_state(&self) -> PartGrantState {
        self.recorded_state
    }

    /// State as of this projection. A part recorded `Granted` becomes
    /// [`PartGrantState::GrantBlocked`] once a *required* scope stops being
    /// effective, so revoking a mandatory grant stops the part rather than
    /// quietly shrinking it.
    pub fn state(&self) -> PartGrantState {
        self.state
    }

    /// Whether a runtime may load this part at all right now.
    pub fn is_loadable(&self) -> bool {
        self.state == PartGrantState::Granted
    }

    /// The narrowed effective authority.
    pub fn effective(&self) -> &CapabilityAuthority {
        &self.effective
    }

    /// The mandatory scopes this part cannot run without.
    pub fn required(&self) -> &BTreeSet<CapabilityAccess> {
        &self.required
    }

    /// Mandatory scopes that are no longer effective.
    pub fn missing_required(&self) -> &BTreeSet<CapabilityAccess> {
        &self.missing_required
    }

    /// Whether the owner's stored approval applies to this subject and revision
    /// right now. A revoked approval reports [`ApprovalStatus::Absent`].
    pub fn owner_approval(&self) -> &ApprovalStatus {
        &self.owner_approval
    }

    /// Whether an administrator ceiling record applies right now.
    pub fn admin_ceiling(&self) -> &ApprovalStatus {
        &self.admin_ceiling
    }

    /// Whether `access` is authorized right now.
    ///
    /// A part that is not loadable authorizes nothing, whatever survived in its
    /// effective set: a plugin missing a mandatory grant must not run at all,
    /// not run with less.
    pub fn permits(&self, access: &CapabilityAccess) -> bool {
        self.is_loadable() && self.effective.access().iter().any(|held| held.covers(access))
    }

    /// A stable fingerprint of exactly what this part may do.
    ///
    /// It covers the subject (account and key included), the revision and the
    /// canonical effective set, so a runtime handed a fingerprint can prove it
    /// is running on the management plane's current answer and not on a stale
    /// or a publisher-derived one. Two different authorities never share one.
    pub fn fingerprint(&self) -> String {
        let canonical = serde_json::json!({
            "subject": self.subject,
            "revision": self.revision,
            "state": self.state,
            "effective": self.effective.access().iter().collect::<Vec<_>>(),
        });
        blake3::hash(
            serde_json::to_vec(&canonical)
                .expect("canonical grant fingerprint input serializes")
                .as_slice(),
        )
        .to_hex()
        .to_string()
    }
}

/// Every installed part of one Extension, projected for the runtimes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuntimeGrantProjection {
    extra: String,
    installed: ExtensionRevision,
    parts: BTreeMap<PartKey, RuntimeGrant>,
}

impl RuntimeGrantProjection {
    /// Project the persisted per-part grants of `extra` into runtime form.
    ///
    /// `document` is the **owner layer's** `extras`-rooted fragment: it carries
    /// both the install record and the owner's approvals, which is why the two
    /// cannot be supplied from different moments. `owner` must be an owner-role
    /// view and `admin` an administrator-role view, checked here as well as in
    /// [`crate::grants::resolve_part`] so neither entry point can be handed the
    /// wrong tier.
    ///
    /// The installed side is rebuilt by [`crate::update::installed_revision`],
    /// the same reader the update planner uses, so a projection and an update
    /// decision can never disagree about what is installed.
    pub fn project(
        document: &J,
        extra: &str,
        owner: &TrustedGrants,
        admin: &TrustedGrants,
        repository: &RepositoryNarrowing,
        runtime: &RuntimeSupport,
    ) -> Result<Self, RuntimeGrantError> {
        if owner.scope().role() != GrantRole::Owner {
            return Err(GrantError::RoleMismatch {
                expected: GrantRole::Owner,
                found: owner.scope().role(),
            }
            .into());
        }
        if admin.scope().role() != GrantRole::Administrator {
            return Err(GrantError::RoleMismatch {
                expected: GrantRole::Administrator,
                found: admin.scope().role(),
            }
            .into());
        }
        // Same structural backstop `resolve_part` applies: an owner view may not
        // hold a record that outlives its revision, whichever part it names.
        if let Some((unbound, _)) = owner
            .grants()
            .iter()
            .find(|(_, grant)| grant.binding() == &GrantBinding::AnyRevision)
        {
            return Err(GrantError::UnboundApproval {
                role: GrantRole::Owner,
                part: unbound.part_id.clone(),
            }
            .into());
        }

        let installed = installed_revision(document, extra)?;
        let revision = installed.artifact_digest().to_string();
        let rows = read_part_rows(document, extra)?;
        // `installed_revision` derives its parts from these same rows, so the two
        // key sets agree by construction. Checked anyway: if they ever diverge,
        // a part with no row would otherwise be projected with no authority at
        // all and look like an honest empty grant rather than a broken record.
        let recorded: BTreeSet<&PartKey> = rows.keys().collect();
        let known: BTreeSet<&PartKey> = installed.parts().keys().collect();
        if recorded != known {
            return Err(RuntimeGrantError::Malformed {
                key: PARTS_KEY.to_string(),
                detail: format!(
                    "the install record names parts {known:?} but carries rows for {recorded:?}"
                ),
            });
        }

        let mut parts = BTreeMap::new();
        for (part, row) in rows {
            let subject = installed
                .parts()
                .get(&part)
                .expect("the key sets were just compared")
                .subject()
                .clone();
            parts.insert(
                part.clone(),
                project_part(
                    &part, &subject, &revision, &row, owner, admin, repository, runtime,
                )?,
            );
        }
        Ok(Self {
            extra: extra.to_string(),
            installed,
            parts,
        })
    }

    /// Extension this projection belongs to.
    pub fn extra(&self) -> &str {
        &self.extra
    }

    /// The installed artifact the projection is bound to, rebuilt from the same
    /// record the update planner reads.
    pub fn installed(&self) -> &ExtensionRevision {
        &self.installed
    }

    /// The installed revision (verified content hash).
    pub fn revision(&self) -> &str {
        self.installed.artifact_digest()
    }

    /// Every projected part, in registry order.
    pub fn parts(&self) -> &BTreeMap<PartKey, RuntimeGrant> {
        &self.parts
    }

    /// One part's projection, or `None` when the record does not contain it.
    pub fn grant(&self, part: &PartKey) -> Option<&RuntimeGrant> {
        self.parts.get(part)
    }

    /// The parts a runtime may load right now.
    pub fn loadable(&self) -> Vec<&RuntimeGrant> {
        self.parts.values().filter(|grant| grant.is_loadable()).collect()
    }

    /// A fingerprint of the whole projection: the Extension, its revision and every
    /// part's own fingerprint.
    pub fn fingerprint(&self) -> String {
        let canonical = serde_json::json!({
            "extra": self.extra,
            "revision": self.revision(),
            "parts": self
                .parts
                .iter()
                .map(|(part, grant)| {
                    serde_json::json!({
                        "part-type": part.part_type,
                        "part-id": part.part_id,
                        "fingerprint": grant.fingerprint(),
                    })
                })
                .collect::<Vec<_>>(),
        });
        blake3::hash(
            serde_json::to_vec(&canonical)
                .expect("canonical projection fingerprint input serializes")
                .as_slice(),
        )
        .to_hex()
        .to_string()
    }

    /// Decide one use against this projection, without re-reading anything.
    ///
    /// [`RuntimeGrantBroker::authorize`] is the surface a runtime should call;
    /// this is the pure decision it makes once the current state has been read.
    pub fn authorize(
        &self,
        part: &PartKey,
        access: &CapabilityAccess,
    ) -> Result<GrantReceipt, RuntimeGrantError> {
        let grant = self.parts.get(part).ok_or_else(|| RuntimeGrantError::UnknownPart {
            extra: self.extra.clone(),
            part: part.clone(),
        })?;
        if !grant.is_loadable() {
            return Err(RuntimeGrantError::NotLoadable {
                extra: self.extra.clone(),
                part: part.clone(),
                state: grant.state,
                missing: grant.missing_required.clone(),
            });
        }
        if !grant.permits(access) {
            return Err(RuntimeGrantError::NotGranted {
                extra: self.extra.clone(),
                part: part.clone(),
                revision: grant.revision.clone(),
                capability: label(access),
                cause: DenialCause::from(&grant.owner_approval),
            });
        }
        Ok(GrantReceipt {
            extra: self.extra.clone(),
            part: part.clone(),
            subject: grant.subject.clone(),
            revision: grant.revision.clone(),
            access: access.clone(),
            fingerprint: grant.fingerprint(),
        })
    }
}

/// Project one part from its persisted row.
#[allow(
    clippy::too_many_arguments,
    reason = "each authority term is a separate input on purpose; collapsing them into one \
              struct would let a caller substitute one tier for another"
)]
fn project_part(
    part: &PartKey,
    subject: &CapabilitySubject,
    revision: &str,
    row: &PartStateRow,
    owner: &TrustedGrants,
    admin: &TrustedGrants,
    repository: &RepositoryNarrowing,
    runtime: &RuntimeSupport,
) -> Result<RuntimeGrant, RuntimeGrantError> {
    let base: BTreeSet<CapabilityAccess> = row.effective.iter().cloned().collect();
    let required: BTreeSet<CapabilityAccess> = row.required.iter().cloned().collect();
    let recorded_missing: BTreeSet<CapabilityAccess> =
        row.missing_required.iter().cloned().collect();
    let (owner_approval, owner_grant) = applicable(owner, part, subject, revision);
    let (admin_ceiling, admin_limit) = applicable(admin, part, subject, revision);
    let empty = CapabilityAuthority::new(subject.clone(), []);
    // The same asymmetry the install-time resolver uses: an absent owner
    // approval denies (revocation is refusal), an inapplicable administrator
    // record imposes no ceiling. Relative to the projection, "no ceiling" is the
    // persisted set — never more.
    let owner_term = owner_grant.unwrap_or_else(|| empty.clone());
    let admin_term = match admin_ceiling {
        ApprovalStatus::Active => admin_limit.unwrap_or_else(|| empty.clone()),
        _ => CapabilityAuthority::new(subject.clone(), base.iter().cloned()),
    };

    if row.state == PartGrantState::NotSelected || !repository.selects(part) {
        return Ok(RuntimeGrant {
            part: part.clone(),
            subject: subject.clone(),
            revision: revision.to_string(),
            recorded_state: row.state,
            state: PartGrantState::NotSelected,
            effective: empty,
            required,
            missing_required: BTreeSet::new(),
            owner_approval,
            admin_ceiling,
        });
    }

    // Integrity: for a row the install actually RESOLVED, `required` must be
    // accounted for by the row itself, either as authority the install granted
    // or as authority it recorded as missing. A row whose required set names
    // something neither column explains has been edited, and believing it would
    // either block a healthy part or, worse, hide a mandatory scope from the
    // blocked check.
    //
    // This deliberately runs AFTER the not-selected return. A part the
    // repository deselected at install time is recorded with an empty
    // `effective` AND an empty `missing-required` — nothing was resolved for it,
    // because nothing was judged — while `required` still names what the
    // publisher made mandatory. For that row `required` is genuinely not a
    // subset of `effective ∪ missing-required`, and it is an honest record, not
    // an edited one. Checking it here refused the whole Extension's projection, so
    // deselecting one part made every OTHER part unauthorizable too.
    for scope in &required {
        let covered = base.iter().any(|held| held.covers(scope));
        if !covered && !recorded_missing.contains(scope) {
            return Err(RuntimeGrantError::Malformed {
                key: PARTS_KEY.to_string(),
                detail: format!(
                    "part {part:?} records required scope {scope:?} that is neither effective \
                     nor listed as missing"
                ),
            });
        }
    }

    let runtime_term = runtime.term_for(subject, part);
    let repository_term = repository.term_from(subject, &base);
    let ResolvedCapabilities {
        effective,
        missing_required,
    } = narrow_capabilities(
        subject,
        &base,
        &required,
        &[&owner_term, &admin_term, &runtime_term, &repository_term],
    )?;
    Ok(RuntimeGrant {
        part: part.clone(),
        subject: subject.clone(),
        revision: revision.to_string(),
        recorded_state: row.state,
        state: if missing_required.is_empty() {
            PartGrantState::Granted
        } else {
            PartGrantState::GrantBlocked
        },
        effective,
        required,
        missing_required,
        owner_approval,
        admin_ceiling,
    })
}

/// Proof that one brokered use was authorized, at the instant it was issued.
///
/// Not a token: it confers nothing, cannot be replayed into a later call, and
/// carries the fingerprint of the authority it was issued under so a stale one
/// is recognizable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GrantReceipt {
    /// Extension the part belongs to.
    pub extra: String,
    /// Typed part identity.
    pub part: PartKey,
    /// Full subject, including publisher account and key.
    pub subject: CapabilitySubject,
    /// Installed revision the authority is bound to.
    pub revision: String,
    /// Exactly the access that was authorized.
    pub access: CapabilityAccess,
    /// Fingerprint of the effective grant this decision was made under.
    pub fingerprint: String,
}

/// The live state every brokered use re-reads.
///
/// Each method is called again on **every** [`RuntimeGrantBroker::authorize`]
/// rather than captured when the broker is built. A source that cached would
/// silently reintroduce exactly the install-time-only enforcement this slice
/// exists to remove.
pub trait GrantState {
    /// The owner layer's `extras`-rooted fragment document right now. It carries
    /// both the install record and the owner's approvals.
    fn owner_fragment(&self) -> Result<J, RuntimeGrantError>;

    /// The administrator layer's `extras`-rooted fragment document right now.
    fn admin_fragment(&self) -> Result<J, RuntimeGrantError>;

    /// Repository narrowing in force right now.
    fn repository(&self) -> Result<RepositoryNarrowing, RuntimeGrantError> {
        Ok(RepositoryNarrowing::unrestricted())
    }

    /// What the runtimes declare they can confine right now. A part with no
    /// declaration is unsupported, and therefore authorizes nothing.
    fn runtime_support(&self) -> Result<RuntimeSupport, RuntimeGrantError>;

    /// Layer the owner document came from. Must classify as
    /// [`GrantRole::Owner`].
    fn owner_layer(&self) -> GrantLayer {
        GrantLayer::Config(Scope::User)
    }

    /// Layer the administrator document came from. Must classify as
    /// [`GrantRole::Administrator`].
    fn admin_layer(&self) -> GrantLayer {
        GrantLayer::Config(Scope::System)
    }
}

/// A [`GrantState`] reading each layer from its own [`FragmentStore`].
///
/// Reading through the stores rather than holding documents is what makes a
/// revocation committed by another process visible here: the next brokered use
/// loads the file again.
pub struct LayeredGrantState<'a> {
    owner: &'a dyn FragmentStore,
    owner_layer: GrantLayer,
    admin: Option<&'a dyn FragmentStore>,
    admin_scope: Scope,
    repository: Option<&'a dyn FragmentStore>,
    extra: String,
    runtime: &'a RuntimeSupport,
}

impl<'a> LayeredGrantState<'a> {
    /// Read the owner layer from `owner` and confine with `runtime`.
    ///
    /// With no administrator layer the ceiling is absent, which imposes no
    /// constraint — the documented administrator-tier default. With no
    /// repository layer nothing is narrowed or deselected.
    pub fn new(
        extra: impl Into<String>,
        owner: &'a dyn FragmentStore,
        runtime: &'a RuntimeSupport,
    ) -> Self {
        Self {
            owner,
            owner_layer: GrantLayer::Config(Scope::User),
            admin: None,
            admin_scope: Scope::System,
            repository: None,
            extra: extra.into(),
            runtime,
        }
    }

    /// Read the administrator ceiling from `admin`, classified as `scope`.
    pub fn with_admin(mut self, admin: &'a dyn FragmentStore, scope: Scope) -> Self {
        self.admin = Some(admin);
        self.admin_scope = scope;
        self
    }

    /// Read the owner layer as the organization's owner grants record rather
    /// than the machine owner's configuration.
    pub fn with_org_owner_record(mut self) -> Self {
        self.owner_layer = GrantLayer::OrgOwnerRecord;
        self
    }

    /// Read the repository's selection/deny list from `repository`.
    pub fn with_repository(mut self, repository: &'a dyn FragmentStore) -> Self {
        self.repository = Some(repository);
        self
    }
}

impl GrantState for LayeredGrantState<'_> {
    fn owner_fragment(&self) -> Result<J, RuntimeGrantError> {
        Ok(self.owner.load()?.fragment.document)
    }

    fn admin_fragment(&self) -> Result<J, RuntimeGrantError> {
        match self.admin {
            Some(store) => Ok(store.load()?.fragment.document),
            None => Ok(serde_json::json!({ "extensions": {} })),
        }
    }

    fn repository(&self) -> Result<RepositoryNarrowing, RuntimeGrantError> {
        match self.repository {
            Some(store) => Ok(RepositoryNarrowing::from_document(
                &store.load()?.fragment.document,
                &self.extra,
            )?),
            None => Ok(RepositoryNarrowing::unrestricted()),
        }
    }

    fn runtime_support(&self) -> Result<RuntimeSupport, RuntimeGrantError> {
        Ok(self.runtime.clone())
    }

    fn owner_layer(&self) -> GrantLayer {
        self.owner_layer
    }

    fn admin_layer(&self) -> GrantLayer {
        GrantLayer::Config(self.admin_scope)
    }
}

/// The single choke point a runtime's brokered calls go through.
///
/// `authorize` re-projects from [`GrantState`] on every call. That is the only
/// way a grant revoked, narrowed or capped *after* the install can be refused
/// at the next use, and it is why this type holds no cached projection.
pub struct RuntimeGrantBroker<S: GrantState> {
    state: S,
    audit: Box<dyn GrantAuditSink>,
}

impl<S: GrantState> RuntimeGrantBroker<S> {
    /// A broker over `state` that records nothing.
    pub fn new(state: S) -> Self {
        Self {
            state,
            audit: Box::new(DiscardingAudit),
        }
    }

    /// A broker over `state` that reports every decision, allowed or denied, to
    /// `audit`.
    pub fn auditing(state: S, audit: impl GrantAuditSink + 'static) -> Self {
        Self {
            state,
            audit: Box::new(audit),
        }
    }

    /// Re-read every layer and project `extra` afresh.
    pub fn project(&self, extra: &str) -> Result<RuntimeGrantProjection, RuntimeGrantError> {
        let owner_document = self.state.owner_fragment()?;
        let admin_document = self.state.admin_fragment()?;
        let owner = TrustedGrants::from_document(
            &owner_document,
            extra,
            TrustedScope::classify(self.state.owner_layer())?,
        )?;
        let admin = TrustedGrants::from_document(
            &admin_document,
            extra,
            TrustedScope::classify(self.state.admin_layer())?,
        )?;
        RuntimeGrantProjection::project(
            &owner_document,
            extra,
            &owner,
            &admin,
            &self.state.repository()?,
            &self.state.runtime_support()?,
        )
    }

    /// Authorize one brokered use against the authority in force right now.
    ///
    /// Every outcome — including a failure to read the state at all, which is a
    /// denial — is audited before it is returned.
    pub fn authorize(
        &self,
        extra: &str,
        part: &PartKey,
        access: &CapabilityAccess,
    ) -> Result<GrantReceipt, RuntimeGrantError> {
        let decision = self.project(extra).and_then(|projection| {
            projection.authorize(part, access).map(|receipt| (projection, receipt))
        });
        match decision {
            Ok((projection, receipt)) => {
                self.audit.record(&BrokeredUse {
                    decision: UseDecision::Allowed,
                    extra: extra.to_string(),
                    part: part.clone(),
                    revision: Some(receipt.revision.clone()),
                    capability: label(access),
                    fingerprint: Some(projection.fingerprint()),
                    refusal: None,
                });
                Ok(receipt)
            }
            Err(error) => {
                self.audit.record(&BrokeredUse {
                    decision: UseDecision::Denied,
                    extra: extra.to_string(),
                    part: part.clone(),
                    revision: None,
                    capability: label(access),
                    fingerprint: None,
                    refusal: Some(error.to_string()),
                });
                Err(error)
            }
        }
    }
}

/// Whether a brokered use was allowed or refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UseDecision {
    /// The capability was effective and the part was loadable.
    Allowed,
    /// The use was refused; `refusal` names why.
    Denied,
}

/// One audited brokered use.
///
/// Deliberately not serializable: persisting an audit trail is the CLI/REST
/// slice's decision, and a shape frozen here before that surface exists would
/// be a guess. The sink trait is the seam.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrokeredUse {
    /// Allowed or denied.
    pub decision: UseDecision,
    /// Extension the part belongs to.
    pub extra: String,
    /// Typed part identity.
    pub part: PartKey,
    /// Installed revision the decision was bound to, when one could be read.
    pub revision: Option<String>,
    /// Stable label of the capability that was attempted.
    pub capability: String,
    /// Fingerprint of the authority an allowed use ran under.
    pub fingerprint: Option<String>,
    /// Operator-facing reason for a refusal.
    pub refusal: Option<String>,
}

/// A sink that records brokered-use decisions.
pub trait GrantAuditSink {
    /// Record one decision. Auditing must never change the decision itself.
    fn record(&self, entry: &BrokeredUse);
}

/// The default sink: records nothing.
struct DiscardingAudit;

impl GrantAuditSink for DiscardingAudit {
    fn record(&self, _entry: &BrokeredUse) {}
}

/// An in-memory sink collecting every decision, for inspection and tests.
#[derive(Clone, Default)]
pub struct CollectingGrantAudit {
    entries: Arc<Mutex<Vec<BrokeredUse>>>,
}

impl CollectingGrantAudit {
    /// A fresh, empty collector.
    pub fn new() -> Self {
        Self::default()
    }

    /// A snapshot of everything recorded so far.
    pub fn entries(&self) -> Vec<BrokeredUse> {
        self.entries.lock().expect("grant audit mutex").clone()
    }
}

impl GrantAuditSink for CollectingGrantAudit {
    fn record(&self, entry: &BrokeredUse) {
        self.entries.lock().expect("grant audit mutex").push(entry.clone());
    }
}

/// Why a projection or a brokered use failed. Every variant is a refusal; none
/// of them can be mistaken for an authorized call.
#[derive(Debug, thiserror::Error)]
pub enum RuntimeGrantError {
    /// The installed record could not be read back.
    #[error(transparent)]
    Record(#[from] InstalledRecordError),
    /// A persisted approval or its layer is not usable.
    #[error(transparent)]
    Grant(#[from] GrantError),
    /// A typed identity or scope in the record is not valid.
    #[error(transparent)]
    Capability(#[from] CapabilityError),
    /// A configuration layer could not be read.
    #[error(transparent)]
    Fragment(#[from] InstallError),
    /// A persisted value does not parse under the strict projection.
    #[error("malformed '{key}' in the extras fragment: {detail}")]
    Malformed {
        /// Offending key.
        key: String,
        /// Strict-parser diagnostic.
        detail: String,
    },
    /// The record does not contain this part at all.
    #[error("'{extra}' has no installed part {part:?}")]
    UnknownPart {
        /// Extension that was projected.
        extra: String,
        /// Part that was asked for.
        part: PartKey,
    },
    /// The part may not run right now, so it authorizes nothing.
    #[error(
        "part {part:?} of '{extra}' is {state:?} and may not run: missing required {missing:?}"
    )]
    NotLoadable {
        /// Extension the part belongs to.
        extra: String,
        /// Part that refused.
        part: PartKey,
        /// Its state as of this projection.
        state: PartGrantState,
        /// Mandatory scopes that are no longer effective.
        missing: BTreeSet<CapabilityAccess>,
    },
    /// The part runs, but this capability is not (or is no longer) effective.
    #[error(
        "part {part:?} of '{extra}' at revision {revision} is not granted '{capability}' \
         ({cause})"
    )]
    NotGranted {
        /// Extension the part belongs to.
        extra: String,
        /// Part that attempted the use.
        part: PartKey,
        /// Revision the authority is bound to.
        revision: String,
        /// Stable label of the capability that was attempted.
        capability: String,
        /// Which of the reasons a capability can be absent applies here.
        cause: DenialCause,
    },
}

/// Why a capability was not effective for a part that is otherwise running.
///
/// A copied discriminant rather than the [`ApprovalStatus`] it summarizes:
/// carrying the status verbatim would put a `String` in the error's largest
/// variant for no diagnostic gain, and a caller that needs the full status can
/// read it from [`RuntimeGrant::owner_approval`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DenialCause {
    /// The owner's approval for this part is gone — revoked, or never made.
    /// This is what a revocation looks like from inside a brokered call.
    NoOwnerApproval,
    /// An approval exists but names another revision or subject, so it is inert.
    /// Consent is never inherited across revisions.
    ApprovalInapplicable,
    /// The approval applies and the part runs, but nothing in the effective set
    /// covers this capability — it was narrowed away, capped by an
    /// administrator, unsupported by the runtime, denied by the repository, or
    /// never recorded by the install at all.
    NotCovered,
}

impl std::fmt::Display for DenialCause {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let text = match self {
            Self::NoOwnerApproval => "the owner's approval for this part is absent",
            Self::ApprovalInapplicable => "the stored approval names another revision or subject",
            Self::NotCovered => "the effective grant does not cover it",
        };
        f.write_str(text)
    }
}

impl From<&ApprovalStatus> for DenialCause {
    fn from(status: &ApprovalStatus) -> Self {
        match status {
            ApprovalStatus::Absent => Self::NoOwnerApproval,
            ApprovalStatus::Inapplicable { .. } => Self::ApprovalInapplicable,
            ApprovalStatus::Active => Self::NotCovered,
        }
    }
}

/// A stable diagnostic/audit label for one access atom.
fn label(access: &CapabilityAccess) -> String {
    let name = serde_json::to_value(access.name())
        .ok()
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_else(|| format!("{:?}", access.name()));
    match serde_json::to_string(access.scope()) {
        Ok(scope) => format!("{name}:{scope}"),
        Err(_) => name,
    }
}

/// Strict on-disk shape of one row under `extensions.<name>.parts`.
///
/// Deliberately a second, independent strict reader rather than a shared one
/// with [`crate::update`]: that module reads the row for *artifact identity*
/// and ignores the authority columns, this one reads it for *authority* and
/// ignores the digests. Both deny unknown fields, so a row written by a build
/// with a different projection is refused here too rather than being
/// reinterpreted as a smaller or larger grant.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct PartStateRow {
    state: PartGrantState,
    #[allow(
        dead_code,
        reason = "the revision is taken from the install record, which `installed_revision` has \
                  already proven every row agrees with"
    )]
    revision: String,
    #[allow(
        dead_code,
        reason = "artifact identity is `crate::update`'s concern, not this projection's"
    )]
    requests_digest: String,
    #[allow(
        dead_code,
        reason = "artifact identity is `crate::update`'s concern, not this projection's"
    )]
    content_digest: String,
    effective: Vec<CapabilityAccess>,
    required: Vec<CapabilityAccess>,
    missing_required: Vec<CapabilityAccess>,
}

/// Read every `extensions.<extra>.parts` row, strictly.
///
/// An Extension with an install record but no `parts` object has no capability-
/// bearing parts; that is honest, and yields an empty projection rather than an
/// error. A `parts` value that is not the two-level typed object the install
/// transaction writes is refused.
fn read_part_rows(
    document: &J,
    extra: &str,
) -> Result<BTreeMap<PartKey, PartStateRow>, RuntimeGrantError> {
    let malformed = |detail: String| RuntimeGrantError::Malformed {
        key: PARTS_KEY.to_string(),
        detail,
    };
    let Some(raw) = document
        .get("extensions")
        .and_then(|extras| extras.get(extra))
        .and_then(J::as_object)
        .and_then(|entry| entry.get(PARTS_KEY))
    else {
        return Ok(BTreeMap::new());
    };
    let outer = raw
        .as_object()
        .ok_or_else(|| malformed("expected a part-type keyed object".into()))?;
    let mut rows = BTreeMap::new();
    for (part_type, inner) in outer {
        let part_type = serde_json::from_value(J::String(part_type.clone()))
            .map_err(|error| malformed(error.to_string()))?;
        let inner = inner
            .as_object()
            .ok_or_else(|| malformed("expected a part-id keyed object".into()))?;
        for (part_id, row) in inner {
            let row: PartStateRow = serde_json::from_value(row.clone())
                .map_err(|error| malformed(format!("{part_type:?}/{part_id}: {error}")))?;
            rows.insert(
                PartKey {
                    part_type,
                    part_id: part_id.clone(),
                },
                row,
            );
        }
    }
    Ok(rows)
}
