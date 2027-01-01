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
use std::future::Future;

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

use crate::config::{DbLayerSelectors, DeploymentMode, resolve_database_configuration};
use crate::error::{ServerError, ServerResult};
use crate::state::AppState;
use crate::sudo_authority::{LaunchAuthority, judge_launch, unproven_fields};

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
    /// The session the server records this launch under (a task's
    /// `parentSessionId`, recorded as its session's parent): the lineage the
    /// history rule of a launch from a named starting point reads whatever the
    /// launch declares (`specs/Named-Starting-Points.md` NSP-AREQ12).
    pub recorded_parent_session: Option<String>,
    /// Whether the launch brings its own LLM credential (a task's
    /// `llmProvider`): the session's agent then uses an account the server
    /// cannot name, so a launch from a named starting point is refused
    /// (`session-accounts-undetermined`, NSP-AREQ12).
    pub brings_llm_credential: bool,
    /// Who asks for it, which decides whether it may state sudo settings
    /// ([`crate::sudo_authority`]).
    pub authority: LaunchAuthority,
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

    /// Record with the contract's origins the limits `request` names that the
    /// contract's fields do not hold ([`crate::task_limits`]).
    pub(crate) fn record_launch_limits(
        &mut self,
        request: &ah_rest_api_contract::CreateTaskRequest,
    ) {
        self.origins.extend(crate::task_limits::launch_input_origins(request));
    }

    /// The launch with `contraction` recorded in its contract, as an earlier
    /// release sealed it.
    #[cfg(test)]
    pub(crate) fn recording(
        mut self,
        contraction: ah_rest_api_contract::ContractContraction,
    ) -> Self {
        self.sealed.contract.contraction = Some(Box::new(contraction));
        self.sealed = ah_execution_profiles::admission::canonicalize(self.sealed.contract)
            .expect("a contract with a contraction");
        self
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
///
/// This is how a session runs (its profile, limits and grants), not who it is:
/// whether it is a Manager session is [`manager_session_contract`]'s answer.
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

/// The contract that makes `session_id` a Manager session, or `None` when it
/// is not one: the one test of "this is a Manager session" every user of the
/// rule asks (a launch's credential and feed options, a dispatch, a resume,
/// the Manager's routes and its consent).
///
/// A Manager session is one the server recorded as created by the launch it
/// admitted for the launch caller `manager`: the session has its own
/// contract of that caller kind ([`record_manager_sessions`]). Belonging to
/// the Manager's task is not enough: the task's contract still governs how
/// such a session runs ([`contract_for_launch`]), but a session added to the
/// task later, by its task id, a parent, a branch or a continuation, has no
/// record and is not a Manager session. Nothing a request carries is read.
///
/// `task_id` is the task the session's own row (or, before its row exists, the
/// store's binding) names. A record of another task's launch is not this
/// session's.
///
/// On a single-user server a Manager launched before the server wrote these
/// records is recognized by what the database recorded then
/// ([`launched_before_records`]). On a multi-tenant server
/// (`deployment_mode`) the record alone decides: a session without one is an
/// ordinary session until the Manager is launched again.
pub async fn manager_session_contract(
    db: &Database,
    deployment_mode: DeploymentMode,
    org_id: &str,
    session_id: &str,
    task_id: Option<&str>,
) -> Result<Option<AdmittedContract>, String> {
    let read = async {
        let mut tx = db.begin_tenant_tx(org_id).await?;
        let own = ExecutionContracts::for_session(tx.as_mut(), org_id, session_id).await?;
        let stored = match (own, task_id) {
            (Some(own), task_id) => is_manager_record(&own, task_id).then_some(own),
            (None, Some(task_id)) if deployment_mode == DeploymentMode::SingleUser => {
                launched_before_records(tx.as_mut(), org_id, session_id, task_id).await?
            }
            (None, _) => None,
        };
        tx.commit().await?;
        Ok::<_, ah_local_db::Error>(stored)
    };
    let stored = read
        .await
        .map_err(|error| format!("read the session's Manager launch record: {error}"))?;
    stored.map(AdmittedContract::from_stored).transpose()
}

/// Whether `own`, a session's own contract, records the session as one the
/// Manager's launch created in the task the session belongs to.
fn is_manager_record(own: &StoredContract, task_id: Option<&str>) -> bool {
    own.caller_kind == LaunchCallerKind::Manager.as_str()
        && own.task_id.as_deref().is_none_or(|recorded| task_id == Some(recorded))
}

/// The longest time between a Manager task's contract and the first record of
/// the session its launch created, for a launch from before the server wrote
/// the sessions' own records. The two are written by one request.
const UNRECORDED_LAUNCH_SECS: i64 = 60;

/// The contract of `task_id` when `session_id` is the session its Manager
/// launch created before the server recorded such sessions by name, so a
/// Manager that was running when a single-user server was upgraded stays one.
///
/// All of these hold, each read from what the database wrote itself:
///
/// * the task's contract was admitted for the launch caller `manager`;
/// * it carries no request digest. Every Manager launch that also records its
///   sessions stores one, so a task launched since is judged by the records
///   alone, even when its launch stopped before writing them;
/// * the session is the task's first ([`ExecutionContracts::first_session_of_task`]):
///   a Manager launch creates one session, before anything can be added;
/// * the database saw the session within [`UNRECORDED_LAUNCH_SECS`] of the
///   contract, so a session added later does not become the Manager's when the
///   first one is deleted.
async fn launched_before_records(
    conn: &mut sqlx::AnyConnection,
    org_id: &str,
    session_id: &str,
    task_id: &str,
) -> Result<Option<StoredContract>, ah_local_db::Error> {
    let Some(contract) = ExecutionContracts::for_task(conn, org_id, task_id).await? else {
        return Ok(None);
    };
    if contract.caller_kind != LaunchCallerKind::Manager.as_str() {
        return Ok(None);
    }
    if contract.request_digest.is_some() {
        return Ok(None);
    }
    let first = ExecutionContracts::first_session_of_task(conn, org_id, task_id).await?;
    let Some(first) = first.filter(|first| first.session_id == session_id) else {
        return Ok(None);
    };
    let with_the_launch = first
        .recorded_at
        .iter()
        .any(|seen| recorded_with_launch(&contract.created_at, seen));
    Ok(with_the_launch.then_some(contract))
}

/// Whether `seen` is at most [`UNRECORDED_LAUNCH_SECS`] after `admitted` (both
/// RFC 3339, from the database's clock). A time that does not parse, or one
/// before the admission, is not evidence.
fn recorded_with_launch(admitted: &str, seen: &str) -> bool {
    let (Ok(admitted), Ok(seen)) = (
        chrono::DateTime::parse_from_rfc3339(admitted),
        chrono::DateTime::parse_from_rfc3339(seen),
    ) else {
        return false;
    };
    let window = chrono::Duration::zero()..=chrono::Duration::seconds(UNRECORDED_LAUNCH_SECS);
    window.contains(&seen.signed_duration_since(admitted))
}

/// Record each of `session_ids`, the sessions a launch is about to create in
/// `task_id`, as Manager sessions when the task was admitted for the launch
/// caller `manager`; any other task's sessions are left as they are.
///
/// The record is the session's own contract: the task's document, caller and
/// principal under the session's id, in the table whose rows the database
/// refuses to change or delete. Only the task launch calls this, with ids the
/// server generated, before the sessions can be seen or started; no request
/// names a session here. An error leaves the launch refused: a Manager
/// session that ran without its record would be an ordinary one.
///
/// The task's contract is read in a transaction of its own (it never changes)
/// and the records are written in one whose first access to a table is the
/// insert, so on SQLite it waits for another writer instead of failing
/// (`specs/State-Persistence.md` § "Concurrency and Locking").
pub async fn record_manager_sessions(
    db: &Database,
    org_id: &str,
    task_id: &str,
    session_ids: &[String],
) -> Result<(), String> {
    let after_read = std::future::ready(());
    record_manager_sessions_after(db, org_id, task_id, session_ids, after_read).await
}

/// [`record_manager_sessions`], awaiting `after_read` between the read of the
/// contract and the write of the records: the moment another connection's
/// commit must not matter, which a test fixes with it.
pub(crate) async fn record_manager_sessions_after(
    db: &Database,
    org_id: &str,
    task_id: &str,
    session_ids: &[String],
    after_read: impl Future<Output = ()>,
) -> Result<(), String> {
    let write = async {
        let mut read = db.begin_tenant_tx(org_id).await?;
        let contract = ExecutionContracts::for_task(read.as_mut(), org_id, task_id).await?;
        read.commit().await?;
        after_read.await;
        let Some(launch) =
            contract.filter(|contract| contract.caller_kind == LaunchCallerKind::Manager.as_str())
        else {
            return Ok(());
        };
        let mut tx = db.begin_tenant_tx(org_id).await?;
        for session_id in session_ids {
            let contract_id = format!("ctr_{}", uuid::Uuid::new_v4().simple());
            let record = NewContract {
                contract_id: &contract_id,
                team_key: &launch.team_key,
                digest: &launch.digest,
                document: &launch.document,
                origins: &launch.origins,
                caller_kind: &launch.caller_kind,
                caller_ref: launch.caller_ref.as_deref(),
                task_id: Some(task_id),
                session_id: Some(session_id),
                parent_contract_id: None,
                idempotency_key: None,
                request_digest: None,
                principal: launch.principal.as_deref(),
                scope_workspace: launch.scope_workspace.as_deref(),
                binding: launch.binding.as_deref(),
            };
            let outcome = ExecutionContracts::insert(tx.as_mut(), org_id, &record).await?;
            if !matches!(outcome, ContractInsertOutcome::Inserted(_)) {
                return Err(ah_local_db::Error::generic(format!(
                    "session {session_id} already has an execution contract"
                )));
            }
        }
        tx.commit().await?;
        Ok::<_, ah_local_db::Error>(())
    };
    write
        .await
        .map_err(|error| format!("record the Manager's sessions of task {task_id}: {error}"))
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
    let sudo = judge_launch(&state.db, scope, &spec, &contract).await?;
    for diagnostic in sudo.refusals {
        contract.push_diagnostic(diagnostic);
    }
    let body = contract.body();

    // From a stored profile, its overrides or an inline field alike.
    if let Some(why) = body
        .secret_shielding
        .as_ref()
        .and_then(crate::shield_refusal::refusal_of_a_request)
    {
        contract.push_diagnostic(FieldDiagnostic::error(
            "secret-shielding",
            DiagnosticCode::InvalidValue,
            why,
            Vec::new(),
        ));
    }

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

    // NSP5: a launch from a named starting point. Admission offers the
    // largest admissible selection and records it in the contract; a child
    // launch works in its parent's already-prepared workspace and names none.
    let contraction = match spec
        .selection
        .as_ref()
        .and_then(|selection| selection.named_starting_point.as_deref())
    {
        Some(launch) if spec.child.is_none() => {
            boxed_named_starting_point_contraction(
                state,
                scope,
                &resolved,
                &spec,
                launch,
                workspace.as_ref(),
                &mut contract,
            )
            .await?
        }
        _ => None,
    };

    let launch_slot = spec.child.as_ref().and_then(|child| child.launch_slot.clone());
    let sealed = seal(
        &contract,
        &SealInputs {
            workspace: workspace.as_ref(),
            sandbox: sandbox.as_ref(),
            closure: planned.as_ref(),
            closure_unavailable: unavailable,
            launch_slot,
            // NSP5: the contraction admission decided above, checked by
            // `contraction_refusals` and recorded in the contract.
            contraction,
            policy_revision: policy_revision(policy_pins(&resolved)),
        },
    )
    .map_err(|diagnostics| ServerError::AdmissionRefused { diagnostics })?;

    let mut body = body;
    if let Some(workspace) = &workspace {
        body.workspace = Some(workspace.id.clone());
    }
    let mut origins = contract.origins();
    for field in sudo.accepted {
        origins.entry(field.to_string()).or_default().push(FieldOrigin::Accepted);
    }
    Ok(Admission::Prepared(Box::new(PreparedLaunch {
        origins,
        spec,
        scope: scope.clone(),
        sealed,
        body,
    })))
}

/// The field a named starting-point diagnostic is about.
const NAMED_STARTING_POINT_FIELD: &str = "executionProfile.namedStartingPoint";

/// NSP5 (`specs/Named-Starting-Points.md` § "Eligibility at admission
/// (NSP5)"): decide the contraction of a launch from the named starting point
/// `launch` names, and record a refusal on `contract` when there is none to
/// admit.
///
/// The offer is computed by `ah_execution_profiles::contraction_offer` over
/// the publication's closure and its planned dependency edges, with the
/// closure repositories' `[repo.llm-policy]` layers and the accounts the
/// server holds for the launch's agent ([`session_accounts`]), which the
/// caller's reported labels can only narrow. The repository LLM policy
/// (RAR3) is then resolved over the offered selection with the history the
/// launch inherits ([`launch_history`]: the server's recorded lineage plus
/// any declared session), so a transcript that has seen a removed repository
/// is refused by RAR3 itself. Every path that cannot decide refuses: a launch
/// whose accounts the server cannot determine is never admitted on the full
/// selection (`specs/Named-Starting-Points.md` NSP-AREQ12; the server's
/// executor is a hosted executor, so the view is an access boundary).
async fn named_starting_point_contraction(
    state: &AppState,
    scope: &AdmissionScope,
    resolved: &config_core::Resolved,
    spec: &LaunchSpec,
    launch: &ah_rest_api_contract::LaunchNamedStartingPoint,
    workspace: Option<&PreviewWorkspace>,
    contract: &mut ah_execution_profiles::ResolvedExecutionContract,
) -> ServerResult<Option<Box<ah_rest_api_contract::ContractContraction>>> {
    use ah_execution_profiles::contraction_offer::{
        OfferRefusal, OfferRepository, offer_contraction,
    };
    use ah_rest_api_contract::ContractionChoice;

    // The caller's labels: those reported for the starting point, else the
    // launch's (`RAR6`). They only narrow the server's accounts below.
    let reported = launch
        .configured_accounts
        .as_deref()
        .map(|accounts| crate::handlers::execution_profiles::configured_accounts_of(Some(accounts)))
        .or_else(|| spec.configured_accounts.clone());
    let refuse = |contract: &mut ah_execution_profiles::ResolvedExecutionContract,
                  code: DiagnosticCode,
                  message: String| {
        contract.push_diagnostic(FieldDiagnostic::error(
            NAMED_STARTING_POINT_FIELD,
            code,
            message,
            Vec::new(),
        ));
    };
    // NSP-AREQ12: the session of a launch from a named starting point works in
    // its contracted view and nothing else. Another starting point selected
    // beside it (`fromSnapshot`, or a profile's `starting-point`, which
    // normalization folds into the same field) would make the executor start
    // the session from that one instead -- an image-backed record's workspace,
    // or `ah branch create --from-snapshot` over the view -- bringing back the
    // repositories the contraction removed. Refused before anything is read
    // or prepared, whatever the value (`auto`, `clean` and `dirty` included).
    if let Some(other) = contract.body().starting_point {
        let origins = contract.origins().remove("starting-point").unwrap_or_default();
        contract.push_diagnostic(FieldDiagnostic::error(
            NAMED_STARTING_POINT_FIELD,
            DiagnosticCode::NamedStartingPointConflictsWithStartingPoint,
            format!(
                "starting point {} is not admitted: the launch also selects the starting point \
                 {other:?} (fromSnapshot or the profile's starting-point); a session launched from \
                 a named starting point works in its contracted view only",
                launch.name
            ),
            origins,
        ));
        return Ok(None);
    }
    let Some(workspace) = workspace else {
        refuse(
            contract,
            DiagnosticCode::UnknownStartingPoint,
            format!(
                "starting point {} is named without a workspace: a named starting point is \
                 one of the launch's workspace",
                launch.name
            ),
        );
        return Ok(None);
    };
    let facts = starting_point_facts(state, &scope.org_id, &workspace.id, &launch.name).await;
    let facts = match facts {
        Ok(facts) => facts,
        Err(reason) => {
            refuse(contract, DiagnosticCode::UnknownStartingPoint, reason);
            return Ok(None);
        }
    };
    let publication = &facts.publication;
    let closure: Vec<OfferRepository> = publication
        .closure
        .iter()
        .map(|id| OfferRepository {
            id: id.clone(),
            depends_on: facts.plan.dependencies.get(id).cloned().unwrap_or_default(),
        })
        .collect();
    let history = match launch_history(
        state,
        &scope.org_id,
        spec.recorded_parent_session.as_deref(),
        launch.inherits_from_session.as_deref(),
    )
    .await
    {
        Ok(history) => history,
        Err(reason) => {
            refuse(
                contract,
                DiagnosticCode::SessionHistoryUndetermined,
                format!(
                    "starting point {} is not admitted: {reason}; the history a launch from a \
                     named starting point inherits is never read as empty",
                    launch.name
                ),
            );
            return Ok(None);
        }
    };
    let agent = ah_execution_profiles::contract::single_agent(&contract.body());
    let accounts = match session_accounts(
        state.config.credential_registry.as_ref(),
        agent.as_deref(),
        spec.brings_llm_credential,
        reported.as_deref(),
    )
    .await
    {
        Ok(accounts) => accounts,
        Err((code, reason)) => {
            refuse(
                contract,
                code,
                format!(
                    "starting point {} is not admitted: {reason}; a launch from a named \
                     starting point is admitted only on the accounts the server releases to \
                     its session",
                    launch.name
                ),
            );
            return Ok(None);
        }
    };
    let mut inputs = match starting_point_policy_inputs(resolved, &publication.closure, &accounts) {
        Ok(inputs) => inputs,
        Err(reason) => {
            refuse(contract, DiagnosticCode::InvalidValue, reason);
            return Ok(None);
        }
    };
    let offer = match offer_contraction(&closure, &inputs, agent.as_deref()) {
        Ok(offer) => offer,
        Err(OfferRefusal::CutsDependency { offer, edges }) => {
            refuse(
                contract,
                DiagnosticCode::ContractionCutsDependency,
                format!(
                    "starting point {} cannot be contracted for this agent: the largest \
                     admissible selection {:?} removes {:?}, but a repository it keeps depends \
                     on one it removes ({}); no partial view is offered",
                    launch.name,
                    offer.remaining,
                    offer.removed_repositories(),
                    edges.join(", ")
                ),
            );
            return Ok(None);
        }
        Err(OfferRefusal::NoAdmissibleSelection { .. }) => {
            // No selection is admissible: RAR3's own refusal over the full
            // closure (with the inherited history) is the diagnostic.
            inputs.history_exposed = history;
            contract.apply_repo_llm_policy(&inputs);
            return Ok(None);
        }
    };
    let reason = (!offer.is_full()).then(|| offer.summary());
    let mut record = match ah_named_starting_points::plan_contraction(
        publication,
        &offer.remaining,
        reason.as_deref(),
    ) {
        Ok(record) => record,
        Err(error) => {
            refuse(contract, DiagnosticCode::InvalidValue, error.to_string());
            return Ok(None);
        }
    };
    record.removal_reasons = offer.removed.clone();
    if !offer.is_full() && launch.contraction == ContractionChoice::Decline {
        let offered = serde_json::to_string(&record)
            .map_err(|error| ServerError::Internal(format!("serialize the offer: {error}")))?;
        refuse(
            contract,
            DiagnosticCode::ContractionDeclined,
            format!(
                "the caller declined the contraction of starting point {} that admission \
                 offered; offer: {offered}",
                launch.name
            ),
        );
        return Ok(None);
    }
    // RAR3 over the offered selection (the removed repositories parked) and
    // the inherited history.
    inputs.parked = offer.removed.keys().cloned().collect();
    inputs.history_exposed = history;
    contract.apply_repo_llm_policy(&inputs);
    // Last, so that a launch refused for another reason as well (its history,
    // a declined offer) still says so.
    if let Some(message) = leaves_repositories_out(&record) {
        refuse(
            contract,
            DiagnosticCode::NamedStartingPointLeavesRepositoriesOut,
            message,
        );
        return Ok(None);
    }
    Ok(Some(Box::new(record)))
}

/// The current publication of starting point `name` of `workspace` and its
/// closure's plan, or why a launch from it cannot be served here.
async fn starting_point_facts(
    state: &AppState,
    org_id: &str,
    workspace: &str,
    name: &str,
) -> Result<crate::named_starting_point_sessions::AdmissionFacts, String> {
    // Test seam: a publication without the filesystem a preparation needs.
    #[cfg(test)]
    if let Some(facts) = left_out_tests::published(state) {
        return Ok(facts);
    }
    let sessions = crate::named_starting_point_sessions::NamedSessions::from_state(state)?;
    let key = sessions.key(workspace, name)?;
    sessions.admission_facts(org_id, &key).await
}

/// Why no session is started, resumed or relaunched from `contraction`, for
/// the refusal; `None` when it leaves no repository out.
///
/// A session from a starting point that leaves repositories of it out is not
/// started in this release (`specs/Named-Starting-Points.md` § "Eligibility
/// at admission (NSP5)"). The rule reads the admitted record only: neither
/// the agent, its sandbox nor where it runs changes the answer.
fn leaves_repositories_out(
    contraction: &ah_rest_api_contract::ContractContraction,
) -> Option<String> {
    if contraction.removed_repositories.is_empty() {
        return None;
    }
    let left_out: Vec<String> = contraction
        .removed_repositories
        .iter()
        .map(
            |repository| match contraction.removal_reasons.get(repository) {
                Some(reason) => format!("{repository} ({reason})"),
                None => repository.clone(),
            },
        )
        .collect();
    Some(format!(
        "a session from starting point {} would leave out {}. A session that leaves \
         repositories of its starting point out is not started in this release. Use an \
         account that every repository of the starting point admits, or a starting point that \
         holds only the repositories the session may use",
        contraction.starting_point,
        left_out.join(", ")
    ))
}

/// Refuse to create, start, resume or relaunch a session under `admitted`
/// when its contract leaves repositories of its starting point out
/// ([`leaves_repositories_out`]). [`named_starting_point_contraction`] admits
/// none; this holds for the contracts an earlier release admitted. A
/// session without a contract was never started from a named starting point.
pub(crate) fn refuse_leaving_repositories_out(
    admitted: Option<&AdmittedContract>,
) -> ServerResult<()> {
    let message = admitted
        .and_then(|admitted| admitted.contract.contraction.as_deref())
        .and_then(leaves_repositories_out);
    match message {
        None => Ok(()),
        Some(message) => Err(refusal(vec![FieldDiagnostic::error(
            NAMED_STARTING_POINT_FIELD,
            DiagnosticCode::NamedStartingPointLeavesRepositoriesOut,
            message,
            Vec::new(),
        )])),
    }
}

/// Refuse to start another session from session `session_id` (a branch, a
/// continuation, its move to another executor, a task from a snapshot of it)
/// when that session, or one it descends from as the server records it
/// ([`recorded_lineage`]), leaves repositories of its starting point out
/// ([`refuse_leaving_repositories_out`]).
///
/// Each session of the lineage is read once. One the server holds no row of
/// is judged by its own contract, if it has one, and followed no further.
/// Callers authorize the caller for the session first.
pub(crate) async fn refuse_source_leaving_repositories_out(
    db: &Database,
    tenant: &ah_local_db::TenantContext,
    session_id: &str,
) -> ServerResult<()> {
    let store = ah_local_db::SessionStore::for_database(db, tenant);
    let org_id = tenant.org_id().as_str();
    let mut visited = std::collections::BTreeSet::new();
    let mut pending = vec![session_id.to_string()];
    while let Some(session) = pending.pop() {
        if !visited.insert(session.clone()) {
            continue;
        }
        let record = store.get(&session).await?;
        let task_id = record.as_ref().and_then(|record| record.task_id.as_deref());
        let admitted = contract_for_launch(db, org_id, &session, task_id)
            .await
            .map_err(ServerError::Internal)?;
        refuse_leaving_repositories_out(admitted.as_ref())?;
        if let Some(record) = &record {
            pending.extend(recorded_lineage(record).map_err(ServerError::Internal)?);
        }
    }
    Ok(())
}

/// Refuse to start, or to let go on, session `session_id` itself when it
/// leaves repositories of its starting point out. A session with a contract,
/// its own or its task's, is judged by that contract, as its launch on this
/// server judges it; one without, such as a continuation, by the sessions it
/// descends from ([`refuse_source_leaving_repositories_out`]).
pub(crate) async fn refuse_session_leaving_repositories_out(
    db: &Database,
    tenant: &ah_local_db::TenantContext,
    session_id: &str,
) -> ServerResult<()> {
    let record = ah_local_db::SessionStore::for_database(db, tenant).get(session_id).await?;
    let task_id = record.as_ref().and_then(|record| record.task_id.as_deref());
    let admitted = contract_for_launch(db, tenant.org_id().as_str(), session_id, task_id)
        .await
        .map_err(ServerError::Internal)?;
    if admitted.is_some() {
        return refuse_leaving_repositories_out(admitted.as_ref());
    }
    refuse_source_leaving_repositories_out(db, tenant, session_id).await
}

/// Refuse a task that starts from `snapshot` (`fromSnapshot`, or its
/// profile's `starting-point`) when that is a snapshot of a session no other
/// session is started from ([`refuse_source_leaving_repositories_out`]): one
/// of the server's own snapshots, or one recorded on a session's timeline.
/// Any other value (`auto`, `clean`, `dirty`, a recorded starting point) names
/// no session.
pub(crate) async fn refuse_snapshot_leaving_repositories_out(
    state: &AppState,
    tenant: &ah_local_db::TenantContext,
    snapshot: &str,
) -> ServerResult<()> {
    if matches!(snapshot, "auto" | "clean" | "dirty") {
        return Ok(());
    }
    let mut sources = ah_local_db::FsSnapshotStore::new(state.db.as_ref(), tenant)
        .sessions_of_ref(snapshot)
        .await?;
    let held = state.agentharborfs_snapshots.list_snapshots_for_tenant(
        &ah_rest_api_contract::ListSnapshotsQuery::default(),
        tenant.org_id().as_str(),
        true,
    )?;
    sources.extend(
        held.snapshots
            .into_iter()
            .filter(|held| held.id == snapshot || held.content_id == snapshot)
            .filter_map(|held| held.session_id),
    );
    for session in sources {
        refuse_source_leaving_repositories_out(state.db.as_ref(), tenant, &session).await?;
    }
    Ok(())
}

/// The future of [`named_starting_point_contraction`], built on the heap in
/// a frame of its own: `Box::pin` of an `async fn` call first materializes the
/// whole future in the caller's frame, and `admit` runs on task-creation
/// paths within a few KiB of a debug build's test stack
/// (`issues/2026-11-19-a-debug-builds-task-creation-request-…`).
type ContractionFuture<'a> = std::pin::Pin<
    Box<
        dyn std::future::Future<
                Output = ServerResult<Option<Box<ah_rest_api_contract::ContractContraction>>>,
            > + Send
            + 'a,
    >,
>;

#[inline(never)]
fn boxed_named_starting_point_contraction<'a>(
    state: &'a AppState,
    scope: &'a AdmissionScope,
    resolved: &'a config_core::Resolved,
    spec: &'a LaunchSpec,
    launch: &'a ah_rest_api_contract::LaunchNamedStartingPoint,
    workspace: Option<&'a PreviewWorkspace>,
    contract: &'a mut ah_execution_profiles::ResolvedExecutionContract,
) -> ContractionFuture<'a> {
    Box::pin(named_starting_point_contraction(
        state, scope, resolved, spec, launch, workspace, contract,
    ))
}

