// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! EX18 **persisted per-part grants and update policy**, projected onto the
//! existing `extras` configuration fragment.
//!
//! The fragment is the source of truth; runtime launch/enablement files remain
//! derived caches. Keys live under the same per-extra object the rest of
//! [`crate::fragment`] owns, so no bespoke table is introduced:
//!
//! - `extensions.<name>.grants.<part-type>.<part-id>` — one approval for exactly
//!   one `(extra, part_type, part_id, publisher account, publisher key)`
//!   subject. An owner record names the revision it approves; an administrator
//!   ceiling may instead name [`ANY_REVISION`], which is how a ceiling is
//!   expressed so that it does not lapse the moment the Extension is updated. See
//!   [`GrantRole`] for why the two tiers differ.
//! - `extensions.<name>.update-policy` — the package default policy.
//! - `extensions.<name>.update-policy-overrides.<part-type>.<part-id>` — per-plugin
//!   overrides (registered plugin types only).
//! - `extensions.<name>.select-parts` / `extensions.<name>.deny-capabilities` — the ONLY
//!   two capability keys a repository layer may write. Both can exclusively
//!   remove.
//!
//! # The repository can never approve or widen
//!
//! This is enforced structurally, in three independent ways, rather than by a
//! check on one code path:
//!
//! 1. **No mintable authority.** Reading approvals requires a [`TrustedScope`]
//!    token, and [`TrustedScope::of`] has no branch that produces one for
//!    [`Scope::Repo`] / [`Scope::RepoUser`] (or for any other non-approving
//!    layer). The approval reader cannot be called without one.
//! 2. **No representation.** The repository's type, [`RepositoryNarrowing`],
//!    has no field capable of holding an approval, and its parser *rejects*
//!    (never ignores) every owner-only key, so an attempt is surfaced rather
//!    than silently dropped.
//! 3. **No widening operation.** The only way repository input reaches
//!    resolution is [`RepositoryNarrowing::term`], which is built from the
//!    signed requested set *minus* the deny list and is then intersected like
//!    every other term by [`crate::capability::resolve_capabilities_with`]. A
//!    term cannot introduce an atom that is not already requested, and
//!    intersection is monotonically decreasing.
//!
//! Nothing in this module authenticates the human behind an approval, verifies
//! a signature, or confines a process. It records and resolves authority that a
//! trusted caller has already established.
//!
//! See [Extensions](https://github.com/agent-harbor/agent-harbor/blob/dev/specs/Public/Extensions.md#capability-bearing-parts-and-grants).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use config_core::Scope;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as J};

use crate::capability::{
    CapabilityAccess, CapabilityAuthority, CapabilityEnvelope, CapabilityError, CapabilitySubject,
    PartType, ResolvedCapabilities, resolve_capabilities_with,
};
use crate::fragment::per_extra_entry;
use crate::update_policy::{ExtensionRevision, PartKey, UpdatePolicy};

/// `extensions.<name>.grants` — owner/administrator approvals. Owner-only.
pub const GRANTS_KEY: &str = "grants";
/// `extensions.<name>.update-policy` — the package default policy. Owner-only.
pub const UPDATE_POLICY_KEY: &str = "update-policy";
/// `extensions.<name>.update-policy-overrides` — per-plugin policies. Owner-only.
pub const UPDATE_POLICY_OVERRIDES_KEY: &str = "update-policy-overrides";
/// `extensions.<name>.installed` — the installed revision record. Owner-only.
pub const INSTALLED_KEY: &str = "installed";
/// `extensions.<name>.parts` — the resolved per-part install state. Owner-only.
pub const PARTS_KEY: &str = "parts";
/// `extensions.<name>.select-parts` — repository part selection (narrowing only).
pub const SELECT_PARTS_KEY: &str = "select-parts";
/// `extensions.<name>.deny-capabilities` — repository deny list (narrowing only).
pub const DENY_CAPABILITIES_KEY: &str = "deny-capabilities";

/// Every key a repository layer must never write.
///
/// One list, consulted by the repository parser, so a future key added to the
/// approval projection cannot accidentally become repository-writable by
/// omission — [`reserved_keys`] is the single place that decides.
pub const fn reserved_keys() -> [&'static str; 5] {
    [
        GRANTS_KEY,
        UPDATE_POLICY_KEY,
        UPDATE_POLICY_OVERRIDES_KEY,
        INSTALLED_KEY,
        PARTS_KEY,
    ]
}

/// The on-disk token a revision-independent (administrator) ceiling records in
/// place of a content hash. Not a valid hash, so it can never collide with one.
pub const ANY_REVISION: &str = "*";

/// Which side of `effective = … ∩ owner approval ∩ admin ceiling ∩ …` a trusted
/// layer supplies.
///
/// # Why the two sides treat absence differently
///
/// An **owner** approval is a positive grant, so absence must deny: consent
/// that was never given cannot be assumed. An **administrator** record is a
/// negative constraint, so absence must permit: a ceiling that defaulted to
/// "deny all" would make every install on the machine depend on an
/// administrator having enumerated it in advance.
///
/// # Why an administrator may bind a ceiling to *any* revision
///
/// Every owner approval is bound to one revision by construction — that is what
/// stops consent being inherited by bytes the approver never saw. Applying the
/// same rule to the administrator tier made a ceiling *lapse* exactly when it
/// matters: the publisher ships a revision that asks for more, the owner
/// re-approves, and the administrator's constraint silently evaporates because
/// its record names the old revision. An administrator therefore records a
/// ceiling with [`GrantBinding::AnyRevision`], which applies to every revision
/// of that exact subject (`extra`, part type, part id, publisher account and
/// publisher key). An owner record may never carry that binding — see
/// [`GrantError::UnboundApproval`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GrantRole {
    /// A positive approval. An **absent** record denies the part entirely, and
    /// every record is bound to exactly one revision.
    Owner,
    /// A negative ceiling. An **absent** record imposes no constraint, and a
    /// record may be bound to one revision or to every revision.
    Administrator,
}

