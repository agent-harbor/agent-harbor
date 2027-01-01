// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Hosted session placement: a hosted server never runs a tenant's session.
//!
//! A hosted deployment runs every tenant session on one of the creating
//! organization's own executors — "a fresh VM/microVM (or equivalently strong
//! sandbox) per session" (`platform/specs/Platform-Commercial.md`, *Hosted
//! executor isolation is mandatory*), with the server role that "does NOT mutate
//! user filesystems" (`specs/REST-Service/API.md`, *Single-topology
//! architecture*). This module is the one place that decides where a hosted
//! session runs, and the one place that runs the placed session's lifecycle, for
//! every path that creates one:
//!
//! | Path                                             | Placement query                                   |
//! | ------------------------------------------------ | ------------------------------------------------- |
//! | `POST /api/v1/tasks` (native, `manager-harness`) | the caller's team; `agentHarbor.executorId` pins  |
//! | `POST /api/v1/sessions`                          | the caller's team; a named task's executor first  |
//! | `POST /api/v1/tasks/{id}/sub-sessions`, graph    | the task's team and `requires`; its executor first |
//! | `POST /api/v1/sessions/{id}/branch` (and M12)    | the parent session's executor, and only it        |
//! | ACP `session/new`                                | the authenticated caller's org                    |
//!
//! The contract is `specs/Hosted-Tenant-Isolation.md` §"Hosted session
//! placement". Three properties hold for every path:
//!
//! - **Placement is atomic with the session.** The `sessions` row, its launch
//!   parameters and its `hosted_executor_assignments` row commit in ONE signed
//!   transaction of the session's organization ([`place_session`]). No replica
//!   ever sees a `queued` session without the executor it was placed on, and a
//!   failed placement leaves no session behind.
//! - **The local executor claims nothing.** [`local_execution_allowed`] is false
//!   in every hosted deployment; the server's `TaskExecutor` neither polls for
//!   queued sessions nor starts one (defence in depth for any path that ever
//!   writes an unplaced row).
//! - **A session finalizes only itself.** A placed session's executor result
//!   ends the SESSION. Its task is then reconciled from all of the task's
//!   sessions by the same rule the local executor uses
//!   ([`crate::executor::final_task_status_from_session_records`]), so a
//!   sub-session finishing while the task's own session still runs leaves the
//!   task running. Recovery after a restart resumes task-bound and task-less
//!   sessions alike ([`recover_jobs`]).
//! - **A placement carries its assembled prompt.** The prompt of an agent
//!   session (Enabled-Practices EP2) is assembled when it is placed, from the
//!   request that creates it, and recorded in `session_prompt_snapshots` in
//!   that same transaction ([`place_session`]); every dispatch of it — the
//!   first, or one recovered after a restart — sends the recorded snapshot and
//!   assembles nothing ([`placed_prompt_snapshot`]).
//!
//! A `script` or `workflow` operation's EXECUTION session is placed the same
//! way, but only on an executor that advertises `operations.program`
//! ([`operation_program_requirement`]), and its executor receives an
//! `ExecuteOperation` command instead of `ExecuteAgent`. Its job holds the
//! operation's execution lease while the executor is connected and reports
//! the executor's answer on the operation's row ([`execute_operation_job`];
//! `specs/Graph-Workflows.md`, "Operation executions on an organization's
//! executor").

use crate::config::{DeploymentMode, ServerConfig};
use crate::error::{ServerError, ServerResult};
use crate::executor_routing::{ExecutorRoute, ExecutorSessionRouter};
use crate::models::InternalSession;
use crate::state::AppState;
use ah_domain_types::executor_features::{FeatureName, RequiredFeature};
use ah_executor_control_proto::{
    AdvertisedWorkflowCommand, AgentCredentialEnv, OPERATION_PROGRAM_FEATURE,
    OperationExecutionRequest, PullRpcRequest, PullRpcResponse, ResumeAgentRequest, ResumeSource,
    WORKFLOW_COMMANDS_ATTRIBUTE, WORKFLOW_PINS_ATTRIBUTE,
};
use ah_local_db::placement::{
    ManagedHostAdmission, ManagedHostRefusal, PlacementError, PlacementScope, UnmetFeatureReason,
};
use ah_local_db::{
    CommandStore, DEFAULT_CELL_ID, ExecutorGatewayStore, ExecutorPlacementMatcher,
    HostedExecutorAssignmentStore, NewHostedExecutorAssignment, SessionRecord, TaskId,
    TaskLaunchParamsRecord, TaskLaunchParamsStore, TaskStore, TeamId, TenantContext, TenantId,
    UpdateTaskParams,
};
use ah_rest_api_contract::{ExtensionsRequest, SessionEvent, SessionLogLevel, SessionStatus};
use std::collections::BTreeSet;

/// How a deployment runs a session that any path creates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionExecution {
    /// The server's own executor runs it: a single-user daemon, a self-hosted
    /// multi-tenant server without the commercial platform, and the hosted
    /// shape's local identity fixtures.
    Local,
    /// The session is placed on one of the creating organization's own
    /// executors (`platform.byo_executor_enabled` in a multi-tenant platform
    /// deployment). The hosted server runs none of it.
    OrgExecutor,
    /// A real hosted deployment with no executor gateway enabled. Nothing may
    /// run a tenant session here: the server must not, and no executor can be
    /// reached. Session-creating paths refuse rather than leave a `queued`
    /// session nobody will ever run.
    Unavailable,
}

/// The execution mode of `config`'s deployment.
pub fn session_execution(config: &ServerConfig) -> SessionExecution {
    let platform_multi_tenant =
        config.deployment_mode == DeploymentMode::MultiTenant && config.platform.enabled;
    if platform_multi_tenant && config.platform.byo_executor_enabled {
        SessionExecution::OrgExecutor
    } else if platform_multi_tenant && !config.platform.local_identity_fixtures_enabled {
        SessionExecution::Unavailable
    } else {
        SessionExecution::Local
    }
}

/// Whether the server's own `TaskExecutor` may claim and start sessions.
///
/// False in every hosted deployment, whatever path wrote the session: this is
/// the defence in depth behind per-path placement, so a path that ever writes an
/// unplaced `queued` row leaves a session nobody runs, never one the hosted
/// server runs.
pub fn local_execution_allowed(config: &ServerConfig) -> bool {
    session_execution(config) == SessionExecution::Local
}

/// Whether this server serves several people: a multi-tenant deployment, or
/// a single-user one whose `[auth.api_keys]` table gives keys to people by
/// name (`ServerConfig::api_keys`), which exists to tell them apart. The
/// server can't tell whether the names in that table are different people,
/// so any name counts: a server that lists only its owner's own key there
/// needs the administrator's setting too. The per-user daemon has no such
/// table: its key, its named keys and the JWT secret it derives all
/// authenticate its owner.
pub fn serves_several_people(config: &ServerConfig) -> bool {
    config.deployment_mode == DeploymentMode::MultiTenant
        || config.api_keys.as_ref().is_some_and(|keys| !keys.is_empty())
}

/// The key of the server's own configuration file with which its
/// administrator lets this server's own executor run the tasks of a
/// server that serves several people ([`other_peoples_tasks_refusal`]).
pub const RUN_TASKS_OF_OTHER_PEOPLE_KEY: &str = "execution.run_tasks_of_other_people";

/// Why this server starts no task on its own host, whether created,
/// scheduled, forked or resumed: it serves several people
/// ([`serves_several_people`]) and runs their sessions here, and its
/// administrator has not set [`RUN_TASKS_OF_OTHER_PEOPLE_KEY`]. `None` when it
/// may: a server with one person, one that runs no session here, or one whose
/// administrator set the key. Every start passes this one decision: the
/// executor's (`TaskExecutor::ensure_local_execution_allowed`), and the task
/// handler's for the orchestrated engines, which it starts itself
/// (`handlers::tasks::create_task_from_body`).
pub fn other_peoples_tasks_refusal(config: &ServerConfig) -> Option<String> {
    if !serves_several_people(config)
        || session_execution(config) != SessionExecution::Local
        || config.run_tasks_of_other_people
    {
        return None;
    }
    Some(format!(
        "this server serves several people and starts no task on its own executor, because its \
         administrator has not set {RUN_TASKS_OF_OTHER_PEOPLE_KEY} = true in the server's own \
         configuration file: with it set, whoever may start tasks here shares the account this \
         server runs as"
    ))
}

/// Refuse to create a session a hosted deployment cannot run anywhere.
pub fn refuse_unavailable_execution(config: &ServerConfig) -> ServerResult<SessionExecution> {
    match session_execution(config) {
        SessionExecution::Unavailable => Err(ServerError::ServiceUnavailable(
            "This hosted deployment runs sessions only on an organization's own executors, \
             and no executor gateway is enabled (platform.byo_executor_enabled is off)"
                .to_string(),
        )),
        execution => Ok(execution),
    }
}

/// Refuse to touch this server's own filesystem on a tenant's behalf.
///
/// A hosted session's workspace path, and a hosted task's, name a directory on
/// the organization's executor, which the server never validates: reading it
/// here would hand whatever the hosted server holds at that path to the
/// tenant. Every route that has an executor to ask serves the workspace from
/// that executor instead ([`crate::hosted_workspace`], Batch E1). The routes
/// left calling this have none: the git-worktree fallback of a session with no
/// executor placement, and the `workspacePath` filters of the snapshot and
/// branch listings, which would probe this server's own directories. They
/// refuse with `501` after authorizing the caller and before any filesystem
/// access (`specs/Hosted-Tenant-Isolation.md` §"The server's own filesystem").
pub fn refuse_server_filesystem(config: &ServerConfig, operation: &str) -> ServerResult<()> {
    if local_execution_allowed(config) {
        return Ok(());
    }
    Err(ServerError::NotImplemented(format!(
        "{operation} is not available in a hosted deployment yet: a hosted session's workspace \
         is on its organization's executor, and the hosted server never reads or writes it"
    )))
}

/// The REST base URL an organization's executor reaches this deployment at.
///
/// A placed session that calls back into the API (the manager harness's SDK
/// calls) runs on another host, so the server's own loopback port is useless to
/// it. The canonical front-door origin is the address every client of a hosted
/// deployment uses (`platform.canonical_origin`, default
/// [`ah_platform_api::front_door::DEFAULT_CANONICAL_ORIGIN`]).
pub fn executor_api_base_url(config: &ServerConfig) -> String {
    format!("{}/api/v1", executor_api_origin(config))
}

/// The origin (no `/api/v1`, no trailing `/`) an organization's executor
/// reaches this deployment at: [`executor_api_base_url`] without its path, as
/// a placed Manager session's CLI is told it in `AH_API_BASE_URL`.
pub fn executor_api_origin(config: &ServerConfig) -> String {
    let origin = config
        .platform
        .canonical_origin
        .as_deref()
        .unwrap_or(ah_platform_api::front_door::DEFAULT_CANONICAL_ORIGIN);
    origin.trim_end_matches('/').to_string()
}

/// What a session must be placed on.
#[derive(Debug, Default, Clone)]
pub struct PlacementQuery<'a> {
    /// The team the session is placed under; `None` is org-level. The candidate
    /// set is the org's executors that serve this team (OT5).
    pub team: Option<&'a str>,
    /// The ONLY executor the session may run on (`agentHarbor.executorId`, or a
    /// branch's parent executor). Not active ⇒ the session is unplaceable.
    pub required_executor: Option<&'a str>,
    /// An executor to prefer when it qualifies (a sub-session's task executor,
    /// which holds the task's workspace).
    pub preferred_executor: Option<&'a str>,
    /// Capabilities every candidate must advertise (the task's `requires`
    /// conjoined with the work's own).
    pub required_features: &'a [RequiredFeature],
    /// The requesting principal, for owner-scoped (self-enrolled) executors.
    pub owner_user: Option<&'a str>,
}

/// Why no executor could take a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlacementRefusal {
    /// No executor of the organization (for the team) is connected; with
    /// `requested`, the named executor is not.
    NoConnectedExecutor { requested: Option<String> },
    /// Executors are connected, but none satisfies these requirements.
    Unmet(Vec<UnmetFeatureReason>),
    /// The only executors that could take the work are managed hosts that take
    /// no hosted work as they stand (Executor-Enrollment §3.1.1, K2, decisions
    /// D4 and D6): an unbound Windows managed host, or a multi-principal one
    /// whose sessions are not isolated from the host. Always a `409` with the
    /// refusal's own code.
    ManagedHostIsolation(ManagedHostRefusal),
}

impl PlacementRefusal {
    /// The `409 no_matching_executor` an SDK caller reads
    /// (`specs/Task-Orchestration-SDK.md` §"Requirements, not resources").
    ///
    /// A fleet with nothing connected is reported against the pseudo-feature
    /// `executor.connected`: `unmet` names what is missing and never which
    /// executors were considered.
    pub fn into_no_matching_executor(self) -> ServerError {
        match self {
            PlacementRefusal::Unmet(unmet) => ServerError::NoMatchingExecutor { unmet },
            PlacementRefusal::ManagedHostIsolation(refusal) => refusal.into(),
            PlacementRefusal::NoConnectedExecutor { .. } => ServerError::NoMatchingExecutor {
                unmet: vec![UnmetFeatureReason {
                    name: connected_executor_feature(),
                    reason: "no executor in this task's fleet is connected".to_string(),
                }],
            },
        }
    }

    /// The refusal a direct session request reads: `503` while nothing is
    /// connected (the caller can retry once an executor connects, exactly as
    /// `POST /api/v1/tasks` always answered), `409` when requirements are unmet.
    pub fn into_unavailable(self) -> ServerError {
        match self {
            PlacementRefusal::Unmet(unmet) => ServerError::NoMatchingExecutor { unmet },
            PlacementRefusal::ManagedHostIsolation(refusal) => refusal.into(),
            PlacementRefusal::NoConnectedExecutor { requested } => {
                ServerError::ServiceUnavailable(match requested {
                    Some(executor_id) => {
                        format!(
                            "Requested BYO executor '{executor_id}' is not active for this tenant"
                        )
                    }
                    None => "No active BYO executor is connected for this tenant".to_string(),
                })
            }
        }
    }
}

fn connected_executor_feature() -> FeatureName {
    FeatureName::new("executor.connected").expect("`executor.connected` is a canonical name")
}

fn placement_unavailable(tenant: &TenantContext, detail: String) -> ServerError {
    tracing::error!(
        org_id = %tenant.org_id(),
        error = %detail,
        "hosted placement authority is unavailable"
    );
    ServerError::ServiceUnavailable("Hosted executor placement is temporarily unavailable".into())
}

/// The executors of `tenant` connected right now (a live gateway lease bound to
/// an active issued SVID) that serve `query.team` and that `query.owner_user`
/// may use, in the gateway store's order (the order [`choose_executor`] has
/// always taken its first candidate from). `query.required_executor` is NOT
/// applied here.
///
/// Fleet Connect M1 §2.4.5: a self-enrolled executor is someone's personal
/// machine, a candidate only for its owner or for a member of a team it was
/// widened to — the same predicate the capability matcher applies, here for
/// connected executors that may advertise no inventory at all.
///
/// Executor-Enrollment §3.1.1, K2 (D4, D6): a managed-class executor must also
/// pass the managed-host rules
/// ([`ah_local_db::placement::managed_host_admission_on`]). One it refuses is
/// returned with its refusal instead, so a placement left with no candidate
/// can say why (`409`); a managed host bound to another principal is simply
/// not a candidate. Every other executor is placed exactly as before.
async fn connected_admitted_executors_on(
    tx: &mut sqlx::AnyConnection,
    tenant: &TenantContext,
    query: &PlacementQuery<'_>,
) -> ServerResult<ConnectedCandidates> {
    let org_id = tenant.org_id().as_ref();
    let active = ExecutorGatewayStore::list_active_for_team_on(
        &mut *tx,
        DEFAULT_CELL_ID,
        org_id,
        query.team,
        chrono::Utc::now().timestamp(),
    )
    .await
    .map_err(|err| placement_unavailable(tenant, err.to_string()))?;
    let mut candidates = ConnectedCandidates::default();
    for gateway in active {
        let admitted = ah_local_db::placement::owner_admits_executor_on(
            &mut *tx,
            org_id,
            &gateway.executor_id,
            query.owner_user,
        )
        .await
        .map_err(|err| placement_unavailable(tenant, err.to_string()))?;
        if !admitted {
            continue;
        }
        match managed_admission_on(tx, tenant, &gateway.executor_id, query.owner_user).await? {
            ManagedHostAdmission::NotManaged | ManagedHostAdmission::Admitted => {
                candidates.admitted.push(gateway.executor_id);
            }
            ManagedHostAdmission::OtherPrincipal => {}
            ManagedHostAdmission::Refused(refusal) => {
                candidates.refused.push((gateway.executor_id, refusal));
            }
        }
    }
    Ok(candidates)
}

/// The connected executors a placement may consider
/// ([`connected_admitted_executors_on`]).
#[derive(Debug, Default)]
struct ConnectedCandidates {
    /// Executors the work may be placed on, in the gateway store's order.
    admitted: Vec<String>,
    /// Managed hosts that passed the owner predicate but take no hosted work
    /// as they stand, with why.
    refused: Vec<(String, ManagedHostRefusal)>,
}

impl ConnectedCandidates {
    /// The refusal a placement left with no candidate answers with: the first
    /// refused managed host's, preferring `required` when the work names one.
    fn refusal_for(&self, required: Option<&str>) -> Option<ManagedHostRefusal> {
        self.refused
            .iter()
            .find(|(executor_id, _)| required.is_none_or(|required| required == executor_id))
            .map(|(_, refusal)| *refusal)
    }
}

/// [`ah_local_db::placement::managed_host_admission_on`] in the placement's
/// signed transaction, with a store failure reported as the placement
/// authority being unavailable.
async fn managed_admission_on(
    tx: &mut sqlx::AnyConnection,
    tenant: &TenantContext,
    executor_id: &str,
    owner_user: Option<&str>,
) -> ServerResult<ManagedHostAdmission> {
    ah_local_db::placement::managed_host_admission_on(
        &mut *tx,
        tenant.org_id().as_ref(),
        executor_id,
        owner_user,
    )
    .await
    .map_err(|err| placement_unavailable(tenant, err.to_string()))
}