/// The repository LLM policy inputs of a named starting point's closure: each
/// closure repository with its `[repo.llm-policy]` layers from the resolved
/// configuration (`[repositories.<id>.llm-policy]` of a workspace layer, or a
/// layer's `[repo.llm-policy]`), the routing layers and the caller's
/// configured accounts. Nothing parked, no history.
fn starting_point_policy_inputs(
    resolved: &config_core::Resolved,
    closure: &[String],
    accounts: &[ah_credentials::routing::ConfiguredAccount],
) -> Result<ah_execution_profiles::session_policy::RepoLlmPolicyInputs, String> {
    use ah_credentials::routing::{GovernedRepo, repo_policy_layers_from_resolved};
    let routing = ah_credentials::routing::routing_layers_from_resolved(&resolved.layers)?;
    let mut workspace_repositories = Vec::new();
    for id in closure {
        let mut repository = GovernedRepo::new(id.clone());
        repository.policy_layers = repo_policy_layers_from_resolved(&resolved.layers, Some(id))?;
        workspace_repositories.push(repository);
    }
    Ok(ah_execution_profiles::session_policy::RepoLlmPolicyInputs {
        workspace_repositories,
        routing,
        configured_accounts: accounts.to_vec(),
        ..Default::default()
    })
}

/// NSP-AREQ12 (`specs/Named-Starting-Points.md`): the accounts a launch from
/// a named starting point is decided from -- the accounts the session's agent
/// can actually use, as the server knows them, narrowed by the caller's
/// labels.
///
/// The server's executor starts the agent without a credential of the
/// launch's own (no `llmProvider`), so the agent's launcher selects one of the
/// stored accounts of the daemon's credential registry
/// ([`crate::config::ServerConfig::credential_registry`]) for its agent
/// software; those accounts (status `active`) are the set. Each is labelled
/// by the server ([`ConfiguredAccount::from_account`]: its provider is the
/// agent's, never a caller's). `reported`, when present, keeps only the
/// server's accounts it names by agent and name; a label the server does not
/// hold adds nothing.
///
/// Refused (`Err(code, reason)`), never widened to the full selection: a
/// launch that brings its own credential, one that does not name exactly one
/// agent (or names one this server does not know), a server without a
/// registry or whose registry cannot be read or holds no usable account of
/// the agent (`session-accounts-undetermined`), and reported labels none of
/// which the server holds (`reported-accounts-not-held`).
///
/// [`ConfiguredAccount::from_account`]: ah_credentials::routing::ConfiguredAccount::from_account
async fn session_accounts(
    registry: Option<&ah_credentials::CredentialsConfig>,
    agent: Option<&str>,
    brings_llm_credential: bool,
    reported: Option<&[ah_credentials::routing::ConfiguredAccount]>,
) -> Result<Vec<ah_credentials::routing::ConfiguredAccount>, (DiagnosticCode, String)> {
    let undetermined = |reason: String| (DiagnosticCode::SessionAccountsUndetermined, reason);
    if brings_llm_credential {
        return Err(undetermined(
            "the launch brings its own LLM credential (llmProvider), whose account the server \
             cannot determine"
                .to_string(),
        ));
    }
    let agent = agent.ok_or_else(|| {
        undetermined("the launch does not name exactly one agent to decide accounts for".into())
    })?;
    let software = ah_domain_types::AgentSoftware::from_str_flexible(agent)
        .ok_or_else(|| undetermined(format!("agent {agent} is not one this server knows")))?;
    let registry = registry.ok_or_else(|| {
        undetermined("this server holds no credential registry to take the accounts from".into())
    })?;
    // Never echo the load error: a TOML diagnostic can quote a line of
    // `accounts.toml`, which can hold a secret.
    let loaded = ah_credentials::storage::load_registry(registry)
        .await
        .map_err(|_| undetermined("the server's credential registry could not be read".into()))?;
    let held = server_accounts_of(&loaded.accounts, software);
    if held.is_empty() {
        return Err(undetermined(format!(
            "the server's credential registry holds no active account of agent {agent}"
        )));
    }
    narrow_to_reported(held, reported)
}