/// Which revisions a stored record applies to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GrantBinding {
    /// Exactly one revision, named by its verified content hash. The **only**
    /// binding an owner approval may carry.
    Revision(String),
    /// Every revision of this subject. An administrator-only binding: it can
    /// only ever *restrict* (the admin term is intersected like every other),
    /// so making it outlive an update cannot widen anything.
    AnyRevision,
}

impl GrantBinding {
    /// Whether a record with this binding speaks about `revision`.
    pub fn applies_to(&self, revision: &str) -> bool {
        match self {
            Self::Revision(bound) => bound == revision,
            Self::AnyRevision => true,
        }
    }

    /// The token this binding is persisted as.
    pub fn token(&self) -> &str {
        match self {
            Self::Revision(bound) => bound,
            Self::AnyRevision => ANY_REVISION,
        }
    }

    /// Parse a persisted token: the wildcard, or a content hash.
    fn parse(token: &str) -> Result<Self, GrantError> {
        if token == ANY_REVISION {
            return Ok(Self::AnyRevision);
        }
        Ok(Self::Revision(revision_id(token)?))
    }
}

/// Where a grant record is kept.
///
/// Most records live in a configuration layer's `extensions` fragment. A
/// server organization has no configuration layer of its own that may approve
/// (every database scope is an administrator ceiling), so its owner approvals
/// live in a record of their own, the organization's owner grants record,
/// which only the server's approve and revoke routes write
/// (`specs/Extensions.md` § "Capability-bearing parts and grants").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GrantLayer {
    /// A configuration layer's `extensions` fragment.
    Config(Scope),
    /// A server organization's owner grants record.
    OrgOwnerRecord,
}

impl fmt::Display for GrantLayer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Config(scope) => write!(f, "{scope:?}"),
            Self::OrgOwnerRecord => f.write_str("the organization's owner grants record"),
        }
    }
}

/// Proof that a layer is permitted to carry approvals at all.
///
/// There is deliberately no constructor that yields this token for a repository
/// (or any other untrusted) scope; see the module-level invariant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TrustedScope {
    layer: GrantLayer,
    role: GrantRole,
}

impl TrustedScope {
    /// Classify `scope`, or refuse it.
    ///
    /// The allowlist is exhaustive and explicit: a scope added to `config-core`
    /// later is refused until it is deliberately classified here, so new layers
    /// fail closed instead of silently inheriting approval authority.
    pub fn of(scope: Scope) -> Result<Self, GrantError> {
        let role = match scope {
            // Machine and database-administered layers set the ceiling.
            Scope::System | Scope::DbOrg | Scope::DbTeam | Scope::DbWorkspace | Scope::DbRepo => {
                GrantRole::Administrator
            }
            // The machine owner's own configuration is the approving party.
            Scope::User => GrantRole::Owner,
            // In-tree repository files are attacker-controlled content. The
            // committed workspace file is too: an enrolled revision earns the
            // configured tier for the policy floor, but an approval is consent
            // the machine owner gives, and no checked-out file can give it.
            Scope::Repo | Scope::RepoUser | Scope::WorkspaceFile => {
                return Err(GrantError::RepositoryCannotApprove {
                    key: GRANTS_KEY.to_string(),
                });
            }
            // Ambient process inputs are not a durable, auditable approval, and
            // the built-in defaults layer carries only the default enablement
            // Agent Harbor's own Extensions declare — never anyone's consent.
            // The managed file can be named by an environment variable, so it
            // is no more a durable approval than the environment itself.
            Scope::BuiltIn | Scope::Managed | Scope::Env | Scope::CliConfig | Scope::Flags => {
                return Err(GrantError::UntrustedApprovalScope(scope));
            }
        };
        Ok(Self {
            layer: GrantLayer::Config(scope),
            role,
        })
    }

    /// The organization's owner grants record, which approves.
    pub fn org_owner_record() -> Self {
        Self {
            layer: GrantLayer::OrgOwnerRecord,
            role: GrantRole::Owner,
        }
    }

    /// Classify `layer`, or refuse it.
    pub fn classify(layer: GrantLayer) -> Result<Self, GrantError> {
        match layer {
            GrantLayer::Config(scope) => Self::of(scope),
            GrantLayer::OrgOwnerRecord => Ok(Self::org_owner_record()),
        }
    }

    /// The classified layer.
    pub fn layer(&self) -> GrantLayer {
        self.layer
    }

    /// Whether this layer approves or constrains.
    pub fn role(&self) -> GrantRole {
        self.role
    }
}

/// One persisted record, bound to an exact subject and to one revision (an
/// owner approval) or to every revision (an administrator ceiling).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PartGrant {
    subject: CapabilitySubject,
    binding: GrantBinding,
    approved: BTreeSet<CapabilityAccess>,
}