/// Whether a single-user deployment places this task's session on one of its
/// enrolled executors rather than running it itself
/// (`specs/Self-Hosted-Fleet.md` §3.4).
///
/// A single-user server runs its own sessions ([`SessionExecution::Local`]).
/// With BYO executors enabled (`platform.byo_executor_enabled`, the hub's
/// fleet listener) a **native** task that names an executor
/// (`agentHarbor.executorId`, what `ah agent start --executor` sends) or
/// declares `requires` (`ah agent start --requires`) is instead placed through
/// the very path a hosted deployment uses — [`choose_executor`],
/// [`place_session`], [`spawn_jobs`] — so the two cannot disagree about which
/// executors are connected, which ones a principal may use, or what they
/// advertise. Everything else keeps running locally, exactly as before: a
/// task with neither, a deployment without BYO executors, and an orchestrated
/// (`agent-harbor` / `manager-harness`) task, whose `requires` bounds its
/// sub-sessions' envelope rather than placing the task itself.
pub fn single_user_places_on_enrolled_executor(
    config: &ServerConfig,
    native_engine: bool,
    names_executor: bool,
    requires: &[RequiredFeature],
) -> bool {
    config.deployment_mode == DeploymentMode::SingleUser
        && config.platform.byo_executor_enabled
        && native_engine
        && (names_executor || !requires.is_empty())
}

/// The refusal a single-user caller reads when [`choose_executor`] could not
/// place its work: what was asked, and every connected executor with the
/// features it advertises (`specs/Self-Hosted-Fleet.md` §3.4).
///
/// Only for a single-user deployment, whose one principal owns every executor
/// it lists (see [`ServerError::ExecutorPlacementRefused`]); a hosted refusal
/// goes through [`PlacementRefusal::into_unavailable`] and names no executor.
/// The connected set is read with the same filters the placement applied
/// (team, owner), in a fresh signed transaction; when even that read fails,
/// the refusal still says what was asked and that the list is unavailable.
pub async fn single_user_refusal(
    state: &AppState,
    tenant: &TenantContext,
    query: &PlacementQuery<'_>,
    refusal: PlacementRefusal,
) -> ServerError {
    let connected = match connected_executor_summaries(state, tenant, query).await {
        Ok(connected) => Some(connected),
        Err(err) => {
            tracing::warn!(error = %err, "could not list connected executors for a placement refusal");
            None
        }
    };
    let listing = match connected.as_deref() {
        Some([]) => "No executor is connected to this server; enroll one (`ah login` on the \
                     machine, or `ah login --bootstrap-token-file` with a token from `ah executors mint-token`)."
            .to_string(),
        Some(connected) => format!(
            "Connected executors (with what each advertises in `connectedExecutors`): {}.",
            connected
                .iter()
                .map(|summary| summary.split_once(' ').map_or(summary.as_str(), |(id, _)| id))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        None => "The connected executors could not be listed.".to_string(),
    };
    let (asked, unmet) = match &refusal {
        PlacementRefusal::NoConnectedExecutor {
            requested: Some(executor_id),
        } => (
            format!("executor '{executor_id}' is not connected to this server"),
            Vec::new(),
        ),
        PlacementRefusal::NoConnectedExecutor { requested: None } => (
            "no enrolled executor is connected to take this session".to_string(),
            Vec::new(),
        ),
        PlacementRefusal::ManagedHostIsolation(refusal) => (
            format!("{} ({})", refusal.detail(), refusal.code()),
            Vec::new(),
        ),
        PlacementRefusal::Unmet(unmet) => {
            let unmet: Vec<String> = unmet
                .iter()
                .map(|reason| format!("{}: {}", reason.name.as_str(), reason.reason))
                .collect();
            let asked = match query.required_executor {
                Some(executor_id) => format!(
                    "executor '{executor_id}' does not satisfy the required features ({})",
                    unmet.join("; ")
                ),
                None => format!(
                    "no connected executor satisfies the required features ({})",
                    unmet.join("; ")
                ),
            };
            (asked, unmet)
        }
    };
    ServerError::ExecutorPlacementRefused {
        detail: format!("Cannot place this session: {asked}. {listing}"),
        connected_executors: connected.unwrap_or_default(),
        unmet,
    }
}

/// `<executor id> [<feature>, …]` for every executor [`choose_executor`] could
/// consider for `query`, sorted by id; an unavailable feature is marked
/// `(unavailable)`, a degraded one `(degraded)`.
async fn connected_executor_summaries(
    state: &AppState,
    tenant: &TenantContext,
    query: &PlacementQuery<'_>,
) -> ServerResult<Vec<String>> {
    use ah_domain_types::executor_features::FeatureHealth;
    let org_id = tenant.org_id().as_ref();
    let mut tx = state
        .db
        .begin_tenant_tx(org_id)
        .await
        .map_err(|err| placement_unavailable(tenant, err.to_string()))?;
    let mut connected = connected_admitted_executors_on(&mut tx, tenant, query).await?.admitted;
    connected.sort();
    connected.dedup();
    let mut summaries = Vec::with_capacity(connected.len());
    for executor_id in connected {
        let features =
            ah_local_db::ExecutorFeaturesStore::list_for_executor_on(&mut tx, &executor_id)
                .await
                .map_err(|err| placement_unavailable(tenant, err.to_string()))?;
        let mut names: Vec<String> = features
            .iter()
            .map(|feature| match feature.health {
                FeatureHealth::Available => feature.name.as_str().to_string(),
                FeatureHealth::Degraded { .. } => format!("{} (degraded)", feature.name.as_str()),
                FeatureHealth::Unavailable { .. } => {
                    format!("{} (unavailable)", feature.name.as_str())
                }
            })
            .collect();
        names.sort();
        summaries.push(if names.is_empty() {
            format!("{executor_id} [no advertised features]")
        } else {
            format!("{executor_id} [{}]", names.join(", "))
        });
    }
    tx.commit()
        .await
        .map_err(|err| placement_unavailable(tenant, err.to_string()))?;
    Ok(summaries)
}

/// Choose the organization executor a session runs on.
///
/// Everything is read in the organization's signed transaction: the gateway
/// presence resolver returns only this org's live leases bound to its own
/// issued SVIDs, and the capability matcher reads only this org's inventory
/// rows, so another organization's executor is never a candidate.
pub async fn choose_executor(
    state: &AppState,
    tenant: &TenantContext,
    query: &PlacementQuery<'_>,
) -> ServerResult<Result<String, PlacementRefusal>> {
    let org_id = tenant.org_id().as_ref();
    let mut tx = state
        .db
        .begin_tenant_tx(org_id)
        .await
        .map_err(|err| placement_unavailable(tenant, err.to_string()))?;
    let connected = connected_admitted_executors_on(&mut tx, tenant, query).await?;
    let managed_refusal = connected.refusal_for(query.required_executor);
    let mut active = connected.admitted;
    if let Some(required) = query.required_executor {
        active.retain(|executor_id| executor_id == required);
    }
    let candidates = if query.required_features.is_empty() {
        Ok(active)
    } else {
        let mut scope = PlacementScope::org(org_id.to_string());
        if let Some(user) = query.owner_user {
            scope = scope.for_user(user.to_string());
        }
        let matched = ExecutorPlacementMatcher::new(state.db.pool())
            .with_owner_scope(scope)
            .find_candidates_on(&mut tx, query.required_features)
            .await;
        match matched {
            Ok(matched) => {
                let matched = crate::placement::drop_executors_not_accepting_placements(
                    matched,
                    Some(state.executor_presence.as_ref()),
                    &crate::executor_presence::PresenceScope::for_request(
                        state.config.deployment_mode,
                        org_id,
                    ),
                )
                .await;
                let connected: Vec<String> = matched
                    .into_iter()
                    .map(|candidate| candidate.executor_id)
                    .filter(|executor_id| active.contains(executor_id))
                    .collect();
                if connected.is_empty() && !active.is_empty() {
                    // Executors are connected, and some executor advertises
                    // every requirement, but no CONNECTED one does. Name the
                    // requirements, never the executors.
                    Err(PlacementRefusal::Unmet(
                        query
                            .required_features
                            .iter()
                            .map(|required| UnmetFeatureReason {
                                name: required.name.clone(),
                                reason: "no connected executor in this fleet satisfies it"
                                    .to_string(),
                            })
                            .collect(),
                    ))
                } else {
                    Ok(connected)
                }
            }
            Err(PlacementError::NoMatchingExecutor { unmet }) => {
                Err(PlacementRefusal::Unmet(unmet))
            }
            Err(PlacementError::StoreError(detail)) => {
                return Err(placement_unavailable(tenant, detail));
            }
        }
    };
    tx.commit()
        .await
        .map_err(|err| placement_unavailable(tenant, err.to_string()))?;
    let candidates = match candidates {
        Ok(candidates) => candidates,
        Err(refusal) => return Ok(Err(refusal)),
    };
    let chosen = query
        .preferred_executor
        .filter(|preferred| candidates.iter().any(|candidate| candidate == preferred))
        .map(str::to_string)
        .or_else(|| candidates.into_iter().next());
    Ok(chosen.ok_or_else(|| match managed_refusal {
        // The only executors that could have taken the work are managed hosts
        // the managed-host rules refuse: say so, rather than that nothing is
        // connected (Executor-Enrollment §3.1.1, K2, D4 and D6).
        Some(refusal) => PlacementRefusal::ManagedHostIsolation(refusal),
        None => PlacementRefusal::NoConnectedExecutor {
            requested: query.required_executor.map(str::to_string),
        },
    }))
}

/// The placement requirement of an operation's execution session: an
/// executor that runs operation programs (`operations.program`, major
/// version one) and, for a `workflow` operation, registers exactly the
/// pinned program (`workflow_pin` is `<name>@<digest>`), and for a `script`,
/// runs its pinned interpreter (`interpreter` among its advertised
/// `interpreters`).
pub fn operation_program_requirement(
    workflow_pin: Option<&str>,
    interpreter: Option<&str>,
) -> RequiredFeature {
    let mut requirement = serde_json::json!({
        "feature": OPERATION_PROGRAM_FEATURE,
        "versionReq": "^1",
    });
    let mut constraints = Vec::new();
    if let Some(pin) = workflow_pin {
        constraints.push(serde_json::json!(
            {"contains": {"key": WORKFLOW_PINS_ATTRIBUTE, "value": pin}}
        ));
    }
    if let Some(interpreter) = interpreter {
        constraints.push(serde_json::json!({"contains": {
            "key": ah_executor_control_proto::INTERPRETERS_ATTRIBUTE,
            "value": interpreter,
        }}));
    }
    if !constraints.is_empty() {
        requirement["attributeConstraints"] = serde_json::Value::Array(constraints);
    }
    serde_json::from_value(requirement)
        .expect("the operations.program requirement is a well-formed RequiredFeature")
}

/// The placement requirement of a continuation that resumes a session on an
/// executor (`ResumeAgent`, Fleet-Session-Archive.md §5): an executor that
/// advertises `sessions.resume`, major version one, listing `source_kind`
/// (`ResumeSource::kind`) in its `sources`. An executor built before the
/// request does not advertise it, so it is refused before anything is
/// placed instead of being sent a request it cannot decode.
pub fn session_resume_requirement(source_kind: &str) -> RequiredFeature {
    serde_json::from_value(serde_json::json!({
        "feature": ah_executor_control_proto::SESSION_RESUME_FEATURE,
        "versionReq": "^1",
        "attributeConstraints": [{"contains": {
            "key": ah_executor_control_proto::SESSION_RESUME_SOURCES_ATTRIBUTE,
            "value": source_kind,
        }}],
    }))
    .expect("the sessions.resume requirement is a well-formed RequiredFeature")
}

/// The organization's connected executors of `query`'s fleet (its team, the
/// principal's admitted executors) that advertise `operations.program`, with
/// what each advertises, the preferred executor first.
///
/// Read in the organization's signed transaction: the presence resolver and
/// the inventory are this organization's only, so a workflow command another
/// organization's executor registers is never seen.
pub async fn advertised_operation_programs(
    state: &AppState,
    tenant: &TenantContext,
    query: &PlacementQuery<'_>,
) -> ServerResult<
    Vec<(
        String,
        ah_domain_types::executor_features::FeatureDescriptor,
    )>,
> {
    let org_id = tenant.org_id().as_ref();
    let mut tx = state
        .db
        .begin_tenant_tx(org_id)
        .await
        .map_err(|err| placement_unavailable(tenant, err.to_string()))?;
    let active = ExecutorGatewayStore::list_active_for_team_on(
        &mut tx,
        DEFAULT_CELL_ID,
        org_id,
        query.team,
        chrono::Utc::now().timestamp(),
    )
    .await
    .map_err(|err| placement_unavailable(tenant, err.to_string()))?;
    let mut advertised = Vec::new();
    for gateway in active {
        let admitted = ah_local_db::placement::owner_admits_executor_on(
            &mut tx,
            org_id,
            &gateway.executor_id,
            query.owner_user,
        )
        .await
        .map_err(|err| placement_unavailable(tenant, err.to_string()))?;
        if !admitted {
            continue;
        }
        // K2 (D4, D6): a managed host the managed-host rules do not admit
        // runs no operation program for this principal either.
        if !matches!(
            managed_admission_on(&mut tx, tenant, &gateway.executor_id, query.owner_user).await?,
            ManagedHostAdmission::NotManaged | ManagedHostAdmission::Admitted
        ) {
            continue;
        }
        let inventory =
            ah_local_db::ExecutorFeaturesStore::list_for_executor_on(&mut tx, &gateway.executor_id)
                .await
                .map_err(|err| placement_unavailable(tenant, err.to_string()))?;
        if let Some(feature) = inventory.into_iter().find(|feature| {
            feature.name.as_str() == OPERATION_PROGRAM_FEATURE
                && feature.health == ah_domain_types::executor_features::FeatureHealth::Available
        }) {
            advertised.push((gateway.executor_id, feature));
        }
    }
    tx.commit()
        .await
        .map_err(|err| placement_unavailable(tenant, err.to_string()))?;
    if let Some(preferred) = query.preferred_executor {
        advertised.sort_by_key(|(executor_id, _)| executor_id != preferred);
    }
    Ok(advertised)
}

/// The workflow commands an `operations.program` capability advertises.
pub fn advertised_workflow_commands(
    feature: &ah_domain_types::executor_features::FeatureDescriptor,
) -> std::collections::BTreeMap<String, AdvertisedWorkflowCommand> {
    feature
        .attributes
        .get(WORKFLOW_COMMANDS_ATTRIBUTE)
        .cloned()
        .and_then(|commands| serde_json::from_value(commands).ok())
        .unwrap_or_default()
}

/// Whether the executor `executor_id` holds a live gateway lease for
/// `tenant`'s organization, read in its signed transaction.
async fn executor_connected(
    state: &AppState,
    tenant: &TenantContext,
    executor_id: &str,
) -> anyhow::Result<bool> {
    let org_id = tenant.org_id().as_ref();
    let mut tx = state.db.begin_tenant_tx(org_id).await?;
    let live = ExecutorGatewayStore::active_for_team_on(
        &mut tx,
        DEFAULT_CELL_ID,
        org_id,
        None,
        chrono::Utc::now().timestamp(),
        Some(executor_id),
    )
    .await?;
    tx.commit().await?;
    Ok(live.is_some())
}

/// The placement requirement of a session whose prompt the server assembles
/// (Enabled-Practices EP2, `specs/Enabled-Practices.md` § "Prompt
/// assembly"): an executor that delivers an `ExecuteAgent`'s
/// `prompt_snapshot` (`sessions.prompt_snapshot`, major version one). An
/// executor built before the field would ignore it and run the agent without
/// its instructions, so it is refused before anything is placed.
pub fn prompt_snapshot_requirement() -> RequiredFeature {
    serde_json::from_value(serde_json::json!({
        "feature": ah_executor_control_proto::PROMPT_SNAPSHOT_FEATURE,
        "versionReq": "^1",
    }))
    .expect("the sessions.prompt_snapshot requirement is a well-formed RequiredFeature")
}

/// The requirements a session with `labels`, running `agent`, adds to its
/// placement because the server will assemble its prompt
/// ([`prompt_snapshot_requirement`]; none when its role is not a built-in
/// one: a deployment's own roles are checked when the session is dispatched,
/// [`require_prompt_snapshot_delivery`]).
pub fn prompt_snapshot_requirements(
    labels: &std::collections::HashMap<String, String>,
    agent: &str,
) -> Vec<RequiredFeature> {
    if crate::session_prompt::certainly_assembles(labels, agent) {
        vec![prompt_snapshot_requirement()]
    } else {
        Vec::new()
    }
}

/// The executor a session was placed on, read in its organization's signed
/// transaction; `None` for a session with no placement.
pub async fn placed_executor(
    state: &AppState,
    tenant: &TenantContext,
    session_id: &str,
) -> ServerResult<Option<String>> {
    HostedExecutorAssignmentStore::for_database(state.db.as_ref(), tenant)
        .get(session_id)
        .await
        .map(|assignment| assignment.map(|assignment| assignment.executor_id))
        .map_err(|err| placement_unavailable(tenant, err.to_string()))
}

/// The executor a task's work runs on: where its earliest placed session runs.
///
/// A sub-session inherits the task's workspace path, which is a path on THAT
/// executor, so it is placed there whenever that executor qualifies.
pub async fn task_executor(
    state: &AppState,
    tenant: &TenantContext,
    session_ids: &[String],
) -> ServerResult<Option<String>> {
    for session_id in session_ids {
        if let Some(executor_id) = placed_executor(state, tenant, session_id).await? {
            return Ok(Some(executor_id));
        }
    }
    Ok(None)
}

/// The credential a placed `manager-harness` session receives as
/// `AH_SDK_TOKEN`: a task-scoped SDK bearer.
///
/// It is minted when the command is dispatched ([`dispatch_request`]) and is
/// never part of a placed request: that request is persisted in the
/// session's `hosted_executor_assignments` row so any replica can recover it,
/// and a durable row must never become a standing credential store
/// (`specs/Durable-Execution-State-and-HA.md` §4, "No long-lived secrets in
/// durable payloads").
pub const SDK_TOKEN_ENV: &str = "AH_SDK_TOKEN";

/// The first sandbox restriction `sandbox` asks for that a session placed on
/// an enrolled executor would run without, by its key.
///
/// The executor launches a placed session from `ExecuteAgent` or
/// `ResumeAgent`, neither of which carries a sandbox, and runs the agent with
/// only the executor's own isolation (a guest VM per session only where the
/// executor is configured to run sessions in guests). The table holds the
/// keys that a person names as a restriction: hidden paths, read-only paths,
/// a read-only workspace, the static posture, overlays (writes that do not
/// reach the host), an executable-mapping restriction (`allow` restricts
/// nothing), and a named profile (`disabled` asks for no sandbox, so it is
/// not one). It also holds `sudo` with allowed commands, which is no
/// restriction, but which the placed agent would not have either.
pub fn placed_launch_drops(sandbox: &ah_rest_api_contract::SandboxConfig) -> Option<&'static str> {
    [
        (
            !sandbox.blacklist_paths.is_empty(),
            "sandbox.blacklist-paths",
        ),
        (!sandbox.ro_paths.is_empty(), "sandbox.ro-paths"),
        (
            sandbox.read_only_workspace == Some(true),
            "sandbox.read-only-workspace",
        ),
        (
            sandbox.mode == Some(ah_rest_api_contract::SandboxMode::Static),
            "sandbox.mode \"static\"",
        ),
        (!sandbox.overlay_paths.is_empty(), "sandbox.overlay-paths"),
        (
            sandbox
                .mmap_exec_policy
                .is_some_and(|policy| policy != ah_rest_api_contract::MmapExecPolicy::Allow),
            "sandbox.mmap-exec-policy",
        ),
        (
            !sandbox.mmap_exec_allowlist.is_empty(),
            "sandbox.mmap-exec-allowlist",
        ),
        (
            sandbox.profile.as_deref().is_some_and(|profile| profile != "disabled"),
            "sandbox.profile",
        ),
        (
            sandbox.sudo.as_ref().is_some_and(|sudo| sudo.is_armed()),
            "sandbox.sudo",
        ),
    ]
    .into_iter()
    .find_map(|(asked, key)| asked.then_some(key))
}

