// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The one admission path (`specs/Execution-Profiles.md` § "Admission";
//! campaign milestone WA5).
//!
//! Every launch the server performs — `POST /api/v1/tasks` from any client, a
//! schedule occurrence, a delegated agent's session, an SDK sub-session, a
//! durable session operation — is admitted here:
//!
//! 1. **Resolve** the launch's settings to one contract: the named execution
//!    profile (its configuration layers in the launch's organization, team and
//!    workspace scope, or a pinned published revision), the launch's explicit
//!    overrides and its inline fields, exactly as a preview resolves them
//!    ([`ah_execution_profiles::resolve_contract`]). A child launch is
//!    narrowed from its parent's sealed contract instead
//!    ([`ah_execution_profiles::admission::child_contract`]).
//! 2. **Authorize** it against what holds now: the workspace must be one of
//!    the caller's team and not unenrolled; the sandbox profile must resolve
//!    in the catalog (it is pinned to its revision); an untrusted-tier layer
//!    may not have set a confinement field; the dependency closure the
//!    workspace's materializer plans (purely, from the recorded resolution
//!    snapshot) must lie within the repository grant, and its credentials
//!    must be released by the contract. Placement (fleet assignment and the
//!    executor feature matcher) and spending rights (the spend ceiling and
//!    its reservation) are authorized by the launch paths that already own
//!    them, on the request this module rebuilds from the contract, before
//!    anything is created.
//! 3. **Persist** the sealed contract ([`PreparedLaunch::persist`]) before
//!    anything is dispatched: before the task row exists, before a session is
//!    published to the executor's cache. A retry with the same idempotency key
//!    recovers the contract it was admitted with, never re-reading changed
//!    defaults.
//!
//! At **dispatch** the executor re-checks the grants in force
//! ([`reauthorize`]): a grant revoked while the launch waited refuses it, and
//! the persisted contract — a record of what was admitted — does not revive
//! it.

use std::collections::BTreeMap;

use ah_config_types::execution_profiles::ExecutionProfileBody;
use ah_config_types::sandbox_profiles::{EffectiveConfig, SandboxProfileCatalog};
use ah_execution_profiles::admission::{
    PolicyPin, SealInputs, SealedContract, child_contract, policy_revision, revoked_grants, seal,
    verify_stored,
};
use ah_execution_profiles::catalog::ResolvedProfile;
use ah_execution_profiles::db::StoredRevisions;
use ah_execution_profiles::merge::{Contribution, Merged};
use ah_execution_profiles::narrow::ParentUsage;
use ah_execution_profiles::normalize::AnonymousProfile;
use ah_execution_profiles::preview::{
    ClosurePlanner, RevisionSource, WorkspaceRef, WorkspaceSourceRevision,
};
use ah_execution_profiles::{ExecutionProfileCatalog, LaunchSettings, resolve_contract};
use ah_local_db::{
    CatalogWorkspace, ContractInsertOutcome, Database, EnrollmentState, ExecutionContracts,
    NewContract, StoredContract, WorkspaceCatalog,
};
use ah_rest_api_contract::{
    ContractLaunchSlot, DiagnosticCode, ExecutionContract, ExecutionContractRecord,
    FieldDiagnostic, FieldOrigin, LaunchCaller, LaunchCallerKind, LaunchExecutionProfile,
    PinnedSandboxProfile, PreviewWorkspace,
};

use crate::config::{DbLayerSelectors, resolve_database_configuration};
use crate::error::{ServerError, ServerResult};
use crate::state::AppState;

/// The team key of an organization-level contract.
const ORG_LEVEL: &str = "";

/// Who a launch is admitted for: its organization, the team it runs under
/// (`None`: the organization level) and the principal that launched it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdmissionScope {
    /// The organization.
    pub org_id: String,
    /// The team, when the launch runs under one.
    pub team_id: Option<String>,
    /// The launching user, when one is known.
    pub principal: Option<String>,
}

/// What the contract is admitted for: the task, and for a child launch its
/// session and parent contract.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LaunchSubject {
    /// The task.
    pub task_id: Option<String>,
    /// The session of a child launch.
    pub session_id: Option<String>,
    /// The contract a child launch is narrowed from.
    pub parent_contract_id: Option<String>,
}

/// One launch to admit.
#[derive(Clone, Debug)]
pub struct LaunchSpec {
    /// Who launched it.
    pub caller: LaunchCaller,
    /// What it is admitted for.
    pub subject: LaunchSubject,
    /// The launch's idempotency key, when it sent one.
    pub idempotency_key: Option<String>,
    /// `sha256:` of the request the key came with: a key reused for another
    /// request is a conflict, not a replay.
    pub request_digest: Option<String>,
    /// The profile it names and its explicit overrides.
    pub selection: Option<LaunchExecutionProfile>,
    /// Its inline fields.
    pub inline: Option<AnonymousProfile>,
    /// The workspace whose DB configuration layer the profile resolves in.
    pub scope_workspace: Option<String>,
    /// For a child launch: what it narrows.
    pub child: Option<ChildSpec>,
    /// The binding that started the launch (a child's is its parent's): its
    /// budget ledger must admit it ([`crate::binding_ledger`]).
    pub binding: Option<String>,
    /// The launching executor's configured credential accounts (`RAR6`), as
    /// labels only -- [`ConfiguredAccount`] is `{ agent, name, provider }` and
    /// carries no secret material, so reporting the inventory never puts a
    /// credential on the server.
    ///
    /// `None` means the caller reported none, and the repository LLM policy is
    /// then left unresolved exactly as before: with an empty inventory no
    /// account could be bound and every governed repository would read as
    /// refused, which is worse than not answering.
    pub configured_accounts: Option<Vec<ah_credentials::routing::ConfiguredAccount>>,
}