impl PartGrant {
    /// Record an approval of `approved` for `subject` at exactly `revision`.
    ///
    /// `revision` is an Extension's verified content hash. Binding here is what
    /// stops a later publication from inheriting consent: resolution compares
    /// this value and treats any other revision's record as inert.
    pub fn new(
        subject: CapabilitySubject,
        revision: &str,
        approved: impl IntoIterator<Item = CapabilityAccess>,
    ) -> Result<Self, GrantError> {
        Ok(Self {
            subject,
            binding: GrantBinding::Revision(revision_id(revision)?),
            approved: approved.into_iter().collect(),
        })
    }

    /// Record a **revision-independent administrator ceiling** of `approved`
    /// for `subject`.
    ///
    /// Unlike [`Self::new`] this record stays in force when the publisher ships
    /// a new revision and the owner re-approves, which is what makes the
    /// administrator tier a ceiling rather than a per-revision opinion. It can
    /// only restrict: the admin term is intersected with the signed request and
    /// with every other term, so it can never introduce an atom.
    ///
    /// Resolution refuses this binding in the owner slot
    /// ([`GrantError::UnboundApproval`]): an owner approval that outlived its
    /// revision would be precisely the inherited-consent hole revision binding
    /// exists to close.
    pub fn ceiling(
        subject: CapabilitySubject,
        approved: impl IntoIterator<Item = CapabilityAccess>,
    ) -> Self {
        Self {
            subject,
            binding: GrantBinding::AnyRevision,
            approved: approved.into_iter().collect(),
        }
    }

    /// Subject this approval belongs to.
    pub fn subject(&self) -> &CapabilitySubject {
        &self.subject
    }

    /// Which revisions this record applies to.
    pub fn binding(&self) -> &GrantBinding {
        &self.binding
    }

    /// The persisted revision token: a content hash, or [`ANY_REVISION`].
    pub fn revision(&self) -> &str {
        self.binding.token()
    }

    /// Canonical approved atoms.
    pub fn approved(&self) -> &BTreeSet<CapabilityAccess> {
        &self.approved
    }

    /// The part this approval addresses.
    pub fn part(&self) -> PartKey {
        PartKey {
            part_type: self.subject.part_type(),
            part_id: self.subject.part_id().to_string(),
        }
    }
}

/// A trusted layer's approvals and update policy for ONE Extension.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrustedGrants {
    scope: TrustedScope,
    grants: BTreeMap<PartKey, PartGrant>,
    package_policy: Option<UpdatePolicy>,
    plugin_policies: BTreeMap<PartKey, UpdatePolicy>,
}

impl TrustedGrants {
    /// An empty view for `scope`: no approvals and no policy statement.
    pub fn empty(scope: TrustedScope) -> Self {
        Self {
            scope,
            grants: BTreeMap::new(),
            package_policy: None,
            plugin_policies: BTreeMap::new(),
        }
    }

    /// Read `extensions.<extra>` out of one layer's fragment document.
    ///
    /// Only this layer's own document may be passed: merging must happen before
    /// the call, because a merged document has lost the scope that decides
    /// whether the values were allowed to approve anything.
    pub fn from_document(
        document: &J,
        extra: &str,
        scope: TrustedScope,
    ) -> Result<Self, GrantError> {
        let mut view = Self::empty(scope);
        let Some(entry) = per_extra(document, extra) else {
            return Ok(view);
        };
        if let Some(raw) = entry.get(GRANTS_KEY) {
            for (part, document) in typed_part_map(raw, GRANTS_KEY)? {
                let record: GrantDocument = parse(document, GRANTS_KEY)?;
                let subject = CapabilitySubject::new(
                    extra,
                    part.part_type,
                    &part.part_id,
                    &record.publisher,
                    &record.publisher_key,
                )?;
                let binding = GrantBinding::parse(&record.revision)?;
                // An owner layer may not persist a record that outlives its
                // revision. Rejected at the parse boundary, loudly, as well as
                // structurally in `resolve_part`.
                if binding == GrantBinding::AnyRevision && scope.role == GrantRole::Owner {
                    return Err(GrantError::UnboundApproval {
                        role: GrantRole::Owner,
                        part: part.part_id,
                    });
                }
                view.grants.insert(
                    part,
                    PartGrant {
                        subject,
                        binding,
                        approved: record.approved.into_iter().collect(),
                    },
                );
            }
        }
        if let Some(raw) = entry.get(UPDATE_POLICY_KEY) {
            view.package_policy = Some(parse(raw, UPDATE_POLICY_KEY)?);
        }
        if let Some(raw) = entry.get(UPDATE_POLICY_OVERRIDES_KEY) {
            for (part, document) in typed_part_map(raw, UPDATE_POLICY_OVERRIDES_KEY)? {
                if !part.part_type.is_plugin() {
                    return Err(GrantError::Malformed {
                        key: UPDATE_POLICY_OVERRIDES_KEY.to_string(),
                        detail: format!(
                            "part type {:?} accepts no per-plugin update-policy override",
                            part.part_type
                        ),
                    });
                }
                view.plugin_policies.insert(part, parse(document, UPDATE_POLICY_OVERRIDES_KEY)?);
            }
        }
        Ok(view)
    }