/// What to do instead, for a sandbox the request itself names.
pub const PLACED_REQUEST_INSTEAD: &str =
    "remove it from the sandbox, or run the task on a server that runs sessions itself";

/// What to do instead, for a sandbox a session is given a copy of (its task's
/// or its parent's).
pub const PLACED_COPY_INSTEAD: &str = "the session is given a copy of that sandbox, so such \
     work runs only on a server that runs sessions itself";

/// Refuse a sandbox restriction a session placed on an enrolled executor
/// would run without ([`placed_launch_drops`]), naming its key and, in
/// `instead`, what the caller can do. Every route that places a session
/// checks it, and [`place_session`] and every dispatch check the session's
/// sandbox again.
pub fn refuse_restrictions_a_placed_launch_drops(
    sandbox: Option<&ah_rest_api_contract::SandboxConfig>,
    instead: &str,
) -> Result<(), String> {
    match sandbox.and_then(placed_launch_drops) {
        Some(key) => Err(format!(
            "{key} is not supported for a session placed on an enrolled executor: the \
             executor's launch does not carry it, and the agent would run without it; \
             {instead}"
        )),
        None => Ok(()),
    }
}

/// The `ExecuteAgent` request a placed session's executor receives.
#[allow(clippy::too_many_arguments)]
pub fn execute_agent_request(
    session_id: &str,
    agent: &str,
    model: &str,
    prompt: &str,
    cwd: Option<String>,
    fs_snapshots: Option<String>,
    credential_env: Vec<AgentCredentialEnv>,
) -> PullRpcRequest {
    let model = model.trim();
    PullRpcRequest::ExecuteAgent {
        session_id: Some(session_id.to_string()),
        agent: agent.to_string(),
        prompt: Some(prompt.to_string()),
        cwd,
        model: (!model.is_empty() && model != "default").then(|| model.to_string()),
        acp_agent_cmd: None,
        non_interactive: true,
        fs_snapshots,
        credential_files: Vec::new(),
        credential_env,
        // Filled in by the durable dispatch, which moves `credential_env`
        // behind a single-use reference (`executor_routing`).
        credential_reference: None,
        credential_projection: None,
        output_files: Vec::new(),
        // Filled in at dispatch (`placed_prompt_snapshot`), from the
        // snapshot `place_session` recorded.
        prompt_snapshot: None,
        session_deadline_unix: None,
    }
}

/// A session ready to be placed: everything [`place_session`] writes.
pub struct PlacedSession {
    /// The session as the server caches and serves it.
    pub internal: InternalSession,
    /// Its durable row (`status = queued`).
    pub record: SessionRecord,
    /// Its launch parameters, when the path records them.
    pub launch_params: Option<TaskLaunchParamsRecord>,
    /// The task it belongs to, if any.
    pub task_id: Option<String>,
    /// The team it was placed under (`None` = org-level).
    pub team: Option<TeamId>,
    /// The executor [`choose_executor`] chose.
    pub executor_id: String,
    /// What that executor is asked to run.
    pub request: PullRpcRequest,
    /// The task request's Extension selection (`extras`: its `with`,
    /// `without`, per-task options and per-role selections), which shapes the
    /// session's assembled prompt. Only `POST /api/v1/tasks` has one; it is
    /// consumed here, at placement, and kept nowhere in memory.
    pub extensions_request: Option<ExtensionsRequest>,
    /// The catalog workspace (WA1) the session runs for, when its creator
    /// knows it before the session's row exists (`POST /api/v1/tasks` records
    /// it after placing its sessions); otherwise its task's, read here.
    pub workspace_uid: Option<String>,
}

/// One placed session's execution on its executor.
#[derive(Clone)]
pub struct HostedByoExecutionJob {
    session_id: String,
    request: PullRpcRequest,
    /// The agent run has ended; only the task-state merge-back is left
    /// (a `merging` placement recovered after a restart).
    merge_only: bool,
}

impl HostedByoExecutionJob {
    pub fn session_id(&self) -> &str {
        &self.session_id
    }
}

/// Persist a placed session atomically and make it visible to this replica.
///
/// The row, the launch parameters and the assignment are one signed
/// transaction; then the session is cached (with its placement mark) so this
/// replica serves its events at once. The returned job is not yet running:
/// the caller starts it with [`spawn_jobs`] once everything else the session
/// depends on (its task's `running` status, its parent fan-out) exists.
pub async fn place_session(
    state: &AppState,
    tenant: &TenantContext,
    placed: PlacedSession,
) -> ServerResult<HostedByoExecutionJob> {
    let PlacedSession {
        internal,
        mut record,
        launch_params,
        task_id,
        team,
        executor_id,
        request,
        extensions_request,
        workspace_uid,
    } = placed;
    // Whatever route placed it, a session is not placed with a sandbox
    // restriction its executor's launch would drop.
    refuse_restrictions_a_placed_launch_drops(
        internal.session.sandbox.as_ref(),
        PLACED_REQUEST_INSTEAD,
    )
    .map_err(ServerError::BadRequest)?;
    // Whatever built the request, the persisted request and the job carry no
    // dispatch-minted bearer: `dispatch_request` mints it at every dispatch.
    let request = without_dispatch_minted_credentials(request);
    let session_id = record.id.clone();
    let org_id = tenant.org_id().as_ref().to_string();
    record.task_id = task_id.clone();
    // The session's prompt, assembled now, from the request that creates it,
    // and recorded below in the transaction that places it.
    let placement = PromptPlacement {
        session_id: &session_id,
        session: &internal.session,
        request: &request,
        team: team.as_ref(),
        task_id: task_id.as_deref(),
        repo_id: record.repo_id,
        workspace_uid,
        extensions_request: extensions_request.as_ref(),
    };
    // A request that starts no agent has nothing to shield.
    if matches!(
        request,
        PullRpcRequest::ExecuteAgent { .. } | PullRpcRequest::ResumeAgent(_)
    ) {
        let scope = placement_scope(state, tenant, &placement).await?;
        crate::shield_refusal::refuse_a_placement(state, &scope).await?;
    }
    let asked_about = refuse_third_party_extensions(
        state,
        tenant,
        &placement,
        internal.extensions_request.as_ref(),
    )
    .await?;
    let prompt = placement_prompt(state, tenant, &placement).await?;
    if let Some(prompt) = &prompt {
        refuse_third_party_prompt(state, tenant, &placement, prompt, asked_about.as_ref()).await?;
    }
    if prompt.is_some() {
        require_prompt_snapshot_delivery(state, tenant, &executor_id)
            .await
            .map_err(|error| match error {
                PromptDeliveryError::Unsupported(message) => ServerError::Conflict(message),
                PromptDeliveryError::Database(error) => ServerError::Database(error),
            })?;
    }
    let request_payload = serde_json::to_string(&request).map_err(|err| {
        ServerError::Internal(format!("Failed to encode hosted executor command: {err}"))
    })?;
    let command_id = uuid::Uuid::new_v4().to_string();
    let persist_failed = |what: &str, err: String| {
        tracing::error!(session_id, executor_id, error = %err, "failed to persist {what}");
        ServerError::Internal(format!(
            "Failed to persist the hosted session placement: {err}"
        ))
    };

    let mut tx = state
        .db
        .begin_tenant_tx(&org_id)
        .await
        .map_err(|err| persist_failed("hosted session", err.to_string()))?;
    ah_local_db::SessionStore::for_database(state.db.as_ref(), tenant)
        .with_team(team.clone())
        // FHA-M8 (G1): the replica that places the session records itself
        // as its owner in the placement's transaction, as every insert does.
        .with_owner_node(state.config.replica.as_ref().and_then(|r| r.session_owner()))
        .insert_on(&mut tx, &record)
        .await
        .map_err(|err| persist_failed("hosted session row", err.to_string()))?;
    if let Some(mut launch_params) = launch_params {
        launch_params.session_id = session_id.clone();
        TaskLaunchParamsStore::for_database(state.db.as_ref(), tenant)
            .insert_on(&mut tx, &launch_params)
            .await
            .map_err(|err| persist_failed("hosted launch parameters", err.to_string()))?;
    }
    HostedExecutorAssignmentStore::for_database(state.db.as_ref(), tenant)
        .assign_on(
            &mut tx,
            NewHostedExecutorAssignment {
                session_id: &session_id,
                org_id: &org_id,
                team_id: team.as_ref().map(TeamId::as_str),
                executor_id: &executor_id,
                executor_session_id: &session_id,
                command_id: &command_id,
                request_payload: &request_payload,
            },
        )
        .await
        .map_err(|err| persist_failed("hosted executor assignment", err.to_string()))?;
    if let Some(prompt) = prompt.as_ref() {
        ah_local_db::PromptSnapshotStore::record_on(tx.as_mut(), prompt)
            .await
            .map_err(|err| persist_failed("hosted session prompt snapshot", err.to_string()))?;
    }
    tx.commit()
        .await
        .map_err(|err| persist_failed("hosted session placement", err.to_string()))?;
    // Before the session is published below, so its first lifecycle record
    // names the executor (Hub Hot-Path Performance L9).
    if let Some(journal) = state.session_store.session_lifecycle() {
        journal.executor_placed(&session_id, &executor_id);
    }

    if let Err(err) = state
        .session_store
        .cache_remotely_placed_session_for_team(internal, task_id, team.as_ref())
        .await
    {
        // The placement is durable but this replica could not publish it.
        // Withdraw it rather than run a session no client can follow.
        tracing::error!(session_id, error = %err, "failed to cache placed hosted session");
        withdraw_placement(state, tenant, &session_id).await;
        return Err(ServerError::Internal(format!(
            "Failed to create the hosted session: {err}"
        )));
    }
    tracing::info!(
        session_id,
        org_id = %org_id,
        executor_id,
        "placed hosted session on the organization's executor"
    );
    Ok(HostedByoExecutionJob {
        session_id,
        request,
        merge_only: false,
    })
}

/// Withdraw placements a request created but will not run (a later step of the
/// same request failed): the assignment is cancelled, so neither this replica
/// nor a recovering one dispatches it, and the session ends `failed`.
pub async fn withdraw_placement(state: &AppState, tenant: &TenantContext, session_id: &str) {
    if let Err(err) = HostedExecutorAssignmentStore::for_database(state.db.as_ref(), tenant)
        .set_status(session_id, "cancelled")
        .await
    {
        tracing::error!(session_id, error = %err, "failed to withdraw hosted placement");
    }
    if let Err(err) = ah_local_db::SessionStore::for_database(state.db.as_ref(), tenant)
        .update_status(session_id, "failed", Some(&chrono::Utc::now().to_rfc3339()))
        .await
    {
        tracing::error!(session_id, error = %err, "failed to fail withdrawn hosted session");
    }
}

/// Start placed sessions' executions in the background.
pub fn spawn_jobs(state: &AppState, tenant: &TenantContext, jobs: Vec<HostedByoExecutionJob>) {
    for job in jobs {
        let state = state.clone();
        let tenant = tenant.clone();
        tokio::spawn(async move {
            run_job(state, tenant, job).await;
        });
    }
}

/// The placement status of a session whose agent run has ended while its
/// task-state merge-back is still pending (`specs/Hosted-Tenant-Isolation.md`
/// §"Task state on more than one executor"). It is incomplete: every replica
/// resumes it after a restart ([`recover_jobs`]).
pub const MERGING_ASSIGNMENT_STATUS: &str = "merging";

/// Run one placed session: copy the task's state in when it is placed on
/// another executor than its task's, dispatch it, record its outcome and its
/// task's, merge the task's state back, and only then mark its placement
/// finished.
async fn run_job(state: AppState, tenant: TenantContext, job: HostedByoExecutionJob) {
    let session_id = job.session_id.clone();
    let replica_root =
        crate::hosted_task_state_sync::execute_agent_cwd(&job.request).map(str::to_string);
    let assignment_store = HostedExecutorAssignmentStore::new(state.background_db.pool());
    if job.merge_only {
        crate::hosted_task_state_sync::merge_back(
            &state,
            &tenant,
            &session_id,
            replica_root.as_deref(),
        )
        .await;
        finish_assignment(&state, &tenant, &session_id).await;
        return;
    }

    // The task's state, into the session's workspace, before its agent starts.
    // A session whose agent had already started (recovered after a restart)
    // is not copied in again.
    let not_started = match ah_local_db::SessionStore::new(state.background_db.pool(), &tenant)
        .get(&session_id)
        .await
    {
        Ok(Some(session)) => crate::hosted_task_state_sync::not_started(&session.status),
        Ok(None) => false,
        // Unknown is treated as not started, so a session never starts on
        // state it was not given. That is safe for one whose agent did start:
        // its replica already has a base (its copy-in wrote it), so the
        // reconcile merges rather than copies.
        Err(err) => {
            tracing::error!(session_id, error = %err, "failed to read the hosted session");
            true
        }
    };
    if not_started {
        if let Err(reason) = crate::hosted_task_state_sync::copy_in(
            &state,
            &tenant,
            &session_id,
            replica_root.as_deref(),
        )
        .await
        {
            append_log(&state, &session_id, SessionLogLevel::Error, reason).await;
            let _ = crate::handlers::tasks::update_background_session_status(
                &state,
                &session_id,
                SessionStatus::Failed,
            )
            .await;
            let _ = assignment_store.set_status(&session_id, "failed").await;
            if let Err(err) = reconcile_task(&state, &tenant, &session_id).await {
                tracing::error!(session_id, error = %err, "failed to reconcile hosted task outcome");
            }
            return;
        }
    }

    let outcome = execute_job(&state, &tenant, job).await;
    let Some(succeeded) = outcome else {
        if let Err(err) = reconcile_task(&state, &tenant, &session_id).await {
            tracing::error!(session_id, error = %err, "failed to reconcile hosted task outcome");
        }
        return;
    };
    // A session placed on another executor than its task's has its task state
    // to merge back; its placement stays incomplete until that has landed.
    let synced = match crate::hosted_task_state_sync::SyncedSession::resolve(
        &state,
        &tenant,
        &session_id,
        replica_root.as_deref(),
    )
    .await
    {
        Ok(synced) => synced.is_some(),
        // Unknown is treated as synced: the merge-back resolves again, and
        // finds nothing to do for a session that is not.
        Err(err) => {
            tracing::warn!(session_id, error = %err, "could not tell whether the hosted session's task state is synced");
            true
        }
    };
    let status = if synced {
        MERGING_ASSIGNMENT_STATUS
    } else if succeeded {
        "succeeded"
    } else {
        "failed"
    };
    if let Err(err) = assignment_store.set_status(&session_id, status).await {
        tracing::error!(session_id, error = %err, "failed to persist hosted assignment outcome");
    }
    if let Err(err) = reconcile_task(&state, &tenant, &session_id).await {
        tracing::error!(session_id, error = %err, "failed to reconcile hosted task outcome");
    }
    if synced {
        crate::hosted_task_state_sync::merge_back(
            &state,
            &tenant,
            &session_id,
            replica_root.as_deref(),
        )
        .await;
        finish_assignment(&state, &tenant, &session_id).await;
    }
}

/// Mark a merged session's placement finished, by the outcome its session
/// recorded.
async fn finish_assignment(state: &AppState, tenant: &TenantContext, session_id: &str) {
    let status = match ah_local_db::SessionStore::new(state.background_db.pool(), tenant)
        .get(session_id)
        .await
    {
        Ok(Some(session)) => match session.status.as_str() {
            "completed" => "succeeded",
            "cancelled" | "stopped" | "interrupted" => "cancelled",
            _ => "failed",
        },
        Ok(None) => "failed",
        Err(err) => {
            tracing::error!(session_id, error = %err, "failed to read the merged hosted session");
            "failed"
        }
    };
    if let Err(err) = HostedExecutorAssignmentStore::new(state.background_db.pool())
        .set_status(session_id, status)
        .await
    {
        tracing::error!(session_id, error = %err, "failed to finish the merged hosted assignment");
    }
}

/// Append `message` to `session_id`'s log (nothing when it is empty).
pub(crate) async fn append_log(
    state: &AppState,
    session_id: &str,
    level: SessionLogLevel,
    message: String,
) {
    if message.is_empty() {
        return;
    }
    if let Err(err) = state
        .background_session_store
        .add_session_event(
            session_id,
            SessionEvent::log(
                level,
                message,
                None,
                chrono::Utc::now().timestamp_millis() as u64,
            ),
        )
        .await
    {
        tracing::warn!(session_id, error = %err, "failed to append hosted session log");
    }
}

/// A placed request without the credentials minted at dispatch
/// ([`SDK_TOKEN_ENV`]).
fn without_dispatch_minted_credentials(mut request: PullRpcRequest) -> PullRpcRequest {
    if let PullRpcRequest::ExecuteAgent { credential_env, .. } = &mut request {
        credential_env.retain(|entry| entry.name != SDK_TOKEN_ENV);
    }
    request
}