/// A child launch: the parent's contract, what the parent used, and what the
/// child asks for.
#[derive(Clone, Debug)]
pub struct ChildSpec {
    /// The parent's sealed contract.
    pub parent: ExecutionContract,
    /// What the parent used so far.
    pub usage: ParentUsage,
    /// What the child asks for (narrowing only).
    pub body: ExecutionProfileBody,
    /// The request field the child's own settings came from, for origins
    /// (`SpawnSessionRequest.execution`).
    pub origin_field: String,
    /// The launch slot it took from the parent's sub-session envelope.
    pub launch_slot: Option<ContractLaunchSlot>,
}

/// A contract that was admitted and persisted.
#[derive(Clone, Debug, PartialEq)]
pub struct AdmittedContract {
    /// The record identity (`ctr_…`).
    pub id: String,
    /// The content address.
    pub digest: String,
    /// The contract.
    pub contract: ExecutionContract,
    /// The stored row.
    pub stored: StoredContract,
}

impl AdmittedContract {
    /// Read a stored row back, verifying the document against its digest.
    pub fn from_stored(stored: StoredContract) -> Result<Self, String> {
        let contract = verify_stored(&stored.digest, &stored.document)?;
        Ok(Self {
            id: stored.contract_id.clone(),
            digest: stored.digest.clone(),
            contract,
            stored,
        })
    }

    /// Whether this contract was narrowed from a parent contract: admitted
    /// for a sub-session an SDK program or the task graph spawned
    /// (`sub-session`) or for a durable operation's session (`operation`), or
    /// recording the contract it was narrowed from. Such a launch is a
    /// sub-session by construction, which works where its spawner placed it
    /// (`specs/Workspace-Repositories.md` § "Server-side preparation under
    /// the admitted contract").
    ///
    /// Only a positive record counts: a caller kind this server cannot read
    /// is not taken for a sub-session, so an unreadable row never exempts a
    /// session from the preparation its contract calls for.
    pub fn is_narrowed_from_parent(&self) -> bool {
        self.stored.parent_contract_id.is_some()
            || matches!(
                LaunchCallerKind::parse(&self.stored.caller_kind),
                Some(LaunchCallerKind::SubSession | LaunchCallerKind::Operation)
            )
    }

    /// The wire record.
    pub fn record(&self) -> ExecutionContractRecord {
        ExecutionContractRecord {
            id: self.id.clone(),
            digest: self.digest.clone(),
            contract: self.contract.clone(),
            origins: serde_json::from_str(&self.stored.origins).unwrap_or_default(),
            caller: LaunchCaller {
                kind: LaunchCallerKind::parse(&self.stored.caller_kind)
                    .unwrap_or(LaunchCallerKind::Manual),
                reference: self.stored.caller_ref.clone(),
            },
            task_id: self.stored.task_id.clone(),
            session_id: self.stored.session_id.clone(),
            parent_contract_id: self.stored.parent_contract_id.clone(),
            idempotency_key: self.stored.idempotency_key.clone(),
            binding: self.stored.binding.clone(),
            created_at: self.stored.created_at.clone(),
        }
    }
}

/// A launch admitted and sealed, not yet persisted. The launch path finishes
/// its own authorization (placement, spending) on [`Self::body`], then calls
/// [`Self::persist`] before it creates anything.
#[derive(Clone, Debug)]
pub struct PreparedLaunch {
    spec: LaunchSpec,
    scope: AdmissionScope,
    sealed: SealedContract,
    origins: BTreeMap<String, Vec<FieldOrigin>>,
    /// The resolved fields, in resolution order (not the sealed normalized
    /// order): what the launch's request is rebuilt from.
    pub body: ExecutionProfileBody,
}

/// The outcome of admitting a launch.
#[derive(Clone, Debug)]
pub enum Admission {
    /// Admitted; persist it before dispatch.
    Prepared(Box<PreparedLaunch>),
    /// The idempotency key already has a contract: the launch is a retry and
    /// runs under the contract it was admitted with.
    Replay(Box<AdmittedContract>),
}

impl PreparedLaunch {
    /// The sealed contract.
    pub fn contract(&self) -> &ExecutionContract {
        &self.sealed.contract
    }

    /// Its digest.
    pub fn digest(&self) -> &str {
        &self.sealed.digest
    }