    /// Add or replace one approval in memory.
    pub fn with_grant(mut self, grant: PartGrant) -> Self {
        self.grants.insert(grant.part(), grant);
        self
    }

    /// State this layer's package default update policy.
    pub fn with_package_policy(mut self, policy: UpdatePolicy) -> Self {
        self.package_policy = Some(policy);
        self
    }

    /// State this layer's policy for one registered plugin part.
    pub fn with_plugin_policy(
        mut self,
        part: PartKey,
        policy: UpdatePolicy,
    ) -> Result<Self, GrantError> {
        if !part.part_type.is_plugin() {
            return Err(GrantError::Malformed {
                key: UPDATE_POLICY_OVERRIDES_KEY.to_string(),
                detail: format!(
                    "part type {:?} accepts no per-plugin update-policy override",
                    part.part_type
                ),
            });
        }
        self.plugin_policies.insert(part, policy);
        Ok(self)
    }

    /// The layer this view was read from.
    pub fn scope(&self) -> TrustedScope {
        self.scope
    }

    /// Approvals by part.
    pub fn grants(&self) -> &BTreeMap<PartKey, PartGrant> {
        &self.grants
    }

    /// This layer's package default policy, if it stated one.
    pub fn package_policy(&self) -> Option<UpdatePolicy> {
        self.package_policy
    }

    /// This layer's per-plugin overrides.
    pub fn plugin_policies(&self) -> &BTreeMap<PartKey, UpdatePolicy> {
        &self.plugin_policies
    }

    /// Persist this view into an `extras`-rooted `(document, enforced)` pair.
    ///
    /// Written keys are **pinned**, so the reform's foundation-upward masking
    /// prevents a higher-precedence layer from overriding the approval — the
    /// ordinary precedence-and-pins rule the EX18 deliverable asks for. The
    /// previous `grants` / `update-policy-overrides` subtrees for this Extension are
    /// replaced wholesale, so a revoked approval leaves no residue.
    pub fn write_into(&self, document: &mut J, enforced: &mut Vec<String>, extra: &str) {
        let entry = per_extra_entry(document, extra);
        let mut grants = Map::new();
        for (part, grant) in &self.grants {
            typed_part_slot(&mut grants, part).insert(
                part.part_id.clone(),
                serde_json::to_value(GrantDocument {
                    publisher: grant.subject.publisher().to_string(),
                    publisher_key: grant.subject.publisher_key().to_string(),
                    revision: grant.binding.token().to_string(),
                    approved: grant.approved.iter().cloned().collect(),
                })
                .unwrap_or(J::Null),
            );
        }
        entry.insert(GRANTS_KEY.to_string(), J::Object(grants));
        match self.package_policy {
            Some(policy) => {
                entry.insert(
                    UPDATE_POLICY_KEY.to_string(),
                    serde_json::to_value(policy).unwrap_or(J::Null),
                );
            }
            None => {
                entry.remove(UPDATE_POLICY_KEY);
            }
        }
        let mut overrides = Map::new();
        for (part, policy) in &self.plugin_policies {
            typed_part_slot(&mut overrides, part).insert(
                part.part_id.clone(),
                serde_json::to_value(policy).unwrap_or(J::Null),
            );
        }
        entry.insert(
            UPDATE_POLICY_OVERRIDES_KEY.to_string(),
            J::Object(overrides),
        );
        for key in [GRANTS_KEY, UPDATE_POLICY_KEY, UPDATE_POLICY_OVERRIDES_KEY] {
            pin(enforced, &format!("extensions.{extra}.{key}"));
        }
    }

    /// Drop every approval and override that the installed revision does not
    /// actually contain.
    ///
    /// A grant survives only when the installed part exists **and** its subject
    /// matches exactly — so an approval left over for a removed part, or one
    /// naming a different publisher account/key for the same part, is discarded
    /// rather than lingering as latent authority. The install transaction
    /// applies this in the same atomic commit that moves the store, which is how
    /// the fragment never retains a grant for something that did not install.
    pub fn retain_installed(&mut self, installed: &BTreeMap<PartKey, CapabilitySubject>) {
        self.grants.retain(|part, grant| installed.get(part) == Some(&grant.subject));
        self.plugin_policies.retain(|part, _| installed.contains_key(part));
    }
}

/// Repository-supplied input: selection and denial ONLY.
///
/// This type has no field that can hold an approval, and the sole path from it
/// into resolution ([`Self::term`]) starts from the signed requested set.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RepositoryNarrowing {
    selected: Option<BTreeSet<PartKey>>,
    denied: BTreeSet<CapabilityAccess>,
}

impl RepositoryNarrowing {
    /// Impose nothing: install every part with the authority the trusted layers
    /// resolved.
    pub fn unrestricted() -> Self {
        Self::default()
    }