/// The request a placed session's executor receives at this dispatch.
///
/// A `manager-harness` session is given a task-scoped SDK token minted now,
/// by the replica that dispatches it, for the task the session's durable row
/// names. Minting at dispatch keeps the bearer out of the assignment's stored
/// request, and a dispatch recovered after a restart carries a token the
/// recovering replica issued rather than one a stopped process signed. The
/// token expires with the dispatch it serves
/// ([`crate::executor_routing::EXECUTE_AGENT_TIMEOUT`]). It never enters the
/// durable command either: the dispatch seals every credential of the request
/// into a grant bound to the command and its executor, and the command carries
/// only the grant's single-use reference, which the executor redeems over its
/// SVID-authenticated connection when the run starts
/// ([`crate::executor_routing::seal_execute_agent_credentials`]).
///
/// Any other agent session, and the continuation of an archived session, is
/// given the prompt [`place_session`] assembled and recorded for it
/// ([`placed_prompt_snapshot`]) the same way: read back from its
/// `session_prompt_snapshots` row at every dispatch and carried in the command
/// rather than the stored request, which keeps one record of the prompt and
/// lets a dispatch recovered after a restart carry exactly what the first one
/// did.
async fn dispatch_request(
    state: &AppState,
    tenant: &TenantContext,
    job: &HostedByoExecutionJob,
) -> anyhow::Result<PullRpcRequest> {
    // Every dispatch, the first, a recovered one or a resume: the session's
    // recorded sandbox asks for nothing its executor's launch would drop.
    let recorded = state.background_session_store.get_session(&job.session_id).await?;
    refuse_restrictions_a_placed_launch_drops(
        recorded.as_ref().and_then(|session| session.session.sandbox.as_ref()),
        PLACED_REQUEST_INSTEAD,
    )
    .map_err(|reason| {
        anyhow::anyhow!("refusing to dispatch session {}: {reason}", job.session_id)
    })?;
    let mut request = without_dispatch_minted_credentials(job.request.clone());
    if let PullRpcRequest::ResumeAgent(resume) = &mut request {
        resume.prompt_snapshot = placed_prompt_snapshot(state, tenant, &job.session_id).await?;
        push_resumed_manager_credential(state, tenant, &job.session_id, resume).await?;
        return Ok(request);
    }
    // Only an agent launch carries the session's deadline; nothing else
    // reads the placement here.
    let deadline = if matches!(request, PullRpcRequest::ExecuteAgent { .. }) {
        hosted_session_deadline_unix(state, tenant, &job.session_id).await?
    } else {
        None
    };
    let PullRpcRequest::ExecuteAgent {
        agent,
        credential_env,
        prompt_snapshot,
        session_deadline_unix,
        ..
    } = &mut request
    else {
        return Ok(request);
    };
    // The session's hard deadline (D5), which a guest-mode host never lets
    // the session's guest outlive (Batch K2c-2). Computed from the placement
    // at every dispatch, so a dispatch recovered after a restart carries the
    // same deadline as the first.
    *session_deadline_unix = deadline;
    if agent.as_str() != ah_executor_control_proto::MANAGER_HARNESS_AGENT {
        *prompt_snapshot = placed_prompt_snapshot(state, tenant, &job.session_id).await?;
        push_dispatched_manager_credential(
            state,
            tenant,
            &job.session_id,
            deadline,
            credential_env,
        )
        .await?;
        return Ok(request);
    }
    let session = ah_local_db::SessionStore::new(state.background_db.pool(), tenant)
        .get(&job.session_id)
        .await?
        .ok_or_else(|| anyhow::anyhow!("the manager-harness session has no durable row"))?;
    let task_id = session
        .task_id
        .ok_or_else(|| anyhow::anyhow!("the manager-harness session belongs to no task"))?;
    // Minted for this session's launch, so it carries the session claim
    // (`specs/Task-Orchestration-SDK.md` § "Authentication and scope", "The
    // session claim") and a deep-research ask the harness makes is
    // attributed to the session.
    let token = state
        .sdk_tokens
        .expiring_in(crate::executor_routing::EXECUTE_AGENT_TIMEOUT)
        .mint_session_launch_token(&task_id, Some(tenant.org_id().as_ref()), &job.session_id)
        .map_err(|err| anyhow::anyhow!("mint the manager harness SDK token: {err}"))?;
    credential_env.insert(
        0,
        AgentCredentialEnv {
            name: SDK_TOKEN_ENV.to_string(),
            value: token,
        },
    );
    Ok(request)
}

/// The execution contract of `session_id` when it is a Manager session
/// ([`crate::admission::manager_session_contract`]), `None` for any other
/// session, one added to the Manager's task included.
async fn manager_launch_contract(
    state: &AppState,
    tenant: &TenantContext,
    session_id: &str,
) -> anyhow::Result<Option<crate::admission::AdmittedContract>> {
    let org_id = tenant.org_id().as_ref();
    let task_id = ah_local_db::SessionStore::new(state.background_db.pool(), tenant)
        .get(session_id)
        .await?
        .and_then(|session| session.task_id);
    crate::admission::manager_session_contract(
        &state.db,
        state.config.deployment_mode,
        org_id,
        session_id,
        task_id.as_deref(),
    )
    .await
    .map_err(anyhow::Error::msg)
}

/// FM23 step 4b (approved 2026-11-28 by operator, relayed by fm-mgr): the
/// Manager's credential, minted for this dispatch of a Manager session placed
/// on a remote executor, exactly as a local launch of it gets one
/// (`TaskExecutor::push_manager_credential_env`): `AH_JWT` (the owner JWT of
/// the Manager's installer carrying the server-set `ah_manager_session` claim
/// naming this session) and `AH_API_BASE_URL` (the origin the executor
/// reaches this deployment at, [`executor_api_origin`]). Only a Manager
/// session ([`manager_launch_contract`]) gets them; any other session's
/// `credential_env` is left as it is.
///
/// FM23 step 5 (Q3, Q4; approved 2026-11-29 by operator, relayed by fm-mgr):
/// the token expires at `deadline`, the session's lifetime (its placement's
/// hard deadline, [`hosted_session_deadline_unix`], the one the request
/// carries as `session_deadline_unix`), and every dispatch, one recovered
/// after a restart included, is a renewal point that mints a fresh one; its
/// `sub` is the installer stored with the session's durable record
/// ([`crate::manager_consent`]), so a restarted hub with nothing in memory
/// still names it.
///
/// The token travels only in this dispatch. [`place_session`] persisted the
/// request before this runs and nothing here writes it back; the durable
/// command carries a single-use reference, the token itself sealed in the
/// command's grant (encrypted with the executor credential key no database
/// holds, deleted when the command finishes). It is never logged. A dispatch
/// that cannot carry it (no executor credential key to seal it with, no
/// signing key, no installer, no deadline) goes without and logs why, as a
/// local launch does.
async fn push_dispatched_manager_credential(
    state: &AppState,
    tenant: &TenantContext,
    session_id: &str,
    deadline: Option<i64>,
    credential_env: &mut Vec<AgentCredentialEnv>,
) -> anyhow::Result<()> {
    let Some(contract) = manager_launch_contract(state, tenant, session_id).await? else {
        return Ok(());
    };
    // Whatever the placed request carries under these names is not the
    // Manager's credential.
    credential_env.retain(|entry| {
        entry.name != crate::manager_consent::MANAGER_JWT_ENV
            && entry.name != crate::manager_consent::API_BASE_URL_ENV
    });
    if let Some(entries) = mint_dispatched_manager_credential(
        state,
        tenant,
        session_id,
        session_id,
        contract.stored.principal.as_deref(),
        deadline,
    )
    .await
    {
        credential_env.extend(entries);
    }
    Ok(())
}

/// FM23 step 5 (Q2, approved 2026-11-29 by operator, relayed by fm-mgr): the
/// Manager's credential for the resume of a Manager session, the continuation
/// `continuation_id` placed on a remote executor: `resume` (the `ResumeAgent`
/// of this dispatch) carries `AH_JWT` and `AH_API_BASE_URL` in its
/// `credential_env`, minted now as a dispatch mints them, sealed by the
/// router behind the command's single-use credential reference exactly as an
/// `ExecuteAgent`'s.
///
/// * Only the continuation of an archived Manager session
///   ([`manager_launch_contract`] of the source) gets them. The token names
///   that resumed Manager session (the continuation has no record of its
///   own, so it is not a Manager session itself), its
///   `sub` is that session's installer, and it expires at the continuation's
///   lifetime (its placement's deadline). A native resume, and the
///   continuation of any other session, gets none.
/// * The fields are a versioned addition: only an executor that advertises
///   `sessions.resume` [`ah_executor_control_proto::SESSION_RESUME_CREDENTIALS_VERSION_REQ`]
///   redeems them ([`session_resume_credentials_requirement`]). One built
///   before them is sent the request it always decoded, without them, and
///   the resumed Manager session runs without a credential; that is logged.
/// * Neither field ever comes from the placement's stored request.
async fn push_resumed_manager_credential(
    state: &AppState,
    tenant: &TenantContext,
    continuation_id: &str,
    resume: &mut ResumeAgentRequest,
) -> anyhow::Result<()> {
    resume.credential_env.clear();
    resume.credential_reference = None;
    let ResumeSource::Archived { session_id: source } = &resume.source else {
        return Ok(());
    };
    let source = source.clone();
    let Some(contract) = manager_launch_contract(state, tenant, &source).await? else {
        return Ok(());
    };
    let executor_id = placed_executor(state, tenant, continuation_id)
        .await
        .map_err(|err| anyhow::anyhow!("reading the continuation's placement: {err}"))?
        .ok_or_else(|| anyhow::anyhow!("the continuation {continuation_id} has no placement"))?;
    if !executor_redeems_resume_credentials(state, tenant, &executor_id).await? {
        tracing::warn!(
            session_id = %source,
            continuation_id,
            executor_id = %executor_id,
            "no Manager session credentials for the resume: executor {executor_id} does not \
             advertise {} {} (it predates resume credentials); the resumed session's CLI has no \
             credential",
            ah_executor_control_proto::SESSION_RESUME_FEATURE,
            ah_executor_control_proto::SESSION_RESUME_CREDENTIALS_VERSION_REQ,
        );
        return Ok(());
    }
    let deadline = hosted_session_deadline_unix(state, tenant, continuation_id).await?;
    if let Some(entries) = mint_dispatched_manager_credential(
        state,
        tenant,
        &source,
        continuation_id,
        contract.stored.principal.as_deref(),
        deadline,
    )
    .await
    {
        resume.credential_env.extend(entries);
    }
    Ok(())
}

/// The Manager credential of Manager session `manager_session_id` for the
/// dispatch of the placed session `placed_session_id` (itself, or its
/// continuation), expiring at `deadline` (the placed session's lifetime), as
/// credential variables; `None` when the dispatch cannot carry one, logged
/// with the reason and never with the token. `principal` is the user the
/// Manager session's launch was admitted for.
async fn mint_dispatched_manager_credential(
    state: &AppState,
    tenant: &TenantContext,
    manager_session_id: &str,
    placed_session_id: &str,
    principal: Option<&str>,
    deadline: Option<i64>,
) -> Option<Vec<AgentCredentialEnv>> {
    let org_id = tenant.org_id().as_ref();
    if state.config.platform.executor_credential_key.is_none() {
        // A durable command never carries a credential value, and without the
        // key nothing can seal one: the router would refuse the whole launch.
        tracing::warn!(
            session_id = manager_session_id,
            placed_session_id,
            org_id,
            "no Manager session credentials for the remote executor: this server has no \
             executor credential key to seal them with; the session's CLI has no credential"
        );
        return None;
    }
    let Some(deadline) = deadline else {
        tracing::warn!(
            session_id = manager_session_id,
            placed_session_id,
            org_id,
            "no Manager session credentials for the remote executor: the session's placement \
             names no lifetime (its placement time does not parse); the session's CLI has no \
             credential"
        );
        return None;
    };
    let environment = crate::manager_consent::manager_session_environment(
        &state.config,
        state.db.as_ref(),
        &executor_api_origin(&state.config),
        deadline,
        manager_session_id,
        org_id,
        principal,
    )
    .await;
    match environment {
        Ok(entries) => {
            // The sessions and organization only: the credential is a secret
            // and is never logged, nor is its payload.
            tracing::info!(
                session_id = manager_session_id,
                placed_session_id,
                org_id,
                expires_at = deadline,
                "minted Manager session credentials (AH_JWT, AH_API_BASE_URL) for the remote \
                 executor's dispatch"
            );
            Some(
                entries
                    .into_iter()
                    .map(|(name, value)| AgentCredentialEnv { name, value })
                    .collect(),
            )
        }
        Err(why) => {
            tracing::warn!(
                session_id = manager_session_id,
                placed_session_id,
                org_id,
                "no Manager session credentials for the remote executor: {why}; the session's \
                 CLI has no credential"
            );
            None
        }
    }
}

/// The requirement an executor must meet to be sent a `ResumeAgent` with
/// credentials (FM23 step 5): `sessions.resume`
/// [`ah_executor_control_proto::SESSION_RESUME_CREDENTIALS_VERSION_REQ`].
pub fn session_resume_credentials_requirement() -> RequiredFeature {
    serde_json::from_value(serde_json::json!({
        "feature": ah_executor_control_proto::SESSION_RESUME_FEATURE,
        "versionReq": ah_executor_control_proto::SESSION_RESUME_CREDENTIALS_VERSION_REQ,
    }))
    .expect("the sessions.resume credentials requirement is a well-formed RequiredFeature")
}

/// Whether `executor_id` advertises `sessions.resume`, `Available`, at a
/// version that redeems a `ResumeAgent`'s credentials
/// ([`session_resume_credentials_requirement`]), read in its organization's
/// signed transaction.
async fn executor_redeems_resume_credentials(
    state: &AppState,
    tenant: &TenantContext,
    executor_id: &str,
) -> anyhow::Result<bool> {
    let mut tx = state.db.begin_tenant_tx(tenant.org_id().as_ref()).await?;
    let advertised =
        ah_local_db::ExecutorFeaturesStore::list_for_executor_on(tx.as_mut(), executor_id).await?;
    tx.commit().await?;
    let requirement = session_resume_credentials_requirement();
    Ok(advertised.iter().any(|feature| {
        requirement.matches(feature)
            && matches!(
                feature.health,
                ah_domain_types::executor_features::FeatureHealth::Available
            )
    }))
}

/// A placed session's hard deadline in Unix seconds
/// ([`ah_local_db::hosted_session_deadline`]: when it was placed plus the
/// server's maximum session lifetime, `max_session_lifetime_secs`), or `None`
/// when the session has no placement or its placement time does not parse.
async fn hosted_session_deadline_unix(
    state: &AppState,
    tenant: &TenantContext,
    session_id: &str,
) -> anyhow::Result<Option<i64>> {
    let assignment = HostedExecutorAssignmentStore::for_database(state.db.as_ref(), tenant)
        .get(session_id)
        .await
        .map_err(|err| anyhow::anyhow!("read the session's placement: {err}"))?;
    Ok(assignment.and_then(|assignment| {
        ah_local_db::hosted_session_deadline(
            &assignment.assigned_at,
            state.config.platform.max_session_lifetime_secs(),
        )
        .map(|deadline| deadline.timestamp())
    }))
}

/// What [`placement_prompt`] reads of a session about to be placed.
struct PromptPlacement<'a> {
    session_id: &'a str,
    session: &'a ah_rest_api_contract::Session,
    request: &'a PullRpcRequest,
    team: Option<&'a TeamId>,
    task_id: Option<&'a str>,
    repo_id: Option<i64>,
    workspace_uid: Option<String>,
    extensions_request: Option<&'a ExtensionsRequest>,
}

/// Refuse to place an agent whose task, or a session it comes from, has a
/// third-party Extension ([`crate::third_party_extensions`]): nothing in
/// [`PullRpcRequest`] tells an executor to limit the session's network. `stored`
/// is the request stored with the session itself. Of a session that comes from
/// another it returns the names of its requests, for [`refuse_third_party_prompt`].
///
/// # Errors
///
/// `422 Unprocessable Entity` naming the Extensions, or saying why they can't
/// be told. Nothing is placed then.
async fn refuse_third_party_extensions(
    state: &AppState,
    tenant: &TenantContext,
    placement: &PromptPlacement<'_>,
    stored: Option<&crate::models::StoredExtensionsRequest>,
) -> ServerResult<Option<BTreeSet<String>>> {
    use crate::models::StoredExtensionsRequest;

    if !matches!(
        placement.request,
        PullRpcRequest::ExecuteAgent { .. } | PullRpcRequest::ResumeAgent(_)
    ) {
        return Ok(None);
    }
    let refused = |error| not_placed(placement.session_id, error);
    let origins = crate::third_party_extensions::origins(placement.session);
    let comes_from_another = !origins.is_empty();
    let of_others = crate::third_party_extensions::stored_requests(
        state.db.as_ref(),
        tenant,
        placement.task_id.map(str::to_string),
        origins,
    )
    .await
    .map_err(refused)?;
    let placed_with = placement
        .extensions_request
        .cloned()
        .map(|request| StoredExtensionsRequest::Request { request });
    let own: Vec<&StoredExtensionsRequest> = stored.into_iter().chain(&placed_with).collect();
    if of_others.is_empty() && own.is_empty() {
        return Ok(comes_from_another.then(BTreeSet::new));
    }
    let configuration = crate::third_party_extensions::Configuration {
        db: state.db.as_ref(),
        scope: &placement_scope(state, tenant, placement).await?,
        task: None,
        entitlement: &crate::extensions_entitlement::platform_entitlement_source(&state.config),
        // The executor's launch doesn't carry the sandbox's `allow-network`.
        network_is_off: false,
    };
    let mut asked_about = configuration.refuse_launch(None, &of_others).await.map_err(refused)?;
    // The server resolves these for the executor, so all of them have to be here.
    for request in own {
        asked_about.extend(configuration.refuse_stored(request).await.map_err(refused)?);
    }
    Ok(comes_from_another.then_some(asked_about))
}

/// Refuse to place an agent whose `prompt` has a third-party Extension, whoever
/// enabled it.
///
/// # Errors
///
/// As [`refuse_third_party_extensions`].
async fn refuse_third_party_prompt(
    state: &AppState,
    tenant: &TenantContext,
    placement: &PromptPlacement<'_>,
    prompt: &ah_local_db::StoredPromptSnapshot,
    asked_about: Option<&BTreeSet<String>>,
) -> ServerResult<()> {
    let refused = |error| not_placed(placement.session_id, error);
    let snapshot =
        ah_prompt_assembly::PromptSnapshot::from_json(&prompt.snapshot).map_err(refused)?;
    crate::third_party_extensions::Configuration {
        db: state.db.as_ref(),
        scope: &placement_scope(state, tenant, placement).await?,
        task: None,
        entitlement: &crate::extensions_entitlement::platform_entitlement_source(&state.config),
        // The executor's launch doesn't carry the sandbox's `allow-network`.
        network_is_off: false,
    }
    .refuse_prompt(&snapshot, true, asked_about)
    .await
    .map_err(refused)
}