    /// Persist the contract before dispatch. `task_id` and `session_id`, when
    /// given, replace the spec's subject (a task id generated after
    /// admission). Returns the stored contract and whether this call stored
    /// it: a concurrent launch with the same idempotency key that persisted
    /// first wins, and its contract is returned instead.
    pub async fn persist(
        self,
        db: &Database,
        task_id: Option<&str>,
        session_id: Option<&str>,
    ) -> ServerResult<(AdmittedContract, bool)> {
        let contract_id = format!("ctr_{}", uuid::Uuid::new_v4().simple());
        let origins = serde_json::to_string(&self.origins)
            .map_err(|error| ServerError::Internal(format!("encode origins: {error}")))?;
        let task_id = task_id.map(str::to_string).or(self.spec.subject.task_id.clone());
        let session_id = session_id.map(str::to_string).or(self.spec.subject.session_id.clone());
        let new = NewContract {
            contract_id: &contract_id,
            team_key: self.scope.team_id.as_deref().unwrap_or(ORG_LEVEL),
            digest: &self.sealed.digest,
            document: &self.sealed.canonical_json,
            origins: &origins,
            caller_kind: self.spec.caller.kind.as_str(),
            caller_ref: self.spec.caller.reference.as_deref(),
            task_id: task_id.as_deref(),
            session_id: session_id.as_deref(),
            parent_contract_id: self.spec.subject.parent_contract_id.as_deref(),
            idempotency_key: self.spec.idempotency_key.as_deref(),
            request_digest: self.spec.request_digest.as_deref(),
            principal: self.scope.principal.as_deref(),
            scope_workspace: self.spec.scope_workspace.as_deref(),
            binding: self.spec.binding.as_deref(),
        };
        let mut tx = db.begin_tenant_tx(&self.scope.org_id).await?;
        let outcome = ExecutionContracts::insert(tx.as_mut(), &self.scope.org_id, &new).await?;
        tx.commit().await.map_err(|error| ServerError::Database(error.into()))?;
        match outcome {
            ContractInsertOutcome::Inserted(stored) => Ok((
                AdmittedContract::from_stored(stored).map_err(ServerError::Internal)?,
                true,
            )),
            ContractInsertOutcome::IdempotencyKeyTaken(stored) => {
                check_same_request(&stored, &self.scope, self.spec.request_digest.as_deref())?;
                Ok((
                    AdmittedContract::from_stored(stored).map_err(ServerError::Internal)?,
                    false,
                ))
            }
            ContractInsertOutcome::SubjectTaken(stored) => Err(ServerError::Conflict(format!(
                "{} already has an execution contract ({})",
                stored
                    .session_id
                    .as_deref()
                    .map(|s| format!("session {s}"))
                    .or_else(|| stored.task_id.as_deref().map(|t| format!("task {t}")))
                    .unwrap_or_default(),
                stored.contract_id
            ))),
        }
    }
}

/// Whether a contract found under an idempotency key may answer this launch.
///
/// A key belongs to the principal that used it, in its team: the unique index
/// is per organization, so without this check a member of another team (or
/// another member of the same one) who sent the same key and body would be
/// answered with that launch's task. Such a key is a conflict whose answer
/// names neither the launch nor its contract. The same principal reusing its
/// key for a different request is a conflict too.
fn check_same_request(
    stored: &StoredContract,
    scope: &AdmissionScope,
    request_digest: Option<&str>,
) -> ServerResult<()> {
    let team_key = scope.team_id.as_deref().unwrap_or(ORG_LEVEL);
    if stored.team_key != team_key || stored.principal != scope.principal {
        return Err(ServerError::Conflict(
            "the idempotency key is already in use by another launch; use a new key for a new \
             launch"
                .to_string(),
        ));
    }
    if stored.request_digest.as_deref() != request_digest {
        return Err(ServerError::Conflict(format!(
            "the idempotency key {} was used for a different request (contract {}); use a new \
             key for a new launch",
            stored.idempotency_key.as_deref().unwrap_or_default(),
            stored.contract_id
        )));
    }
    Ok(())
}

/// `sha256:` of a request's canonical JSON, for idempotency checks.
pub fn request_digest(value: &serde_json::Value) -> String {
    let canonical = ah_domain_types::canonical_json::canonicalize(value).unwrap_or_default();
    ah_domain_types::canonical_json::sha256_address(canonical.as_bytes())
}

/// The contract stored under an idempotency key, if any.
pub async fn by_idempotency_key(
    db: &Database,
    org_id: &str,
    key: &str,
) -> ServerResult<Option<AdmittedContract>> {
    let mut tx = db.begin_tenant_tx(org_id).await?;
    let stored = ExecutionContracts::by_idempotency_key(tx.as_mut(), org_id, key).await?;
    tx.commit().await.map_err(|error| ServerError::Database(error.into()))?;
    stored
        .map(AdmittedContract::from_stored)
        .transpose()
        .map_err(ServerError::Internal)
}

/// The contract a session launches under: its own (a child launch's), else
/// its task's. `None` for a launch admitted before contracts existed.
pub async fn contract_for_launch(
    db: &Database,
    org_id: &str,
    session_id: &str,
    task_id: Option<&str>,
) -> Result<Option<AdmittedContract>, String> {
    let read = async {
        let mut tx = db.begin_tenant_tx(org_id).await?;
        let mut stored = ExecutionContracts::for_session(tx.as_mut(), org_id, session_id).await?;
        if stored.is_none() {
            if let Some(task_id) = task_id {
                stored = ExecutionContracts::for_task(tx.as_mut(), org_id, task_id).await?;
            }
        }
        tx.commit().await?;
        Ok::<_, ah_local_db::Error>(stored)
    };
    let stored = read.await.map_err(|error| format!("read the execution contract: {error}"))?;
    stored.map(AdmittedContract::from_stored).transpose()
}