    /// Read `extensions.<extra>` out of a repository layer's fragment document.
    ///
    /// Every owner-only key is **rejected**, with the offending key named, so a
    /// repository that tries to approve or widen fails loudly instead of having
    /// its attempt quietly discarded. Keys owned by other Extensions projections
    /// (`enabled`, `options`, the admin disabled markers) are left alone.
    pub fn from_document(document: &J, extra: &str) -> Result<Self, GrantError> {
        let mut narrowing = Self::default();
        let Some(entry) = per_extra(document, extra) else {
            return Ok(narrowing);
        };
        for key in reserved_keys() {
            if entry.contains_key(key) {
                return Err(GrantError::RepositoryCannotApprove {
                    key: key.to_string(),
                });
            }
        }
        if let Some(raw) = entry.get(SELECT_PARTS_KEY) {
            let selected: Vec<PartKeyDocument> = parse(raw, SELECT_PARTS_KEY)?;
            narrowing.selected = Some(selected.into_iter().map(PartKey::from).collect());
        }
        if let Some(raw) = entry.get(DENY_CAPABILITIES_KEY) {
            let denied: Vec<CapabilityAccess> = parse(raw, DENY_CAPABILITIES_KEY)?;
            narrowing.denied = denied.into_iter().collect();
        }
        Ok(narrowing)
    }

    /// Restrict the install to exactly `parts`.
    pub fn selecting(mut self, parts: impl IntoIterator<Item = PartKey>) -> Self {
        self.selected = Some(parts.into_iter().collect());
        self
    }

    /// Remove `access` (and everything it covers) from every part's envelope.
    pub fn denying(mut self, access: impl IntoIterator<Item = CapabilityAccess>) -> Self {
        self.denied.extend(access);
        self
    }

    /// Whether this input keeps `part`. An unselected part is **absent**, not
    /// grant-blocked: the repository chose not to install it.
    pub fn selects(&self, part: &PartKey) -> bool {
        self.selected.as_ref().is_none_or(|set| set.contains(part))
    }

    /// Atoms this input removes.
    pub fn denied(&self) -> &BTreeSet<CapabilityAccess> {
        &self.denied
    }

    /// The narrowing term for one part: the signed request minus the deny list.
    ///
    /// Building the term from `requested` is what makes widening impossible — a
    /// deny list can only subtract, and an atom that is not requested has
    /// nowhere to enter the result from.
    pub fn term(&self, requested: &CapabilityEnvelope) -> CapabilityAuthority {
        self.term_from(requested.subject(), requested.requested())
    }

    /// The narrowing term for one subject over an arbitrary already-established
    /// `base` set.
    ///
    /// The use-time projection passes the *persisted* effective set rather than
    /// the signed request, so a repository deny list subtracts from what the
    /// owner actually approved. Widening stays impossible for the same reason it
    /// is impossible in [`Self::term`]: the result is a filter of `base`, and an
    /// atom that is not in `base` has nowhere to enter the result from.
    pub(crate) fn term_from(
        &self,
        subject: &CapabilitySubject,
        base: &BTreeSet<CapabilityAccess>,
    ) -> CapabilityAuthority {
        CapabilityAuthority::new(
            subject.clone(),
            base.iter()
                .filter(|access| !self.denied.iter().any(|deny| deny.covers(access)))
                .cloned(),
        )
    }
}

/// What each runtime declares it can actually confine for a part.
///
/// A part with no declaration is UNSUPPORTED and resolves to an empty effective
/// envelope: a missing runtime is never read as "unrestricted". This type is a
/// declaration of what a runtime *can confine*, not proof that one exists; it is
/// an input to install-time resolution and, through
/// [`crate::runtime_grant_projection`], to every use-time re-check, where
/// withdrawing a declaration narrows the live grant just like any other term.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RuntimeSupport {
    parts: BTreeMap<PartKey, BTreeSet<CapabilityAccess>>,
}

impl RuntimeSupport {
    /// No runtime support at all (every part resolves empty).
    pub fn none() -> Self {
        Self::default()
    }

    /// Declare the exact atoms a runtime can confine for `part`.
    pub fn declare(
        mut self,
        part: PartKey,
        access: impl IntoIterator<Item = CapabilityAccess>,
    ) -> Self {
        self.parts.insert(part, access.into_iter().collect());
        self
    }

    /// Declare that the runtime confines everything `envelope` requests.
    ///
    /// A real runtime adapter must enumerate what it implements; this is the
    /// explicit "this runtime supports this part completely" statement a caller
    /// makes when that is genuinely true.
    pub fn declare_supporting_all_of(self, envelope: &CapabilityEnvelope) -> Self {
        let part = PartKey {
            part_type: envelope.subject().part_type(),
            part_id: envelope.subject().part_id().to_string(),
        };
        self.declare(part, envelope.requested().iter().cloned())
    }

    fn term(&self, requested: &CapabilityEnvelope, part: &PartKey) -> CapabilityAuthority {
        self.term_for(requested.subject(), part)
    }

    /// The runtime term for one part of one subject.
    ///
    /// The use-time projection has no signed envelope to take the subject from —
    /// deliberately, since taking it from the publisher's manifest is exactly
    /// what this slice removes — so it supplies the subject rebuilt from the
    /// persisted install record instead. Both paths build the same term.
    pub(crate) fn term_for(
        &self,
        subject: &CapabilitySubject,
        part: &PartKey,
    ) -> CapabilityAuthority {
        CapabilityAuthority::new(
            subject.clone(),
            self.parts.get(part).into_iter().flatten().cloned(),
        )
    }
}

/// Why an owner/administrator approval did or did not apply to this revision.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApprovalStatus {
    /// No record exists for this part in that layer.
    Absent,
    /// A record exists but is bound to a different revision or subject, so it
    /// contributes nothing. Consent is never inherited across revisions.
    Inapplicable {
        /// The revision the stored record was approved for.
        recorded_revision: String,
    },
    /// The record applies to exactly this subject and revision.
    Active,
}