/// The active accounts of `accounts` for agent `software`, labelled by the
/// server, in registry order.
fn server_accounts_of(
    accounts: &[ah_credentials::Account],
    software: ah_domain_types::AgentSoftware,
) -> Vec<ah_credentials::routing::ConfiguredAccount> {
    accounts
        .iter()
        .filter(|account| {
            account.agent == software && account.status == ah_credentials::AccountStatus::Active
        })
        .map(ah_credentials::routing::ConfiguredAccount::from_account)
        .collect()
}

/// `held` restricted to the accounts `reported` names by agent and name (the
/// reported provider is ignored: the server's label stands). `None` keeps
/// all of `held`; a report naming none of them is refused.
fn narrow_to_reported(
    held: Vec<ah_credentials::routing::ConfiguredAccount>,
    reported: Option<&[ah_credentials::routing::ConfiguredAccount]>,
) -> Result<Vec<ah_credentials::routing::ConfiguredAccount>, (DiagnosticCode, String)> {
    let Some(reported) = reported else {
        return Ok(held);
    };
    let narrowed: Vec<_> = held
        .into_iter()
        .filter(|account| {
            reported
                .iter()
                .any(|label| label.agent == account.agent && label.name == account.name)
        })
        .collect();
    if narrowed.is_empty() {
        let named: Vec<String> = reported.iter().map(|label| label.qualified()).collect();
        return Err((
            DiagnosticCode::ReportedAccountsNotHeld,
            format!(
                "none of the reported accounts ({}) is an account the server holds for the \
                 launch's agent",
                named.join(", ")
            ),
        ));
    }
    Ok(narrowed)
}