fn not_placed(session_id: &str, error: anyhow::Error) -> ServerError {
    match error.downcast::<ah_local_db::Error>() {
        Ok(error) => ServerError::Database(error),
        Err(error) => ServerError::UnprocessableEntity(format!(
            "refusing to run session {session_id} on an executor: {error:#}"
        )),
    }
}

/// Which layers of the database apply to a session about to be placed, whose
/// row is not there yet.
pub(crate) async fn placement_config_scope(
    state: &AppState,
    tenant: &TenantContext,
    team: Option<&TeamId>,
    task_id: Option<&str>,
    repo_id: Option<i64>,
    workspace_uid: Option<String>,
) -> ServerResult<ah_local_db::SessionConfigScope> {
    let org_id = tenant.org_id().as_ref().to_string();
    let workspace_uid = match (workspace_uid, task_id) {
        (Some(uid), _) => Some(uid),
        (None, Some(task_id)) => {
            let mut tx = state.db.begin_tenant_tx(&org_id).await?;
            let uid =
                ah_local_db::WorkspaceReferences::task_workspace_uid(tx.as_mut(), task_id).await?;
            tx.commit().await.map_err(|error| ServerError::Database(error.into()))?;
            uid
        }
        (None, None) => None,
    };
    Ok(ah_local_db::SessionConfigScope {
        org_id,
        team_id: team.map(|team| team.as_str().to_string()),
        workspace_uid,
        repo_key: repo_id.map(|id| id.to_string()),
    })
}

/// The configuration scope a session about to be placed will have.
async fn placement_scope(
    state: &AppState,
    tenant: &TenantContext,
    placement: &PromptPlacement<'_>,
) -> ServerResult<ah_local_db::SessionConfigScope> {
    let org_id = tenant.org_id().as_ref().to_string();
    let workspace_uid = match (&placement.workspace_uid, placement.task_id) {
        (Some(uid), _) => Some(uid.clone()),
        (None, Some(task_id)) => {
            let mut tx = state.db.begin_tenant_tx(&org_id).await?;
            let uid =
                ah_local_db::WorkspaceReferences::task_workspace_uid(tx.as_mut(), task_id).await?;
            tx.commit().await.map_err(|error| ServerError::Database(error.into()))?;
            uid
        }
        (None, None) => None,
    };
    Ok(ah_local_db::SessionConfigScope {
        org_id,
        team_id: placement.team.map(|team| team.as_str().to_string()),
        workspace_uid,
        repo_key: placement.repo_id.map(|id| id.to_string()),
    })
}

/// The prompt snapshot a session about to be placed is recorded with
/// (`specs/Enabled-Practices.md` § "Prompt assembly": assembly happens once
/// per session, at creation), or `None` when it gets none:
///
/// * an agent session (`ExecuteAgent`, not the `manager-harness`): the one
///   server-side assembly the local task executor uses
///   ([`crate::session_prompt::placement_prompt_snapshot`]: a fork's parent's
///   snapshot, a sub-session's from its parent's, otherwise assembled from
///   the session's organization, team, workspace and repository
///   configuration and the task request's Extension selection);
/// * the continuation of an archived session (`ResumeAgent` of a
///   [`ResumeSource::Archived`] source): its source's snapshot, byte for byte,
///   as a fork's — the resumed agent continues the conversation its source
///   began under those instructions;
/// * anything else (an operation, a native session the hub never recorded):
///   none.
///
/// # Errors
///
/// An assembly failure (a missing or empty base prompt, a missing fragment or
/// virtual file, a failing prompt program, an unresolved option) is
/// `422 Unprocessable Entity` naming the reason, and a database failure is a
/// database error: nothing is placed, since a launch with its instructions
/// silently dropped is what assembly exists to prevent.
async fn placement_prompt(
    state: &AppState,
    tenant: &TenantContext,
    placement: &PromptPlacement<'_>,
) -> ServerResult<Option<ah_local_db::StoredPromptSnapshot>> {
    let org_id = tenant.org_id().as_ref().to_string();
    let session_id = placement.session_id;
    let failed = |error: anyhow::Error| match error.downcast::<ah_local_db::Error>() {
        Ok(error) => ServerError::Database(error),
        Err(error) => ServerError::UnprocessableEntity(format!(
            "the prompt of session {session_id} could not be assembled: {error:#}"
        )),
    };
    let snapshot = match placement.request {
        PullRpcRequest::ExecuteAgent { agent, .. }
            if agent.as_str() != ah_executor_control_proto::MANAGER_HARNESS_AGENT =>
        {
            let scope = placement_scope(state, tenant, placement).await?;
            let entitlement =
                crate::extensions_entitlement::platform_entitlement_source(&state.config);
            crate::session_prompt::placement_prompt_snapshot(
                state.db.as_ref(),
                &org_id,
                session_id,
                placement.session,
                scope,
                placement.extensions_request,
                &entitlement,
            )
            .await
            .map_err(failed)?
        }
        PullRpcRequest::ResumeAgent(ResumeAgentRequest {
            source: ResumeSource::Archived { session_id: source },
            ..
        }) => {
            // The source's recorded document itself, verified, so the
            // continuation's row is its source's byte for byte.
            let Some(recorded) = ah_local_db::PromptSnapshotStore::for_database(state.db.as_ref())
                .get(&org_id, source)
                .await?
            else {
                return Ok(None);
            };
            ah_prompt_assembly::PromptSnapshot::from_json(&recorded.snapshot).map_err(|error| {
                failed(error.context(format!(
                    "the recorded prompt snapshot of session {source}, which session \
                     {session_id} continues"
                )))
            })?;
            return Ok(Some(ah_local_db::StoredPromptSnapshot {
                session_id: session_id.to_string(),
                org_id: org_id.clone(),
                created_at: chrono::Utc::now().timestamp_millis(),
                ..recorded
            }));
        }
        _ => None,
    };
    snapshot
        .map(|snapshot| crate::session_prompt::stored_snapshot(&org_id, session_id, &snapshot))
        .transpose()
        .map_err(|error| ServerError::Internal(format!("{error:#}")))
}

/// The prompt a placed session's executor delivers: the JSON snapshot
/// [`place_session`] recorded for it, read in the organization's signed
/// transaction. `None` for a session recorded with none (no role, an unknown
/// one, an execution session, a native resume). Nothing is assembled here:
/// the first dispatch and one recovered after a restart send the same row.
///
/// # Errors
///
/// A recorded snapshot that does not verify, an executor that does not (any
/// longer) advertise `sessions.prompt_snapshot`, and a database failure. The
/// caller fails the session on any of them: a launch with its instructions
/// silently dropped is what assembly exists to prevent.
async fn placed_prompt_snapshot(
    state: &AppState,
    tenant: &TenantContext,
    session_id: &str,
) -> anyhow::Result<Option<String>> {
    use anyhow::Context as _;
    let Some(recorded) = ah_local_db::PromptSnapshotStore::for_database(state.db.as_ref())
        .get(tenant.org_id().as_ref(), session_id)
        .await?
    else {
        return Ok(None);
    };
    // Verified before it is sent, and sent as recorded, byte for byte.
    ah_prompt_assembly::PromptSnapshot::from_json(&recorded.snapshot)
        .with_context(|| format!("the recorded prompt snapshot of session {session_id}"))?;
    let executor_id = placed_executor(state, tenant, session_id)
        .await
        .map_err(|err| anyhow::anyhow!("reading the session's placement: {err}"))?
        .ok_or_else(|| anyhow::anyhow!("the session {session_id} has no placement"))?;
    require_prompt_snapshot_delivery(state, tenant, &executor_id).await.map_err(
        |error| match error {
            PromptDeliveryError::Unsupported(message) => anyhow::anyhow!(message),
            PromptDeliveryError::Database(error) => anyhow::Error::from(error),
        },
    )?;
    Ok(Some(recorded.snapshot))
}

/// Why [`require_prompt_snapshot_delivery`] refused.
enum PromptDeliveryError {
    /// The executor does not advertise the capability (the message names it).
    Unsupported(String),
    /// Its advertised inventory could not be read.
    Database(ah_local_db::Error),
}

impl From<ah_local_db::Error> for PromptDeliveryError {
    fn from(error: ah_local_db::Error) -> Self {
        Self::Database(error)
    }
}

/// Refuse to send a prompt snapshot to `executor_id` unless it advertises
/// `sessions.prompt_snapshot`, `Available`. Placement already requires it of
/// a session whose role is built in ([`prompt_snapshot_requirements`]) and of
/// a continuation whose source has a snapshot; a role the deployment
/// configured itself is known only once the session's prompt is assembled, so
/// its executor is checked against the inventory it advertised when the
/// session is placed, and again at every dispatch, before anything reaches
/// it.
async fn require_prompt_snapshot_delivery(
    state: &AppState,
    tenant: &TenantContext,
    executor_id: &str,
) -> Result<(), PromptDeliveryError> {
    let mut tx = state.db.begin_tenant_tx(tenant.org_id().as_ref()).await?;
    let advertised =
        ah_local_db::ExecutorFeaturesStore::list_for_executor_on(tx.as_mut(), executor_id).await?;
    tx.commit().await.map_err(|error| PromptDeliveryError::Database(error.into()))?;
    let requirement = prompt_snapshot_requirement();
    let delivers = advertised.iter().any(|feature| {
        requirement.matches(feature)
            && matches!(
                feature.health,
                ah_domain_types::executor_features::FeatureHealth::Available
            )
    });
    if delivers {
        Ok(())
    } else {
        Err(PromptDeliveryError::Unsupported(format!(
            "executor {executor_id} does not advertise {} (major version 1, available), so it \
             would run the agent without the session's assembled prompt; upgrade the executor",
            ah_executor_control_proto::PROMPT_SNAPSHOT_FEATURE
        )))
    }
}

/// The credential environment an operation's execution is dispatched with:
/// for a registered workflow command, the SDK token bound to its operation
/// and the SDK base URL executors reach this deployment at
/// ([`crate::operation_execution::execution_sdk_environment`]); for a
/// script, nothing.
async fn dispatched_credentials(
    state: &AppState,
    tenant: &TenantContext,
    execution: &ah_executor_control_proto::OperationExecutionRequest,
) -> anyhow::Result<Vec<AgentCredentialEnv>> {
    if !matches!(
        execution.program,
        ah_executor_control_proto::OperationProgram::Workflow { .. }
    ) {
        return Ok(Vec::new());
    }
    let row = ah_local_db::TaskOperationStore::new(state.db.as_ref(), tenant)
        .get(&execution.task_id, &execution.operation_id)
        .await?
        .ok_or_else(|| {
            anyhow::anyhow!(
                "operation {} of task {} does not exist",
                execution.operation_id,
                execution.task_id
            )
        })?;
    let stored =
        crate::task_operations::StoredOperation::from_row(row).map_err(anyhow::Error::msg)?;
    let environment = crate::operation_execution::execution_sdk_environment(
        &state.sdk_tokens.expiring_in(crate::executor_routing::EXECUTE_AGENT_TIMEOUT),
        &executor_api_base_url(&state.config),
        &stored,
        Some(tenant.org_id().as_ref()),
    )
    .map_err(anyhow::Error::msg)?;
    Ok(environment
        .into_iter()
        .map(|(name, value)| AgentCredentialEnv { name, value })
        .collect())
}

/// Refuse to dispatch placed session `session_id` when it leaves repositories
/// of its starting point out
/// ([`crate::admission::refuse_session_leaving_repositories_out`]).
///
/// Only while its placement is `assigned`: a dispatch of a `running` one,
/// recovered after a restart ([`recover_jobs`]), attaches to an agent that is
/// running already.
async fn refuse_unstarted_leaving_repositories_out(
    state: &AppState,
    tenant: &TenantContext,
    session_id: &str,
) -> anyhow::Result<()> {
    let placement = HostedExecutorAssignmentStore::new(state.background_db.pool())
        .get(session_id)
        .await?;
    if placement.is_some_and(|placement| placement.status == "assigned") {
        // Not on `background_db`: its login signs no organization and has no
        // grant on `execution_contracts`, so every session would be refused.
        Box::pin(crate::admission::refuse_session_leaving_repositories_out(
            state.db.as_ref(),
            tenant,
            session_id,
        ))
        .await?;
    }
    Ok(())
}

/// Dispatch a placed session to its executor through the durable command
/// queue, and record the executor's result as the SESSION's outcome.
///
/// `Some(succeeded)` once the agent ran (the caller records the placement's
/// outcome); `None` when it never started, in which case the placement is
/// already `failed`, or when it is an operation execution, whose job records
/// its placement's outcome itself ([`execute_operation_job`]).
async fn execute_job(
    state: &AppState,
    tenant: &TenantContext,
    job: HostedByoExecutionJob,
) -> Option<bool> {
    if let PullRpcRequest::ExecuteOperation(execution) = &job.request {
        let execution = execution.clone();
        execute_operation_job(state, tenant, &job, execution).await;
        return None;
    }
    let assignment_store = HostedExecutorAssignmentStore::new(state.background_db.pool());
    let prepared =
        match refuse_unstarted_leaving_repositories_out(state, tenant, &job.session_id).await {
            Ok(()) => dispatch_request(state, tenant, &job).await,
            Err(refused) => Err(refused),
        };
    let request = match prepared {
        Ok(request) => request,
        Err(err) => {
            tracing::error!(session_id = %job.session_id, error = %err, "failed to prepare the hosted dispatch");
            append_log(
                state,
                &job.session_id,
                SessionLogLevel::Error,
                format!("Hosted execution failed: {err}"),
            )
            .await;
            let _ = crate::handlers::tasks::update_background_session_status(
                state,
                &job.session_id,
                SessionStatus::Failed,
            )
            .await;
            let _ = assignment_store.set_status(&job.session_id, "failed").await;
            return None;
        }
    };
    if let Err(err) = assignment_store.set_status(&job.session_id, "running").await {
        tracing::error!(session_id = %job.session_id, error = %err, "failed to mark hosted assignment running");
        return None;
    }
    if let Err(err) = crate::handlers::tasks::update_background_session_status(
        state,
        &job.session_id,
        SessionStatus::Running,
    )
    .await
    {
        tracing::error!(session_id = %job.session_id, error = %err, "failed to mark hosted session running");
        let _ = assignment_store.set_status(&job.session_id, "failed").await;
        return None;
    }

    // The command carries the run's credentials only as a single-use
    // reference, sealed with the deployment's executor credential key.
    let background_router =
        crate::executor_routing::DurableExecutorRouter::new(state.background_db.pool().clone())
            .with_credential_key(state.config.platform.executor_credential_key.clone());
    let result = match background_router.route_session(&job.session_id).await {
        Some(ExecutorRoute::Executor { client, .. }) => client.call(request).await,
        Some(_) | None => Err(crate::executor_routing::PullClientError::Transport(
            "durable hosted executor assignment is not routable".to_string(),
        )),
    };

    if matches!(job.request, PullRpcRequest::ResumeAgent(_)) {
        return Some(record_resume_outcome(state, &job.session_id, result).await);
    }

    let succeeded = match result {
        Ok(PullRpcResponse::AgentExited(exit)) => {
            append_log(state, &job.session_id, SessionLogLevel::Info, exit.stdout).await;
            append_log(state, &job.session_id, SessionLogLevel::Error, exit.stderr).await;
            exit.exit_code == 0
        }
        Ok(PullRpcResponse::Error(err)) => {
            append_log(
                state,
                &job.session_id,
                SessionLogLevel::Error,
                format!("Executor returned {}: {}", err.code, err.message),
            )
            .await;
            false
        }
        Ok(other) => {
            append_log(
                state,
                &job.session_id,
                SessionLogLevel::Error,
                format!(
                    "Executor returned an unexpected response to execute_agent: {:?}",
                    std::mem::discriminant(&other)
                ),
            )
            .await;
            false
        }
        Err(err) => {
            append_log(
                state,
                &job.session_id,
                SessionLogLevel::Error,
                format!("Hosted execution failed: {err}"),
            )
            .await;
            false
        }
    };

    let terminal_status = if succeeded {
        SessionStatus::Completed
    } else {
        SessionStatus::Failed
    };
    if let Err(err) = crate::handlers::tasks::update_background_session_status(
        state,
        &job.session_id,
        terminal_status,
    )
    .await
    {
        tracing::error!(session_id = %job.session_id, error = %err, "failed to persist hosted session outcome");
    }
    Some(succeeded)
}

/// Record how a launched continuation's resume ended
/// (`POST /api/v1/sessions/{id}/continuations/launch`, Fleet-Session-Archive.md
/// §5): its terminal status, and the labels `ah session resume --executor`
/// reads back (`agentHarbor.continuation.*`): the run's exit code, native
/// session and uploaded frames, or the refusal's stable code and detail. What
/// the agent printed is log data, recorded as such. Returns whether the run
/// succeeded.
async fn record_resume_outcome(
    state: &AppState,
    session_id: &str,
    result: Result<PullRpcResponse, crate::executor_routing::PullClientError>,
) -> bool {
    use ah_rest_api_contract::{
        CONTINUATION_ERROR_CODE_LABEL, CONTINUATION_ERROR_MESSAGE_LABEL,
        CONTINUATION_EXIT_CODE_LABEL, CONTINUATION_NATIVE_SESSION_LABEL,
        CONTINUATION_UPLOADED_FRAMES_LABEL,
    };
    let refused = |code: &str, message: String| {
        (
            false,
            vec![
                (CONTINUATION_ERROR_CODE_LABEL, code.to_string()),
                (CONTINUATION_ERROR_MESSAGE_LABEL, message),
            ],
        )
    };
    let (succeeded, labels) = match result {
        Ok(PullRpcResponse::AgentResumed(resumed)) => {
            append_log(
                state,
                session_id,
                SessionLogLevel::Info,
                resumed.output_tail.clone(),
            )
            .await;
            (
                resumed.exit_code == 0,
                vec![
                    (CONTINUATION_EXIT_CODE_LABEL, resumed.exit_code.to_string()),
                    (
                        CONTINUATION_NATIVE_SESSION_LABEL,
                        resumed.native_session_id.clone(),
                    ),
                    (
                        CONTINUATION_UPLOADED_FRAMES_LABEL,
                        resumed.uploaded_frames.to_string(),
                    ),
                ],
            )
        }
        Ok(PullRpcResponse::Error(err)) => refused(&err.code, err.message),
        Ok(PullRpcResponse::OutcomeUnknown { message, .. }) => refused(
            "outcome_unknown",
            format!(
                "the executor cannot tell whether the resumed agent ran to completion{}",
                message.map(|message| format!(": {message}")).unwrap_or_default()
            ),
        ),
        Ok(_) => refused(
            "unexpected_response",
            "the executor answered resume_agent with an unexpected response".to_string(),
        ),
        // A command that ended without a success result: the gateway keeps the
        // executor's refusal as `{"error": <code>, "message": <detail>}`.
        Err(crate::executor_routing::PullClientError::Responder { code, message }) => {
            match serde_json::from_str::<serde_json::Value>(&message).ok().and_then(|envelope| {
                let code = envelope.get("error")?.as_str()?.to_string();
                let detail = envelope
                    .get("message")
                    .and_then(|message| message.as_str())
                    .unwrap_or_default()
                    .to_string();
                Some((code, detail))
            }) {
                Some((code, detail)) => refused(&code, detail),
                None => refused(&code, message),
            }
        }
        Err(err) => refused("executor_unreachable", err.to_string()),
    };
    if let Some((_, code)) = labels.iter().find(|(name, _)| *name == CONTINUATION_ERROR_CODE_LABEL)
    {
        let message = labels
            .iter()
            .find(|(name, _)| *name == CONTINUATION_ERROR_MESSAGE_LABEL)
            .map(|(_, message)| message.as_str())
            .unwrap_or_default();
        append_log(
            state,
            session_id,
            SessionLogLevel::Error,
            format!("Executor returned {code}: {message}"),
        )
        .await;
    }
    let status = if succeeded {
        SessionStatus::Completed
    } else {
        SessionStatus::Failed
    };
    if let Err(err) =
        crate::handlers::tasks::update_background_session_status(state, session_id, status.clone())
            .await
    {
        tracing::error!(session_id, error = %err, "failed to persist a continuation's outcome");
    }
    finish_placed_session(state, session_id, status, &labels).await;
    succeeded
}