/// The management plane's resolved state for one part of one revision.
///
/// `Granted` reports that authorization resolved completely; it is not a claim
/// that a runtime loaded the part, and it does not survive a later revocation —
/// [`crate::runtime_grant_projection`] recomputes this state from the persisted
/// record on every brokered use.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PartGrantState {
    /// Every required scope is effective.
    Granted,
    /// A required scope is missing: installed, recorded, and not loadable.
    GrantBlocked,
    /// Repository selection excluded this part; it is absent, not inert.
    NotSelected,
}

/// One part's complete, explainable resolution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedPart {
    /// Typed part identity.
    pub part: PartKey,
    /// Full subject, including publisher account and key.
    pub subject: CapabilitySubject,
    /// Revision the resolution is bound to.
    pub revision: String,
    /// Management-plane state.
    pub state: PartGrantState,
    /// `requested ∩ owner ∩ admin ceiling ∩ runtime ∩ repository narrowing`.
    pub effective: CapabilityAuthority,
    /// The signed request's mandatory scopes, i.e. the scopes this resolution
    /// was judged against. Persisted alongside `effective` so a later use-time
    /// re-check knows which of the surviving atoms the part cannot run without;
    /// see [`crate::runtime_grant_projection`].
    pub required: BTreeSet<CapabilityAccess>,
    /// Required scopes not fully covered by `effective`.
    pub missing_required: BTreeSet<CapabilityAccess>,
    /// Whether the owner's stored approval applied to this revision.
    pub owner_approval: ApprovalStatus,
    /// Whether an administrator ceiling record applied to this revision.
    pub admin_ceiling: ApprovalStatus,
}

/// Resolve one part's effective envelope from all four authority terms plus the
/// repository's narrowing.
///
/// `revision` is the candidate's verified content hash. Owner and administrator
/// records that name any other revision, or a different subject, are treated as
/// inert rather than as an error: an Extension may legitimately be updated while old
/// approvals are still on disk, and silently *applying* them would be the bug.
pub fn resolve_part(
    requested: &CapabilityEnvelope,
    revision: &str,
    owner: &TrustedGrants,
    admin: &TrustedGrants,
    repository: &RepositoryNarrowing,
    runtime: &RuntimeSupport,
) -> Result<ResolvedPart, GrantError> {
    if owner.scope.role != GrantRole::Owner {
        return Err(GrantError::RoleMismatch {
            expected: GrantRole::Owner,
            found: owner.scope.role,
        });
    }
    if admin.scope.role != GrantRole::Administrator {
        return Err(GrantError::RoleMismatch {
            expected: GrantRole::Administrator,
            found: admin.scope.role,
        });
    }
    let revision = revision_id(revision)?;
    let subject = requested.subject().clone();
    let part = PartKey {
        part_type: subject.part_type(),
        part_id: subject.part_id().to_string(),
    };
    // Structural backstop for the parse-time check in `from_document`: an owner
    // view assembled in memory must not smuggle in a record that outlives its
    // revision either. Checked across the whole view, not just this part, so an
    // unbound owner record can never sit latent behind a part that happens not
    // to be resolved today.
    if let Some((unbound, _)) = owner
        .grants
        .iter()
        .find(|(_, grant)| grant.binding == GrantBinding::AnyRevision)
    {
        return Err(GrantError::UnboundApproval {
            role: GrantRole::Owner,
            part: unbound.part_id.clone(),
        });
    }
    let empty = CapabilityAuthority::new(subject.clone(), []);

    let (owner_status, owner_term) = applicable(owner, &part, &subject, &revision);
    let (admin_status, admin_limit) = applicable(admin, &part, &subject, &revision);
    // Asymmetry by design: an absent owner approval denies, an absent
    // administrator record imposes no ceiling (see `GrantRole`).
    //
    // An administrator record bound to ANOTHER revision is inapplicable and
    // therefore imposes no ceiling either. That is the correct reading of a
    // record that names one revision — but it used to be the *only* reading
    // available, which made every ceiling lapse on update. An administrator who
    // means "never more than this, whatever ships next" records the ceiling
    // with `GrantBinding::AnyRevision` (`PartGrant::ceiling`), which stays
    // `Active` here at every revision of the same subject. Either way the term
    // is intersected, so the administrator tier can only ever restrict.
    let admin_term = match admin_status {
        ApprovalStatus::Active => admin_limit.unwrap_or_else(|| empty.clone()),
        _ => CapabilityAuthority::new(subject.clone(), requested.requested().iter().cloned()),
    };
    let owner_term = owner_term.unwrap_or(empty);

    if !repository.selects(&part) {
        return Ok(ResolvedPart {
            part,
            subject: subject.clone(),
            revision,
            state: PartGrantState::NotSelected,
            effective: CapabilityAuthority::new(subject, []),
            required: requested.required().clone(),
            missing_required: BTreeSet::new(),
            owner_approval: owner_status,
            admin_ceiling: admin_status,
        });
    }

    let runtime_term = runtime.term(requested, &part);
    let repository_term = repository.term(requested);
    let ResolvedCapabilities {
        effective,
        missing_required,
    } = resolve_capabilities_with(
        requested,
        &[&owner_term, &admin_term, &runtime_term, &repository_term],
    )?;
    Ok(ResolvedPart {
        part,
        subject,
        revision,
        state: if missing_required.is_empty() {
            PartGrantState::Granted
        } else {
            PartGrantState::GrantBlocked
        },
        effective,
        required: requested.required().clone(),
        missing_required,
        owner_approval: owner_status,
        admin_ceiling: admin_status,
    })
}