/// How many sessions of a launch's lineage admission follows. A lineage the
/// server records longer than this is refused (`session-history-undetermined`)
/// rather than read in part.
const LINEAGE_LIMIT: usize = 256;

/// The history a launch from a named starting point inherits (RAR3's
/// `HistoryExposedRepos`, NSP-AREQ12): the exposure of every session in the
/// lineage the server records, starting from the session it records the launch
/// under (`recorded_parent`, a task's `parentSessionId`) whether or not the
/// launch declares it, and from the session the launch declares (`declared`,
/// `inheritsFromSession`), which can only add.
///
/// The lineage is followed transitively through what the server records of
/// each session ([`recorded_lineage`]: the sessions it was spawned or forked
/// from and the one it continues), so a fork of a fork carries what the first
/// session saw. Each session is read once (the lineage may share ancestors or
/// hold a cycle), and at most [`LINEAGE_LIMIT`] are read.
///
/// `Err` (the launch is refused, never read as an empty history) when a
/// session in the lineage is absent or cannot be read, its recorded lineage
/// cannot be decoded, its exposure cannot be determined
/// ([`session_exposure`]), or the lineage exceeds the limit.
async fn launch_history(
    state: &AppState,
    org_id: &str,
    recorded_parent: Option<&str>,
    declared: Option<&str>,
) -> Result<Vec<String>, String> {
    let tenant = ah_local_db::TenantContext::new(
        ah_local_db::TenantId::new(org_id)
            .map_err(|error| format!("invalid org {org_id}: {error}"))?,
    );
    let store = ah_local_db::SessionStore::for_database(state.db.as_ref(), &tenant);
    let mut history = std::collections::BTreeSet::new();
    let mut visited = std::collections::BTreeSet::new();
    let mut pending: Vec<String> =
        recorded_parent.into_iter().chain(declared).map(str::to_string).collect();
    while let Some(session) = pending.pop() {
        if !visited.insert(session.clone()) {
            continue;
        }
        if visited.len() > LINEAGE_LIMIT {
            return Err(format!(
                "its lineage holds more than {LINEAGE_LIMIT} sessions, more than admission follows"
            ));
        }
        let record = store
            .get(&session)
            .await
            .map_err(|error| format!("session {session} of its lineage cannot be read: {error}"))?
            .ok_or_else(|| format!("session {session} of its lineage does not exist"))?;
        let admitted = contract_for_launch(
            state.db.as_ref(),
            org_id,
            &session,
            record.task_id.as_deref(),
        )
        .await
        .map_err(|error| format!("session {session} of its lineage cannot be read: {error}"))?;
        history.extend(session_exposure(
            &session,
            admitted.as_ref().map(|admitted| &admitted.contract),
            &record.history_exposed_repositories,
        )?);
        pending.extend(recorded_lineage(&record)?);
    }
    Ok(history.into_iter().collect())
}