/// Set a placed session's status (unless it already ended), and the result
/// and failure labels its views read, in one write of its background record.
async fn finish_placed_session(
    state: &AppState,
    session_id: &str,
    status: SessionStatus,
    labels: &[(&str, String)],
) {
    let update = async {
        let Some(mut session) = state.background_session_store.get_session(session_id).await?
        else {
            anyhow::bail!("the session disappeared");
        };
        for (key, value) in labels {
            session.session.task.labels.insert((*key).to_string(), value.clone());
        }
        // A session something else already ended (a cancel, or the progress
        // driver recording the run as interrupted) keeps that ending. Those
        // endings are status EVENTS, which the stored status can lag; the
        // latest one decides, as on every read path.
        let events = state.background_session_store.get_session_events(session_id).await?;
        let ended = session.session.status.is_terminal()
            || crate::handlers::tasks::latest_session_status(&events)
                .is_some_and(|status| status.is_terminal());
        if !ended {
            session.session.status = status.clone();
            if status.is_terminal() {
                session.session.ended_at = Some(chrono::Utc::now());
            }
        }
        state.background_session_store.update_session(session_id, &session).await
    };
    if let Err(err) = update.await {
        tracing::error!(session_id, error = %err, "failed to record a hosted execution's outcome on its session");
    }
}

/// Stop a placed execution whose operation no longer binds it: withdraw its
/// command when no gateway has claimed it yet, otherwise ask the executor to
/// stop the program (`CancelOperation`, which also keeps a not-yet-started
/// program from running). The session ends `cancelled`.
async fn stop_fenced_execution(
    state: &AppState,
    target: &crate::operation_execution::ExecutionTarget,
    command_id: &str,
    client: Option<std::sync::Arc<dyn crate::executor_routing::ExecutorPullClient>>,
) {
    let session_id = target.session_id.as_str();
    let reason = crate::operation_execution::fenced_reason(state.db.as_ref(), target).await;
    let withdrawn = CommandStore::new(state.background_db.pool())
        .cancel(command_id)
        .await
        .unwrap_or(false);
    if !withdrawn {
        if let Some(client) = client {
            let session = session_id.to_string();
            tokio::spawn(async move {
                match client
                    .call(PullRpcRequest::CancelOperation {
                        session_id: session.clone(),
                    })
                    .await
                {
                    Ok(PullRpcResponse::Ack) => {
                        tracing::info!(session_id = %session, "stopped a fenced-out execution on its executor");
                    }
                    other => {
                        tracing::warn!(session_id = %session, outcome = ?other, "the executor did not confirm stopping a fenced-out execution");
                    }
                }
            });
        }
    }
    append_log(
        state,
        session_id,
        SessionLogLevel::Warn,
        format!(
            "execution fenced out: its operation no longer binds this run ({reason}); stopping it"
        ),
    )
    .await;
    finish_placed_session(state, session_id, SessionStatus::Cancelled, &[]).await;
    let _ = HostedExecutorAssignmentStore::new(state.background_db.pool())
        .set_status(session_id, "cancelled")
        .await;
}

/// Run a placed operation EXECUTION on the organization's executor
/// (`specs/Graph-Workflows.md`, "Operation executions on an organization's
/// executor").
///
/// The executor cannot reach the operation's row, so this job is its
/// stand-in there, with request authority signed for the operation's
/// organization, exactly as the server's own executor acts for a local run
/// (`crate::operation_execution`):
///
/// - **Lease.** While the command is in flight the job renews the
///   operation's execution lease every third of `operation_execution_lease`,
///   but only while the executor holds its live gateway lease. An executor
///   that disconnects (or this replica stopping) lets the lease lapse, and
///   the progress driver applies the interruption rules — retry what never
///   started or is idempotent, block the rest as `effect_ambiguous` — as for
///   a crashed local executor. The run counts as started once a gateway has
///   claimed its command for delivery (the conservative reading).
/// - **Fencing.** A renewal that finds the lease taken (the operation
///   settled, was cancelled, or binds another attempt) stops the run
///   ([`stop_fenced_execution`]).
/// - **Report.** The executor's answer is written to the operation's row by
///   [`crate::operation_execution::record_report`] and settled there; its
///   output tails are recorded on the session as log data. An answer that
///   reports no outcome — `outcome_unknown` after an executor crash, an
///   undeliverable command — writes nothing and leaves the session running:
///   the lapsing lease decides, never a guess.
async fn execute_operation_job(
    state: &AppState,
    tenant: &TenantContext,
    job: &HostedByoExecutionJob,
    execution: OperationExecutionRequest,
) {
    use crate::operation_execution::{
        ExecutionSettings, ExecutionTarget, LeaseState, failure_reason, lease_state,
        outcome_from_remote, record_report, renew_lease,
    };
    use crate::task_operations::ExecutionOutcome;

    let session_id = job.session_id.as_str();
    let assignment_store = HostedExecutorAssignmentStore::new(state.background_db.pool());
    let assignment = match assignment_store.get(session_id).await {
        Ok(Some(assignment)) => assignment,
        Ok(None) => {
            tracing::error!(session_id, "a placed execution has no assignment");
            return;
        }
        Err(err) => {
            tracing::error!(session_id, error = %err, "failed to read a placed execution's assignment");
            return;
        }
    };
    let target = ExecutionTarget::from_request(&execution, tenant.clone());
    let mut settings = ExecutionSettings::new(
        std::sync::Arc::new(state.config.operations.clone()),
        state.config.operation_execution_lease,
    );
    settings.owner = format!(
        "hosted:{}:{}:{}",
        assignment.executor_id,
        std::process::id(),
        uuid::Uuid::new_v4()
    );
    let background_router =
        crate::executor_routing::DurableExecutorRouter::new(state.background_db.pool().clone())
            .with_credential_key(state.config.platform.executor_credential_key.clone());
    let client = match background_router.route_session(session_id).await {
        Some(ExecutorRoute::Executor { client, .. }) => Some(client),
        _ => None,
    };

    // A run nobody is waiting for any more starts nothing.
    match renew_lease(state.db.as_ref(), &target, &settings, None).await {
        Ok(LeaseState::Lost) => {
            stop_fenced_execution(state, &target, &assignment.command_id, client).await;
            return;
        }
        Ok(_) => {}
        Err(err) => {
            tracing::warn!(session_id, error = %err, "execution lease renewal failed; retrying while the run is in flight");
        }
    }
    let Some(client) = client else {
        // Nothing can be dispatched: report nothing and let the lease lapse.
        append_log(
            state,
            session_id,
            SessionLogLevel::Error,
            "Hosted execution failed: durable hosted executor assignment is not routable"
                .to_string(),
        )
        .await;
        let _ = assignment_store.set_status(session_id, "failed").await;
        return;
    };
    if let Err(err) = assignment_store.set_status(session_id, "running").await {
        tracing::error!(session_id, error = %err, "failed to mark hosted assignment running");
        return;
    }
    if let Err(err) = crate::handlers::tasks::update_background_session_status(
        state,
        session_id,
        SessionStatus::Running,
    )
    .await
    {
        tracing::error!(session_id, error = %err, "failed to mark hosted execution running");
        let _ = assignment_store.set_status(session_id, "failed").await;
        return;
    }
    let program = match &execution.program {
        ah_executor_control_proto::OperationProgram::Script { path, .. } => {
            format!("script {path}")
        }
        ah_executor_control_proto::OperationProgram::Workflow { command, .. } => {
            format!("registered workflow command {command}")
        }
    };
    append_log(
        state,
        session_id,
        SessionLogLevel::Info,
        format!(
            "running {program} for operation {} (attempt {}) on the organization's executor; its \
             output is recorded as log data only",
            execution.operation_id, execution.attempt
        ),
    )
    .await;

    let commands = CommandStore::new(state.background_db.pool());
    let period =
        (state.config.operation_execution_lease / 3).max(std::time::Duration::from_millis(200));
    let mut ticker = tokio::time::interval(period);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    ticker.tick().await;
    // A registered command's execution is given an SDK token bound to its
    // own operation (Graph-Workflows GW4), minted now by the dispatching
    // replica and sealed by the router into a grant only this command's
    // executor redeems — never stored with the placed request.
    let mut dispatched = execution.clone();
    match dispatched_credentials(state, tenant, &execution).await {
        Ok(credentials) => dispatched.credential_env = credentials,
        Err(err) => {
            tracing::error!(session_id, error = %err, "failed to mint the execution's SDK credential");
            append_log(
                state,
                session_id,
                SessionLogLevel::Error,
                format!("Hosted execution failed: {err}"),
            )
            .await;
            let _ = assignment_store.set_status(session_id, "failed").await;
            return;
        }
    }
    let call_client = std::sync::Arc::clone(&client);
    let call = call_client.call(PullRpcRequest::ExecuteOperation(dispatched));
    tokio::pin!(call);
    let mut started_at: Option<String> = None;
    let mut recorded_start = false;
    let answer = loop {
        tokio::select! {
            answer = &mut call => break Some(answer),
            _ = ticker.tick() => {
                // A claimed command may have reached the executor: from then
                // on an interruption may have performed effects.
                if started_at.is_none() {
                    match commands.attempt_count_of(&assignment.command_id).await {
                        Ok(Some(attempts)) if attempts > 0 => {
                            started_at = Some(chrono::Utc::now().to_rfc3339());
                        }
                        Ok(_) => {}
                        Err(err) => tracing::warn!(session_id, error = %err, "failed to read a placed execution's command"),
                    }
                }
                let connected = match executor_connected(state, tenant, &assignment.executor_id).await {
                    Ok(connected) => connected,
                    Err(err) => {
                        tracing::warn!(session_id, error = %err, "failed to read the executor's presence; renewing nothing this period");
                        false
                    }
                };
                // Record the start once even if the executor is already gone,
                // so the lapse is read as an interruption after it started.
                let must_record_start = started_at.is_some() && !recorded_start;
                if !connected && !must_record_start {
                    tracing::info!(session_id, executor_id = %assignment.executor_id, "the executor is not connected; the execution lease is not renewed");
                    // Not renewing, but still fenced: once the lapse is
                    // recorded (or the operation moved on) this run stops.
                    match lease_state(state.db.as_ref(), &target).await {
                        Ok(LeaseState::Lost) => break None,
                        Ok(_) => {}
                        Err(err) => tracing::warn!(session_id, error = %err, "failed to read the operation of a placed execution"),
                    }
                    continue;
                }
                match renew_lease(state.db.as_ref(), &target, &settings, started_at.as_deref()).await {
                    Ok(LeaseState::Lost) => break None,
                    Ok(_) => recorded_start = started_at.is_some(),
                    Err(err) => tracing::warn!(session_id, error = %err, "execution lease renewal failed; retrying next period"),
                }
            }
        }
    };
    let Some(answer) = answer else {
        stop_fenced_execution(state, &target, &assignment.command_id, Some(client)).await;
        return;
    };
    let exit = match answer {
        Ok(PullRpcResponse::OperationExited(exit)) => exit,
        other => {
            // No outcome: `outcome_unknown` after an executor crash, an
            // executor error, or a command that could not be delivered. The
            // session stays running and nothing is reported; the lease, no
            // longer renewed, lapses and the interruption rules decide.
            let detail = match other {
                Ok(PullRpcResponse::OutcomeUnknown { message, .. }) => format!(
                    "the executor cannot tell whether the program ran to completion \
                     (outcome_unknown{})",
                    message.map(|message| format!(": {message}")).unwrap_or_default()
                ),
                Ok(PullRpcResponse::Error(err)) => {
                    format!("the executor returned {}: {}", err.code, err.message)
                }
                Ok(_) => "the executor answered execute_operation with an unexpected response"
                    .to_string(),
                Err(err) => format!("the command did not complete: {err}"),
            };
            append_log(
                state,
                session_id,
                SessionLogLevel::Error,
                format!(
                    "Hosted execution reported no outcome: {detail}; the operation's lease decides"
                ),
            )
            .await;
            let _ = assignment_store.set_status(session_id, "failed").await;
            return;
        }
    };
    // What the program printed is DATA: recorded as log events, never read
    // as its result, never as an engine directive.
    for (level, label, tail) in [
        (SessionLogLevel::Info, "stdout", exit.stdout_tail.as_deref()),
        (SessionLogLevel::Warn, "stderr", exit.stderr_tail.as_deref()),
    ] {
        if let Some(tail) = tail.filter(|tail| !tail.is_empty()) {
            append_log(state, session_id, level, format!("{label}:\n{tail}")).await;
        }
    }
    let Some(outcome) = outcome_from_remote(exit.outcome) else {
        // Only a `CancelOperation` stops a run, and only a fenced-out job
        // sends one: the stop is the outcome.
        finish_placed_session(state, session_id, SessionStatus::Cancelled, &[]).await;
        let _ = assignment_store.set_status(session_id, "cancelled").await;
        return;
    };
    if let Err(err) = record_report(state.db.as_ref(), &target, outcome.clone()).await {
        tracing::error!(session_id, error = %err, "could not record the hosted execution's report");
    }
    let succeeded = matches!(outcome, ExecutionOutcome::Exited { .. });
    let mut labels = Vec::new();
    if let ExecutionOutcome::Exited {
        result: Some(result),
    } = &outcome
    {
        labels.push((crate::output_schema::RESULT_LABEL, result.to_string()));
    }
    if let Some(reason) = failure_reason(&outcome) {
        labels.push((
            crate::output_schema::FAILURE_REASON_LABEL,
            reason.to_string(),
        ));
    }
    finish_placed_session(
        state,
        session_id,
        if succeeded {
            SessionStatus::Completed
        } else {
            SessionStatus::Failed
        },
        &labels,
    )
    .await;
    let _ = assignment_store
        .set_status(session_id, if succeeded { "succeeded" } else { "failed" })
        .await;
}

/// Reconcile the task a finished placed session belongs to.
///
/// The task is final only once ALL of its sessions are, by the rule the local
/// executor applies ([`crate::executor::final_task_status_from_session_records`]):
/// a sub-session, graph node or branch finishing while the task's own session
/// runs leaves the task running, and a task-less session has nothing to
/// reconcile. A task already terminal (a user cancelled it) keeps its status.
async fn reconcile_task(
    state: &AppState,
    tenant: &TenantContext,
    session_id: &str,
) -> anyhow::Result<()> {
    let pool = state.background_db.pool();
    let Some(session) = ah_local_db::SessionStore::new(pool, tenant).get(session_id).await? else {
        return Ok(());
    };
    let Some(task_id) = session.task_id else {
        return Ok(());
    };
    let task_id = TaskId(task_id);
    let task_store = TaskStore::new(pool, tenant);
    let Some(task) = task_store.get(&task_id).await? else {
        return Ok(());
    };
    if matches!(task.status.as_str(), "completed" | "failed" | "cancelled") {
        return Ok(());
    }
    let sessions = task_store.get_sessions(&task_id).await?;
    let Some(final_status) = crate::executor::final_task_status_from_session_records(&sessions)
    else {
        return Ok(());
    };
    task_store
        .update(
            &task_id,
            &UpdateTaskParams {
                status: Some(final_status.to_string()),
                workspace_path: None,
            },
        )
        .await?;
    tracing::info!(task_id = %task_id.0, status = final_status, "reconciled hosted task outcome");
    Ok(())
}