/// The task's own contract.
pub async fn contract_for_task(
    db: &Database,
    org_id: &str,
    task_id: &str,
) -> ServerResult<Option<AdmittedContract>> {
    let mut tx = db.begin_tenant_tx(org_id).await?;
    let stored = ExecutionContracts::for_task(tx.as_mut(), org_id, task_id).await?;
    tx.commit().await.map_err(|error| ServerError::Database(error.into()))?;
    stored
        .map(AdmittedContract::from_stored)
        .transpose()
        .map_err(ServerError::Internal)
}

/// The workspace a contract names, found in the scope's team by identity or
/// name, with whether it still holds.
async fn find_workspace(
    db: &Database,
    scope: &AdmissionScope,
    name_or_id: &str,
) -> Result<CatalogWorkspace, String> {
    let read = async {
        let mut tx = db.begin_tenant_tx(&scope.org_id).await?;
        let list =
            WorkspaceCatalog::list(tx.as_mut(), &scope.org_id, scope.team_id.as_deref()).await?;
        tx.commit().await?;
        Ok::<_, ah_local_db::Error>(list)
    };
    let workspaces = read
        .await
        .map_err(|error| format!("cannot read the workspace catalog: {error}"))?;
    workspaces
        .iter()
        .find(|w| w.uid == name_or_id)
        .or_else(|| workspaces.iter().find(|w| w.name == name_or_id))
        .cloned()
        .ok_or_else(|| format!("no workspace {name_or_id} in this team (by identity or name)"))
}

fn workspace_ref(found: &CatalogWorkspace) -> WorkspaceRef {
    WorkspaceRef {
        id: found.uid.clone(),
        name: found.name.clone(),
        source: found.enrollment.source.as_ref().and_then(|source| source.revision.clone()).map(
            |revision| WorkspaceSourceRevision {
                repository: None,
                commit: Some(revision.clone()),
                revision,
            },
        ),
        materializer: found
            .enrollment
            .source
            .as_ref()
            .and_then(|source| source.materializer.clone()),
    }
}

/// The configuration pins in force, as the policy revision records them.
fn policy_pins(resolved: &config_core::Resolved) -> Vec<PolicyPin> {
    resolved
        .provenance
        .pinned_by
        .iter()
        .map(|(key, scope)| {
            let value = key
                .split('.')
                .try_fold(&resolved.json, |node, part| node.get(part))
                .cloned()
                .unwrap_or(serde_json::Value::Null);
            PolicyPin::new(key.clone(), scope.policy_tag(), &value)
        })
        .collect()
}

async fn resolve_scope_config(
    db: &Database,
    scope: &AdmissionScope,
    workspace: Option<&str>,
) -> Result<config_core::Resolved, String> {
    resolve_database_configuration(
        db,
        &DbLayerSelectors {
            org_id: &scope.org_id,
            team_key: scope.team_id.as_deref(),
            workspace_key: workspace,
            repo_key: None,
        },
    )
    .await
    .map_err(|error| format!("cannot resolve configuration: {error}"))
}

/// The profile a selection names: its live layers, or the pinned revision.
async fn selected_profile(
    db: &Database,
    scope: &AdmissionScope,
    config: &EffectiveConfig,
    selection: &LaunchExecutionProfile,
    diagnostics: &mut Vec<FieldDiagnostic>,
) -> (Option<ResolvedProfile>, Option<String>) {
    if let Some(revision) = &selection.revision {
        let source = StoredRevisions::new(db, &scope.org_id, scope.team_id.as_deref());
        match source.revision(revision).await {
            Ok(Some((name, document))) => {
                if selection.profile.as_ref().is_some_and(|named| named != &name) {
                    diagnostics.push(FieldDiagnostic::error(
                        "executionProfile.revision",
                        DiagnosticCode::UnknownRevision,
                        format!(
                            "revision {revision} was published from profile {name}, not {}",
                            selection.profile.as_deref().unwrap_or_default()
                        ),
                        Vec::new(),
                    ));
                }
                let contribution = Contribution::from_body(
                    FieldOrigin::Revision {
                        revision: revision.clone(),
                    },
                    &document.fields,
                );
                return (
                    Some(ResolvedProfile {
                        name,
                        merged: Merged::of(&[contribution]),
                        diagnostics: Vec::new(),
                    }),
                    Some(revision.clone()),
                );
            }
            Ok(None) => diagnostics.push(FieldDiagnostic::error(
                "executionProfile.revision",
                DiagnosticCode::UnknownRevision,
                format!("no published revision {revision} in this team"),
                Vec::new(),
            )),
            Err(message) => diagnostics.push(FieldDiagnostic::error(
                "executionProfile.revision",
                DiagnosticCode::UnknownRevision,
                message,
                Vec::new(),
            )),
        }
        return (None, None);
    }
    if let Some(name) = &selection.profile {
        match ExecutionProfileCatalog::from_config(config).resolve(name) {
            Ok(profile) => return (Some(profile), None),
            Err(diagnostic) => diagnostics.push(diagnostic),
        }
    }
    (None, None)
}