/// The effective update policy for one part, applying ordinary precedence and
/// the administrator ceiling.
///
/// Absence is the safe default (`only-manual-update`), and the administrator
/// tier can only make the policy *more* restrictive — an administrator ceiling
/// that widened an owner's delegation would be the same widening hole the
/// repository invariant closes.
pub fn effective_update_policy(
    part: Option<&PartKey>,
    owner: &TrustedGrants,
    admin: &TrustedGrants,
) -> UpdatePolicy {
    let pick = |view: &TrustedGrants| -> Option<UpdatePolicy> {
        part.filter(|key| key.part_type.is_plugin())
            .and_then(|key| view.plugin_policies.get(key).copied())
            .or(view.package_policy)
    };
    // An owner that states no policy gets the most restrictive default. An
    // administrator that states none imposes no ceiling, as an absent
    // administrator record never does (see `GrantRole`).
    let owner_policy = pick(owner).unwrap_or_default();
    match pick(admin) {
        Some(admin_policy) if restrictiveness(admin_policy) < restrictiveness(owner_policy) => {
            admin_policy
        }
        _ => owner_policy,
    }
}

/// Lower is more restrictive; `only-manual-update` is the floor.
fn restrictiveness(policy: UpdatePolicy) -> u8 {
    match policy {
        UpdatePolicy::OnlyManualUpdate => 0,
        UpdatePolicy::AutoUpdateOnlyWithTheSameCapabilities => 1,
        UpdatePolicy::AutoUpdateAlways => 2,
    }
}

/// Decide whether a stored record applies to this exact subject and revision.
pub(crate) fn applicable(
    view: &TrustedGrants,
    part: &PartKey,
    subject: &CapabilitySubject,
    revision: &str,
) -> (ApprovalStatus, Option<CapabilityAuthority>) {
    match view.grants.get(part) {
        None => (ApprovalStatus::Absent, None),
        Some(grant) if grant.subject != *subject || !grant.binding.applies_to(revision) => (
            ApprovalStatus::Inapplicable {
                recorded_revision: grant.binding.token().to_string(),
            },
            None,
        ),
        Some(grant) => (
            ApprovalStatus::Active,
            Some(CapabilityAuthority::new(
                subject.clone(),
                grant.approved.iter().cloned(),
            )),
        ),
    }
}

/// Fail-closed persistence/authority failures, never an honestly empty grant.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum GrantError {
    /// A repository layer tried to approve or widen. It may only narrow/select.
    #[error(
        "repository configuration may narrow or select, but never approve or widen: \
         '{key}' is an owner-only key"
    )]
    RepositoryCannotApprove {
        /// The owner-only key that was attempted.
        key: String,
    },
    /// An ambient or command-line layer is not a durable, auditable approval.
    #[error("configuration scope {0:?} cannot carry a durable capability approval")]
    UntrustedApprovalScope(Scope),
    /// A record that applies to every revision was found in a layer that is not
    /// allowed to hold one. Only an administrator ceiling may outlive a
    /// revision; an owner approval that did would inherit consent for bytes the
    /// approver never saw.
    #[error(
        "a {role:?} layer may not record an approval that applies to every revision: \
         '{part}' is bound to '*'"
    )]
    UnboundApproval {
        /// Role of the offending layer.
        role: GrantRole,
        /// Part the offending record names.
        part: String,
    },
    /// An owner view was supplied where a ceiling was required, or vice versa.
    #[error("expected a {expected:?} grant layer, got {found:?}")]
    RoleMismatch {
        /// Role the resolver required.
        expected: GrantRole,
        /// Role the supplied view actually carries.
        found: GrantRole,
    },
    /// A persisted value does not parse under the strict projection.
    #[error("malformed '{key}' in the extras fragment: {detail}")]
    Malformed {
        /// Offending key.
        key: String,
        /// Strict-parser diagnostic.
        detail: String,
    },
    /// A revision identifier is not a content hash.
    #[error("expected a 32-byte hexadecimal revision identifier")]
    Revision,
    /// Typed capability identity/scope failure.
    #[error(transparent)]
    Capability(#[from] CapabilityError),
}

/// Strict on-disk shape of one approval. Unknown fields fail closed.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct GrantDocument {
    publisher: String,
    publisher_key: String,
    revision: String,
    approved: Vec<CapabilityAccess>,
}

/// Strict on-disk shape of a part reference in a repository selection.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct PartKeyDocument {
    part_type: PartType,
    part_id: String,
}

impl From<PartKeyDocument> for PartKey {
    fn from(value: PartKeyDocument) -> Self {
        Self {
            part_type: value.part_type,
            part_id: value.part_id,
        }
    }
}

fn revision_id(value: &str) -> Result<String, GrantError> {
    if value.len() != 64 || !value.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err(GrantError::Revision);
    }
    Ok(value.to_ascii_lowercase())
}

fn per_extra<'a>(document: &'a J, extra: &str) -> Option<&'a Map<String, J>> {
    document.get("extensions")?.get(extra)?.as_object()
}