/// The sessions the server records `record` as descending from: the sessions
/// that spawned it (`parent_session_ids`, which a task's `parentSessionId`
/// sets), the session it was forked from and the one it continues.
///
/// `Err` when `parent_session_ids` holds something other than a JSON array
/// of session ids: an undecodable lineage is never read as none.
pub(crate) fn recorded_lineage(record: &ah_local_db::SessionRecord) -> Result<Vec<String>, String> {
    let mut lineage = Vec::new();
    if let Some(raw) = record.parent_session_ids.as_deref().filter(|raw| !raw.trim().is_empty()) {
        let parents: Option<Vec<String>> = serde_json::from_str(raw).map_err(|_| {
            format!(
                "the parents the server records for session {} cannot be decoded",
                record.id
            )
        })?;
        lineage.extend(parents.unwrap_or_default());
    }
    lineage.extend(record.forked_from_session_id.iter().cloned());
    lineage.extend(record.continues_from.iter().cloned());
    lineage.retain(|id| !id.trim().is_empty());
    Ok(lineage)
}

/// The repositories `session`'s transcript exposes to a launch that inherits
/// it (RAR3's `HistoryExposedRepos`), from what the server recorded when it
/// admitted the session (`contract`, its admitted contract) and since
/// (`recorded`, the session row's `history_exposed_repositories`, which only
/// ever grows).
///
/// The contract's part is the union of what it records of the session's
/// view: its repository LLM policy's governed repositories, the repositories
/// its contraction kept and its dependency closure (the workspace
/// repositories an ordinary task session was admitted on). A union, not the
/// first of them: the governed set leaves out a remaining repository outside
/// the contract's `repositories` grant, which the session's view still holds
/// (the grant parks nothing on the server), and a contracted session's
/// closure lies within what its contraction kept, so the union adds no
/// removed repository. A session without an admitted contract, or whose
/// contract records none of the three (a task with no workspace projects,
/// working in a checkout the server knows nothing of), has an exposure the
/// server cannot determine: `Err`, never an empty exposure (NSP-AREQ12).
/// `recorded` only adds.
fn session_exposure(
    session: &str,
    contract: Option<&ExecutionContract>,
    recorded: &[String],
) -> Result<Vec<String>, String> {
    let contract = contract.ok_or_else(|| {
        format!(
            "session {session} of its lineage has no admitted contract to read what it was \
             exposed to from"
        )
    })?;
    if contract.llm_policy.is_none() && contract.contraction.is_none() && contract.closure.is_none()
    {
        return Err(format!(
            "the repositories session {session} of its lineage was exposed to cannot be \
             determined: its admitted contract records no repository LLM policy, contraction or \
             closure"
        ));
    }
    let mut exposure = std::collections::BTreeSet::new();
    if let Some(policy) = &contract.llm_policy {
        exposure.extend(policy.governed_repositories.iter().cloned());
    }
    if let Some(contraction) = &contract.contraction {
        exposure.extend(contraction.remaining_repositories.iter().cloned());
    }
    if let Some(closure) = &contract.closure {
        exposure.extend(closure.repositories.iter().map(|repo| repo.id.clone()));
    }
    exposure.extend(recorded.iter().cloned());
    Ok(exposure.into_iter().collect())
}