/// Admit a launch: resolve, authorize and seal its contract. Nothing is
/// written; [`PreparedLaunch::persist`] stores it.
/// The repository LLM policy inputs (`RAR6`) for a launch, from the planned
/// dependency closure and the resolved configuration.
///
/// `parked` is empty and `history_exposed` likewise: the server has no session
/// root to read a parking directory from, and nothing is parked before a
/// launch. The contract's `repositories` grant is *not* applied here --
/// `ExecutionContract::apply_repo_llm_policy` passes it to
/// `resolve_session_llm_policy` separately, which is where
/// RemainingRepos(S) is formed.
fn repo_llm_policy_inputs(
    resolved: &config_core::Resolved,
    closure: &ah_execution_profiles::preview::PlannedClosure,
    accounts: &[ah_credentials::routing::ConfiguredAccount],
) -> Result<ah_execution_profiles::session_policy::RepoLlmPolicyInputs, String> {
    use ah_credentials::routing::{GovernedRepo, repo_policy_layers_from_resolved};
    let routing = ah_credentials::routing::routing_layers_from_resolved(&resolved.layers)?;
    let mut workspace_repositories = Vec::new();
    for repository in &closure.plan.repositories {
        workspace_repositories.push(GovernedRepo {
            id: repository.id.clone(),
            remote_url: Some(repository.url.clone()),
            path: Some(repository.path.clone()),
            policy_layers: repo_policy_layers_from_resolved(
                &resolved.layers,
                Some(&repository.id),
            )?,
        });
    }
    Ok(ah_execution_profiles::session_policy::RepoLlmPolicyInputs {
        workspace_repositories,
        parked: std::collections::BTreeSet::new(),
        history_exposed: Vec::new(),
        role: ah_execution_profiles::session_policy::SessionRole::Implementation,
        routing,
        manager_policy: Default::default(),
        workspace_root_repository: None,
        configured_accounts: accounts.to_vec(),
        requested_account: None,
    })
}

pub async fn admit(
    state: &AppState,
    scope: &AdmissionScope,
    spec: LaunchSpec,
) -> ServerResult<Admission> {
    // A retry: the key has a contract already.
    if let Some(key) = &spec.idempotency_key {
        if let Some(existing) = by_idempotency_key(&state.db, &scope.org_id, key).await? {
            check_same_request(&existing.stored, scope, spec.request_digest.as_deref())?;
            return Ok(Admission::Replay(Box::new(existing)));
        }
    }

    // The binding's ledger: an exhausted budget refuses the launch before
    // anything is resolved or created. A retry above is answered from its
    // contract regardless: it was admitted while the budget held.
    if let Some(binding) = &spec.binding {
        if let Some(diagnostic) =
            crate::binding_ledger::check_admits(state, &scope.org_id, binding).await?
        {
            return Err(ServerError::AdmissionRefused {
                diagnostics: vec![diagnostic],
            });
        }
    }

    let resolved = resolve_scope_config(&state.db, scope, spec.scope_workspace.as_deref())
        .await
        .map_err(ServerError::Internal)?;
    let config = resolved.sandbox_effective_config();
    let mut early = Vec::new();

    let mut contract = match &spec.child {
        Some(child) => {
            let field = child.origin_field.clone();
            child_contract(&child.parent, child.usage, &child.body, |path| {
                FieldOrigin::Inline {
                    field: format!("{field}.{path}"),
                }
            })
            .map_err(|diagnostics| ServerError::AdmissionRefused { diagnostics })?
        }
        None => {
            let (profile, pinned) = match &spec.selection {
                Some(selection) => {
                    selected_profile(&state.db, scope, &config, selection, &mut early).await
                }
                None => (None, None),
            };
            let mut contract = resolve_contract(&LaunchSettings {
                profile,
                binding: None,
                overrides: spec.selection.as_ref().and_then(|s| s.overrides.clone()),
                inline: spec.inline.clone(),
                // The repository LLM policy (RAR3) is resolved inside this
                // same contract resolution when its inputs are known, and a
                // disjoint policy is an error diagnostic that `seal` refuses.
                // The server does not see the requester's checkout (which
                // members are parked in its session root, which accounts it
                // holds), so, as in the server preview, it passes none; the
                // launching client enforces the policy at credential
                // selection, and the server-side inputs are RAR4/RAR6's.
                repo_llm_policy: None,
            });
            if let Some(revision) = pinned {
                contract = contract.pinned_to(revision);
            }
            contract
        }
    };
    for diagnostic in early {
        contract.push_diagnostic(diagnostic);
    }
    let body = contract.body();

    // The workspace: one of the caller's team, not unenrolled.
    let mut workspace = None;
    let mut workspace_found = None;
    if let Some(name) = &body.workspace {
        match find_workspace(&state.db, scope, name).await {
            Ok(found) if found.enrollment.state == EnrollmentState::Unenrolled => {
                contract.push_diagnostic(FieldDiagnostic::error(
                    "workspace",
                    DiagnosticCode::GrantRevoked,
                    format!(
                        "workspace {} was unenrolled; its authority no longer holds",
                        found.uid
                    ),
                    contract.origins().remove("workspace").unwrap_or_default(),
                ));
            }
            Ok(found) => {
                workspace = Some(PreviewWorkspace {
                    id: found.uid.clone(),
                    name: found.name.clone(),
                });
                workspace_found = Some(found);
            }
            Err(message) => contract.push_diagnostic(FieldDiagnostic::error(
                "workspace",
                DiagnosticCode::UnknownWorkspace,
                message,
                contract.origins().remove("workspace").unwrap_or_default(),
            )),
        }
    }

    // The sandbox profile, pinned to its catalog revision.
    let mut sandbox: Option<PinnedSandboxProfile> = None;
    if let Some(name) = &body.sandbox_profile {
        match SandboxProfileCatalog::from_config(&config).normalize(name) {
            Ok(normalized) => {
                sandbox = Some(PinnedSandboxProfile {
                    name: name.clone(),
                    revision: normalized.revision.to_string(),
                    kind: normalized.kind().as_str().to_string(),
                });
            }
            Err(errors) => contract.push_diagnostic(FieldDiagnostic::error(
                "sandbox-profile",
                DiagnosticCode::UnknownSandboxProfile,
                errors.to_string(),
                contract.origins().remove("sandbox-profile").unwrap_or_default(),
            )),
        }
    }

    // The dependency closure, planned purely from the recorded snapshot.
    let mut planned = None;
    let mut unavailable = None;
    if let (Some(found), Some(projects)) = (&workspace_found, &body.projects) {
        let planner = crate::handlers::execution_profiles::ServerPlanner::new(state, &resolved);
        match planner.plan(&workspace_ref(found), projects).await {
            Ok(closure) => planned = Some(closure),
            Err(reason) => unavailable = Some(reason),
        }
    }

    // The repository LLM policy (`RAR6`), which `RAR3` had to leave unresolved
    // here: its inputs come from the closure above, and the closure is planned
    // from the contract body's projects, so they cannot exist when the contract
    // is resolved. Applying it now, before `seal`, keeps the refusal in the
    // same place -- a disjoint policy is a `seal` diagnostic either way.
    if let (Some(accounts), Some(closure)) = (&spec.configured_accounts, planned.as_ref()) {
        match repo_llm_policy_inputs(&resolved, closure, accounts) {
            Ok(inputs) => contract.apply_repo_llm_policy(&inputs),
            Err(reason) => tracing::warn!(
                %reason,
                "cannot read the repository LLM policy layers; leaving the policy unresolved"
            ),
        }
    }

    let launch_slot = spec.child.as_ref().and_then(|child| child.launch_slot.clone());
    let sealed = seal(
        &contract,
        &SealInputs {
            workspace: workspace.as_ref(),
            sandbox: sandbox.as_ref(),
            closure: planned.as_ref(),
            closure_unavailable: unavailable,
            launch_slot,
            // No REST or CLI path launches a session from a named starting
            // point yet: until NSP5 wires admission to it, a contraction
            // record is computed and sealed by the callers of NSP4's
            // `plan_contraction` (through `SealInputs::contraction`). A task
            // launch names none.
            contraction: None,
            policy_revision: policy_revision(policy_pins(&resolved)),
        },
    )
    .map_err(|diagnostics| ServerError::AdmissionRefused { diagnostics })?;

    let mut body = body;
    if let Some(workspace) = &workspace {
        body.workspace = Some(workspace.id.clone());
    }
    Ok(Admission::Prepared(Box::new(PreparedLaunch {
        origins: contract.origins(),
        spec,
        scope: scope.clone(),
        sealed,
        body,
    })))
}