/// Resume durable hosted executions after an HTTP replica restart.
///
/// Every incomplete assignment is resumed, whether or not its session belongs
/// to a task: the assignment holds the typed request and its command id, so
/// recovery is safe on every replica (enqueue is idempotent and terminal
/// updates converge). A session whose task was cancelled, or which itself
/// already ended, is not dispatched again.
pub async fn recover_jobs(state: AppState) {
    let assignments = match HostedExecutorAssignmentStore::new(state.background_db.pool())
        .list_incomplete()
        .await
    {
        Ok(assignments) => assignments,
        Err(err) => {
            tracing::error!(error = %err, "failed to load hosted recovery assignments");
            return;
        }
    };
    for assignment in assignments {
        let tenant = match TenantId::new(&assignment.org_id) {
            Ok(org_id) => TenantContext::new(org_id),
            Err(err) => {
                tracing::error!(
                    session_id = %assignment.session_id,
                    org_id = %assignment.org_id,
                    error = %err,
                    "hosted assignment has invalid tenant identity"
                );
                continue;
            }
        };
        let pool = state.background_db.pool();
        let session = match ah_local_db::SessionStore::new(pool, &tenant)
            .get(&assignment.session_id)
            .await
        {
            Ok(Some(session)) => session,
            Ok(None) => {
                tracing::warn!(session_id = %assignment.session_id, "hosted recovery session no longer exists");
                continue;
            }
            Err(err) => {
                tracing::error!(session_id = %assignment.session_id, error = %err, "failed to load hosted recovery session");
                continue;
            }
        };
        let task_cancelled = match session.task_id.as_ref() {
            Some(task_id) => matches!(
                TaskStore::new(pool, &tenant).get(&TaskId(task_id.clone())).await,
                Ok(Some(task)) if task.status == "cancelled"
            ),
            None => false,
        };
        let request: PullRpcRequest = match serde_json::from_str(&assignment.request_payload) {
            Ok(request) => request,
            Err(err) => {
                tracing::error!(session_id = %assignment.session_id, error = %err, "hosted recovery request is invalid");
                let _ = HostedExecutorAssignmentStore::new(pool)
                    .set_status(&assignment.session_id, "failed")
                    .await;
                continue;
            }
        };
        // A session whose agent run ended with its task-state merge pending:
        // the merge is resumed, never dropped.
        if assignment.status == MERGING_ASSIGNMENT_STATUS {
            spawn_jobs(
                &state,
                &tenant,
                vec![HostedByoExecutionJob {
                    session_id: assignment.session_id,
                    request,
                    merge_only: true,
                }],
            );
            continue;
        }
        if task_cancelled
            || matches!(
                session.status.as_str(),
                "cancelled" | "stopped" | "interrupted"
            )
        {
            let _ = CommandStore::new(pool).cancel(&assignment.command_id).await;
            // A cancelled session's agent may have written task state on
            // another executor: that is merged back before its placement
            // ends.
            let synced = crate::hosted_task_state_sync::SyncedSession::resolve(
                &state,
                &tenant,
                &assignment.session_id,
                crate::hosted_task_state_sync::execute_agent_cwd(&request),
            )
            .await
            .map(|synced| synced.is_some())
            .unwrap_or(true);
            if synced {
                let _ = HostedExecutorAssignmentStore::new(pool)
                    .set_status(&assignment.session_id, MERGING_ASSIGNMENT_STATUS)
                    .await;
                spawn_jobs(
                    &state,
                    &tenant,
                    vec![HostedByoExecutionJob {
                        session_id: assignment.session_id,
                        request,
                        merge_only: true,
                    }],
                );
            } else {
                let _ = HostedExecutorAssignmentStore::new(pool)
                    .set_status(&assignment.session_id, "cancelled")
                    .await;
            }
            continue;
        }
        spawn_jobs(
            &state,
            &tenant,
            vec![HostedByoExecutionJob {
                session_id: assignment.session_id,
                request,
                merge_only: false,
            }],
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::PlatformConfig;
    use ah_rest_api_contract::{MmapExecPolicy, SandboxConfig, SandboxMode};

    /// Each sandbox key a placed launch drops, alone in a sandbox, and the key
    /// its refusal names.
    fn restrictions_a_placed_launch_drops() -> Vec<(SandboxConfig, &'static str)> {
        let one = |set: fn(&mut SandboxConfig)| {
            let mut sandbox = SandboxConfig::default();
            set(&mut sandbox);
            sandbox
        };
        vec![
            (
                one(|s| s.blacklist_paths = vec!["/srv/hidden".to_string()]),
                "sandbox.blacklist-paths",
            ),
            (
                one(|s| s.ro_paths = vec!["/srv/reference".to_string()]),
                "sandbox.ro-paths",
            ),
            (
                one(|s| s.read_only_workspace = Some(true)),
                "sandbox.read-only-workspace",
            ),
            (
                one(|s| s.mode = Some(SandboxMode::Static)),
                "sandbox.mode \"static\"",
            ),
            (
                one(|s| s.overlay_paths = vec!["/srv/scratch".to_string()]),
                "sandbox.overlay-paths",
            ),
            (
                one(|s| s.mmap_exec_policy = Some(MmapExecPolicy::Deny)),
                "sandbox.mmap-exec-policy",
            ),
            (
                one(|s| s.mmap_exec_allowlist = vec!["/usr/lib".to_string()]),
                "sandbox.mmap-exec-allowlist",
            ),
            (
                one(|s| s.profile = Some("local".to_string())),
                "sandbox.profile",
            ),
            (
                one(|s| {
                    s.sudo = Some(ah_config_types::sudo::SudoConfig {
                        allow_dynamic: Some(true),
                        ..Default::default()
                    });
                }),
                "sandbox.sudo",
            ),
        ]
    }

    /// Sandboxes that ask for none of the restrictions a placed launch drops.
    fn sandboxes_a_placed_launch_keeps() -> Vec<(&'static str, SandboxConfig)> {
        let capacity = crate::sandbox_defaults::SandboxHostCapacity {
            available_cpus: Some(8),
            physical_memory_bytes: Some(16 * 1024 * 1024 * 1024),
        };
        vec![
            ("none asked", SandboxConfig::default()),
            (
                "the server's defaults",
                crate::sandbox_defaults::resolve_sandbox_defaults_for_host(
                    SandboxConfig::default(),
                    capacity,
                ),
            ),
            (
                "writable paths",
                SandboxConfig {
                    rw_paths: vec!["/srv/out".to_string()],
                    ..SandboxConfig::default()
                },
            ),
            (
                "the disabled profile",
                SandboxConfig {
                    profile: Some("disabled".to_string()),
                    ..SandboxConfig::default()
                },
            ),
            (
                "the dynamic posture",
                SandboxConfig {
                    mode: Some(SandboxMode::Dynamic),
                    ..SandboxConfig::default()
                },
            ),
            (
                "executable mappings allowed",
                SandboxConfig {
                    mmap_exec_policy: Some(MmapExecPolicy::Allow),
                    ..SandboxConfig::default()
                },
            ),
            (
                "read-only workspace off",
                SandboxConfig {
                    read_only_workspace: Some(false),
                    ..SandboxConfig::default()
                },
            ),
        ]
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_placed_session_is_refused_each_dropped_restriction_by_key() {
        for (sandbox, key) in restrictions_a_placed_launch_drops() {
            let refused =
                refuse_restrictions_a_placed_launch_drops(Some(&sandbox), PLACED_REQUEST_INSTEAD)
                    .expect_err(key);
            assert!(
                refused.starts_with(key)
                    && refused.contains("placed on an enrolled executor")
                    && refused.contains("remove it from the sandbox"),
                "{refused}"
            );
        }
        assert!(refuse_restrictions_a_placed_launch_drops(None, PLACED_REQUEST_INSTEAD).is_ok());
        for (label, sandbox) in sandboxes_a_placed_launch_keeps() {
            assert_eq!(placed_launch_drops(&sandbox), None, "{label}");
            assert!(
                refuse_restrictions_a_placed_launch_drops(Some(&sandbox), PLACED_REQUEST_INSTEAD)
                    .is_ok(),
                "{label}"
            );
        }
    }

    /// A placed session accepts the server's own defaults.
    #[test]
    #[serial_test::parallel(env)]
    fn a_placed_session_accepts_the_servers_own_defaults() {
        let no_network = SandboxConfig {
            allow_network: Some(false),
            ..SandboxConfig::default()
        };
        assert!(
            refuse_restrictions_a_placed_launch_drops(Some(&no_network), PLACED_REQUEST_INSTEAD)
                .is_ok()
        );
    }

    async fn mock_state() -> AppState {
        crate::mock_dependencies::MockServerDependencies::new(ServerConfig::default())
            .await
            .expect("mock dependencies")
            .into_state()
    }

    fn session_with(sandbox: Option<SandboxConfig>) -> InternalSession {
        let mut internal = crate::handlers::session_continuation::tests_support_internal_session();
        internal.session.sandbox = sandbox;
        internal
    }

    /// The last net: whatever route placed it, `place_session` refuses a
    /// session whose sandbox asks for a restriction its launch drops, before
    /// anything is written.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn place_session_refuses_a_restriction_the_placed_launch_drops() {
        let state = mock_state().await;
        let tenant = TenantContext::default();
        for (sandbox, key) in restrictions_a_placed_launch_drops() {
            let internal = session_with(Some(sandbox));
            let record = crate::models::DatabaseSessionStore::record_for_insert(&internal, None)
                .expect("a record");
            let session_id = internal.session.id.clone();
            let refused = place_session(
                &state,
                &tenant,
                PlacedSession {
                    internal,
                    record,
                    launch_params: None,
                    task_id: None,
                    team: None,
                    executor_id: "byo-executor-a".to_string(),
                    request: PullRpcRequest::GetSessionDiff {
                        session_id: session_id.clone(),
                    },
                    extensions_request: None,
                    workspace_uid: None,
                },
            )
            .await
            .err()
            .expect(key);
            assert!(
                matches!(&refused, ServerError::BadRequest(text) if text.starts_with(key)),
                "{refused}"
            );
            assert!(
                state.session_store.get_session(&session_id).await.expect("read").is_none(),
                "{key}: nothing is written"
            );
        }
    }

    /// A session placed on an executor runs its agent without the proxy that
    /// masks: it is refused while the organization's settings have secret
    /// shielding on, before anything is written. A placed request that starts no
    /// agent is not.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn place_session_refuses_an_agent_while_secret_shielding_is_on() {
        const REFUSAL: &str = "nothing was started";
        let state = mock_state().await;
        let tenant = TenantContext::default();
        let shield = ah_local_db::NewConfigFragment {
            scope: ah_local_db::FragmentScope::Org,
            scope_key: String::new(),
            fragment_name: "shield".to_string(),
            document: serde_json::json!({ "secret-shielding": { "mode": "on" } }),
            enforced: Vec::new(),
            updated_by: None,
        };
        let place = |request: serde_json::Value| {
            let internal = session_with(None);
            let record = crate::models::DatabaseSessionStore::record_for_insert(&internal, None)
                .expect("a record");
            let request = serde_json::from_value(request).expect("a request");
            let placed = PlacedSession {
                internal,
                record,
                launch_params: None,
                task_id: None,
                team: None,
                executor_id: "byo-executor-a".to_string(),
                request,
                extensions_request: None,
                workspace_uid: None,
            };
            let (state, tenant) = (&state, &tenant);
            async move {
                let result = place_session(state, tenant, placed).await;
                result.err().map(|error| error.to_string()).unwrap_or_default()
            }
        };
        let agent = PullRpcRequest::ExecuteAgent {
            session_id: Some("placed".to_string()),
            agent: "claude".to_string(),
            prompt: Some("hi".to_string()),
            cwd: None,
            model: None,
            acp_agent_cmd: None,
            non_interactive: true,
            fs_snapshots: None,
            credential_files: Vec::new(),
            credential_env: Vec::new(),
            credential_reference: None,
            credential_projection: None,
            output_files: Vec::new(),
            prompt_snapshot: None,
            session_deadline_unix: None,
        };
        let agent = serde_json::to_value(agent).expect("encode");
        let diff = PullRpcRequest::GetSessionDiff {
            session_id: "placed".to_string(),
        };
        let diff = serde_json::to_value(diff).expect("encode");

        let text = place(agent.clone()).await;
        assert!(!text.contains(REFUSAL), "the control: {text}");
        ah_local_db::ConfigFragmentsStore::new(state.db.pool())
            .upsert_fragment(tenant.org_id().as_ref(), &shield)
            .await
            .expect("the organization's settings");
        let text = place(agent).await;
        assert!(text.contains(REFUSAL), "an agent: {text}");
        let text = place(diff).await;
        assert!(!text.contains(REFUSAL), "no agent: {text}");
    }

    /// An agent whose request, the session's own or the one it is placed with,
    /// has a third-party Extension is not placed, and nothing is written. One that
    /// this server doesn't have counts as such: it can't tell whose it is, and
    /// says so.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn place_session_refuses_a_third_party_extension() {
        use crate::models::StoredExtensionsRequest;
        use ah_rest_api_contract::ExtensionsWithEntry;

        let home = tempfile::tempdir().expect("a home");
        for name in ["own", "unsigned"] {
            let dir = home.path().join("extensions").join(name);
            std::fs::create_dir_all(&dir).expect("the Extension's folder");
            std::fs::write(
                dir.join("extension.toml"),
                format!(
                    "name = \"{name}\"\nversion = \"1.0.0\"\ndescription = \"{name}\"\n\n\
                     [[skills]]\npath = \"SKILL.md\"\n"
                ),
            )
            .expect("the manifest");
            std::fs::write(dir.join("SKILL.md"), "a skill").expect("the skill");
        }
        ah_extensions::provenance::ExtensionProvenance::known_publisher(
            ah_extensions::provenance::InstallSource::Marketplace,
            "fixtures",
            ah_extensions::load_extension(home.path().join("extensions/own"))
                .expect("a fixture Extension")
                .version_identity()
                .to_string(),
        )
        .write_to_store_dir(&home.path().join("extensions/own"))
        .expect("the record of a signed install");
        ah_extensions::provenance::ExtensionProvenance::local_unsigned()
            .write_to_store_dir(&home.path().join("extensions/unsigned"))
            .expect("the record of the install");
        let previous = std::env::var_os("AH_HOME");
        std::env::set_var("AH_HOME", home.path());

        let state = mock_state().await;
        let tenant = TenantContext::default();
        let mut outcomes = Vec::new();
        for (name, stored) in [
            ("unsigned", true),
            ("unsigned", false),
            ("own", false),
            ("not-here", false),
        ] {
            let request = ExtensionsRequest {
                with: vec![ExtensionsWithEntry::name(name)],
                ..ExtensionsRequest::default()
            };
            let mut internal = session_with(None);
            internal.extensions_request =
                StoredExtensionsRequest::from_task_request(Some(&request)).filter(|_| stored);
            let record = crate::models::DatabaseSessionStore::record_for_insert(&internal, None)
                .expect("a record");
            let id = internal.session.id.clone();
            let placed = place_session(
                &state,
                &tenant,
                PlacedSession {
                    internal,
                    record,
                    launch_params: None,
                    task_id: None,
                    team: None,
                    executor_id: "byo-executor-a".to_string(),
                    request: execute_agent_request(&id, "claude", "", "go", None, None, Vec::new()),
                    extensions_request: (!stored).then_some(request),
                    workspace_uid: None,
                },
            )
            .await;
            let written = state.session_store.get_session(&id).await.expect("read").is_some();
            outcomes.push((name, stored, placed.err(), written));
        }
        match previous {
            Some(home) => std::env::set_var("AH_HOME", home),
            None => std::env::remove_var("AH_HOME"),
        }

        for (name, stored, error, written) in outcomes {
            let case = format!("{name}, stored with the session: {stored}: {error:?}");
            let said = match name {
                "not-here" => {
                    "{\"not-here\"} are not installed on this server, so it can't tell whose they \
                     are, and they count as third-party. Install them on this server too, or start \
                     a new task without them"
                }
                _ => "[\"unsigned\"] are third-party",
            };
            let refused = matches!(&error, Some(ServerError::UnprocessableEntity(text))
                if text.contains(said));
            assert_eq!(refused, name != "own", "{case}");
            assert!(!(refused && written), "{case}: nothing is written");
        }
    }

    /// The server assembles the prompt of a session it places, and runs the
    /// prompt programs for it. One of a third-party Extension that the
    /// organization enables doesn't run; one of another Extension does.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn placing_a_session_runs_no_prompt_program_of_a_third_party_extension() {
        let home = tempfile::tempdir().expect("a home");
        let ran = |name: &str| home.path().join(format!("{name}-ran"));
        for name in ["own", "unsigned"] {
            let dir = home.path().join("extensions").join(name);
            std::fs::create_dir_all(&dir).expect("the Extension's folder");
            std::fs::write(
                dir.join("extension.toml"),
                format!(
                    "name = \"{name}\"\nversion = \"1.0.0\"\ndescription = \"{name}\"\n\n\
                     [[prompt_fragments]]\nid = \"p\"\ntarget = \"base\"\n\
                     program = \"program.sh\"\n"
                ),
            )
            .expect("the manifest");
            std::fs::write(
                dir.join("program.sh"),
                format!("#!/bin/sh\n: > '{}'\necho text\n", ran(name).display()),
            )
            .expect("the program");
        }
        ah_extensions::provenance::ExtensionProvenance::known_publisher(
            ah_extensions::provenance::InstallSource::Marketplace,
            "fixtures",
            ah_extensions::load_extension(home.path().join("extensions/own"))
                .expect("a fixture Extension")
                .version_identity()
                .to_string(),
        )
        .write_to_store_dir(&home.path().join("extensions/own"))
        .expect("the record of a signed install");
        ah_extensions::provenance::ExtensionProvenance::local_unsigned()
            .write_to_store_dir(&home.path().join("extensions/unsigned"))
            .expect("the record of the install");
        let previous = std::env::var_os("AH_HOME");
        std::env::set_var("AH_HOME", home.path());

        let mut outcomes = Vec::new();
        for name in ["own", "unsigned"] {
            let state = mock_state().await;
            ah_local_db::ConfigFragmentsStore::for_database(state.db.as_ref())
                .upsert_fragment(
                    ah_local_db::DEFAULT_TENANT_ID,
                    &ah_local_db::NewConfigFragment {
                        scope: ah_local_db::FragmentScope::Org,
                        scope_key: String::new(),
                        fragment_name: "extensions".to_string(),
                        document: serde_json::json!({ "extensions": { "default": [name] } }),
                        enforced: Vec::new(),
                        updated_by: None,
                    },
                )
                .await
                .expect("the organization's configuration");
            let mut internal = session_with(None);
            internal
                .session
                .task
                .labels
                .insert("role".to_string(), "implementation".to_string());
            let record = crate::models::DatabaseSessionStore::record_for_insert(&internal, None)
                .expect("a record");
            let id = internal.session.id.clone();
            let placed = place_session(
                &state,
                &TenantContext::default(),
                PlacedSession {
                    internal,
                    record,
                    launch_params: None,
                    task_id: None,
                    team: None,
                    executor_id: "byo-executor-a".to_string(),
                    request: execute_agent_request(&id, "claude", "", "go", None, None, Vec::new()),
                    extensions_request: None,
                    workspace_uid: None,
                },
            )
            .await;
            outcomes.push((name, placed.err(), ran(name).exists()));
        }
        match previous {
            Some(home) => std::env::set_var("AH_HOME", home),
            None => std::env::remove_var("AH_HOME"),
        }

        for (name, error, ran) in outcomes {
            assert_eq!(
                ran,
                name == "own",
                "whether the program of {name} ran: {error:?}"
            );
            let refused = matches!(&error, Some(ServerError::UnprocessableEntity(text))
                if text.contains("[\"unsigned\"] are third-party"));
            assert_eq!(refused, name == "unsigned", "{name}: {error:?}");
        }
    }

    /// Every dispatch, a recovered one and a resume included, refuses a
    /// session whose recorded sandbox asks for a restriction the launch
    /// drops; a session asking for none is not refused for it.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_dispatch_refuses_a_recorded_restriction_the_placed_launch_drops() {
        let state = mock_state().await;
        let tenant = TenantContext::default();
        let mut cases: Vec<(Option<SandboxConfig>, Option<&str>)> =
            restrictions_a_placed_launch_drops()
                .into_iter()
                .map(|(sandbox, key)| (Some(sandbox), Some(key)))
                .collect();
        cases.push((None, None));
        for (index, (sandbox, key)) in cases.into_iter().enumerate() {
            let mut internal = session_with(sandbox);
            internal.session.id = format!("dispatch-net-{index}");
            let session_id = internal.session.id.clone();
            state
                .background_session_store
                .insert_session(internal, None, None)
                .await
                .expect("the session row");
            let job = HostedByoExecutionJob {
                session_id: session_id.clone(),
                request: PullRpcRequest::GetSessionDiff { session_id },
                merge_only: false,
            };
            let outcome = dispatch_request(&state, &tenant, &job).await;
            match key {
                Some(key) => {
                    let refused = outcome.expect_err(key).to_string();
                    assert!(refused.contains(key), "{refused}");
                }
                None => {
                    outcome.expect("a session asking for no restriction is dispatched");
                }
            }
        }
    }

    /// Place session `session` on an executor, its placement `assigned`.
    async fn assign(state: &AppState, session: &str) {
        HostedExecutorAssignmentStore::new(state.background_db.pool())
            .assign(ah_local_db::NewHostedExecutorAssignment {
                session_id: session,
                org_id: ah_local_db::DEFAULT_TENANT_ID,
                team_id: None,
                executor_id: "byo-executor-a",
                executor_session_id: session,
                command_id: &format!("command-of-{session}"),
                request_payload: "{}",
            })
            .await
            .expect("place the session");
    }

    /// A server with the sessions of
    /// [`crate::admission::left_out_tests::server_with_sessions`], a
    /// continuation `continued` of the one that leaves a repository out, and a
    /// task's session `beside` recorded under that one, all placed and none
    /// dispatched.
    async fn server_with_placed_sessions() -> AppState {
        use crate::admission::left_out_tests::{record_row, record_session, server_with_sessions};
        let state = server_with_sessions().await;
        record_row(&state, "continued").await;
        record_session(&state, "beside", None).await;
        for sql in [
            "UPDATE sessions SET continues_from = 'narrowed' WHERE id = 'continued'",
            "UPDATE sessions SET forked_from_session_id = 'narrowed' WHERE id = 'beside'",
        ] {
            sqlx::query(sql).execute(state.db.pool()).await.expect("the session's lineage");
        }
        for session in ["narrowed", "continued", "beside", "whole", "ordinary"] {
            assign(&state, session).await;
        }
        state
    }

    /// A placed session that leaves a repository out is not dispatched, and
    /// neither is a continuation of one: the session and its placement fail,
    /// and the session's record says why. Control: a session over the full
    /// selection, an ordinary one, and a task's own session recorded under
    /// the first are not refused.
    ///
    /// Falsifying mutation: removing the check from `execute_job`.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_placed_session_that_leaves_repositories_out_is_not_dispatched() {
        let state = server_with_placed_sessions().await;
        let tenant = TenantContext::default();
        for session in ["narrowed", "continued"] {
            let job = HostedByoExecutionJob {
                session_id: session.to_string(),
                request: PullRpcRequest::GetSessionDiff {
                    session_id: session.to_string(),
                },
                merge_only: false,
            };
            // A dispatched one waits for its executor, which never answers.
            let outcome = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                Box::pin(execute_job(&state, &tenant, job)),
            )
            .await;
            assert!(
                matches!(outcome, Ok(None)),
                "{session}: dispatched although it leaves gamma out: {outcome:?}"
            );
            let placement = HostedExecutorAssignmentStore::new(state.background_db.pool())
                .get(session)
                .await
                .expect("read the placement")
                .expect("the placement");
            assert_eq!(placement.status, "failed", "{session}");
            let status = state
                .background_session_store
                .get_session(session)
                .await
                .expect("read the session")
                .expect("the session")
                .session
                .status;
            assert_eq!(status, SessionStatus::Failed, "{session}");
            let events = state
                .background_session_store
                .get_session_events(session)
                .await
                .expect("the session's record");
            assert!(
                events.iter().any(|event| matches!(
                    event,
                    SessionEvent::Log(entry)
                        if String::from_utf8_lossy(&entry.message)
                            .contains("would leave out gamma")
                )),
                "{session}: its record does not say why: {events:?}"
            );
        }
        for session in ["beside", "whole", "ordinary"] {
            refuse_unstarted_leaving_repositories_out(&state, &tenant, session)
                .await
                .unwrap_or_else(|refused| panic!("control: {session}: {refused:#}"));
        }
    }

    /// A placed session whose agent is running already is not refused when
    /// its dispatch is recovered after a restart. Vacuity guard: the same
    /// session is refused while its placement is `assigned`.
    ///
    /// Falsifying mutation: refusing whatever the placement's status.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_running_placement_that_leaves_repositories_out_goes_on() {
        let state = server_with_placed_sessions().await;
        let tenant = TenantContext::default();
        for session in ["narrowed", "continued"] {
            refuse_unstarted_leaving_repositories_out(&state, &tenant, session)
                .await
                .expect_err("an assigned placement is refused");
            HostedExecutorAssignmentStore::new(state.background_db.pool())
                .set_status(session, "running")
                .await
                .expect("the agent runs");
            if let Err(refused) =
                refuse_unstarted_leaving_repositories_out(&state, &tenant, session).await
            {
                panic!("{session}: a running session was refused: {refused:#}");
            }
        }
    }

    /// The organization context of the background worker's database login:
    /// it can sign for no organization.
    #[derive(Debug)]
    struct SignsNoOrganization;

    #[async_trait::async_trait]
    impl ah_local_db::TenantTransactionContext for SignsNoOrganization {
        async fn establish(
            &self,
            _tx: &mut sqlx::Transaction<'_, sqlx::Any>,
            org_id: &str,
        ) -> Result<(), sqlx::Error> {
            Err(sqlx::Error::Protocol(format!(
                "the worker login signs nothing for {org_id}"
            )))
        }
    }

    /// On a server whose background work has a database login of its own, one
    /// that signs for no organization, a placed session is dispatched, and
    /// one that leaves a repository out is refused by that repository's name.
    /// Vacuity guard: the background login does refuse a tenant transaction.
    ///
    /// Falsifying mutation: reading the contract with `background_db`.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_dispatch_is_judged_with_the_login_that_signs_for_the_organization() {
        let mut state = server_with_placed_sessions().await;
        state.background_db = std::sync::Arc::new(
            state
                .db
                .as_ref()
                .clone()
                .with_tenant_transaction_context(std::sync::Arc::new(SignsNoOrganization)),
        );
        let tenant = TenantContext::default();
        state
            .background_db
            .begin_tenant_tx(tenant.org_id().as_str())
            .await
            .map(|_| ())
            .expect_err("the background login signs for no organization");
        for (session, expected) in [("ordinary", "running"), ("narrowed", "failed")] {
            let job = HostedByoExecutionJob {
                session_id: session.to_string(),
                request: PullRpcRequest::GetSessionDiff {
                    session_id: session.to_string(),
                },
                merge_only: false,
            };
            let placements = HostedExecutorAssignmentStore::new(state.background_db.pool());
            let judged = async {
                loop {
                    let placement = placements
                        .get(session)
                        .await
                        .expect("read the placement")
                        .expect("the placement");
                    if placement.status != "assigned" {
                        return placement.status;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
            };
            // A dispatched session's job goes on waiting for its executor, so
            // the placement is watched beside it.
            let execution = async {
                Box::pin(execute_job(&state, &tenant, job)).await;
                std::future::pending::<()>().await;
            };
            let status = tokio::time::timeout(std::time::Duration::from_secs(20), async {
                tokio::select! {
                    status = judged => status,
                    () = execution => unreachable!("it never ends"),
                }
            })
            .await
            .unwrap_or_else(|_| panic!("{session}: the dispatch was never judged"));
            let record: Vec<String> = state
                .background_session_store
                .get_session_events(session)
                .await
                .expect("the session's record")
                .into_iter()
                .filter_map(|event| match event {
                    SessionEvent::Log(log) => {
                        Some(String::from_utf8_lossy(&log.message).to_string())
                    }
                    _ => None,
                })
                .collect();
            assert_eq!(
                status, expected,
                "{session}: judged with the wrong login: {record:?}"
            );
            assert_eq!(
                record.iter().any(|line| line.contains("would leave out gamma")),
                expected == "failed",
                "{session}: {record:?}"
            );
        }
    }

    fn config(mode: DeploymentMode, enabled: bool, fixtures: bool, byo: bool) -> ServerConfig {
        ServerConfig {
            deployment_mode: mode,
            platform: PlatformConfig {
                enabled,
                local_identity_fixtures_enabled: fixtures,
                byo_executor_enabled: byo,
                ..PlatformConfig::default()
            },
            ..ServerConfig::default()
        }
    }

    /// A deployment that serves several people and runs their sessions on its
    /// own executor starts none of them until its administrator sets the key;
    /// the refusal names the key and says what it means. A deployment whose
    /// own executor runs nothing is not concerned.
    #[test]
    #[serial_test::parallel(env)]
    fn a_server_for_several_people_runs_no_task_without_its_administrators_setting() {
        for (enabled, fixtures) in [(false, false), (true, true)] {
            let mut several = config(DeploymentMode::MultiTenant, enabled, fixtures, false);
            let refusal = other_peoples_tasks_refusal(&several)
                .expect("a server for several people refuses without the setting");
            assert!(
                refusal.contains(RUN_TASKS_OF_OTHER_PEOPLE_KEY)
                    && refusal.contains("shares the account"),
                "{refusal}"
            );
            several.run_tasks_of_other_people = true;
            assert_eq!(
                other_peoples_tasks_refusal(&several),
                None,
                "the administrator allowed it"
            );
        }
        for byo in [false, true] {
            let hosted = config(DeploymentMode::MultiTenant, true, false, byo);
            assert_eq!(other_peoples_tasks_refusal(&hosted), None);
        }
    }

    /// A server for several people as it loads its administrator's file
    /// (`ServerConfig::load_toml_file`) holding `document`.
    fn several_people_from_file(dir: &std::path::Path, document: &str) -> ServerConfig {
        let path = dir.join("server.toml");
        std::fs::write(&path, document).expect("write the administrator's file");
        let mut loaded = ServerConfig::default()
            .load_toml_file(path.to_str().expect("a UTF-8 path"))
            .expect("load the administrator's file");
        loaded.deployment_mode = DeploymentMode::MultiTenant;
        loaded
    }

    const ALLOWING: &str = "[execution]\nrun_tasks_of_other_people = true\n";
    const SILENT: &str = "[execution]\nsandbox_enabled = true\n";

    /// A variable never sets the administrator's setting: with every name it
    /// might have set to `true`, the server's own file alone decides.
    #[test]
    #[serial_test::serial(env)]
    fn a_variable_never_sets_the_administrators_setting() {
        let _env = crate::test_env::EnvSnapshot::take();
        for name in [
            "AH_RUN_TASKS_OF_OTHER_PEOPLE",
            "AH_EXECUTION_RUN_TASKS_OF_OTHER_PEOPLE",
            "RUN_TASKS_OF_OTHER_PEOPLE",
        ] {
            std::env::set_var(name, "true");
        }
        let dir = tempfile::tempdir().expect("a directory");
        let loaded = several_people_from_file(dir.path(), SILENT);
        assert!(
            other_peoples_tasks_refusal(&loaded).is_some(),
            "a variable never sets the administrator's setting"
        );
        let allowed = several_people_from_file(dir.path(), ALLOWING);
        assert_eq!(
            other_peoples_tasks_refusal(&allowed),
            None,
            "the administrator's file does"
        );
    }

    /// A user's file never sets the administrator's setting: the user
    /// configuration layer the server reads for its own user allows it, and
    /// the server still refuses.
    #[test]
    #[serial_test::parallel(env)]
    fn a_users_file_never_sets_the_administrators_setting() {
        let dir = tempfile::tempdir().expect("a directory");
        let users_file = dir.path().join("user.toml");
        std::fs::write(&users_file, ALLOWING).expect("write the user's file");
        let mut loaded = several_people_from_file(dir.path(), SILENT);
        loaded.user_config_path = Some(users_file);
        assert!(
            other_peoples_tasks_refusal(&loaded).is_some(),
            "a user's file never sets the administrator's setting"
        );
    }

    /// A single-user server whose `[auth.api_keys]` gives keys to people by
    /// name serves several people: without the setting it starts no task.
    #[test]
    #[serial_test::parallel(env)]
    fn a_single_user_server_with_keys_for_people_by_name_serves_several_people() {
        let mut keyed = config(DeploymentMode::SingleUser, false, false, false);
        keyed.api_keys = Some(std::collections::HashMap::from([(
            "key-of-a-colleague".to_string(),
            "colleague".to_string(),
        )]));
        assert!(
            other_peoples_tasks_refusal(&keyed).is_some(),
            "keys for people by name make a server for several people"
        );
    }

    /// A server with one person notices nothing: a single-user deployment's
    /// executor, its owner's own key included, starts every task with the
    /// setting unset.
    #[test]
    #[serial_test::parallel(env)]
    fn a_server_with_one_person_notices_nothing() {
        let mut one = config(DeploymentMode::SingleUser, false, false, false);
        one.api_key = Some("the owner's key".to_string());
        one.api_keys = Some(std::collections::HashMap::new());
        assert!(
            !one.run_tasks_of_other_people,
            "the setting is off by default"
        );
        assert_eq!(
            other_peoples_tasks_refusal(&one),
            None,
            "a server with one person notices nothing"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn only_non_hosted_deployments_run_sessions_locally() {
        use DeploymentMode::{MultiTenant, SingleUser};
        use SessionExecution::{Local, OrgExecutor, Unavailable};
        for (mode, enabled, fixtures, byo, expected) in [
            (SingleUser, false, false, false, Local),
            (MultiTenant, false, false, false, Local),
            (MultiTenant, true, true, false, Local),
            (MultiTenant, true, false, false, Unavailable),
            (MultiTenant, true, false, true, OrgExecutor),
            (MultiTenant, true, true, true, OrgExecutor),
        ] {
            let config = config(mode, enabled, fixtures, byo);
            assert_eq!(
                session_execution(&config),
                expected,
                "mode={mode:?} platform={enabled} fixtures={fixtures} byo={byo}"
            );
            assert_eq!(local_execution_allowed(&config), expected == Local);
            assert_eq!(
                refuse_unavailable_execution(&config).is_err(),
                expected == Unavailable
            );
        }
    }

    /// Self-Hosted-Fleet M4: only a single-user deployment with BYO executors
    /// places native work that names an executor or declares `requires`;
    /// everything else keeps its previous execution.
    #[test]
    #[serial_test::parallel(env)]
    fn single_user_placement_needs_byo_native_and_a_placement_request() {
        use DeploymentMode::{MultiTenant, SingleUser};
        let requires: Vec<RequiredFeature> =
            serde_json::from_value(serde_json::json!([{"feature": "os.linux"}])).unwrap();
        let single_user_byo = config(SingleUser, false, false, true);
        for (native, names_executor, requires, expected) in [
            (true, true, &[][..], true),
            (true, false, &requires[..], true),
            (true, true, &requires[..], true),
            (true, false, &[][..], false),
            (false, true, &requires[..], false),
        ] {
            assert_eq!(
                single_user_places_on_enrolled_executor(
                    &single_user_byo,
                    native,
                    names_executor,
                    requires
                ),
                expected,
                "native={native} names_executor={names_executor} requires={}",
                requires.len()
            );
        }
        for config in [
            config(SingleUser, false, false, false),
            config(MultiTenant, true, false, true),
            config(MultiTenant, false, false, true),
        ] {
            assert!(
                !single_user_places_on_enrolled_executor(&config, true, true, &requires),
                "{:?} byo={}",
                config.deployment_mode,
                config.platform.byo_executor_enabled
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn executor_api_base_url_is_the_front_door_origin() {
        let mut config = ServerConfig::default();
        assert_eq!(
            executor_api_base_url(&config),
            format!(
                "{}/api/v1",
                ah_platform_api::front_door::DEFAULT_CANONICAL_ORIGIN.trim_end_matches('/')
            )
        );
        config.platform.canonical_origin = Some("https://cell.example.test/".to_string());
        assert_eq!(
            executor_api_base_url(&config),
            "https://cell.example.test/api/v1"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn refusals_name_requirements_never_executors() {
        let ServerError::NoMatchingExecutor { unmet } = (PlacementRefusal::NoConnectedExecutor {
            requested: Some("exec-secret".to_string()),
        })
        .into_no_matching_executor() else {
            panic!("a fleet with nothing connected is a no_matching_executor refusal");
        };
        assert_eq!(unmet.len(), 1);
        assert_eq!(unmet[0].name.as_str(), "executor.connected");
        assert!(!unmet[0].reason.contains("exec-secret"));
        assert!(matches!(
            PlacementRefusal::NoConnectedExecutor { requested: None }.into_unavailable(),
            ServerError::ServiceUnavailable(_)
        ));
    }

    /// GW4 asset placement: a script's execution requires an executor whose
    /// `operations.program` capability lists the script's pinned interpreter;
    /// an executor that lists another one — or none, as one that predates the
    /// attribute — is never chosen for it.
    #[test]
    #[serial_test::parallel(env)]
    fn a_script_is_placed_only_where_its_interpreter_is() {
        use ah_domain_types::executor_features::{
            FeatureDescriptor, FeatureHealth, FeatureName, FeatureScope,
        };
        let capability = |interpreters: Option<serde_json::Value>| FeatureDescriptor {
            name: FeatureName::new(OPERATION_PROGRAM_FEATURE).expect("feature"),
            version: "1.0.0".to_string(),
            attributes: interpreters
                .map(|list| {
                    std::collections::BTreeMap::from([(
                        ah_executor_control_proto::INTERPRETERS_ATTRIBUTE.to_string(),
                        list,
                    )])
                })
                .unwrap_or_default(),
            scope: FeatureScope::SystemWide,
            health: FeatureHealth::Available,
        };
        let python = operation_program_requirement(None, Some("python"));
        assert!(python.matches(&capability(Some(serde_json::json!(["bash", "python"])))));
        assert!(!python.matches(&capability(Some(serde_json::json!(["node"])))));
        assert!(!python.matches(&capability(None)));
        // A registered command's requirement still names only its pin, and an
        // execution with neither matches any capable executor.
        let any = operation_program_requirement(None, None);
        assert!(any.matches(&capability(None)));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn execute_agent_request_drops_the_default_model() {
        let PullRpcRequest::ExecuteAgent {
            model,
            non_interactive,
            session_id,
            ..
        } = execute_agent_request("s-1", "codex", "default", "go", None, None, Vec::new())
        else {
            panic!("ExecuteAgent");
        };
        assert_eq!(model, None);
        assert!(non_interactive);
        assert_eq!(session_id.as_deref(), Some("s-1"));
    }
}