fn parse<T: serde::de::DeserializeOwned>(value: &J, key: &str) -> Result<T, GrantError> {
    serde_json::from_value(value.clone()).map_err(|error| GrantError::Malformed {
        key: key.to_string(),
        detail: error.to_string(),
    })
}

/// Flatten a `<part-type>.<part-id>` two-level object into typed part keys.
fn typed_part_map<'a>(value: &'a J, key: &str) -> Result<Vec<(PartKey, &'a J)>, GrantError> {
    let malformed = |detail: String| GrantError::Malformed {
        key: key.to_string(),
        detail,
    };
    let outer = value
        .as_object()
        .ok_or_else(|| malformed("expected a part-type keyed object".into()))?;
    let mut flattened = Vec::new();
    for (part_type, inner) in outer {
        let part_type: PartType = serde_json::from_value(J::String(part_type.clone()))
            .map_err(|error| malformed(error.to_string()))?;
        let inner = inner
            .as_object()
            .ok_or_else(|| malformed("expected a part-id keyed object".into()))?;
        for (part_id, document) in inner {
            flattened.push((
                PartKey {
                    part_type,
                    part_id: part_id.clone(),
                },
                document,
            ));
        }
    }
    Ok(flattened)
}

/// The `<part-type>` slot of a two-level object, created on demand.
fn typed_part_slot<'a>(outer: &'a mut Map<String, J>, part: &PartKey) -> &'a mut Map<String, J> {
    let part_type = serde_json::to_value(part.part_type)
        .ok()
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_else(|| format!("{:?}", part.part_type));
    outer
        .entry(part_type)
        .or_insert_with(|| J::Object(Map::new()))
        .as_object_mut()
        .expect("part-type slot is an object")
}

fn pin(enforced: &mut Vec<String>, key: &str) {
    if !enforced.iter().any(|existing| existing == key) {
        enforced.push(key.to_string());
    }
}

/// Write the typed per-part install state into the fragment (used by the atomic
/// install transaction; exposed so the same projection has one definition).
///
/// Each row records the resolved `effective` authority, the `required` scopes
/// the resolution was judged against and the `missing-required` remainder.
/// Recording *which* atoms are mandatory is what lets
/// [`crate::runtime_grant_projection`] decide, after a later revocation,
/// whether the part is still loadable at all instead of guessing.
///
/// `required` is the publisher's mandatory set verbatim, so it is NOT in
/// general a subset of `effective ∪ missing-required`:
///
/// - For a part this install actually resolved, every required atom is
///   *covered by* `effective` or listed in `missing-required` — but "covered
///   by" is the lattice order, not set membership, so a required subtree may be
///   recorded here while only its broader parent appears in `effective`.
/// - For a part the repository DESELECTED, nothing was resolved at all:
///   `effective` and `missing-required` are both empty while `required` still
///   names the publisher's mandatory scopes.
///
/// What it can never contain is an OPTIONAL request. Requiredness is decided by
/// the signed manifest, so a facility the owner declined stays absent from every
/// column of this row — the privacy property the install transaction owes the
/// owner's document is unaffected by recording requiredness.
///
/// Each row also records the part's canonical **request** and **content**
/// digests taken from `snapshot`, which is what lets
/// [`crate::update::installed_revision`] rebuild the installed
/// [`crate::update_policy::ExtensionRevision`] from this record instead of trusting
/// a caller's idea of what is installed. Digests rather than the envelopes
/// themselves: see [`crate::update_policy::PartRevision`] for why the owner's
/// own document must not accumulate the publisher's withheld optional requests.
///
/// A part with no row in `snapshot` is refused, because a record missing a
/// part's digests would later rebuild as a *different* installed artifact.
pub(crate) fn write_part_states(
    document: &mut J,
    enforced: &mut Vec<String>,
    extra: &str,
    parts: &[ResolvedPart],
    snapshot: &ExtensionRevision,
) -> Result<(), GrantError> {
    let entry = per_extra_entry(document, extra);
    let mut states = Map::new();
    for part in parts {
        let revision = snapshot.parts().get(&part.part).ok_or_else(|| GrantError::Malformed {
            key: PARTS_KEY.to_string(),
            detail: format!(
                "the artifact snapshot has no entry for installed part {:?}",
                part.part
            ),
        })?;
        let record = serde_json::json!({
            "state": part.state,
            "revision": part.revision,
            "requests-digest": revision.requests_digest(),
            "content-digest": revision.content_digest(),
            "effective": part.effective.access().iter().collect::<Vec<_>>(),
            "required": part.required.iter().collect::<Vec<_>>(),
            "missing-required": part.missing_required.iter().collect::<Vec<_>>(),
        });
        typed_part_slot(&mut states, &part.part).insert(part.part.part_id.clone(), record);
    }
    entry.insert(PARTS_KEY.to_string(), J::Object(states));
    pin(enforced, &format!("extensions.{extra}.{PARTS_KEY}"));
    Ok(())
}

/// Write the installed-revision record.
pub(crate) fn write_installed(
    document: &mut J,
    enforced: &mut Vec<String>,
    extra: &str,
    record: &J,
) {
    per_extra_entry(document, extra).insert(INSTALLED_KEY.to_string(), record.clone());
    pin(enforced, &format!("extensions.{extra}.{INSTALLED_KEY}"));
}