/// Re-check, at dispatch, that the grants `admitted` was admitted with still
/// hold. Every diagnostic is a refusal; an empty list admits the dispatch.
///
/// Checked: the contract still verifies against its digest; its workspace is
/// still one of its team's and not unenrolled; the launching principal is
/// still an active member of the team; and a contract resolved from a live
/// profile still holds every repository, capability and credential reference
/// that profile grants now (a profile that no longer resolves grants nothing).
pub async fn reauthorize(
    db: &Database,
    org_id: &str,
    admitted: &AdmittedContract,
) -> Vec<FieldDiagnostic> {
    let mut out = Vec::new();
    if let Err(message) = verify_stored(&admitted.stored.digest, &admitted.stored.document) {
        out.push(FieldDiagnostic::error(
            "(contract)",
            DiagnosticCode::InvalidValue,
            message,
            Vec::new(),
        ));
        return out;
    }
    let team = (!admitted.stored.team_key.is_empty()).then(|| admitted.stored.team_key.clone());
    let scope = AdmissionScope {
        org_id: org_id.to_string(),
        team_id: team.clone(),
        principal: admitted.stored.principal.clone(),
    };

    if let Some(workspace) = &admitted.contract.workspace {
        let read = async {
            let mut tx = db.begin_tenant_tx(org_id).await?;
            let found = WorkspaceCatalog::get(tx.as_mut(), org_id, &workspace.id).await?;
            tx.commit().await?;
            Ok::<_, ah_local_db::Error>(found)
        };
        match read.await {
            Ok(Some(found))
                if found.team_id == team
                    && found.enrollment.state != EnrollmentState::Unenrolled => {}
            Ok(Some(found)) if found.enrollment.state == EnrollmentState::Unenrolled => {
                out.push(FieldDiagnostic::error(
                    "workspace",
                    DiagnosticCode::GrantRevoked,
                    format!("workspace {} was unenrolled after admission", workspace.id),
                    Vec::new(),
                ));
            }
            Ok(_) => out.push(FieldDiagnostic::error(
                "workspace",
                DiagnosticCode::GrantRevoked,
                format!(
                    "workspace {} is no longer one of the launch's team",
                    workspace.id
                ),
                Vec::new(),
            )),
            Err(error) => out.push(FieldDiagnostic::error(
                "workspace",
                DiagnosticCode::GrantRevoked,
                format!("cannot read the workspace catalog: {error}"),
                Vec::new(),
            )),
        }
    }

    if let (Some(team), Some(user)) = (&team, &admitted.stored.principal) {
        let read = async {
            let mut tx = db.begin_tenant_tx(org_id).await?;
            let role = ah_local_db::team_role_on(tx.as_mut(), org_id, team, user)
                .await
                .map_err(|error| ah_local_db::Error::generic(error.to_string()))?;
            tx.commit().await?;
            Ok::<_, ah_local_db::Error>(role)
        };
        match read.await {
            Ok(Some(_)) => {}
            Ok(None) => out.push(FieldDiagnostic::error(
                "(principal)",
                DiagnosticCode::NotAuthorized,
                format!("{user} is no longer an active member of team {team}"),
                Vec::new(),
            )),
            Err(error) => out.push(FieldDiagnostic::error(
                "(principal)",
                DiagnosticCode::NotAuthorized,
                format!("cannot read the team membership: {error}"),
                Vec::new(),
            )),
        }
    }

    // Grants of a live profile: the profile as it resolves now, in the same
    // scope. A pinned revision is immutable; nothing to re-read.
    if let (Some(name), None) = (
        &admitted.contract.profile,
        &admitted.contract.profile_revision,
    ) {
        match resolve_scope_config(db, &scope, admitted.stored.scope_workspace.as_deref()).await {
            Ok(resolved) => {
                let config = resolved.sandbox_effective_config();
                let current = ExecutionProfileCatalog::from_config(&config).resolve(name).ok().map(
                    |profile| {
                        let table = profile.merged.table();
                        serde_json::from_value::<ExecutionProfileBody>(serde_json::Value::Object(
                            table,
                        ))
                        .unwrap_or_default()
                    },
                );
                out.extend(revoked_grants(&admitted.contract, current.as_ref()));
            }
            Err(message) => out.push(FieldDiagnostic::error(
                "execution-profile",
                DiagnosticCode::GrantRevoked,
                message,
                Vec::new(),
            )),
        }
    }
    out
}