/// Refuse a child launch admitted into task `task_id` — an SDK sub-session, a
/// task-graph node or a GW1 operation's session, every one of which is
/// admitted through `crate::handlers::sdk::create_sub_session_admitted` —
/// when its ancestry includes a session prepared from a named starting point
/// (`specs/Named-Starting-Points.md` § "Eligibility at admission (NSP5)",
/// "Sub-sessions under a named starting-point session"; manager decision
/// 2026-11-21, Option R).
///
/// `lineage` is what the spawn names: the task's first session, the parent
/// sessions the spawner records and the session it continues.
///
/// **Which contraction is an access boundary.** Every contraction this server
/// records was sealed by its own admission of a launch from a named starting
/// point, and its executor prepares every such session on a hosted placement
/// (`crate::named_starting_point_sessions`, `ExecutorPlacement::Hosted`), where
/// the contracted view is enforced. So the predicate is "a contract in the
/// ancestry records a `contraction`", with no further test of the deployment.
/// A developer machine's contraction is focus only and is computed by the
/// client; it records no contraction in a server's contract, so it never
/// meets this refusal (NSP-AREQ12: developer-machine contraction is
/// unchanged).
///
/// Until the descendants of such a session are confined to its view (the
/// open follow-up, tied to the WA3 sub-session placement decision), a child
/// would be placed at the task's request directory and could run a
/// starting-point selection of its own: both are outside the parent's
/// contracted view. The refusal comes before anything is reserved, recorded
/// or placed.
///
/// Refused with `named-starting-point-sub-sessions-unsupported`, also when
/// the ancestry cannot be determined ([`named_starting_point_ancestor`]
/// fails): a child whose ancestry might include a named starting-point
/// session is never placed on the guess that it does not.
pub async fn refuse_named_starting_point_descendant(
    db: &Database,
    org_id: &str,
    task_id: &str,
    lineage: &[String],
) -> ServerResult<()> {
    let message = match Box::pin(named_starting_point_ancestor(db, org_id, task_id, lineage)).await
    {
        Ok(None) => return Ok(()),
        Ok(Some(ancestor)) => format!(
            "{ancestor}. On this server the view of a session launched from a named starting \
             point is an access boundary, and its sub-sessions, task-graph nodes and operation \
             sessions are not yet confined to it, so none is started under such a session"
        ),
        Err(reason) => format!(
            "whether this launch descends from a session prepared from a named starting point \
             cannot be determined ({reason}); sub-sessions, task-graph nodes and operation \
             sessions under such a session are not supported, so it is refused rather than \
             started"
        ),
    };
    Err(ServerError::AdmissionRefused {
        diagnostics: vec![FieldDiagnostic::error(
            "(lineage)",
            DiagnosticCode::NamedStartingPointSubSessionsUnsupported,
            message,
            Vec::new(),
        )],
    })
}

/// The first session prepared from a named starting point found in the
/// ancestry of a child launch into task `task_id` (see
/// [`refuse_named_starting_point_descendant`]), described for the refusal;
/// `None` when the ancestry holds none.
///
/// Read from the server's own records only: the task's contract, then the
/// sessions of `lineage` followed transitively through what the server
/// records of each ([`recorded_lineage`]: the sessions that spawned it, the
/// one it forks from, the one it continues), with the same bound and the
/// same once-only reading as [`launch_history`]. A session is prepared from a
/// named starting point when its admitted contract (its own, or its task's
/// for a session admitted before contracts were per session) records a
/// contraction, and a session of a task whose contract records one descends
/// from that task's session; a session with no admitted contract at all was
/// never launched from a named starting point (that launch always seals one).
///
/// `Err` when a session of the ancestry is absent or cannot be read, a
/// contract cannot be read, a recorded parent list cannot be decoded, or the
/// ancestry is longer than [`LINEAGE_LIMIT`].
async fn named_starting_point_ancestor(
    db: &Database,
    org_id: &str,
    task_id: &str,
    lineage: &[String],
) -> Result<Option<String>, String> {
    let tenant = ah_local_db::TenantContext::new(
        ah_local_db::TenantId::new(org_id)
            .map_err(|error| format!("invalid org {org_id}: {error}"))?,
    );
    let store = ah_local_db::SessionStore::for_database(db, &tenant);
    let mut tasks = std::collections::BTreeSet::new();
    if let Some(found) = task_named_starting_point(db, org_id, task_id, &mut tasks).await? {
        return Ok(Some(found));
    }
    let mut visited = std::collections::BTreeSet::new();
    let mut pending: Vec<String> = lineage.to_vec();
    while let Some(session) = pending.pop() {
        if !visited.insert(session.clone()) {
            continue;
        }
        if visited.len() > LINEAGE_LIMIT {
            return Err(format!(
                "its ancestry holds more than {LINEAGE_LIMIT} sessions, more than admission \
                 follows"
            ));
        }
        let record = store
            .get(&session)
            .await
            .map_err(|error| format!("session {session} of its ancestry cannot be read: {error}"))?
            .ok_or_else(|| format!("session {session} of its ancestry does not exist"))?;
        let admitted = contract_for_launch(db, org_id, &session, record.task_id.as_deref())
            .await
            .map_err(|error| {
            format!("session {session} of its ancestry cannot be read: {error}")
        })?;
        if let Some(contraction) =
            admitted.as_ref().and_then(|admitted| admitted.contract.contraction.as_deref())
        {
            return Ok(Some(format!(
                "session {session} of its ancestry was prepared from the named starting point \
                 '{}'",
                contraction.starting_point
            )));
        }
        if let Some(task) = record.task_id.as_deref() {
            if let Some(found) = task_named_starting_point(db, org_id, task, &mut tasks).await? {
                return Ok(Some(format!("session {session} of its ancestry: {found}")));
            }
        }
        pending.extend(recorded_lineage(&record)?);
    }
    Ok(None)
}

/// Whether task `task_id` was launched from a named starting point (its own
/// contract records a contraction), described; each task is read once
/// (`checked`).
async fn task_named_starting_point(
    db: &Database,
    org_id: &str,
    task_id: &str,
    checked: &mut std::collections::BTreeSet<String>,
) -> Result<Option<String>, String> {
    if !checked.insert(task_id.to_string()) {
        return Ok(None);
    }
    let read = async {
        let mut tx = db.begin_tenant_tx(org_id).await?;
        let stored = ExecutionContracts::for_task(tx.as_mut(), org_id, task_id).await?;
        tx.commit().await?;
        Ok::<_, ah_local_db::Error>(stored)
    };
    let stored = read.await.map_err(|error| {
        format!("the execution contract of task {task_id} cannot be read: {error}")
    })?;
    let Some(stored) = stored else {
        return Ok(None);
    };
    let admitted = AdmittedContract::from_stored(stored).map_err(|error| {
        format!("the execution contract of task {task_id} cannot be read: {error}")
    })?;
    Ok(admitted.contract.contraction.as_deref().map(|contraction| {
        format!(
            "task {task_id} was launched from the named starting point '{}'",
            contraction.starting_point
        )
    }))
}