/// One line of diagnostics, for logs and session events.
pub fn describe(diagnostics: &[FieldDiagnostic]) -> String {
    diagnostics.iter().map(ToString::to_string).collect::<Vec<_>>().join("; ")
}

// ---------------------------------------------------------------------------
// Task launches (`POST /api/v1/tasks` and every caller that creates a task)
// ---------------------------------------------------------------------------

/// Who is creating a task, besides the request itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskLaunchOrigin {
    /// The caller.
    pub caller: LaunchCaller,
    /// The launch's idempotency key (`Idempotency-Key`; a schedule occurrence's
    /// identity).
    pub idempotency_key: Option<String>,
    /// A schedule's `timeout_secs`, which `max-runtime` subsumes.
    pub schedule_timeout_secs: Option<u32>,
    /// The binding that started the launch (`schedule:<id>`,
    /// `conversation:<channel-id>`), whose budget ledger counts it.
    pub binding: Option<String>,
}

impl TaskLaunchOrigin {
    /// A manual launch (`POST /api/v1/tasks` from any client).
    pub fn manual(idempotency_key: Option<String>) -> Self {
        Self {
            caller: LaunchCaller {
                kind: LaunchCallerKind::Manual,
                reference: None,
            },
            idempotency_key,
            schedule_timeout_secs: None,
            binding: None,
        }
    }
}

/// The admission of a task launch.
#[derive(Clone, Debug)]
pub enum TaskAdmission {
    /// Admitted: the request rebuilt from the contract, to create the task
    /// with, and the contract to persist before the task row.
    Fresh {
        /// The request the task is created from.
        request: Box<ah_rest_api_contract::CreateTaskRequest>,
        /// The contract, persisted by the caller before it creates anything.
        prepared: Box<PreparedLaunch>,
    },
    /// The idempotency key has a contract: the launch is a retry. The request
    /// is rebuilt from the persisted contract (changed defaults do not apply)
    /// and the retry's caller-owned input.
    Retry {
        /// The request rebuilt from the persisted contract.
        request: Box<ah_rest_api_contract::CreateTaskRequest>,
        /// The persisted contract.
        contract: Box<AdmittedContract>,
    },
}

/// The tenancy launches through this server have.
pub fn tenancy(state: &AppState) -> ah_execution_profiles::Tenancy {
    match state.config.deployment_mode {
        crate::config::DeploymentMode::MultiTenant => ah_execution_profiles::Tenancy::MultiTenant,
        _ => ah_execution_profiles::Tenancy::SingleTenant,
    }
}

fn refusal(diagnostics: Vec<FieldDiagnostic>) -> ServerError {
    ServerError::AdmissionRefused { diagnostics }
}

/// Admit a task launch: normalize the request into its inline profile and
/// caller-owned input, resolve it with the profile it names, authorize and
/// seal the contract, and rebuild the request the task is created from.
pub async fn admit_task_request(
    state: &AppState,
    scope: &AdmissionScope,
    request: &ah_rest_api_contract::CreateTaskRequest,
    origin: &TaskLaunchOrigin,
) -> ServerResult<TaskAdmission> {
    let normalized =
        ah_execution_profiles::normalize::normalize_create_task_request(request, tenancy(state))
            .map_err(refusal)?;
    let mut inline = normalized.profile;
    let input = normalized.input;
    if let Some(seconds) = origin.schedule_timeout_secs {
        if seconds == 0 {
            return Err(refusal(vec![FieldDiagnostic::error(
                "max-runtime",
                DiagnosticCode::InvalidValue,
                "timeout_secs must be positive",
                Vec::new(),
            )]));
        }
        inline.body.max_runtime = Some(ah_config_types::execution_profiles::render_max_runtime(
            u64::from(seconds),
        ));
        inline.sources.insert("max-runtime".into(), "ScheduledTask.timeout_secs".into());
    }
    let request_value = serde_json::to_value(request)
        .map_err(|error| ServerError::Internal(format!("encode the request: {error}")))?;
    let spec = LaunchSpec {
        caller: origin.caller.clone(),
        subject: LaunchSubject::default(),
        idempotency_key: origin.idempotency_key.clone(),
        request_digest: origin.idempotency_key.as_ref().map(|_| {
            request_digest(&serde_json::json!({
                "request": request_value,
                "timeout": origin.schedule_timeout_secs,
            }))
        }),
        selection: request.execution_profile.clone(),
        inline: Some(inline),
        scope_workspace: request.workspace.as_ref().and_then(|w| w.id.clone()),
        child: None,
        binding: origin.binding.clone(),
        configured_accounts: None,
    };
    let admitted = match admit(state, scope, spec).await {
        // A request whose own fields are malformed (a non-positive budget, a
        // value its schema refuses) is a bad request, as it was before
        // admission existed; only a refusal of what the request asks for is
        // `422`.
        Err(ServerError::AdmissionRefused { diagnostics })
            if diagnostics.iter().filter(|d| d.is_error()).all(|d| {
                matches!(
                    d.code,
                    DiagnosticCode::SchemaViolation | DiagnosticCode::InvalidValue
                ) && !d.origins.is_empty()
                    && d.origins.iter().all(|o| matches!(o, FieldOrigin::Inline { .. }))
            }) =>
        {
            return Err(ServerError::BadRequest(format!(
                "Invalid request: {}",
                describe(&diagnostics)
            )));
        }
        other => other?,
    };
    match admitted {
        Admission::Prepared(prepared) => {
            let rebuilt = ah_execution_profiles::normalize::launch_request(&prepared.body, &input)
                .map_err(refusal)?;
            Ok(TaskAdmission::Fresh {
                request: Box::new(rebuilt),
                prepared,
            })
        }
        Admission::Replay(contract) => {
            let rebuilt =
                ah_execution_profiles::normalize::launch_request(&contract.contract.fields, &input)
                    .map_err(refusal)?;
            Ok(TaskAdmission::Retry {
                request: Box::new(rebuilt),
                contract,
            })
        }
    }
}

// ---------------------------------------------------------------------------
// Delegated agents
// ---------------------------------------------------------------------------

/// Admits every new delegated-agent session
/// ([`ah_delegated_agent_session::SessionManager::with_admission`]): the
/// agent's execution settings normalize to an anonymous profile
/// ([`ah_execution_profiles::normalize::normalize_delegated_agent`]), resolve
/// and authorize like any launch, and the contract is persisted — keyed by the
/// session's label, the row not existing yet — before anything is
/// materialized. The template, owner, monthly cost budget and session
/// concurrency stay with the agent and are not part of the contract.
pub struct DelegatedAgentAdmission {
    state: AppState,
}

impl DelegatedAgentAdmission {
    /// The admission of `state`'s server.
    pub fn new(state: AppState) -> Self {
        Self { state }
    }
}

#[async_trait::async_trait]
impl ah_delegated_agent_session::SessionAdmission for DelegatedAgentAdmission {
    async fn admit(
        &self,
        agent: &ah_domain_types::delegated_agent::DelegatedAgent,
        scope_key: &str,
        session_label: &str,
    ) -> Result<ah_delegated_agent_session::AdmittedSession, String> {
        let scope = AdmissionScope {
            org_id: agent.org_id.clone(),
            team_id: None,
            principal: Some(agent.created_by_ah_user_id.clone()),
        };
        let spec = LaunchSpec {
            caller: LaunchCaller {
                kind: LaunchCallerKind::DelegatedAgent,
                reference: Some(format!("{}/{scope_key}", agent.id)),
            },
            subject: LaunchSubject {
                task_id: None,
                session_id: Some(session_label.to_string()),
                parent_contract_id: None,
            },
            idempotency_key: None,
            request_digest: None,
            selection: None,
            inline: Some(ah_execution_profiles::normalize::normalize_delegated_agent(
                agent,
            )),
            scope_workspace: Some(agent.workspace_id.clone()),
            child: None,
            // A delegated agent keeps its own monthly budget and concurrency;
            // it is not a ledger binding.
            binding: None,
            configured_accounts: None,
        };
        let admitted = match admit(&self.state, &scope, spec).await.map_err(|e| e.to_string())? {
            Admission::Prepared(prepared) => {
                let body = prepared.body.clone();
                let (contract, _) = prepared
                    .persist(&self.state.db, None, None)
                    .await
                    .map_err(|e| e.to_string())?;
                (contract.id, body)
            }
            Admission::Replay(contract) => (contract.id.clone(), contract.contract.fields.clone()),
        };
        Ok(ah_delegated_agent_session::AdmittedSession {
            contract_id: admitted.0,
            agent: ah_execution_profiles::normalize::apply_to_delegated_agent(&admitted.1, agent),
        })
    }
}