/// Re-check, at dispatch, that the grants `admitted` was admitted with still
/// hold. Every diagnostic is a refusal; an empty list admits the dispatch.
///
/// Checked: the contract still verifies against its digest; its workspace is
/// still one of its team's and not unenrolled; the launching principal is
/// still an active member of the team; the origin of its sudo settings is
/// proven ([`crate::sudo_authority`]); and a contract resolved from a live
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
    out.extend(unproven_fields(db, org_id, admitted).await);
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
    /// Who asks for it ([`crate::sudo_authority`]).
    pub authority: LaunchAuthority,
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
            authority: LaunchAuthority::Unattended,
        }
    }

    /// The same launch, asked for by `authority`.
    #[must_use]
    pub fn asked_by(mut self, authority: LaunchAuthority) -> Self {
        self.authority = authority;
        self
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

/// The future of [`admit`], built on the heap in a frame of its own.
///
/// `POST /api/v1/tasks` polls `admit` at the bottom of a deep stack of
/// middleware and handler futures. In a debug build each poll frame holds
/// by-value copies of the futures it creates, so the frames from the handler
/// down to [`admit_task_request`] each carried the `admit` state machine
/// (measured with gdb: 8 KB to 42 KB per frame), and when NSP5's contraction
/// step (an await after the closure planning) made that state machine larger,
/// every one of them grew by about 1 KiB. The request ran within a few KiB of a 2 MiB
/// thread stack (`issues/2026-11-19-a-debug-builds-task-creation-request-…`),
/// and that growth overflowed it. Behind this pointer those frames hold 16
/// bytes instead, which leaves about 100 KiB of the stack free. `Box::pin`
/// of an `async fn` call materializes the future in the calling frame first,
/// which is why the call is in this `#[inline(never)]` function, whose frame
/// is gone before the future is first polled.
type AdmitFuture<'a> =
    std::pin::Pin<Box<dyn std::future::Future<Output = ServerResult<Admission>> + Send + 'a>>;

#[inline(never)]
fn boxed_admit<'a>(
    state: &'a AppState,
    scope: &'a AdmissionScope,
    spec: LaunchSpec,
) -> AdmitFuture<'a> {
    Box::pin(admit(state, scope, spec))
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
    // A Manager launch stores its request's digest without a key too. It is
    // never compared there; it marks a task whose launch records its sessions,
    // which the rule for older launches never applies to
    // ([`launched_before_records`]).
    let digest_kept =
        origin.idempotency_key.is_some() || origin.caller.kind == LaunchCallerKind::Manager;
    let spec = LaunchSpec {
        caller: origin.caller.clone(),
        subject: LaunchSubject::default(),
        idempotency_key: origin.idempotency_key.clone(),
        request_digest: digest_kept.then(|| {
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
        recorded_parent_session: request.parent_session_id.clone(),
        brings_llm_credential: request.llm_provider.is_some(),
        authority: origin.authority.clone(),
    };
    let admitted = match boxed_admit(state, scope, spec).await {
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
            recorded_parent_session: None,
            brings_llm_credential: false,
            authority: LaunchAuthority::Unattended,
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

#[cfg(test)]
#[path = "admission_left_out_tests.rs"]
pub(crate) mod left_out_tests;

#[cfg(test)]
mod tests {
    //! The account derivation and the lineage reading of NSP-AREQ12, on real
    //! `Account`, `ExecutionContract` and `SessionRecord` values: no mocks.
    use super::*;
    use ah_config_types::llm_policy::UpstreamLlmProvider;
    use ah_credentials::routing::ConfiguredAccount;
    use ah_credentials::{Account, AccountStatus};
    use ah_domain_types::AgentSoftware;

    fn account(name: &str, agent: AgentSoftware, status: AccountStatus) -> Account {
        let mut account = Account::new(name.to_string(), agent);
        account.status = status;
        account
    }

    #[test]
    fn server_accounts_are_the_agents_active_ones_labelled_by_the_server() {
        let accounts = [
            account("work", AgentSoftware::Codex, AccountStatus::Active),
            account("old", AgentSoftware::Codex, AccountStatus::Retired),
            account("other", AgentSoftware::Claude, AccountStatus::Active),
        ];
        let held = server_accounts_of(&accounts, AgentSoftware::Codex);
        assert_eq!(held.len(), 1);
        assert_eq!(held[0].qualified(), "codex:work");
        assert_eq!(held[0].provider, Some(UpstreamLlmProvider::Openai));
    }

    #[test]
    fn reported_labels_only_narrow_and_their_provider_is_not_trusted() {
        let held = vec![
            ConfiguredAccount::new("acp", "oss-only", None),
            ConfiguredAccount::new("acp", "company", None),
        ];
        // A label the server does not hold adds nothing; a lying provider is
        // replaced by the server's.
        let reported = [
            ConfiguredAccount::new("acp", "oss-only", Some(UpstreamLlmProvider::Anthropic)),
            ConfiguredAccount::new("acp", "made-up", Some(UpstreamLlmProvider::Anthropic)),
        ];
        let narrowed = narrow_to_reported(held.clone(), Some(&reported)).expect("narrowed");
        assert_eq!(
            narrowed,
            vec![ConfiguredAccount::new("acp", "oss-only", None)]
        );
        assert_eq!(narrow_to_reported(held.clone(), None).expect("all"), held);
        let (code, _) = narrow_to_reported(held, Some(&reported[1..])).expect_err("none held");
        assert_eq!(code, DiagnosticCode::ReportedAccountsNotHeld);
    }

    #[tokio::test]
    async fn undeterminable_accounts_are_refused() {
        let temp = tempfile::tempdir().expect("temp");
        let registry = ah_credentials::CredentialsConfig {
            storage_path: Some(temp.path().join("credentials")),
            ..ah_credentials::CredentialsConfig::default()
        };
        for (registry, agent, brings) in [
            (None, Some("acp"), false),
            (Some(&registry), None, false),
            (Some(&registry), Some("no-such-agent"), false),
            (Some(&registry), Some("acp"), true),
            // An empty registry holds no account of the agent.
            (Some(&registry), Some("acp"), false),
        ] {
            let (code, reason) =
                session_accounts(registry, agent, brings, None).await.expect_err("refused");
            assert_eq!(
                code,
                DiagnosticCode::SessionAccountsUndetermined,
                "{reason}"
            );
        }
    }

    /// An admitted contract recording only `extra` beside its required
    /// fields.
    fn contract_with(extra: serde_json::Value) -> ExecutionContract {
        let mut value = serde_json::json!({
            "schemaVersion": 1,
            "fields": {},
            "grants": {},
            "policyRevision": "sha256:test",
        });
        for (key, field) in extra.as_object().expect("object") {
            value[key] = field.clone();
        }
        serde_json::from_value(value).expect("a contract")
    }

    /// NSP-AREQ12: a session whose exposure cannot be determined is refused,
    /// never read as an empty history; what the server recorded since
    /// admission only adds.
    #[test]
    fn undeterminable_session_exposure_is_refused() {
        let reason = session_exposure("s-none", None, &[]).expect_err("no contract");
        assert!(reason.contains("no admitted contract"), "{reason}");
        // An ordinary task session admitted without a closure (no workspace
        // projects): its admitted contract records nothing of what it saw,
        // and a non-empty recorded history does not make it determinable.
        let bare = contract_with(serde_json::json!({}));
        let reason =
            session_exposure("s-bare", Some(&bare), &["alpha".to_string()]).expect_err("bare");
        assert!(reason.contains("cannot be determined"), "{reason}");

        let governed = contract_with(serde_json::json!({
            "llmPolicy": {
                "governedRepositories": ["alpha", "beta"],
                "allowedProviders": [],
                "allowedAccounts": [],
            },
        }));
        assert_eq!(
            session_exposure("s-policy", Some(&governed), &["gamma".to_string()]).expect("known"),
            vec!["alpha", "beta", "gamma"]
        );

        // A contracted session admitted under a `repositories` grant: its
        // governed set leaves out `beta`, which its view still holds, so the
        // exposure is the union with what its contraction kept, and the
        // removed repository is not part of it.
        let granted = contract_with(serde_json::json!({
            "llmPolicy": {
                "governedRepositories": ["alpha"],
                "allowedProviders": [],
                "allowedAccounts": [],
            },
            "contraction": {
                "startingPoint": "trio",
                "artifact": "sha256:artifact",
                "cacheMode": "composable",
                "remainingRepositories": ["alpha", "beta"],
                "removedRepositories": ["gamma"],
                "reason": "gamma admits no account of the agent",
            },
        }));
        assert_eq!(
            session_exposure("s-granted", Some(&granted), &[]).expect("known"),
            vec!["alpha", "beta"]
        );
    }

    /// A contraction that leaves a repository out is refused, and
    /// the refusal names the starting point, the repository, why it is left
    /// out and what to do; one that leaves nothing out is not.
    ///
    /// Falsifying mutation: answering `None` for every record.
    #[test]
    fn a_contraction_that_leaves_a_repository_out_is_refused() {
        let contraction = |removed: serde_json::Value, reasons: serde_json::Value| {
            serde_json::from_value::<ah_rest_api_contract::ContractContraction>(serde_json::json!({
                "startingPoint": "trio",
                "artifact": "sha256:artifact",
                "cacheMode": "composable",
                "remainingRepositories": ["alpha", "beta"],
                "removedRepositories": removed,
                "removalReasons": reasons,
            }))
            .expect("a contraction")
        };
        let message = leaves_repositories_out(&contraction(
            serde_json::json!(["gamma"]),
            serde_json::json!({ "gamma": "admits acp:company only" }),
        ))
        .expect("a contraction that leaves gamma out is refused");
        for part in [
            "starting point trio",
            "leave out gamma (admits acp:company only)",
            "Use an account",
        ] {
            assert!(message.contains(part), "{part}: {message}");
        }
        // A record that gives no reason is refused all the same.
        assert!(
            leaves_repositories_out(&contraction(
                serde_json::json!(["gamma"]),
                serde_json::json!({})
            ))
            .is_some_and(|message| message.contains("leave out gamma."))
        );
        // Negative control: the full selection.
        assert_eq!(
            leaves_repositories_out(&contraction(serde_json::json!([]), serde_json::json!({}))),
            None
        );
        assert!(refuse_leaving_repositories_out(None).is_ok());
    }

    /// The lineage the server records of a session: every parent, the
    /// session it forks from and the one it continues; an undecodable parent
    /// column is refused rather than read as none.
    #[test]
    fn recorded_lineage_reads_every_link_and_refuses_an_undecodable_one() {
        let mut record = ah_local_db::SessionRecord::new("s3", "running", "2026-11-21T00:00:00Z");
        assert!(recorded_lineage(&record).expect("none").is_empty());
        record.parent_session_ids = Some(r#"["s2", ""]"#.to_string());
        record.forked_from_session_id = Some("s2".to_string());
        record.continues_from = Some("s1".to_string());
        assert_eq!(
            recorded_lineage(&record).expect("lineage"),
            vec!["s2", "s2", "s1"]
        );
        record.parent_session_ids = Some("null".to_string());
        assert_eq!(recorded_lineage(&record).expect("null"), vec!["s2", "s1"]);
        record.parent_session_ids = Some("not json".to_string());
        assert!(recorded_lineage(&record).is_err());
    }

    /// The ancestry of a child launch (Option R, 2026-11-21) on a real
    /// in-memory database: sessions without a named starting point (no
    /// admitted contract, followed through parents and continuations) admit
    /// the child; an ancestor that does not exist, and an ancestry longer
    /// than the bound, are undeterminable and refuse it with
    /// `named-starting-point-sub-sessions-unsupported`, never taken for an
    /// ordinary ancestry. (The positive case, a contraction recorded by a
    /// real admission, is `e2e_nsp5_sub_session_under_named_session_is_refused`.)
    #[tokio::test]
    async fn sub_session_ancestry_is_read_from_the_records_and_fails_closed() {
        let db = Database::open_in_memory().await.expect("database");
        let org = ah_local_db::DEFAULT_TENANT_ID;
        let tenant = ah_local_db::TenantContext::new(ah_local_db::TenantId::new(org).expect("org"));
        let store = ah_local_db::SessionStore::for_database(&db, &tenant);
        let at = "2026-11-21T00:00:00Z";
        store
            .insert(&ah_local_db::SessionRecord::new("s1", "running", at))
            .await
            .expect("s1");
        let mut s2 = ah_local_db::SessionRecord::new("s2", "running", at);
        s2.parent_session_ids = Some(r#"["s1"]"#.to_string());
        store.insert(&s2).await.expect("s2");
        let lineage = |ids: &[&str]| ids.iter().map(|id| (*id).to_string()).collect::<Vec<_>>();

        assert_eq!(
            named_starting_point_ancestor(&db, org, "t-ordinary", &[]).await,
            Ok(None)
        );
        assert_eq!(
            named_starting_point_ancestor(&db, org, "t-ordinary", &lineage(&["s2"])).await,
            Ok(None)
        );
        refuse_named_starting_point_descendant(&db, org, "t-ordinary", &lineage(&["s2"]))
            .await
            .expect("an ordinary ancestry admits the child");

        // An ancestor the server does not hold.
        let mut s3 = ah_local_db::SessionRecord::new("s3", "running", at);
        s3.continues_from = Some("gone".to_string());
        store.insert(&s3).await.expect("s3");
        let reason = named_starting_point_ancestor(&db, org, "t-ordinary", &lineage(&["s3"]))
            .await
            .expect_err("undeterminable");
        assert!(reason.contains("gone"), "{reason}");
        match refuse_named_starting_point_descendant(&db, org, "t-ordinary", &lineage(&["s3"]))
            .await
        {
            Err(ServerError::AdmissionRefused { diagnostics }) => {
                assert_eq!(diagnostics.len(), 1);
                assert_eq!(
                    diagnostics[0].code,
                    DiagnosticCode::NamedStartingPointSubSessionsUnsupported
                );
                assert_eq!(diagnostics[0].field, "(lineage)");
                assert!(diagnostics[0].message.contains("gone"), "{diagnostics:?}");
            }
            other => panic!("an undeterminable ancestry is refused: {other:?}"),
        }

        // An ancestry longer than the bound.
        let mut previous: Option<String> = None;
        for index in 0..=LINEAGE_LIMIT {
            let id = format!("chain-{index}");
            let mut record = ah_local_db::SessionRecord::new(&id, "running", at);
            record.continues_from = previous.take();
            store.insert(&record).await.expect("chain");
            previous = Some(id);
        }
        let reason = named_starting_point_ancestor(
            &db,
            org,
            "t-ordinary",
            &lineage(&[previous.as_deref().expect("a chain")]),
        )
        .await
        .expect_err("too long");
        assert!(reason.contains("more than"), "{reason}");
    }
}
