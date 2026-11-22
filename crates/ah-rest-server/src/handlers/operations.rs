// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `/api/v1/tasks/{taskId}/operations` and `/api/v1/tasks/{taskId}/wait-events`
//! — the durable operation API of `specs/Graph-Workflows.md` §"Shared
//! operation API" (milestones GW1 and GW2).
//!
//! A program (`--loop=program`) and a graph (`--loop=custom`) both start work
//! through these routes, which is what makes them share ONE admission and
//! execution implementation. Every kind the server executes reuses an existing
//! boundary instead of re-implementing it:
//!
//! | Kind          | Executes as                                                                                       |
//! | ------------- | ------------------------------------------------------------------------------------------------- |
//! | `session`     | a sub-session admitted through [`create_sub_session`], as `spawnSession` and the task graph are   |
//! | `script`      | an EXECUTION session admitted the same way, whose executor runs the pinned script asset           |
//! | `workflow`    | an execution session running a workflow command registered in the server configuration            |
//! | `integration` | a registered outward HTTP action the server performs, with recorded receipts and reconciliation   |
//! | `wait`        | a durable wait (deadline, buffered event, another operation, a person's answer) holding no agent |
//!
//! Role gates, the placement envelope (`requires`), the spend ceiling and
//! parentage therefore cannot drift between kinds or from the existing paths.
//!
//! ## What an operation adds over `spawnSession`
//!
//! **A stable key.** The caller names the work (`verify/round-2`); the server
//! derives the operation id from the task, scope and key
//! ([`ah_rest_api_contract::workflow::operation_id`]). A retry with the same
//! key and the same input returns the same operation and starts nothing; the
//! same key with different input is `409 operation_key_conflict`.
//!
//! **Durable intent before effect.** The operation is recorded (exclusively —
//! a second creator, on this replica or another, loses) before any session or
//! effect exists, and every dispatch attempt is claimed durably, with a lease,
//! before it is performed. A session the dispatch creates carries server-owned
//! labels naming the operation and attempt, so a server that stopped between
//! creating it and recording it recovers by FINDING the session rather than
//! creating another; an outward effect whose answer was lost is recovered only
//! through what its registration declares, and is otherwise `blocked` as an
//! ambiguous effect for a person to `reconcile`. See [`crate::task_operations`].
//!
//! **Typed outcomes.** Placement and budget refusals do not throw the work
//! away: the operation is `blocked` (with `unmet` features) or `deferred` (with
//! the budget numbers) and can be `resume`d. Every refusal of a request is a
//! [`ContractError`] whose code a client discriminates on.
//!
//! **Output is data.** What a script prints, what an integration answers and
//! what an event carries reach the caller only as the operation's typed,
//! schema-checked `result` over this JSON API. Nothing here ever reads an
//! execution's output as an engine directive: directives are interpreted only
//! on a router's own trusted channel (`ah exec`), never on node output.
//!
//! ## Storage, and replicas
//!
//! Operations are rows of the `task_operations` table
//! ([`ah_local_db::TaskOperationStore`]) and buffered wait events rows of
//! `task_wait_events` ([`ah_local_db::TaskWaitEventStore`]), in the server's
//! database — the one source of truth every replica of a fleet reads and
//! writes (`specs/State-Persistence.md`), and out of reach of the task's
//! agents. Nothing here is serialized by an in-process lock; correctness
//! across replicas comes from the database alone:
//!
//! - creation is a uniqueness-enforced insert on (task, scope, key);
//! - every later change is a compare-and-swap on the operation's revision. A
//!   writer that loses re-reads the operation and decides again from what the
//!   winner did ([`OperationContext::advance`]);
//! - a dispatch attempt — a session to create, an HTTP request to send, a
//!   feedback request to raise — is claimed by such a swap, with a lease
//!   ([`crate::config::ServerConfig::operation_dispatch_lease`]). While the
//!   claim is live no other replica performs that attempt; once it lapses,
//!   another replica takes it over, treating the effect as possibly performed;
//! - a session is bound to at most one operation, a wait event is consumed by
//!   at most one wait and a wait consumes at most one event, each enforced by
//!   a unique index;
//! - an execution's liveness is its executor's lease on the operation's row
//!   ([`ah_local_db::TaskOperationStore::renew_execution_lease`]), so any
//!   replica can tell an interrupted run from a live one;
//! - an event goes to the earliest-registered wait that can take it, decided
//!   by the consuming statement from the waits' registrations;
//! - nothing waits for a client to read: every replica's progress driver
//!   ([`drive_unsettled_operations`]) brings every unsettled operation forward
//!   as a read would — deadlines and timeouts, event delivery, takeovers of
//!   lapsed claims, interrupted executions and ambiguous effects — through
//!   the same swaps and claims, so passes and requests never act twice;
//! - only the session an operation is bound to may run for it. A session that
//!   carries the operation's labels but lost the race to be recorded is an
//!   orphan, and is stopped: by the losing replica itself when it learns it
//!   lost, by every read of the operation on any replica settled or not
//!   ([`OperationContext::stop_orphans`]), and by the periodic sweep every
//!   replica runs ([`sweep_orphaned_sessions`]).
//!
//! ## Authority
//!
//! The routes are SDK routes (`crate::sdk_auth` allowlists them; the token's
//! task must be the path's task). Creating, cancelling, resuming and
//! reconciling operations, and delivering wait events, are role-gated to
//! `{manager, supervisor}` exactly as `putGraph` is — an operation is work
//! with a scheduler attached. Reading, listing, waiting, reading events and
//! listing wait events are open to every session of the task, as `readGraph`
//! is.
//!
//! [`create_sub_session`]: crate::handlers::sdk::create_sub_session

use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::Duration;

use ah_local_db::{
    DeliverOutcome, FeedbackRequestFilter, FeedbackRequestId, FeedbackStatus, InsertOutcome,
    LabelledSession, TaskOperationFilter, TaskOperationStore, TaskOperationSweepReader,
    TaskWaitEventStore, TenantContext, TenantId, UnsettledOperation, WaitEventMatch, WaitEventRow,
    wait_event_timestamp,
};
use ah_rest_api_contract::workflow::{
    BudgetShortfall, ContractError, ContractErrorCode, CreateOperationRequest,
    CreateOperationResponse, DeliverWaitEventRequest, DeliverWaitEventResponse,
    IntegrationOperationRequest, MAX_DESCRIPTION_CHARS, MAX_QUESTION_CHARS,
    MAX_WAIT_EVENT_PAYLOAD_BYTES, MAX_WAIT_TIMEOUT_SECONDS, OperationCaller, OperationDisposition,
    OperationEventKind, OperationEventList, OperationKind, OperationList, OperationReceiptKind,
    OperationRecord, OperationStatus, PinnedExecution, ReconcileOperationRequest,
    ScriptOperationRequest, SessionOperationRequest, UnmetRequirement, WaitEventList,
    WaitEventRecord, WaitOperationRequest, WaitUntil, WorkflowOperationRequest, canonical_json,
    is_operation_id, negotiate_operations_version, operation_id, peek_operation_header,
    validate_identifier, validate_registered_name,
};
use ah_rest_api_contract::workflow_run::{RunLineageEntry, is_workflow_run_id};
use ah_rest_api_contract::{Session, SessionEvent, SessionStatus};
use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::error::ServerError;
use crate::handlers::sdk::{
    SpawnSubSessionRequest, create_sub_session_admitted, ensure_sdk_task, observe_task_sessions_in,
    resolve_envelope_agent, task_record, task_sessions_in, validate_sub_session_role,
};
use crate::models::SessionStore;
use crate::operation_effects::{LookupOutcome, SendOutcome};
use crate::operation_registry::RegisteredIntegrationAction;
use crate::sdk_auth::SdkAuthContext;
use crate::state::AppState;
use crate::task_operations::{
    DEFAULT_WAIT_MILLIS, DispatchPoint, EXECUTION_LABEL, MAX_AUTOMATIC_ATTEMPTS,
    MAX_OPERATIONS_PER_TASK, MAX_WAIT_MILLIS, OPERATION_ATTEMPT_LABEL, OPERATION_KEY_LABEL,
    OPERATION_LABEL, ObservedExecution, STORE_VERSION, StoredOperation, apply_interruption,
    apply_reconcile, apply_stopped_execution, cancel_allowed, claim_is_live, contract_violations,
    deadline_reached, execution_interruption, find_recovered_session, if_match_satisfied,
    is_execution_kind, is_orphan, is_swept_orphan, new_claim, normalize_request, parse_instant,
    reconcile_allowed, register_wait, resume_allowed, settle_from_report, settle_from_session,
    settle_operation_wait, settle_validated, time_out_wait, wait_expiry,
};

/// Whether this server's OWN executor runs EXECUTION sessions (scripts and
/// registered workflow commands): it has a local executor that claims queued
/// sessions, and its deployment lets that executor run tenant sessions
/// ([`crate::hosted_placement::local_execution_allowed`]). A hosted
/// deployment runs every session on one of the organization's own executors,
/// never on the server (`specs/Hosted-Tenant-Isolation.md`, "Hosted session
/// placement"); see [`executes_operation_programs`].
fn executes_locally(state: &AppState) -> bool {
    state.task_controller.is_some()
        && crate::hosted_placement::local_execution_allowed(&state.config)
}

/// Whether `task_id`'s execution sessions can run anywhere: on this server's
/// own executor, or — on a hosted deployment that places sessions on the
/// organization's executors — while placement can reach an executor of the
/// task's fleet (its team, its owner's admitted executors, its `requires`)
/// that advertises `operations.program` (`specs/Graph-Workflows.md`,
/// "Operation executions on an organization's executor"). An executor that
/// does not advertise it is never handed an execution, so a fleet of such
/// executors offers neither kind.
async fn executes_operation_programs(
    state: &AppState,
    tenant_ctx: &TenantContext,
    task_id: &str,
) -> Result<bool, ServerError> {
    if executes_locally(state) {
        return Ok(true);
    }
    if crate::hosted_placement::session_execution(&state.config)
        != crate::hosted_placement::SessionExecution::OrgExecutor
    {
        return Ok(false);
    }
    let fleet = crate::handlers::sdk::hosted_task_fleet(state, tenant_ctx, task_id).await?;
    let required = crate::placement::effective_requirements(
        &fleet.task_requires,
        &[crate::hosted_placement::operation_program_requirement(
            None, None,
        )],
    );
    Ok(
        crate::hosted_placement::choose_executor(state, tenant_ctx, &fleet.query(&required))
            .await?
            .is_ok(),
    )
}

/// Whether this server performs `integration` operations: only a server
/// whose tenants share one operator, because the actions it performs and the
/// credentials it sends are the operator's (`[operations.integration-actions]`,
/// bearer tokens read from the server's environment). On a multi-tenant
/// deployment that registry would let every organization invoke the
/// operator's actions with the operator's credentials; per-organization
/// actions need credentials scoped to the organization and released through
/// the credential system (`specs/Trigger-Bindings.md` §"Authority, revisions,
/// and replay"), which the execution-profile campaign owns
/// (`specs/Execution-Profiles.md`, `credential-refs`; milestones WA4 and WA5
/// of `milestones/2026-10-06-Workspace-and-Execution-Profiles.milestones.org`)
/// and has not delivered. Until it does, multi-tenant servers neither
/// advertise nor accept the kind.
fn performs_integrations(state: &AppState) -> bool {
    state.config.deployment_mode != crate::config::DeploymentMode::MultiTenant
}

/// The operation kinds this server's DEPLOYMENT can execute at all,
/// whatever executors are connected right now: `script` and `workflow` where
/// its own executor runs executions or a hosted deployment places sessions on
/// the organization's executors, `integration` on single-operator servers
/// ([`performs_integrations`]), and always `session` and `wait`.
/// `observation` is part of the contract vocabulary but executed by no server
/// yet (custom observation workflows arrive with trigger bindings).
///
/// A create request of any other kind is refused before its key is even
/// looked up: no record of it can exist. A kind in this list may still be
/// unavailable for a NEW record ([`executable_kinds`]), but a retry of a
/// recorded one is answered from its record (see [`create_operation`]).
fn deployment_kinds(state: &AppState) -> Vec<OperationKind> {
    let mut kinds = vec![OperationKind::Session];
    if executes_locally(state)
        || crate::hosted_placement::session_execution(&state.config)
            == crate::hosted_placement::SessionExecution::OrgExecutor
    {
        kinds.extend([OperationKind::Script, OperationKind::Workflow]);
    }
    if performs_integrations(state) {
        kinds.push(OperationKind::Integration);
    }
    kinds.push(OperationKind::Wait);
    kinds
}

/// The operation kinds this server can execute for `task_id` now, advertised
/// by `GET /sdk` as `contracts.operations.kinds`. A new operation of any
/// other kind is refused before anything is recorded.
///
/// These are the [`deployment_kinds`], less `script` and `workflow` while no
/// executor that runs operation programs can be reached
/// ([`executes_operation_programs`]): a read-only replay server never offers
/// them, and a hosted deployment only while the task's fleet can be placed on
/// such an executor.
pub(crate) async fn executable_kinds(
    state: &AppState,
    tenant_ctx: &TenantContext,
    task_id: &str,
) -> Result<Vec<OperationKind>, ServerError> {
    let mut kinds = deployment_kinds(state);
    if kinds.contains(&OperationKind::Script)
        && !executes_operation_programs(state, tenant_ctx, task_id).await?
    {
        kinds.retain(|kind| !is_execution_kind(*kind));
    }
    Ok(kinds)
}

/// The refusal of an operation of `kind`, which this server cannot execute
/// (for this task, now): `unsupported_operation_kind`, naming the kinds it
/// can.
fn unsupported_kind(kind: OperationKind, executable: &[OperationKind]) -> ContractError {
    ContractError::new(
        ContractErrorCode::UnsupportedOperationKind,
        format!(
            "this server cannot execute '{kind}' operations; check contracts.operations.kinds in \
             GET /sdk before submitting one"
        ),
    )
    .with_field("kind")
    .with_supported(executable.iter().map(|kind| kind.as_str().to_string()).collect())
}

/// The roles that may create, cancel, resume or reconcile operations and
/// deliver wait events — the same allowlist `putGraph` enforces, for the same
/// reason.
pub(crate) const OPERATION_MUTATING_ROLES: &[&str] = &["manager", "supervisor"];

/// How often `wait` re-reads an operation while it holds the request open.
const WAIT_POLL_INTERVAL: Duration = Duration::from_millis(200);

/// How many times one request re-reads an operation after losing a
/// compare-and-swap before it gives up. Each loss means another writer made
/// progress, so the bound is only reached under sustained contention on one
/// operation — far beyond what a task's own programs and graphs generate.
const MAX_SWAP_ROUNDS: usize = 16;

/// How deep a wait on an operation brings the awaited operation up to date
/// before it only reads it. Waits name operations that existed when they were
/// created, so chains are acyclic; the bound keeps a long chain from turning
/// one read into a deep recursion.
const MAX_OPERATION_WAIT_DEPTH: usize = 8;

/// How many earlier-registered waits holding back its event one read of a
/// wait brings forward ([`OperationContext::serve_holders`]). Each one served
/// takes an event (or settles) and so stops holding; a wait queued behind
/// more holders than this is still served, by the next read or the progress
/// driver.
const MAX_HOLDER_ROUNDS: usize = 8;

/// The most options a human-response wait may offer.
const MAX_WAIT_OPTIONS: usize = 20;
/// The most arguments a workflow operation may append.
const MAX_WORKFLOW_ARGS: usize = 64;
/// The longest single workflow argument.
const MAX_WORKFLOW_ARG_BYTES: usize = 4096;
/// The longest execution timeout an operation may ask for (one day).
const MAX_EXECUTION_TIMEOUT_SECONDS: u64 = 24 * 60 * 60;
/// What an HTTP effect keeps of its claim's lease as a margin: the request is
/// abandoned that long before the lease lapses, so a replica taking the claim
/// over never overlaps a request still in flight.
const EFFECT_LEASE_MARGIN: Duration = Duration::from_secs(2);

/// The feedback-request `context` keys a human-response wait stamps on the
/// request it raises, so a replica taking over an in-doubt dispatch finds it.
const FEEDBACK_OPERATION_KEY: &str = "sdk.operation";
const FEEDBACK_NONCE_KEY: &str = "sdk.effectNonce";

/// This server process's name in the dispatch claims it records.
///
/// Diagnostic only: claim liveness is decided by the lease deadline, never by
/// comparing owners, so two servers in one process (as tests run them) sharing
/// the name is harmless.
fn claim_owner() -> &'static str {
    static OWNER: OnceLock<String> = OnceLock::new();
    OWNER.get_or_init(|| {
        format!(
            "ah-rest-server:{}:{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        )
    })
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// Either a typed contract refusal or an ordinary server error.
///
/// Contract refusals render as the [`ContractError`] body with the code's own
/// status; everything else keeps the server's existing problem rendering, so a
/// missing task is still the same `404` it is everywhere else.
#[derive(Debug)]
pub enum OperationFailure {
    Contract(ContractError),
    Server(ServerError),
}

impl From<ContractError> for OperationFailure {
    fn from(error: ContractError) -> Self {
        Self::Contract(error)
    }
}

impl From<ServerError> for OperationFailure {
    fn from(error: ServerError) -> Self {
        Self::Server(error)
    }
}

impl IntoResponse for OperationFailure {
    fn into_response(self) -> Response {
        match self {
            Self::Contract(error) => {
                let status = StatusCode::from_u16(error.error.http_status())
                    .unwrap_or(StatusCode::BAD_REQUEST);
                let retryable = error.error == ContractErrorCode::EventBufferFull;
                let mut response = (status, Json(error)).into_response();
                if retryable {
                    // A full wait-event buffer frees as waits consume events;
                    // tell the producer when to try again.
                    response
                        .headers_mut()
                        .insert(header::RETRY_AFTER, HeaderValue::from_static("5"));
                }
                response
            }
            Self::Server(error) => error.into_response(),
        }
    }
}

type OpResult<T> = Result<T, OperationFailure>;

fn internal(context: &str, err: impl std::fmt::Display) -> OperationFailure {
    OperationFailure::Server(ServerError::Internal(format!("{context}: {err}")))
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339()
}

/// Who creates an operation: the caller recorded as its `createdBy`, and the
/// nested-workflow path its execution acts within
/// ([`StoredOperation::nesting`]).
#[derive(Debug, Clone)]
pub(crate) struct OperationCreator {
    pub(crate) caller: OperationCaller,
    pub(crate) nesting: Vec<RunLineageEntry>,
}

/// The nested-workflow path of an SDK caller, outermost first: what a run it
/// starts is nested under, and what an operation it creates records
/// (Graph-Workflows GW4, `specs/Graph-Workflows.md` §"Workflow runs").
///
/// It is derived from the AUTHENTICATED ORIGINATOR, never from the request:
/// the SDK token the server issued to an operation's execution names that
/// operation ([`crate::sdk_auth::SdkOrigin`]), and the operation's path was
/// recorded by the server when it was created — a run's node carries the
/// run's path plus the node, an operation an execution created carries that
/// execution's path. Every hop therefore inherits its originator's path, so
/// nothing an execution starts, directly or through operations it creates,
/// is shallower than the execution itself. A caller holding no execution's
/// token — the task's Manager, a REST caller — has an empty path.
pub(crate) async fn caller_nesting(
    state: &AppState,
    tenant_ctx: &TenantContext,
    task_id: &str,
    origin: Option<&crate::sdk_auth::SdkOrigin>,
) -> OpResult<Vec<RunLineageEntry>> {
    let Some(crate::sdk_auth::SdkOrigin::Operation { operation_id }) = origin else {
        return Ok(Vec::new());
    };
    let row = TaskOperationStore::new(state.db.as_ref(), tenant_ctx)
        .get(task_id, operation_id)
        .await
        .map_err(|err| internal("read the calling execution's operation", err))?
        .ok_or_else(|| {
            // The token is the server's own, for an operation of this very
            // task: one that does not exist was not issued here.
            ContractError::new(
                ContractErrorCode::PolicyViolation,
                format!(
                    "the calling execution's operation {operation_id} is not an operation of \
                     this task"
                ),
            )
        })?;
    let stored = StoredOperation::from_row(row)
        .map_err(|err| internal("read the calling execution's operation", err))?;
    Ok(stored.nesting)
}

/// The role gate, as a TYPED refusal: a client must be able to tell "my role
/// may not do this" from "this token cannot reach this task", and both are 403.
pub(crate) fn require_mutating_role(
    sdk: &SdkAuthContext,
    capability: &str,
) -> Result<(), ContractError> {
    if OPERATION_MUTATING_ROLES.contains(&sdk.role.as_str()) {
        Ok(())
    } else {
        Err(ContractError::new(
            ContractErrorCode::RoleForbidden,
            format!(
                "{capability} is limited to {}; this token's role is '{}'",
                OPERATION_MUTATING_ROLES.join(", "),
                sdk.role
            ),
        ))
    }
}

fn not_found(operation_id: &str) -> ContractError {
    ContractError::new(
        ContractErrorCode::OperationNotFound,
        format!("this task has no operation '{operation_id}'"),
    )
    .with_operation(operation_id)
}

fn contention(operation_id: &str) -> OperationFailure {
    internal(
        "operation contention",
        format!(
            "operation {operation_id} changed under this request {MAX_SWAP_ROUNDS} times in a \
             row; retry the request"
        ),
    )
}

// ---------------------------------------------------------------------------
// Storage
// ---------------------------------------------------------------------------

/// What [`OperationStore::create`] did.
enum Created {
    /// This request recorded the operation.
    Inserted,
    /// Another request (possibly on another replica) recorded the same
    /// identity first; this is its operation.
    Existing(Box<StoredOperation>),
    /// The operation adopts a session another operation already binds; the
    /// database refused to bind it twice. Carries that operation's id.
    SessionBound(String),
    /// The task already holds [`MAX_OPERATIONS_PER_TASK`] operations.
    LimitReached,
}

/// Where an [`OperationContext`] reads and writes.
///
/// Every context — a request's, and the progress driver's — acts with request
/// authority for ONE organization: the server's request database (on hosted
/// PostgreSQL every statement runs in a transaction signed for that
/// organization, `ah_local_db::Database::begin_tenant_tx`), its session
/// store, and the feedback delivery that runs on them. The progress driver
/// ([`drive_unsettled_operations`]) only LISTS operations across
/// organizations on the background database; it then acts on each one
/// exactly as a request of that operation's organization would, so on hosted
/// it needs no cross-organization write authority at all — the pattern of the
/// hosted organization-deletion sweeper (`specs/Hosted-Tenant-Isolation.md`,
/// `org_deletion_jobs`).
#[derive(Clone)]
struct OperationBackend {
    db: std::sync::Arc<ah_local_db::Database>,
    session_store: std::sync::Arc<dyn SessionStore>,
    feedback: crate::feedback_channels::FeedbackDeliveryContext,
}

impl OperationBackend {
    fn for_request(state: &AppState) -> Self {
        Self {
            db: std::sync::Arc::clone(&state.db),
            session_store: std::sync::Arc::clone(&state.session_store),
            feedback: crate::feedback_channels::FeedbackDeliveryContext::from_state(state),
        }
    }

    fn operations<'s>(&'s self, tenant_ctx: &'s TenantContext) -> TaskOperationStore<'s> {
        TaskOperationStore::new(self.db.as_ref(), tenant_ctx)
    }

    fn wait_events<'s>(&'s self, tenant_ctx: &'s TenantContext) -> TaskWaitEventStore<'s> {
        TaskWaitEventStore::new(self.db.as_ref(), tenant_ctx)
    }
}

/// One task's operations, in the database.
struct OperationStore<'a> {
    backend: OperationBackend,
    tenant_ctx: &'a TenantContext,
    task_id: &'a str,
}

impl<'a> OperationStore<'a> {
    fn rows(&self) -> TaskOperationStore<'_> {
        self.backend.operations(self.tenant_ctx)
    }

    fn decode(row: ah_local_db::TaskOperationRow) -> OpResult<StoredOperation> {
        StoredOperation::from_row(row).map_err(|err| internal("stored operation", err))
    }

    /// The operation, if this task has it. The id must ALREADY have been
    /// checked with `is_operation_id`.
    async fn load(&self, id: &str) -> OpResult<Option<StoredOperation>> {
        self.rows()
            .get(self.task_id, id)
            .await
            .map_err(|err| internal("read operation", err))?
            .map(Self::decode)
            .transpose()
    }

    /// The task's operations in id order, optionally only those of one run.
    async fn list(&self, run_id: Option<&str>) -> OpResult<Vec<StoredOperation>> {
        let filter = TaskOperationFilter {
            run_id: run_id.map(str::to_string),
            status: None,
        };
        self.rows()
            .list(self.task_id, &filter)
            .await
            .map_err(|err| internal("list operations", err))?
            .into_iter()
            .map(Self::decode)
            .collect()
    }

    /// Record a NEW operation — the exclusive, durable intent.
    async fn create(&self, stored: &mut StoredOperation) -> OpResult<Created> {
        let row = stored.to_row().map_err(|err| internal("create operation", err))?;
        let outcome = self
            .rows()
            .insert(&row, MAX_OPERATIONS_PER_TASK)
            .await
            .map_err(|err| internal("create operation", err))?;
        Ok(match outcome {
            InsertOutcome::Inserted => {
                stored.stored_revision = Some(stored.record.revision);
                Created::Inserted
            }
            InsertOutcome::Exists(row) => Created::Existing(Box::new(Self::decode(*row)?)),
            InsertOutcome::SessionBound(holder) => Created::SessionBound(holder.operation_id),
            InsertOutcome::LimitReached => Created::LimitReached,
        })
    }

    /// Persist `stored` if the operation still has the revision `stored` was
    /// read at. Returns `false`, writing nothing, when another writer got
    /// there first.
    async fn swap(&self, stored: &mut StoredOperation) -> OpResult<bool> {
        let expected = stored.stored_revision.ok_or_else(|| {
            internal(
                "save operation",
                format!("{} was never read", stored.record.id),
            )
        })?;
        // Every write advances the revision, so the next compare — on this
        // replica or another — sees it.
        if stored.record.revision <= expected {
            stored.touch(&now());
        }
        let row = stored.to_row().map_err(|err| internal("save operation", err))?;
        let expected = i64::try_from(expected)
            .map_err(|_| internal("save operation", "revision out of range"))?;
        let swapped = self
            .rows()
            .compare_and_swap(&row, expected)
            .await
            .map_err(|err| internal("save operation", err))?;
        if swapped {
            stored.stored_revision = Some(stored.record.revision);
        }
        Ok(swapped)
    }
}

// ---------------------------------------------------------------------------
// Observation
// ---------------------------------------------------------------------------

/// The task's sessions and what each has got to, read once per decision.
struct TaskSnapshot {
    sessions: Vec<Session>,
    observed: HashMap<String, ObservedExecution>,
}

impl TaskSnapshot {
    async fn load(
        session_store: &dyn SessionStore,
        tenant_ctx: &TenantContext,
        task_id: &str,
    ) -> OpResult<Self> {
        let sessions = task_sessions_in(session_store, tenant_ctx, task_id).await?;
        let observed = observe_task_sessions_in(session_store, &sessions).await;
        Ok(Self { sessions, observed })
    }

    /// The observation of an operation that runs as no session (a wait, an
    /// integration effect): nothing about the task's sessions bears on it.
    fn empty() -> Self {
        Self {
            sessions: Vec::new(),
            observed: HashMap::new(),
        }
    }

    fn session(&self, session_id: &str) -> Option<&Session> {
        self.sessions.iter().find(|session| session.id == session_id)
    }

    fn recovered(&self, operation_id: &str, attempt: u32) -> Option<String> {
        find_recovered_session(
            self.sessions.iter().map(|session| (session.id.as_str(), &session.task.labels)),
            operation_id,
            attempt,
        )
    }

    /// Whether the session has not ended. A session the observation does not
    /// cover is treated as live: stopping must never be skipped for want of
    /// evidence that it already stopped.
    fn is_live(&self, session_id: &str) -> bool {
        self.observed
            .get(session_id)
            .is_none_or(|observed| !observed.status.is_terminal())
    }
}

/// What one [`OperationContext::step`] did.
enum Step {
    /// Nothing more can happen now.
    Idle,
    /// A write landed; the operation may be able to move again.
    Wrote,
    /// Another writer changed the operation first; re-read and decide again.
    Lost,
}

/// Whether a kind runs as a session the dispatch creates (an agent session or
/// an execution session).
fn is_session_like(kind: OperationKind) -> bool {
    kind == OperationKind::Session || is_execution_kind(kind)
}

/// The output schema an operation's result is checked against at its
/// boundary: the request's own, or else the registration's, pinned with it.
fn effective_output_schema<'r>(
    request: &'r CreateOperationRequest,
    record: &'r OperationRecord,
) -> Option<&'r Value> {
    request
        .output_schema()
        .or_else(|| record.pinned.as_ref().and_then(|pinned| pinned.output_schema.as_ref()))
}

/// Everything a handler (or the progress driver) needs to act on one task's
/// operations.
struct OperationContext<'a> {
    state: &'a AppState,
    tenant_ctx: &'a TenantContext,
    task_id: &'a str,
    backend: OperationBackend,
    store: OperationStore<'a>,
    /// How many operation waits deep this context is bringing operations up
    /// to date ([`MAX_OPERATION_WAIT_DEPTH`]).
    depth: usize,
}

impl<'a> OperationContext<'a> {
    /// The context of a request for a task this tenant can see; `404` for
    /// any other.
    async fn new(
        state: &'a AppState,
        tenant_ctx: &'a TenantContext,
        task_id: &'a str,
    ) -> OpResult<Self> {
        task_record(state, tenant_ctx, task_id).await?;
        Ok(Self::for_known_task(
            state,
            tenant_ctx,
            task_id,
            0,
            OperationBackend::for_request(state),
        ))
    }

    fn for_known_task(
        state: &'a AppState,
        tenant_ctx: &'a TenantContext,
        task_id: &'a str,
        depth: usize,
        backend: OperationBackend,
    ) -> Self {
        Self {
            state,
            tenant_ctx,
            task_id,
            store: OperationStore {
                backend: backend.clone(),
                tenant_ctx,
                task_id,
            },
            backend,
            depth,
        }
    }

    async fn snapshot(&self) -> OpResult<TaskSnapshot> {
        TaskSnapshot::load(
            self.backend.session_store.as_ref(),
            self.tenant_ctx,
            self.task_id,
        )
        .await
    }

    /// The observation one decision about `stored` needs: the task's sessions
    /// for an operation that runs as one, nothing for any other.
    async fn snapshot_for(&self, stored: &StoredOperation) -> OpResult<TaskSnapshot> {
        if is_session_like(stored.record.kind) {
            self.snapshot().await
        } else {
            Ok(TaskSnapshot::empty())
        }
    }

    /// The execution contract `session_id` launches under — its own, or its
    /// task's — which the operation records next to the session it binds.
    async fn session_contract(&self, session_id: &str) -> OpResult<Option<String>> {
        crate::admission::contract_for_launch(
            self.state.db.as_ref(),
            self.tenant_ctx.org_id().as_ref(),
            session_id,
            Some(self.task_id),
        )
        .await
        .map(|contract| contract.map(|contract| contract.id))
        .map_err(|error| internal("execution contract", error))
    }

    async fn reload(&self, operation_id: &str) -> OpResult<StoredOperation> {
        self.store
            .load(operation_id)
            .await?
            .ok_or_else(|| not_found(operation_id).into())
    }

    /// Bring an operation as far forward as observation allows.
    ///
    /// Each step makes at most one durable write; a step that loses its
    /// compare-and-swap re-reads the operation and decides again from what the
    /// other writer did, so concurrent requests — on this replica or another —
    /// converge instead of overwriting each other. `first` is an observation
    /// the caller already holds; every later step observes afresh, because a
    /// write (a dispatch above all) changes what there is to observe.
    ///
    /// The returned future is boxed here, in a frame of its own, and that is
    /// load-bearing rather than incidental. An unoptimized build gives every
    /// `async fn`'s poll a stack slot for each child future it constructs, so
    /// an operation's chain — handler, advance, step, dispatch, sub-session
    /// admission — inlined end to end outgrew a 2 MiB runtime worker stack
    /// once admission persisted execution contracts. Boxed at its widest
    /// joints (here, [`Self::step`] and the admission call in
    /// [`Self::dispatch`]), a caller's frame holds only a pointer, and the
    /// chain stays shallower than task creation's.
    fn advance<'s>(
        &'s self,
        stored: StoredOperation,
        first: Option<&'s TaskSnapshot>,
    ) -> futures::future::BoxFuture<'s, OpResult<StoredOperation>> {
        Box::pin(self.advance_inline(stored, first))
    }

    async fn advance_inline(
        &self,
        mut stored: StoredOperation,
        mut first: Option<&TaskSnapshot>,
    ) -> OpResult<StoredOperation> {
        let mut fresh: Option<TaskSnapshot> = None;
        for _ in 0..MAX_SWAP_ROUNDS {
            let snapshot: &TaskSnapshot = match first.take() {
                Some(snapshot) => snapshot,
                None => fresh.insert(self.snapshot_for(&stored).await?),
            };
            match self.step(&mut stored, snapshot).await? {
                Step::Idle => {
                    self.cleanup(&stored, snapshot).await?;
                    return Ok(stored);
                }
                Step::Wrote => {}
                Step::Lost => stored = self.reload(&stored.record.id).await?,
            }
        }
        Err(contention(&stored.record.id))
    }

    /// One decision about an operation, boxed for the reason given on
    /// [`Self::advance`].
    fn step<'s>(
        &'s self,
        stored: &'s mut StoredOperation,
        snapshot: &'s TaskSnapshot,
    ) -> futures::future::BoxFuture<'s, OpResult<Step>> {
        Box::pin(self.step_inline(stored, snapshot))
    }

    async fn step_inline(
        &self,
        stored: &mut StoredOperation,
        snapshot: &TaskSnapshot,
    ) -> OpResult<Step> {
        if stored.record.status.is_settled() {
            return Ok(Step::Idle);
        }
        let request = typed_request(&stored.record)?;
        match (&request, stored.record.status) {
            (CreateOperationRequest::Integration(effect), OperationStatus::Pending) => {
                self.step_effect(stored, effect).await
            }
            (CreateOperationRequest::Integration(_), _) => Ok(Step::Idle),
            (CreateOperationRequest::Wait(wait), OperationStatus::Pending) => {
                self.step_wait_pending(stored, wait).await
            }
            (CreateOperationRequest::Wait(wait), OperationStatus::Running) => {
                self.step_wait_running(stored, wait).await
            }
            (CreateOperationRequest::Wait(_), _) => Ok(Step::Idle),
            (_, OperationStatus::Pending) => {
                self.step_pending_session(stored, &request, snapshot).await
            }
            (_, OperationStatus::Running) => {
                if self.settle(stored, &request, snapshot).await? {
                    self.write(stored).await
                } else {
                    Ok(Step::Idle)
                }
            }
            _ => Ok(Step::Idle),
        }
    }

    async fn write(&self, stored: &mut StoredOperation) -> OpResult<Step> {
        Ok(if self.store.swap(stored).await? {
            Step::Wrote
        } else {
            Step::Lost
        })
    }

    // -- Sessions and executions ----------------------------------------------

    /// A pending `session`, `script` or `workflow` operation: honour a live
    /// claim, reconcile a lapsed one's in-doubt dispatch by label, or
    /// dispatch.
    async fn step_pending_session(
        &self,
        stored: &mut StoredOperation,
        request: &CreateOperationRequest,
        snapshot: &TaskSnapshot,
    ) -> OpResult<Step> {
        if let CreateOperationRequest::Session(session) = request {
            if session.adopt_session_id.is_some() {
                // An adopting operation is recorded already bound, in its
                // insert (`create_operation`), so that the database's unique
                // binding decides between two adopters. One that is pending
                // was not written by this server; binding it here would bypass
                // that decision.
                return Err(internal(
                    "stored operation",
                    format!(
                        "adopting operation {} is pending, but adoption is recorded with its \
                         intent",
                        stored.record.id
                    ),
                ));
            }
        }
        if let Some(claim) = stored.dispatch_claim.clone() {
            let live = claim_is_live(&claim, chrono::Utc::now())
                .map_err(|err| internal("dispatch claim", err))?;
            if live {
                // A replica holds the attempt and may be creating its session
                // right now — or has created it and is about to record it.
                // Starting another here could start it twice, and binding the
                // one it created (visible by its labels the moment its row
                // commits) would record the holder's own dispatch as an
                // in-doubt recovery and make the holder's write lose. A live
                // claim is honoured by every replica (Graph-Workflows.md,
                // "Shared operation API"): the holder records its dispatch, or
                // its lease lapses.
                return Ok(Step::Idle);
            }
            if let Some(session_id) = snapshot.recovered(&stored.record.id, claim.attempt) {
                // The holder stopped or stalled past its lease after creating
                // the attempt's session: whoever created it, it IS the
                // attempt. Bind it.
                self.bind_recovered(stored, &session_id, claim.attempt);
                stored.record.execution_contract = self.session_contract(&session_id).await?;
                self.settle(stored, request, snapshot).await?;
                return self.write(stored).await;
            }
            // The holder stopped or stalled past its lease, and the attempt
            // demonstrably created nothing: take it over.
            return self.dispatch(stored, request, claim.attempt).await;
        }
        let attempt = stored.record.attempts + 1;
        self.dispatch(stored, request, attempt).await
    }

    /// Fold what the bound session (and, for an execution, its executor) has
    /// got to into a `running` operation. Returns whether anything changed.
    async fn settle(
        &self,
        stored: &mut StoredOperation,
        request: &CreateOperationRequest,
        snapshot: &TaskSnapshot,
    ) -> OpResult<bool> {
        let Some(session_id) = stored.record.session_id.clone() else {
            return Ok(false);
        };
        let schema = effective_output_schema(request, &stored.record).cloned();
        let observed = snapshot.observed.get(&session_id);
        let now_text = now();
        if !is_execution_kind(stored.record.kind) {
            return Ok(observed.is_some_and(|observed| {
                settle_from_session(stored, schema.as_ref(), observed, &now_text)
            }));
        }
        // An execution reports its own outcome on the operation's row; that
        // report — not the session's labels, which no other replica sees — is
        // the authority on what the run produced.
        if settle_from_report(stored, schema.as_ref(), &now_text) {
            return Ok(true);
        }
        let idempotent = match request {
            CreateOperationRequest::Script(script) => script.idempotent,
            _ => stored.record.pinned.as_ref().is_some_and(|pinned| pinned.idempotent),
        };
        if let Some(observed) = observed.filter(|observed| observed.status.is_terminal()) {
            if matches!(
                observed.status,
                SessionStatus::Cancelled | SessionStatus::Stopped | SessionStatus::Interrupted
            ) {
                // The operation is still running, so its own cancel (which
                // settles it first) did not do this: the session was ended
                // under a run that may have started. Whether it had is the
                // lease's record of the program's start.
                let lease = self
                    .store
                    .rows()
                    .execution_lease(self.task_id, &stored.record.id)
                    .await
                    .map_err(|err| internal("read execution lease", err))?;
                let started = lease.is_some_and(|lease| {
                    lease.session_id == session_id && lease.started_at.is_some()
                });
                apply_stopped_execution(stored, &observed.status, started, idempotent, &now_text);
                return Ok(true);
            }
            // Ended without its executor reporting: the executor refused the
            // session before it started the program (a session it cannot
            // provision, a plan it cannot read). Nothing ran.
            let error = ContractError::new(
                ContractErrorCode::ExecutionFailed,
                format!(
                    "execution session {session_id} ended {}{} before its executor reported a run",
                    observed.status,
                    observed
                        .failure_reason
                        .as_deref()
                        .map(|reason| format!(" ({reason})"))
                        .unwrap_or_default()
                ),
            );
            stored.settle(OperationStatus::Failed, Some(error.clone()), &now_text);
            stored.push_event(
                OperationEventKind::Failed,
                &now_text,
                None,
                Some(session_id),
                Some(error.to_string()),
            );
            return Ok(true);
        }
        let lease = self
            .store
            .rows()
            .execution_lease(self.task_id, &stored.record.id)
            .await
            .map_err(|err| internal("read execution lease", err))?;
        let interrupted = execution_interruption(
            stored,
            lease.as_ref(),
            observed,
            self.state.config.operation_execution_lease,
            chrono::Utc::now(),
        )
        .map_err(|err| internal("execution lease", err))?;
        let Some(started) = interrupted else {
            return Ok(false);
        };
        apply_interruption(stored, started, idempotent, &now_text);
        // The run's executor is gone (or cut off and fenced out). Its session
        // is recorded as failed only once this decision is durable
        // ([`Self::mark_interrupted_sessions`], after the write): marked
        // first, a replica racing this one would read the failed session as
        // an execution its executor refused, and settle the operation
        // `execution_failed` instead of retrying or blocking it.
        Ok(true)
    }

    /// Bind an existing session as this operation's execution.
    fn adopt(&self, stored: &mut StoredOperation, session_id: &str, snapshot: &TaskSnapshot) {
        let now = now();
        stored.record.attempts = 1;
        stored.record.session_id = Some(session_id.to_string());
        stored.record.status = OperationStatus::Running;
        stored.push_receipt(OperationReceiptKind::SessionAdopted, session_id, 1, &now);
        stored.push_event(
            OperationEventKind::Adopted,
            &now,
            Some(1),
            Some(session_id.to_string()),
            snapshot
                .session(session_id)
                .and_then(|session| session.task.labels.get("sdk.graphNode"))
                .map(|node| format!("adopted the session of task-graph node '{node}'")),
        );
    }

    /// Bind the session a claimed attempt created but never recorded.
    fn bind_recovered(&self, stored: &mut StoredOperation, session_id: &str, attempt: u32) {
        let now = now();
        stored.dispatch_claim = None;
        stored.record.attempts = attempt;
        stored.record.session_id = Some(session_id.to_string());
        stored.record.status = OperationStatus::Running;
        stored.push_receipt(
            OperationReceiptKind::SessionRecovered,
            session_id,
            attempt,
            &now,
        );
        stored.push_event(
            OperationEventKind::Recovered,
            &now,
            Some(attempt),
            Some(session_id.to_string()),
            Some(
                "the dispatch was in doubt; its session was found by its operation labels and \
                 adopted instead of launching another"
                    .to_string(),
            ),
        );
    }

    /// Start a session for `attempt`, with the claim made durable first.
    async fn dispatch(
        &self,
        stored: &mut StoredOperation,
        request: &CreateOperationRequest,
        attempt: u32,
    ) -> OpResult<Step> {
        // DURABLE BEFORE EFFECT: the claim is a compare-and-swap, so of two
        // replicas deciding to start this attempt exactly one goes on. If this
        // one stops after the session below exists, the claim is what tells
        // the next one to look for it.
        stored.dispatch_claim = Some(new_claim(
            attempt,
            claim_owner(),
            chrono::Utc::now(),
            self.state.config.operation_dispatch_lease,
        ));
        stored.push_event(
            OperationEventKind::DispatchClaimed,
            &now(),
            Some(attempt),
            None,
            None,
        );
        if !self.store.swap(stored).await? {
            return Ok(Step::Lost);
        }
        self.probe(DispatchPoint::Claimed, &stored.record.id, attempt).await?;

        // A script runs only where its pinned interpreter is. On a hosted
        // deployment placement matches the executors' advertised
        // `interpreters`; this server's own executor runs it here, so it must
        // be on this server's PATH — otherwise the operation is blocked for
        // placement (and `resume`d once it is), never started to fail.
        if let CreateOperationRequest::Script(script) = request {
            let interpreter = script.asset.interpreter;
            if executes_locally(self.state)
                && !crate::operation_execution::interpreter_available(
                    &self.state.config.operations,
                    interpreter,
                )
            {
                let detail = format!(
                    "no executor in this task's fleet satisfies its requirements: {} (interpreter \
                     '{interpreter}' — program '{}' — is not on the PATH this server's executions \
                     run with)",
                    ah_executor_control_proto::OPERATION_PROGRAM_FEATURE,
                    interpreter.program()
                );
                let error =
                    ContractError::new(ContractErrorCode::PlacementUnsatisfied, detail.clone())
                        .with_unmet(vec![UnmetRequirement {
                            name: ah_executor_control_proto::OPERATION_PROGRAM_FEATURE.to_string(),
                            reason: format!("interpreter '{interpreter}' is not available"),
                        }]);
                return self
                    .record_dispatch(stored, attempt, &DispatchOutcome::Blocked { error, detail })
                    .await;
            }
        }

        let spawn = spawn_request(&stored.record, request, attempt)?;
        // Boxed for the reason given on [`Self::advance`]: admission is the
        // deepest frame of an operation's chain.
        let admitted: futures::future::BoxFuture<'_, _> = Box::pin(create_sub_session_admitted(
            self.state,
            self.tenant_ctx,
            self.task_id,
            spawn,
        ));
        let outcome = admitted.await;
        if outcome.is_ok() {
            self.probe(DispatchPoint::SessionCreated, &stored.record.id, attempt).await?;
        }
        let decided = match outcome {
            Ok((info, contract)) => DispatchOutcome::Dispatched {
                session_id: info.id,
                contract,
            },
            // UNFUNDED: the spend ceiling would not cover it. Nothing started.
            Err(ServerError::BudgetExhausted(refusal)) => {
                let error =
                    ContractError::new(ContractErrorCode::BudgetExhausted, refusal.detail.clone())
                        .with_budget(BudgetShortfall {
                            unit: refusal.unit.to_string(),
                            remaining: Some(refusal.remaining),
                            reserved: refusal.reserved,
                            available: Some(refusal.available),
                            required: refusal.required,
                        });
                DispatchOutcome::Deferred {
                    error,
                    detail: refusal.detail,
                }
            }
            // UNPLACEABLE: no executor in the task's fleet satisfies the
            // requirements. Named by FEATURE, never by executor.
            Err(ServerError::NoMatchingExecutor { unmet }) => {
                let unmet: Vec<UnmetRequirement> = unmet
                    .into_iter()
                    .map(|reason| UnmetRequirement {
                        name: reason.name.as_str().to_string(),
                        reason: reason.reason,
                    })
                    .collect();
                let named = unmet
                    .iter()
                    .map(|reason| format!("{} ({})", reason.name, reason.reason))
                    .collect::<Vec<_>>()
                    .join("; ");
                let detail =
                    format!("no executor in this task's fleet satisfies its requirements: {named}");
                let error =
                    ContractError::new(ContractErrorCode::PlacementUnsatisfied, detail.clone())
                        .with_unmet(unmet);
                DispatchOutcome::Blocked { error, detail }
            }
            // IN DOUBT: an internal failure may have happened after the
            // session row was written. The durable claim stays, so the next
            // touch reconciles by label before it considers starting anything.
            Err(err @ (ServerError::Internal(_) | ServerError::Database(_))) => {
                return Err(err.into());
            }
            Err(err) => {
                let detail = format!("the session could not be started: {err}");
                let error = ContractError::new(ContractErrorCode::DispatchFailed, detail.clone());
                DispatchOutcome::Failed { error, detail }
            }
        };
        self.record_dispatch(stored, attempt, &decided).await
    }

    /// Record what this replica's dispatch of `attempt` decided, as the holder
    /// of the attempt's claim.
    ///
    /// While the claim is live no other replica binds the attempt's session
    /// (a live claim is honoured by every replica, even once its session is
    /// visible: [`Self::step_pending_session`]), so the holder's write is what
    /// records the dispatch, as `dispatched`. A write that loses to one which
    /// left the claim exactly as this replica wrote it — the operation still
    /// `pending` under the same claim — changed nothing this decision depends
    /// on, so it is re-applied to the row as it now is. Any other loss means
    /// another writer moved the operation while the session was being
    /// created — a cancel, or a replica that took over a lapsed claim — and
    /// the caller's re-read decides: the session is adopted by its labels if
    /// the operation is still unbound, and stopped as an orphan if the
    /// operation is bound elsewhere or settled.
    async fn record_dispatch(
        &self,
        stored: &mut StoredOperation,
        attempt: u32,
        decided: &DispatchOutcome,
    ) -> OpResult<Step> {
        let held = stored.dispatch_claim.clone();
        for _ in 0..MAX_SWAP_ROUNDS {
            decided.apply(stored, attempt, &now());
            if self.store.swap(stored).await? {
                return Ok(Step::Wrote);
            }
            let current = self.reload(&stored.record.id).await?;
            let still_held =
                current.record.status == OperationStatus::Pending && current.dispatch_claim == held;
            *stored = current;
            if !still_held {
                return Ok(Step::Lost);
            }
        }
        Err(contention(&stored.record.id))
    }

    // -- Integration effects --------------------------------------------------

    /// A pending `integration` operation: perform its effect, or recover one
    /// whose outcome a stopped (or stalled) replica left unknown.
    async fn step_effect(
        &self,
        stored: &mut StoredOperation,
        request: &IntegrationOperationRequest,
    ) -> OpResult<Step> {
        let action = match self.pinned_action(stored, request) {
            Ok(action) => action,
            Err(error) => {
                // The registration was removed or changed since the operation
                // pinned it: what would run is not what was asked for.
                let now = now();
                stored.dispatch_claim = None;
                stored.settle(OperationStatus::Failed, Some(error.clone()), &now);
                stored.push_event(
                    OperationEventKind::DispatchFailed,
                    &now,
                    None,
                    None,
                    Some(error.to_string()),
                );
                return self.write(stored).await;
            }
        };
        if let Some(claim) = stored.dispatch_claim.clone() {
            let live = claim_is_live(&claim, chrono::Utc::now())
                .map_err(|err| internal("dispatch claim", err))?;
            if live {
                // The holder may be sending right now; its answer, or its
                // lapsed lease, decides.
                return Ok(Step::Idle);
            }
            // The holder stopped or stalled holding the claim, and nothing it
            // learned was recorded: the effect may have happened.
            return self.recover_effect(stored, request, &action, claim.attempt).await;
        }
        let attempt = stored.record.attempts + 1;
        self.send_effect(stored, request, &action, attempt, None).await
    }

    /// The registered action an integration operation pinned, or why it can
    /// no longer run.
    fn pinned_action(
        &self,
        stored: &StoredOperation,
        request: &IntegrationOperationRequest,
    ) -> Result<RegisteredIntegrationAction, ContractError> {
        let action = self.state.config.operations.integration_action(&request.action)?.clone();
        let current = action.pin(&request.action);
        match stored.record.pinned.as_ref() {
            Some(pinned) if pinned.digest == current.digest => Ok(action),
            pinned => Err(ContractError::new(
                ContractErrorCode::AssetUnavailable,
                format!(
                    "integration action '{}' is registered as {} now, but the operation pinned \
                     {}; it does not run something it was not created for",
                    request.action,
                    current.digest,
                    pinned.map(|pinned| pinned.digest.as_str()).unwrap_or("nothing")
                ),
            )
            .with_field("action")),
        }
    }

    /// Claim `attempt`, send the effect, and record what it proved.
    ///
    /// `reconciling` names the recovery this send performs (re-sending under
    /// the idempotency key), recorded as a receipt beside the effect's own.
    async fn send_effect(
        &self,
        stored: &mut StoredOperation,
        request: &IntegrationOperationRequest,
        action: &RegisteredIntegrationAction,
        attempt: u32,
        reconciling: Option<&str>,
    ) -> OpResult<Step> {
        if attempt > MAX_AUTOMATIC_ATTEMPTS {
            return self
                .block_ambiguous(
                    stored,
                    format!(
                        "the effect was sent {MAX_AUTOMATIC_ATTEMPTS} times without a usable \
                         answer; establish whether it happened and reconcile the operation"
                    ),
                )
                .await;
        }
        let claimed_at = chrono::Utc::now();
        let claim = new_claim(
            attempt,
            claim_owner(),
            claimed_at,
            self.state.config.operation_dispatch_lease,
        );
        stored.dispatch_claim = Some(claim);
        stored.push_event(
            OperationEventKind::DispatchClaimed,
            &now(),
            Some(attempt),
            None,
            reconciling.map(|how| format!("re-sending to resolve an ambiguous effect ({how})")),
        );
        if !self.store.swap(stored).await? {
            return Ok(Step::Lost);
        }
        self.probe(DispatchPoint::Claimed, &stored.record.id, attempt).await?;

        // The request is abandoned before the claim lapses, so a replica that
        // takes the claim over never overlaps a request still in flight.
        let lease_left =
            self.state.config.operation_dispatch_lease.saturating_sub(EFFECT_LEASE_MARGIN);
        let timeout = action.timeout.min(lease_left).max(Duration::from_millis(100));
        let input = request.input.clone().unwrap_or(Value::Null);
        let outcome =
            crate::operation_effects::send(action, &input, &stored.record.id, timeout).await;
        self.probe(DispatchPoint::EffectPerformed, &stored.record.id, attempt).await?;

        let now = now();
        match outcome {
            SendOutcome::Answered { status, body } => {
                stored.dispatch_claim = None;
                stored.record.attempts = attempt;
                stored.push_receipt(
                    OperationReceiptKind::EffectPerformed,
                    &format!("HTTP {status}"),
                    attempt,
                    &now,
                );
                if let Some(how) = reconciling {
                    stored.push_receipt(OperationReceiptKind::EffectReconciled, how, attempt, &now);
                    stored.push_event(
                        OperationEventKind::EffectReconciled,
                        &now,
                        Some(attempt),
                        None,
                        Some(format!("resolved by {how}")),
                    );
                }
                stored.push_event(
                    OperationEventKind::EffectPerformed,
                    &now,
                    Some(attempt),
                    None,
                    Some(format!("answered HTTP {status}")),
                );
                let schema = effective_output_schema(
                    &CreateOperationRequest::Integration(request.clone()),
                    &stored.record,
                )
                .cloned();
                match body {
                    Ok(body) if (200..300).contains(&status) => settle_validated(
                        stored,
                        schema.as_ref(),
                        Some(crate::operation_effects::result_value(status, &body)),
                        &now,
                    ),
                    Ok(body) => {
                        let error = ContractError::new(
                            ContractErrorCode::ExecutionFailed,
                            format!(
                                "the action answered HTTP {status}; outward actions are not \
                                 retried automatically: {}",
                                truncate(&body.to_string(), 512)
                            ),
                        );
                        stored.settle(OperationStatus::Failed, Some(error), &now);
                        stored.push_event(
                            OperationEventKind::Failed,
                            &now,
                            Some(attempt),
                            None,
                            None,
                        );
                    }
                    Err(detail) => {
                        let error = ContractError::new(
                            ContractErrorCode::ExecutionFailed,
                            format!("the action answered HTTP {status}, but {detail}"),
                        );
                        stored.settle(OperationStatus::Failed, Some(error), &now);
                        stored.push_event(
                            OperationEventKind::Failed,
                            &now,
                            Some(attempt),
                            None,
                            None,
                        );
                    }
                }
                let receipt = format!("HTTP {status}");
                match self.write(stored).await? {
                    Step::Lost => {
                        // A cancel landed while the request was in flight. The
                        // effect happened all the same, so its evidence is
                        // recorded on whatever the operation now is.
                        self.record_late_receipt(&stored.record.id, attempt, &receipt).await?;
                        Ok(Step::Lost)
                    }
                    step => Ok(step),
                }
            }
            SendOutcome::NotSent(detail) => {
                stored.dispatch_claim = None;
                stored.record.attempts = attempt;
                let error = ContractError::new(
                    ContractErrorCode::DispatchFailed,
                    format!("the action was not sent, so nothing happened: {detail}"),
                );
                stored.settle(OperationStatus::Failed, Some(error), &now);
                stored.push_event(
                    OperationEventKind::DispatchFailed,
                    &now,
                    Some(attempt),
                    None,
                    Some(detail),
                );
                self.write(stored).await
            }
            SendOutcome::Ambiguous(detail) => {
                // Still holding the claim: resolve it now, exactly as a replica
                // taking it over would. (Boxed: recovery may send again.)
                stored.record.attempts = attempt;
                stored.push_event(
                    OperationEventKind::EffectAmbiguous,
                    &now,
                    Some(attempt),
                    None,
                    Some(detail),
                );
                Box::pin(self.recover_effect(stored, request, action, attempt)).await
            }
        }
    }

    /// Resolve an effect whose outcome is unknown, through what the
    /// registration declares and nothing else.
    async fn recover_effect(
        &self,
        stored: &mut StoredOperation,
        request: &IntegrationOperationRequest,
        action: &RegisteredIntegrationAction,
        in_doubt: u32,
    ) -> OpResult<Step> {
        // The in-doubt attempt counts, whatever comes of it: the next attempt
        // is numbered after it.
        stored.record.attempts = stored.record.attempts.max(in_doubt);
        if action.idempotent {
            // The receiver performs the effect at most once per key, so
            // sending again under the same key either performs it now or
            // returns what it already did.
            return self
                .send_effect(
                    stored,
                    request,
                    action,
                    in_doubt + 1,
                    Some("idempotency-key"),
                )
                .await;
        }
        if action.reconcile_url.is_some() {
            // Claim the lookup: what follows from it (sending again when the
            // effect did not happen) must be decided by one replica.
            stored.dispatch_claim = Some(new_claim(
                in_doubt,
                claim_owner(),
                chrono::Utc::now(),
                self.state.config.operation_dispatch_lease,
            ));
            stored.push_event(
                OperationEventKind::DispatchClaimed,
                &now(),
                Some(in_doubt),
                None,
                Some("looking up whether the in-doubt effect happened".to_string()),
            );
            if !self.store.swap(stored).await? {
                return Ok(Step::Lost);
            }
            let timeout = action.timeout.min(
                self.state.config.operation_dispatch_lease.saturating_sub(EFFECT_LEASE_MARGIN),
            );
            let looked_up =
                crate::operation_effects::lookup(action, &stored.record.id, timeout).await;
            let now = now();
            return match looked_up {
                Some(LookupOutcome::Performed { body }) => {
                    stored.dispatch_claim = None;
                    stored.push_receipt(
                        OperationReceiptKind::EffectReconciled,
                        "lookup",
                        in_doubt,
                        &now,
                    );
                    stored.push_event(
                        OperationEventKind::EffectReconciled,
                        &now,
                        Some(in_doubt),
                        None,
                        Some("the reconciliation lookup found the effect performed".to_string()),
                    );
                    let schema = effective_output_schema(
                        &CreateOperationRequest::Integration(request.clone()),
                        &stored.record,
                    )
                    .cloned();
                    settle_validated(
                        stored,
                        schema.as_ref(),
                        Some(crate::operation_effects::result_value(200, &body)),
                        &now,
                    );
                    self.write(stored).await
                }
                Some(LookupOutcome::NotPerformed) => {
                    stored.dispatch_claim = None;
                    stored.push_event(
                        OperationEventKind::RetryScheduled,
                        &now,
                        Some(in_doubt),
                        None,
                        Some(
                            "the reconciliation lookup found no trace of the effect; sending it \
                             again"
                                .to_string(),
                        ),
                    );
                    self.send_effect(stored, request, action, in_doubt + 1, None).await
                }
                Some(LookupOutcome::Unknown(detail)) => {
                    self.block_ambiguous(
                        stored,
                        format!(
                            "the effect's outcome is unknown and the reconciliation lookup could \
                             not tell ({detail}); establish what happened and reconcile the \
                             operation"
                        ),
                    )
                    .await
                }
                None => Err(internal(
                    "reconcile",
                    "a lookup URL vanished from the registration",
                )),
            };
        }
        self.block_ambiguous(
            stored,
            format!(
                "attempt {in_doubt}'s outcome is unknown, and action '{}' declares neither an \
                 idempotent receiver nor a reconciliation lookup; establish what happened and \
                 reconcile the operation (performed with its result, or notPerformed to send it \
                 again)",
                request.action
            ),
        )
        .await
    }

    /// Block an operation on an effect whose outcome nothing can resolve.
    async fn block_ambiguous(
        &self,
        stored: &mut StoredOperation,
        detail: String,
    ) -> OpResult<Step> {
        let now = now();
        stored.dispatch_claim = None;
        stored.settle(
            OperationStatus::Blocked,
            Some(ContractError::new(
                ContractErrorCode::EffectAmbiguous,
                detail.clone(),
            )),
            &now,
        );
        stored.push_event(
            OperationEventKind::EffectAmbiguous,
            &now,
            Some(stored.record.attempts),
            None,
            Some(detail),
        );
        self.write(stored).await
    }

    /// Append the receipt of an effect that was performed after another writer
    /// (a cancel) moved the operation. Receipts are evidence: an effect that
    /// happened is recorded whatever the operation's status became.
    async fn record_late_receipt(
        &self,
        operation_id: &str,
        attempt: u32,
        reference: &str,
    ) -> OpResult<()> {
        for _ in 0..MAX_SWAP_ROUNDS {
            let mut stored = self.reload(operation_id).await?;
            if stored.receipt(OperationReceiptKind::EffectPerformed, attempt).is_some() {
                return Ok(());
            }
            let now = now();
            stored.push_receipt(
                OperationReceiptKind::EffectPerformed,
                reference,
                attempt,
                &now,
            );
            stored.push_event(
                OperationEventKind::EffectPerformed,
                &now,
                Some(attempt),
                None,
                Some(format!(
                    "answered {reference} after the operation became {}",
                    stored.record.status
                )),
            );
            if self.store.swap(&mut stored).await? {
                return Ok(());
            }
        }
        Err(contention(operation_id))
    }

    // -- Waits ----------------------------------------------------------------

    /// A pending wait: a human-response wait raises its feedback request (an
    /// effect, claimed first); every other wait is registered — its intent is
    /// already durable — and examined from the next step on.
    async fn step_wait_pending(
        &self,
        stored: &mut StoredOperation,
        wait: &WaitOperationRequest,
    ) -> OpResult<Step> {
        if let WaitUntil::HumanResponse { question, options } = &wait.until {
            return self.step_human_pending(stored, wait, question, options).await;
        }
        let condition = match &wait.until {
            WaitUntil::Deadline { at } => format!("the deadline {at}"),
            WaitUntil::Event { event, correlation } => match correlation {
                Some(correlation) => format!("event '{event}' correlated '{correlation}'"),
                None => format!("event '{event}'"),
            },
            WaitUntil::Operation { operation_id } => format!("operation {operation_id}"),
            WaitUntil::HumanResponse { .. } => unreachable!("handled above"),
        };
        register_wait(stored, &condition, &now());
        self.write(stored).await
    }

    /// A running wait: examine its condition, then its timeout.
    async fn step_wait_running(
        &self,
        stored: &mut StoredOperation,
        wait: &WaitOperationRequest,
    ) -> OpResult<Step> {
        let now_instant = chrono::Utc::now();
        let expiry = wait_expiry(stored, wait.timeout_seconds)
            .map_err(|err| internal("wait timeout", err))?;
        let expired = expiry.is_some_and(|expiry| expiry <= now_instant);
        let schema = wait.output_schema.clone();
        let settled = match &wait.until {
            WaitUntil::Deadline { at } => {
                let reached = deadline_reached(at, now_instant)
                    .map_err(|err| internal("wait deadline", err))?;
                let at_instant = chrono::DateTime::parse_from_rfc3339(at)
                    .map_err(|err| internal("wait deadline", err))?
                    .with_timezone(&chrono::Utc);
                if reached && expiry.is_none_or(|expiry| at_instant <= expiry) {
                    settle_validated(
                        stored,
                        schema.as_ref(),
                        Some(json!({ "at": at, "reachedAt": now_instant.to_rfc3339() })),
                        &now(),
                    );
                    true
                } else {
                    false
                }
            }
            WaitUntil::Event { event, correlation } => {
                self.consume_event(
                    stored,
                    event,
                    correlation.as_deref(),
                    expiry,
                    schema.as_ref(),
                )
                .await?
            }
            WaitUntil::Operation { operation_id } => {
                self.follow_operation(stored, operation_id, expiry, schema.as_ref()).await?
            }
            WaitUntil::HumanResponse { .. } => {
                match self.collect_answer(stored, expiry, schema.as_ref()).await? {
                    HumanAnswer::Settled => true,
                    // An answer recorded after the wait gave up is not its
                    // answer; the wait times out below.
                    HumanAnswer::Late => false,
                    HumanAnswer::Open(open) if expired => {
                        // The question must close BEFORE the wait gives up,
                        // or a person could answer a question nobody waits
                        // for any more.
                        self.retire_question(stored, *open, expiry, schema.as_ref()).await?
                    }
                    HumanAnswer::Open(_) => false,
                }
            }
        };
        if settled {
            return self.write(stored).await;
        }
        if expired {
            time_out_wait(stored, wait.timeout_seconds.unwrap_or_default(), &now());
            return self.write(stored).await;
        }
        Ok(Step::Idle)
    }

    /// Consume the event this wait waits for, if one has been delivered.
    ///
    /// The store returns the event this operation already consumed when a
    /// stopped replica consumed it without recording it, so recovery never
    /// consumes a second one.
    ///
    /// An event goes to the earliest-registered wait that can take it, so
    /// this wait may find the event it waits for held back for an earlier
    /// wait that nobody has evaluated since the event arrived. Reading THIS
    /// wait must still bring it up to date, so the holder is brought forward
    /// first ([`Self::serve_holders`]) and the consume is tried again.
    async fn consume_event(
        &self,
        stored: &mut StoredOperation,
        event: &str,
        correlation: Option<&str>,
        expiry: Option<chrono::DateTime<chrono::Utc>>,
        schema: Option<&Value>,
    ) -> OpResult<bool> {
        let before = expiry.map(wait_event_timestamp);
        let matching = WaitEventMatch {
            event_name: event,
            correlation,
            received_before: before.as_deref(),
        };
        let mut consumed = self.take_event(&stored.record.id, matching).await?;
        if consumed.is_none() && self.serve_holders(&stored.record.id, matching).await? {
            consumed = self.take_event(&stored.record.id, matching).await?;
        }
        let Some(row) = consumed else {
            return Ok(false);
        };
        self.probe(DispatchPoint::EventConsumed, &stored.record.id, 1).await?;
        let payload: Value = serde_json::from_str(&row.payload)
            .map_err(|err| internal("stored wait event payload", err))?;
        let now = now();
        stored.push_receipt(OperationReceiptKind::EventConsumed, &row.event_id, 1, &now);
        stored.push_event(
            OperationEventKind::EventConsumed,
            &now,
            Some(1),
            None,
            Some(format!(
                "consumed event '{}' ({})",
                row.event_name, row.event_id
            )),
        );
        settle_validated(stored, schema, Some(payload), &now);
        Ok(true)
    }

    /// Claim (or read back) the event `operation_id` consumes
    /// ([`TaskWaitEventStore::consume`]).
    async fn take_event(
        &self,
        operation_id: &str,
        matching: WaitEventMatch<'_>,
    ) -> OpResult<Option<WaitEventRow>> {
        self.backend
            .wait_events(self.tenant_ctx)
            .consume(
                self.task_id,
                operation_id,
                matching,
                &wait_event_timestamp(chrono::Utc::now()),
            )
            .await
            .map_err(|err| internal("consume wait event", err))
    }

    /// Bring forward, one at a time, the earlier-registered waits that hold
    /// back the event `operation_id` waits for
    /// ([`TaskWaitEventStore::holder`]) — and the waits that already claimed
    /// a matching event but have not recorded it
    /// ([`TaskWaitEventStore::unrecorded_consumer`]) — until none does or
    /// none can move now. Returns whether any holder moved, so the caller's consume is
    /// worth trying again.
    ///
    /// Bounded twice: by [`MAX_OPERATION_WAIT_DEPTH`] (a holder brought
    /// forward from here is itself an operation brought up to date, as
    /// [`Self::follow_operation`] does) and by [`MAX_HOLDER_ROUNDS`] holders
    /// per read. Neither bound loses anything: the progress driver brings
    /// every unsettled wait forward on its own.
    ///
    /// A holder that cannot be brought forward (its own read fails) does not
    /// fail the read of THIS wait, whose state is still accurate: it is
    /// logged, this wait stays waiting, and the holder's next read or the
    /// progress driver retries it.
    async fn serve_holders(
        &self,
        operation_id: &str,
        matching: WaitEventMatch<'_>,
    ) -> OpResult<bool> {
        if self.depth >= MAX_OPERATION_WAIT_DEPTH {
            return Ok(false);
        }
        let deeper = OperationContext::for_known_task(
            self.state,
            self.tenant_ctx,
            self.task_id,
            self.depth + 1,
            self.backend.clone(),
        );
        let mut moved = false;
        for _ in 0..MAX_HOLDER_ROUNDS {
            let events = self.backend.wait_events(self.tenant_ctx);
            let holder = match events
                .holder(self.task_id, operation_id, matching)
                .await
                .map_err(|err| internal("find the wait holding an event", err))?
            {
                Some(holder) => Some(holder),
                // No wait holds a matching event back, but one may have
                // claimed it without recording it yet (another replica is
                // between the two writes, or stopped there): bring it
                // forward too, so this read returns with the event served.
                None => events
                    .unrecorded_consumer(self.task_id, operation_id, matching)
                    .await
                    .map_err(|err| internal("find a wait's unrecorded consumption", err))?,
            };
            let Some(holder_id) = holder else {
                break;
            };
            let Some(holder) = self.store.load(&holder_id).await? else {
                break;
            };
            let revision = holder.record.revision;
            match deeper.advance(holder, None).await {
                Ok(advanced) if advanced.record.revision != revision => moved = true,
                // The holder cannot move now (an in-doubt step it must wait
                // out): the event stays held for it.
                Ok(_) => break,
                Err(failure) => {
                    tracing::warn!(
                        operation_id,
                        holder = %holder_id,
                        error = ?failure,
                        "could not bring forward the earlier wait holding this wait's event"
                    );
                    break;
                }
            }
        }
        Ok(moved)
    }

    /// Settle a wait on another operation from that operation's record,
    /// bringing it up to date first (to a bounded depth).
    async fn follow_operation(
        &self,
        stored: &mut StoredOperation,
        awaited_id: &str,
        expiry: Option<chrono::DateTime<chrono::Utc>>,
        schema: Option<&Value>,
    ) -> OpResult<bool> {
        let awaited = self.reload(awaited_id).await?;
        let awaited =
            if self.depth < MAX_OPERATION_WAIT_DEPTH && !awaited.record.status.is_settled() {
                let deeper = OperationContext::for_known_task(
                    self.state,
                    self.tenant_ctx,
                    self.task_id,
                    self.depth + 1,
                    self.backend.clone(),
                );
                deeper.advance(awaited, None).await?
            } else {
                awaited
            };
        if let (Some(expiry), Some(settled_at)) = (expiry, awaited.record.settled_at.as_deref()) {
            let settled_at = chrono::DateTime::parse_from_rfc3339(settled_at)
                .map_err(|err| internal("awaited operation settled_at", err))?
                .with_timezone(&chrono::Utc);
            if settled_at > expiry {
                // The awaited operation settled after this wait gave up.
                return Ok(false);
            }
        }
        Ok(settle_operation_wait(
            stored,
            &awaited.record,
            schema,
            &now(),
        ))
    }

    /// A pending human-response wait: find the feedback request an in-doubt
    /// dispatch raised, honour a live claim, or raise it — unless the wait
    /// already timed out, which raises nothing.
    async fn step_human_pending(
        &self,
        stored: &mut StoredOperation,
        wait: &WaitOperationRequest,
        question: &str,
        options: &[String],
    ) -> OpResult<Step> {
        let expiry = wait_expiry(stored, wait.timeout_seconds)
            .map_err(|err| internal("wait timeout", err))?;
        let expired = expiry.is_some_and(|expiry| expiry <= chrono::Utc::now());
        if let Some(claim) = stored.dispatch_claim.clone() {
            let nonce = stored.effect_nonce.clone().ok_or_else(|| {
                internal(
                    "stored operation",
                    format!(
                        "{} holds a feedback claim without its nonce",
                        stored.record.id
                    ),
                )
            })?;
            if let Some(found) =
                self.raised_feedback(&stored.record.id, Some(&nonce)).await?.first()
            {
                // The claimed dispatch raised its request before its replica
                // stopped: that request IS the attempt (and, if the wait has
                // timed out meanwhile, the running step withdraws it).
                self.bind_feedback(stored, found.id, claim.attempt);
                return self.write(stored).await;
            }
            let live = claim_is_live(&claim, chrono::Utc::now())
                .map_err(|err| internal("dispatch claim", err))?;
            if live && !expired {
                return Ok(Step::Idle);
            }
            if expired {
                // Asking now would ask a question nobody waits for. A raise
                // still in flight on the claim's holder finds the wait settled
                // and its request is withdrawn as an orphan (`cleanup`).
                stored.dispatch_claim = None;
                time_out_wait(stored, wait.timeout_seconds.unwrap_or_default(), &now());
                return self.write(stored).await;
            }
            return self
                .raise_feedback(stored, question, options, expiry, claim.attempt, nonce)
                .await;
        }
        if expired {
            time_out_wait(stored, wait.timeout_seconds.unwrap_or_default(), &now());
            return self.write(stored).await;
        }
        let nonce = uuid::Uuid::new_v4().to_string();
        self.raise_feedback(stored, question, options, expiry, 1, nonce).await
    }

    /// Claim the dispatch (stamping its nonce), raise the feedback request on
    /// the task's channel, and record it.
    ///
    /// A wait with a timeout raises a request that EXPIRES with it
    /// (`expiresAt`, and the timeout as its human-readable `timeout`): the
    /// person sees how long the question is open, and an answer given after
    /// that is refused by the feedback API as an answer to an expired request
    /// — never accepted and then silently dropped.
    async fn raise_feedback(
        &self,
        stored: &mut StoredOperation,
        question: &str,
        options: &[String],
        expiry: Option<chrono::DateTime<chrono::Utc>>,
        attempt: u32,
        nonce: String,
    ) -> OpResult<Step> {
        stored.effect_nonce = Some(nonce.clone());
        stored.dispatch_claim = Some(new_claim(
            attempt,
            claim_owner(),
            chrono::Utc::now(),
            self.state.config.operation_dispatch_lease,
        ));
        stored.push_event(
            OperationEventKind::DispatchClaimed,
            &now(),
            Some(attempt),
            None,
            None,
        );
        if !self.store.swap(stored).await? {
            return Ok(Step::Lost);
        }
        self.probe(DispatchPoint::Claimed, &stored.record.id, attempt).await?;
        let request = ah_rest_api_contract::CreateFeedbackRequest {
            feedback_type: if options.is_empty() {
                ah_rest_api_contract::FeedbackType::Question
            } else {
                ah_rest_api_contract::FeedbackType::Options
            },
            question: question.to_string(),
            options: (!options.is_empty()).then(|| {
                options
                    .iter()
                    .map(|option| ah_rest_api_contract::FeedbackOption {
                        id: option.clone(),
                        label: option.clone(),
                        description: None,
                        attachments: None,
                    })
                    .collect()
            }),
            attachments: None,
            context: Some(json!({
                FEEDBACK_OPERATION_KEY: stored.record.id,
                "sdk.operationKey": stored.record.key,
                FEEDBACK_NONCE_KEY: nonce,
            })),
            session_id: None,
            content_dir: None,
            timeout: expiry.map(|expiry| {
                let created = parse_instant(&stored.record.created_at).unwrap_or(expiry);
                format!("{}s", (expiry - created).num_seconds().max(0))
            }),
            expires_at: expiry.map(feedback_timestamp),
            origin: None,
        };
        let raised = crate::handlers::feedback::create_task_feedback(
            self.state,
            self.tenant_ctx,
            self.task_id,
            &request,
        )
        .await;
        if raised.is_ok() {
            self.probe(DispatchPoint::EffectPerformed, &stored.record.id, attempt).await?;
        }
        match raised {
            Ok((record, _origin)) => {
                self.bind_feedback(stored, record.id, attempt);
                self.write(stored).await
            }
            // In doubt: the request row may exist. The claim (and its nonce)
            // stays, so the next touch finds it before raising another.
            Err(err @ (ServerError::Internal(_) | ServerError::Database(_))) => Err(err.into()),
            Err(err) => {
                let now = now();
                stored.dispatch_claim = None;
                let detail = format!("the feedback request could not be raised: {err}");
                stored.settle(
                    OperationStatus::Failed,
                    Some(ContractError::new(
                        ContractErrorCode::DispatchFailed,
                        detail.clone(),
                    )),
                    &now,
                );
                stored.push_event(
                    OperationEventKind::DispatchFailed,
                    &now,
                    Some(attempt),
                    None,
                    Some(detail),
                );
                self.write(stored).await
            }
        }
    }

    fn bind_feedback(
        &self,
        stored: &mut StoredOperation,
        feedback_id: FeedbackRequestId,
        attempt: u32,
    ) {
        let now = now();
        stored.dispatch_claim = None;
        stored.record.attempts = attempt;
        stored.record.status = OperationStatus::Running;
        stored.push_receipt(
            OperationReceiptKind::FeedbackRequested,
            &feedback_id.to_string(),
            attempt,
            &now,
        );
        stored.push_event(
            OperationEventKind::FeedbackRequested,
            &now,
            Some(attempt),
            None,
            Some(format!(
                "raised feedback request {feedback_id} on the task's channel"
            )),
        );
    }

    /// The feedback request a human-response wait is bound to.
    fn bound_feedback(stored: &StoredOperation) -> Option<i64> {
        stored
            .receipt(
                OperationReceiptKind::FeedbackRequested,
                stored.record.attempts,
            )
            .and_then(|receipt| receipt.reference.parse().ok())
    }

    /// Feedback requests of this task raised for `operation_id` (and, when
    /// given, under `nonce`), lowest id first. The stamp is server-written:
    /// a session can read a raised request's context, but a request planted
    /// with the same stamp is created after the real one and so never sorts
    /// first.
    async fn raised_feedback(
        &self,
        operation_id: &str,
        nonce: Option<&str>,
    ) -> OpResult<Vec<ah_local_db::FeedbackRequestRecord>> {
        let filter = FeedbackRequestFilter {
            task_id: Some(self.task_id.to_string()),
            ..FeedbackRequestFilter::default()
        };
        let mut raised: Vec<_> = self
            .backend
            .feedback
            .feedback_store(self.tenant_ctx)
            .list(&filter)
            .await
            .map_err(|err| internal("list feedback requests", err))?
            .into_iter()
            .filter(|record| {
                let context = record.context.as_ref();
                context.and_then(|context| context.get(FEEDBACK_OPERATION_KEY))
                    == Some(&Value::String(operation_id.to_string()))
                    && nonce.is_none_or(|nonce| {
                        context.and_then(|context| context.get(FEEDBACK_NONCE_KEY))
                            == Some(&Value::String(nonce.to_string()))
                    })
            })
            .collect();
        raised.sort_by_key(|record| record.id.0);
        Ok(raised)
    }

    /// Read a running human-response wait's feedback request, and settle the
    /// wait if it was answered in time.
    ///
    /// "In time" is the request's own `answered_at` against the wait's
    /// expiry — never `updated_at`, which delivery bookkeeping rewrites after
    /// the answer. A request that expires with its wait (`raise_feedback`)
    /// cannot be answered after that instant (the feedback store refuses
    /// it), so a late answer only arises from a request answered outside the
    /// feedback API's answer path; it is reported as [`HumanAnswer::Late`].
    async fn collect_answer(
        &self,
        stored: &mut StoredOperation,
        expiry: Option<chrono::DateTime<chrono::Utc>>,
        schema: Option<&Value>,
    ) -> OpResult<HumanAnswer> {
        let Some(feedback_id) = Self::bound_feedback(stored) else {
            return Err(internal(
                "stored operation",
                format!(
                    "running human-response wait {} names no feedback request",
                    stored.record.id
                ),
            ));
        };
        let record = self
            .backend
            .feedback
            .feedback_store(self.tenant_ctx)
            .get(FeedbackRequestId(feedback_id))
            .await
            .map_err(|err| internal("read feedback request", err))?;
        self.answer_from(stored, feedback_id, record, expiry, schema)
    }

    /// Decide a human-response wait from the state of its feedback request.
    fn answer_from(
        &self,
        stored: &mut StoredOperation,
        feedback_id: i64,
        record: Option<ah_local_db::FeedbackRequestRecord>,
        expiry: Option<chrono::DateTime<chrono::Utc>>,
        schema: Option<&Value>,
    ) -> OpResult<HumanAnswer> {
        let now = now();
        let Some(record) = record else {
            let error = ContractError::new(
                ContractErrorCode::ExecutionFailed,
                format!("feedback request {feedback_id} no longer exists"),
            );
            stored.settle(OperationStatus::Failed, Some(error), &now);
            stored.push_event(OperationEventKind::Failed, &now, None, None, None);
            return Ok(HumanAnswer::Settled);
        };
        match record.status {
            FeedbackStatus::Pending => Ok(HumanAnswer::Open(Box::new(record))),
            FeedbackStatus::Answered => {
                if let (Some(expiry), Some(answered_at)) = (expiry, record.answered_at.as_deref()) {
                    let answered = crate::feedback_channels::parse_feedback_timestamp(answered_at)
                        .map_err(|err| internal("feedback answered_at", err))?;
                    if answered > expiry {
                        return Ok(HumanAnswer::Late);
                    }
                }
                settle_validated(stored, schema, record.response.clone(), &now);
                Ok(HumanAnswer::Settled)
            }
            status @ (FeedbackStatus::Expired | FeedbackStatus::Withdrawn) => {
                if expiry.is_some_and(|expiry| expiry <= chrono::Utc::now()) {
                    // The wait withdrew it on its way to timing out (or it
                    // expired at the same instant): the wait times out. The
                    // withdrawal may have been made by another replica (or
                    // pass) whose own write then lost to this one; the
                    // timeout this write records carries it all the same.
                    if status == FeedbackStatus::Withdrawn {
                        Self::note_withdrawn(stored, feedback_id);
                    }
                    return Ok(HumanAnswer::Late);
                }
                let error = ContractError::new(
                    ContractErrorCode::ExecutionFailed,
                    format!("feedback request {feedback_id} was {status} without an answer"),
                );
                stored.settle(OperationStatus::Failed, Some(error), &now);
                stored.push_event(OperationEventKind::Failed, &now, None, None, None);
                Ok(HumanAnswer::Settled)
            }
        }
    }

    /// Record, once, that a timed-out wait's question was withdrawn. Whoever
    /// withdrew it — this request, or a replica or pass racing it for the
    /// same timeout whose write lost — the wait's event log says so exactly
    /// once.
    fn note_withdrawn(stored: &mut StoredOperation, feedback_id: i64) {
        let noted = stored
            .events
            .iter()
            .any(|event| event.kind == OperationEventKind::FeedbackWithdrawn);
        if !noted {
            stored.push_event(
                OperationEventKind::FeedbackWithdrawn,
                &now(),
                Some(stored.record.attempts),
                None,
                Some(format!(
                    "withdrew feedback request {feedback_id}: the wait timed out unanswered"
                )),
            );
        }
    }

    /// Close the open question of a human-response wait that reached its
    /// timeout, and settle the wait from what that decided.
    ///
    /// The withdrawal is conditional on the request still being pending, so
    /// it and a person's answer are ordered by the database: either the
    /// question is withdrawn first (taken off its channel, and any later
    /// answer refused) and the wait times out, or the answer landed first and
    /// is the wait's result. Returns whether the wait settled here; `false`
    /// leaves the timeout to the caller.
    async fn retire_question(
        &self,
        stored: &mut StoredOperation,
        open: ah_local_db::FeedbackRequestRecord,
        expiry: Option<chrono::DateTime<chrono::Utc>>,
        schema: Option<&Value>,
    ) -> OpResult<bool> {
        let feedback_id = open.id.0;
        match crate::feedback_channels::withdraw(&self.backend.feedback, self.tenant_ctx, open)
            .await
        {
            Ok(_) => {
                tracing::info!(
                    operation_id = %stored.record.id,
                    feedback_id,
                    "withdrew the question of a human-response wait that timed out"
                );
                Self::note_withdrawn(stored, feedback_id);
                Ok(false)
            }
            // Refused: the request is no longer pending — answered or
            // withdrawn concurrently. Its current state decides.
            Err(refusal) => {
                let record = self
                    .backend
                    .feedback
                    .feedback_store(self.tenant_ctx)
                    .get(FeedbackRequestId(feedback_id))
                    .await
                    .map_err(|err| internal("read feedback request", err))?;
                if record.as_ref().is_some_and(|record| record.is_pending()) {
                    return Err(internal("withdraw timed-out question", refusal));
                }
                Ok(
                    match self.answer_from(stored, feedback_id, record, expiry, schema)? {
                        HumanAnswer::Settled => true,
                        HumanAnswer::Late | HumanAnswer::Open(_) => false,
                    },
                )
            }
        }
    }

    // -- Orphans --------------------------------------------------------------

    /// After every decision: stop orphaned sessions, and withdraw feedback
    /// requests a human-response wait raised that are not (or no longer) its
    /// execution.
    async fn cleanup(&self, stored: &StoredOperation, snapshot: &TaskSnapshot) -> OpResult<()> {
        let marked = if is_execution_kind(stored.record.kind) {
            self.mark_interrupted_sessions(stored, snapshot).await?
        } else {
            Vec::new()
        };
        if is_session_like(stored.record.kind) {
            self.stop_orphans(stored, snapshot, &marked).await?;
        }
        if stored.record.kind == OperationKind::Wait && stored.effect_nonce.is_some() {
            self.withdraw_orphan_feedback(stored).await?;
        }
        Ok(())
    }

    /// Stop every live session that carries this operation's labels but is
    /// not its execution ([`is_orphan`]).
    ///
    /// Runs after every decision about an operation, SETTLED ones included: a
    /// replica that stalled past its claim's lease can create its session
    /// after the operation was settled by the takeover's session or by a
    /// cancel, and stop before it learns it lost. The next read of the
    /// operation, on whichever replica, stops that session; the periodic
    /// sweep ([`sweep_orphaned_sessions`]) stops it if nobody reads.
    /// Record as failed every still-live session whose run the operation
    /// recorded as interrupted (an `execution_interrupted` event naming it),
    /// so it does not read as running. Returns the sessions it marked.
    ///
    /// Runs after the decision is durable, never before: see
    /// [`Self::settle`]. Every read and pass repeats it, so a server that
    /// stopped between recording the interruption and marking the session
    /// leaves it to the next one; a session already ended is left alone.
    async fn mark_interrupted_sessions(
        &self,
        stored: &StoredOperation,
        snapshot: &TaskSnapshot,
    ) -> OpResult<Vec<String>> {
        let mut marked: Vec<String> = Vec::new();
        for event in &stored.events {
            let Some(session_id) = event.session_id.as_deref() else {
                continue;
            };
            if event.kind == OperationEventKind::ExecutionInterrupted
                && snapshot.session(session_id).is_some()
                && snapshot.is_live(session_id)
                && !marked.iter().any(|done| done == session_id)
            {
                mark_interrupted(self.state, self.backend.session_store.as_ref(), session_id)
                    .await?;
                marked.push(session_id.to_string());
            }
        }
        Ok(marked)
    }

    async fn stop_orphans(
        &self,
        stored: &StoredOperation,
        snapshot: &TaskSnapshot,
        marked: &[String],
    ) -> OpResult<()> {
        let candidates: Vec<&str> = snapshot
            .sessions
            .iter()
            .filter(|session| {
                session.task.labels.get(OPERATION_LABEL) == Some(&stored.record.id)
                    && !marked.iter().any(|id| id == &session.id)
                    && is_orphan(stored, &session.id)
                    && snapshot.is_live(&session.id)
            })
            .map(|session| session.id.as_str())
            .collect();
        if candidates.is_empty() {
            return Ok(());
        }
        // `stored` was read BEFORE the snapshot, so a session the snapshot
        // shows may belong to an attempt dispatched since — by another
        // replica, which claimed it and is binding it now. Only a read of the
        // operation made after the snapshot can tell an orphan from that
        // attempt's execution: a session created before the snapshot was
        // created after its attempt's claim, which this read therefore sees.
        let Some(fresh) = self.store.load(&stored.record.id).await? else {
            return Ok(());
        };
        for session_id in candidates {
            if !is_orphan(&fresh, session_id) {
                continue;
            }
            tracing::warn!(
                operation_id = %stored.record.id,
                session_id = %session_id,
                "stopping a session that lost the race to execute its operation"
            );
            stop_execution(self.state, self.backend.session_store.as_ref(), session_id).await?;
        }
        Ok(())
    }

    /// Withdraw pending feedback requests raised for a human-response wait
    /// that are not its bound one — a stalled replica's duplicate — or all of
    /// them once the wait is settled (cancelled, timed out, failed).
    async fn withdraw_orphan_feedback(&self, stored: &StoredOperation) -> OpResult<()> {
        // A pending wait's request may be the one its claim is about to bind:
        // nothing is an orphan yet. A running wait keeps the request it is
        // bound to; a settled one needs none (an answered request is not
        // pending, so a success keeps its answer).
        let keep = match stored.record.status {
            OperationStatus::Pending => return Ok(()),
            OperationStatus::Running => Self::bound_feedback(stored),
            _ => None,
        };
        for record in self.raised_feedback(&stored.record.id, None).await? {
            if record.is_pending() && Some(record.id.0) != keep {
                tracing::info!(
                    operation_id = %stored.record.id,
                    feedback_id = record.id.0,
                    "withdrawing a feedback request its wait no longer needs"
                );
                crate::feedback_channels::withdraw(&self.backend.feedback, self.tenant_ctx, record)
                    .await?;
            }
        }
        Ok(())
    }

    /// Let a test hold or abandon the dispatch at one of its in-doubt points
    /// ([`crate::task_operations::OperationDispatchProbe`]). A no-op unless a
    /// probe is configured, which only the tests of those races do.
    #[cfg(feature = "test-support")]
    async fn probe(&self, point: DispatchPoint, operation_id: &str, attempt: u32) -> OpResult<()> {
        use crate::task_operations::DispatchProbeAction;
        let Some(probe) = self.state.config.operation_dispatch_probe.as_ref() else {
            return Ok(());
        };
        match probe.reached(point, operation_id, attempt).await {
            DispatchProbeAction::Continue => Ok(()),
            DispatchProbeAction::Abandon => Err(internal(
                "dispatch",
                format!(
                    "operation {operation_id} attempt {attempt} abandoned at {point:?}, as by a \
                     server that stopped there"
                ),
            )),
        }
    }

    #[cfg(not(feature = "test-support"))]
    async fn probe(
        &self,
        _point: DispatchPoint,
        _operation_id: &str,
        _attempt: u32,
    ) -> OpResult<()> {
        Ok(())
    }
}

/// What one dispatch of an attempt decided, once its session was created or
/// refused for a reason that leaves nothing in doubt.
enum DispatchOutcome {
    /// The session exists: bind it, with the execution contract it was
    /// admitted and launches under.
    Dispatched {
        session_id: String,
        contract: Option<String>,
    },
    /// Unfunded: the spend ceiling would not cover it. Nothing started.
    Deferred {
        error: ContractError,
        detail: String,
    },
    /// Unplaceable: no executor in the task's fleet satisfies its
    /// requirements. Nothing started.
    Blocked {
        error: ContractError,
        detail: String,
    },
    /// Refused for any other definite reason. Nothing started.
    Failed {
        error: ContractError,
        detail: String,
    },
}

impl DispatchOutcome {
    /// Write the decision into `stored`, releasing the attempt's claim.
    fn apply(&self, stored: &mut StoredOperation, attempt: u32, now: &str) {
        stored.dispatch_claim = None;
        match self {
            Self::Dispatched {
                session_id,
                contract,
            } => {
                stored.record.attempts = attempt;
                stored.record.session_id = Some(session_id.clone());
                stored.record.execution_contract = contract.clone();
                stored.record.status = OperationStatus::Running;
                stored.record.error = None;
                stored.record.settled_at = None;
                stored.push_receipt(
                    OperationReceiptKind::SessionDispatched,
                    session_id,
                    attempt,
                    now,
                );
                stored.push_event(
                    OperationEventKind::Dispatched,
                    now,
                    Some(attempt),
                    Some(session_id.clone()),
                    None,
                );
            }
            Self::Deferred { error, detail } => {
                stored.settle(OperationStatus::Deferred, Some(error.clone()), now);
                stored.push_event(
                    OperationEventKind::AdmissionDeferred,
                    now,
                    Some(attempt),
                    None,
                    Some(detail.clone()),
                );
            }
            Self::Blocked { error, detail } => {
                stored.settle(OperationStatus::Blocked, Some(error.clone()), now);
                stored.push_event(
                    OperationEventKind::PlacementBlocked,
                    now,
                    Some(attempt),
                    None,
                    Some(detail.clone()),
                );
            }
            Self::Failed { error, detail } => {
                stored.settle(OperationStatus::Failed, Some(error.clone()), now);
                stored.push_event(
                    OperationEventKind::DispatchFailed,
                    now,
                    Some(attempt),
                    None,
                    Some(detail.clone()),
                );
            }
        }
    }
}

/// What a human-response wait's feedback request says about the wait.
enum HumanAnswer {
    /// The wait settled (answered in time, or the request ended unanswered
    /// before the wait's timeout).
    Settled,
    /// The question is still open.
    Open(Box<ah_local_db::FeedbackRequestRecord>),
    /// The request ended after the wait's timeout — answered too late, or
    /// withdrawn by the wait itself as it gave up: the wait times out.
    Late,
}

/// The form feedback timestamps are written in (`expires_at`, compared by
/// the feedback store against its own millisecond UTC clock text).
fn feedback_timestamp(at: chrono::DateTime<chrono::Utc>) -> String {
    at.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

fn truncate(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_string();
    }
    let mut end = limit;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

/// The server-owned labels naming an operation's attempt on its session.
fn operation_labels(record: &OperationRecord, attempt: u32) -> HashMap<String, String> {
    HashMap::from([
        (OPERATION_LABEL.to_string(), record.id.clone()),
        (OPERATION_KEY_LABEL.to_string(), record.key.clone()),
        (OPERATION_ATTEMPT_LABEL.to_string(), attempt.to_string()),
    ])
}

/// The `spawnSession`-equivalent request an operation's attempt dispatches.
///
/// The operation's identity rides as SERVER-OWNED labels, which
/// `create_sub_session` applies after stripping the caller's labels — the
/// recovery path trusts them, so nothing but this function may write them.
/// An execution session additionally carries [`EXECUTION_LABEL`], which is
/// what makes an executor run the operation's program instead of an agent.
fn spawn_request(
    record: &OperationRecord,
    request: &CreateOperationRequest,
    attempt: u32,
) -> OpResult<SpawnSubSessionRequest> {
    let mut server_labels = operation_labels(record, attempt);
    let metadata = |input: Option<&Value>| {
        json!({
            "operation": {
                "id": record.id,
                "key": record.key,
                "input": input.cloned().unwrap_or(Value::Null),
            }
        })
    };
    Ok(match request {
        CreateOperationRequest::Session(session) => SpawnSubSessionRequest::for_operation(
            session.role.clone().unwrap_or_default(),
            session.prompt.clone().unwrap_or_default(),
            session.agent.clone(),
            session.parent_session_ids.clone(),
            metadata(session.input.as_ref()),
            session.timeout_minutes,
            session.output_schema.clone(),
            session.output_repair_attempts,
            session.requires.clone(),
            session.tier.clone(),
            server_labels,
        ),
        CreateOperationRequest::Script(script) => {
            server_labels.insert(EXECUTION_LABEL.to_string(), "script".to_string());
            SpawnSubSessionRequest::for_execution(
                "script",
                script
                    .description
                    .clone()
                    .unwrap_or_else(|| format!("Run script {}", script.asset.path)),
                script.parent_session_ids.clone(),
                metadata(script.input.as_ref()),
                effective_output_schema(request, record).cloned(),
                script.requires.clone(),
                server_labels,
            )
        }
        CreateOperationRequest::Workflow(workflow) => {
            server_labels.insert(EXECUTION_LABEL.to_string(), "workflow".to_string());
            SpawnSubSessionRequest::for_execution(
                "workflow",
                format!("Run registered workflow command {}", workflow.command),
                workflow.parent_session_ids.clone(),
                metadata(workflow.input.as_ref()),
                effective_output_schema(request, record).cloned(),
                workflow.requires.clone(),
                server_labels,
            )
        }
        CreateOperationRequest::Integration(_) | CreateOperationRequest::Wait(_) => {
            return Err(internal(
                "dispatch",
                format!(
                    "operation {} of kind {} has no session",
                    record.id, record.kind
                ),
            ));
        }
    })
}

fn typed_request(record: &OperationRecord) -> OpResult<CreateOperationRequest> {
    serde_json::from_value(record.request.clone())
        .map_err(|err| internal("stored operation request", err))
}

// ---------------------------------------------------------------------------
// Validation
// ---------------------------------------------------------------------------

/// Parse and check a create body. Nothing here touches storage; every refusal
/// happens before an intent is recorded, so a malformed request never leaves a
/// durable operation behind under its key.
fn parse_request(
    body: Value,
    executable: &[OperationKind],
) -> Result<CreateOperationRequest, ContractError> {
    let header = peek_operation_header(&body)?;
    if !executable.contains(&header.kind) {
        return Err(unsupported_kind(header.kind, executable));
    }
    // The infrastructure envelope is checked on the RAW body, before typed
    // parsing, for the same reason the task graph does: the refusal has to say
    // WHICH knob was reached for, as a policy violation rather than a parse
    // error about an unknown field.
    if let Some(object) = body.as_object() {
        for field in crate::task_graph::FORBIDDEN_NODE_FIELDS {
            if object.contains_key(*field) {
                return Err(ContractError::new(
                    ContractErrorCode::PolicyViolation,
                    format!(
                        "an operation may not name '{field}'. Operations inherit the task's \
                         infrastructure envelope; express what the work needs with `requires` \
                         and `tier`"
                    ),
                )
                .with_field(*field));
            }
        }
    }
    let request: CreateOperationRequest = serde_json::from_value(body).map_err(|err| {
        ContractError::new(
            ContractErrorCode::InvalidOperation,
            format!("operation request is malformed: {err}"),
        )
    })?;
    validate_request(&request)?;
    Ok(request)
}

/// Every check of a typed request that needs nothing but the request: its
/// identifiers, its kind's shape, its schemas and its input. A request a
/// workflow run builds for one of its nodes is held to exactly these, as a
/// request from the wire is.
fn validate_request(request: &CreateOperationRequest) -> Result<(), ContractError> {
    validate_identifier("key", request.key())?;
    if let Some(run_id) = request.scope().run_id.as_deref() {
        validate_identifier("scope.runId", run_id)?;
    }
    if let Some(revision) = request.scope().definition_revision.as_deref() {
        validate_identifier("scope.definitionRevision", revision)?;
    }
    match request {
        CreateOperationRequest::Session(session) => validate_session_shape(session)?,
        CreateOperationRequest::Script(script) => validate_script_shape(script)?,
        CreateOperationRequest::Workflow(workflow) => validate_workflow_shape(workflow)?,
        CreateOperationRequest::Integration(effect) => {
            validate_registered_name("action", &effect.action)?;
        }
        CreateOperationRequest::Wait(wait) => validate_wait_shape(wait)?,
    }
    validate_schemas(request)
}

/// Every kind's declared schemas compile, and its input satisfies its own
/// input schema.
fn validate_schemas(request: &CreateOperationRequest) -> Result<(), ContractError> {
    for (field, schema) in [
        ("inputSchema", request.input_schema()),
        ("outputSchema", request.output_schema()),
    ] {
        if let Some(schema) = schema {
            crate::output_schema::compile(schema).map_err(|err| {
                ContractError::new(
                    ContractErrorCode::SchemaInvalid,
                    format!("{field} is not a valid JSON Schema: {err}"),
                )
                .with_field(field)
            })?;
        }
    }
    if let Some(schema) = request.input_schema() {
        validate_input(schema, request.input())?;
    }
    Ok(())
}

fn validate_input(schema: &Value, input: Option<&Value>) -> Result<(), ContractError> {
    let input = input.cloned().unwrap_or(Value::Null);
    crate::output_schema::validate(schema, &input).map_err(|violations| {
        ContractError::new(
            ContractErrorCode::InputSchemaViolation,
            "the operation's input does not satisfy its inputSchema",
        )
        .with_field("input")
        .with_violations(contract_violations(violations))
    })
}

/// The checks of a session operation that need nothing but the request.
fn validate_session_shape(request: &SessionOperationRequest) -> Result<(), ContractError> {
    if request.adopt_session_id.is_some() {
        for (field, present) in [
            ("role", request.role.is_some()),
            ("prompt", request.prompt.is_some()),
            ("requires", !request.requires.is_empty()),
            ("tier", request.tier.is_some()),
            ("agent", request.agent.is_some()),
            ("timeoutMinutes", request.timeout_minutes.is_some()),
            (
                "outputRepairAttempts",
                request.output_repair_attempts.is_some(),
            ),
            ("parentSessionIds", !request.parent_session_ids.is_empty()),
        ] {
            if present {
                return Err(ContractError::new(
                    ContractErrorCode::InvalidOperation,
                    format!(
                        "an adopting operation binds an EXISTING session; '{field}' describes a \
                         session to launch and cannot accompany adoptSessionId"
                    ),
                )
                .with_field(field));
            }
        }
    } else {
        let role = request.role.as_deref().ok_or_else(|| {
            ContractError::new(
                ContractErrorCode::InvalidOperation,
                "a session operation needs a `role`",
            )
            .with_field("role")
        })?;
        validate_sub_session_role(role).map_err(|err| {
            ContractError::new(ContractErrorCode::InvalidOperation, err.to_string())
                .with_field("role")
        })?;
        if request.prompt.as_deref().is_none_or(|prompt| prompt.trim().is_empty()) {
            return Err(ContractError::new(
                ContractErrorCode::InvalidOperation,
                "a session operation needs a non-empty `prompt`",
            )
            .with_field("prompt"));
        }
        if request.agent.is_some() && request.tier.is_some() {
            // The same refusal admission makes (`resolve_envelope_agent`):
            // two answers to one question.
            return Err(ContractError::new(
                ContractErrorCode::InvalidOperation,
                "a session operation names either a tier or an agent, not both",
            )
            .with_field("agent"));
        }
        if let Some(agent) = request.agent.as_deref() {
            if ah_domain_types::AgentSoftware::from_str_flexible(agent).is_none() {
                return Err(ContractError::new(
                    ContractErrorCode::InvalidOperation,
                    format!("a session operation names an unknown agent '{agent}'"),
                )
                .with_field("agent"));
            }
        }
        if request.output_repair_attempts.is_some() && request.output_schema.is_none() {
            return Err(ContractError::new(
                ContractErrorCode::InvalidOperation,
                "outputRepairAttempts has no meaning without an outputSchema",
            )
            .with_field("outputRepairAttempts"));
        }
    }
    Ok(())
}

fn validate_timeout(timeout_seconds: Option<u64>) -> Result<(), ContractError> {
    if timeout_seconds
        .is_some_and(|seconds| seconds == 0 || seconds > MAX_EXECUTION_TIMEOUT_SECONDS)
    {
        return Err(ContractError::new(
            ContractErrorCode::InvalidOperation,
            format!("timeoutSeconds must be 1..={MAX_EXECUTION_TIMEOUT_SECONDS}"),
        )
        .with_field("timeoutSeconds"));
    }
    Ok(())
}

/// A script operation: its asset is pinned by the digest of the bytes it
/// carries (`asset_unavailable` when they differ), and its limits are sane.
fn validate_script_shape(request: &ScriptOperationRequest) -> Result<(), ContractError> {
    request.asset.verify()?;
    if request
        .description
        .as_deref()
        .is_some_and(|description| description.chars().count() > MAX_DESCRIPTION_CHARS)
    {
        return Err(ContractError::new(
            ContractErrorCode::InvalidOperation,
            format!("description is longer than {MAX_DESCRIPTION_CHARS} characters"),
        )
        .with_field("description"));
    }
    validate_timeout(request.timeout_seconds)
}

fn validate_workflow_shape(request: &WorkflowOperationRequest) -> Result<(), ContractError> {
    validate_registered_name("command", &request.command)?;
    if request.args.len() > MAX_WORKFLOW_ARGS
        || request
            .args
            .iter()
            .any(|arg| arg.len() > MAX_WORKFLOW_ARG_BYTES || arg.contains('\0'))
    {
        return Err(ContractError::new(
            ContractErrorCode::InvalidOperation,
            format!(
                "args must be at most {MAX_WORKFLOW_ARGS} arguments of at most \
                 {MAX_WORKFLOW_ARG_BYTES} bytes, with no NUL"
            ),
        )
        .with_field("args"));
    }
    validate_timeout(request.timeout_seconds)
}

fn validate_wait_shape(request: &WaitOperationRequest) -> Result<(), ContractError> {
    if request
        .timeout_seconds
        .is_some_and(|seconds| seconds == 0 || seconds > MAX_WAIT_TIMEOUT_SECONDS)
    {
        return Err(ContractError::new(
            ContractErrorCode::InvalidOperation,
            format!("timeoutSeconds must be 1..={MAX_WAIT_TIMEOUT_SECONDS}"),
        )
        .with_field("timeoutSeconds"));
    }
    match &request.until {
        WaitUntil::Deadline { at } => {
            chrono::DateTime::parse_from_rfc3339(at).map_err(|err| {
                ContractError::new(
                    ContractErrorCode::InvalidOperation,
                    format!("until.at '{at}' is not an RFC 3339 instant: {err}"),
                )
                .with_field("until.at")
            })?;
        }
        WaitUntil::Event { event, correlation } => {
            validate_identifier("until.event", event)?;
            if let Some(correlation) = correlation {
                validate_identifier("until.correlation", correlation)?;
            }
        }
        WaitUntil::Operation { operation_id } => {
            if !is_operation_id(operation_id) {
                return Err(ContractError::new(
                    ContractErrorCode::InvalidOperation,
                    format!("until.operationId '{operation_id}' is not an operation id"),
                )
                .with_field("until.operationId"));
            }
        }
        WaitUntil::HumanResponse { question, options } => {
            if question.trim().is_empty() || question.chars().count() > MAX_QUESTION_CHARS {
                return Err(ContractError::new(
                    ContractErrorCode::InvalidOperation,
                    format!("until.question must be 1..={MAX_QUESTION_CHARS} characters"),
                )
                .with_field("until.question"));
            }
            let mut seen = std::collections::HashSet::new();
            if options.len() > MAX_WAIT_OPTIONS
                || options.iter().any(|option| {
                    option.trim().is_empty() || option.chars().count() > 200 || !seen.insert(option)
                })
            {
                return Err(ContractError::new(
                    ContractErrorCode::InvalidOperation,
                    format!(
                        "until.options must be at most {MAX_WAIT_OPTIONS} distinct, non-empty \
                         options of at most 200 characters"
                    ),
                )
                .with_field("until.options"));
            }
        }
    }
    Ok(())
}

/// The refusal of an adoption whose session is another operation's execution.
fn already_bound(session_id: &str) -> ContractError {
    ContractError::new(
        ContractErrorCode::SessionNotAdoptable,
        format!("session '{session_id}' is already the execution of another operation"),
    )
    .with_field("adoptSessionId")
}

/// The checks of a session operation that need the task: the tier must
/// resolve inside the task's envelope, and an adopted session must be
/// adoptable.
fn validate_session_against_task(
    state: &AppState,
    task_id: &str,
    operation_id: &str,
    request: &SessionOperationRequest,
    snapshot: &TaskSnapshot,
) -> Result<(), ContractError> {
    if let Some(session_id) = request.adopt_session_id.as_deref() {
        let session = snapshot.session(session_id).ok_or_else(|| {
            ContractError::new(
                ContractErrorCode::SessionNotAdoptable,
                format!("session '{session_id}' is not a session of this task"),
            )
            .with_field("adoptSessionId")
        })?;
        let role = session.task.labels.get("sdk.role").map(String::as_str).unwrap_or("");
        if validate_sub_session_role(role).is_err() {
            return Err(ContractError::new(
                ContractErrorCode::SessionNotAdoptable,
                format!(
                    "session '{session_id}' is not SDK-spawned work (it has no sub-session role); \
                     only sessions started through spawnSession or a task graph can be adopted"
                ),
            )
            .with_field("adoptSessionId"));
        }
        // A session started FOR another operation is that operation's, bound
        // or not. Whether some operation already BINDS it is decided by the
        // database when this operation is inserted bound (`create_operation`),
        // not by a read here that nothing would serialize with the insert.
        if session
            .task
            .labels
            .get(OPERATION_LABEL)
            .is_some_and(|owner| owner != operation_id)
        {
            return Err(already_bound(session_id));
        }
        return Ok(());
    }
    if request.tier.is_some() {
        let template = snapshot.sessions.first().map(|session| &session.agent);
        resolve_envelope_agent(
            state,
            task_id,
            None,
            request.tier.as_deref(),
            template,
            "operation",
            "startOperation",
        )
        .map_err(|err| {
            ContractError::new(ContractErrorCode::PolicyViolation, err.to_string())
                .with_field("tier")
        })?;
    }
    Ok(())
}

/// What an operation pins at creation, for the kinds that run something:
/// the script's bytes, the registered command's program, the registered
/// action's configuration. Registrations are checked here too — a request
/// naming nothing registered is `not_registered`, an input the registration's
/// own contract refuses is `input_schema_violation` — so nothing is recorded
/// for work that could never run.
///
/// A registered workflow command resolves where it will run: in this server's
/// configuration when its own executor runs executions, and on a hosted
/// deployment among the organization's executors ([`pin_hosted_workflow`]).
async fn pin_execution(
    state: &AppState,
    tenant_ctx: &TenantContext,
    task_id: &str,
    request: &CreateOperationRequest,
) -> OpResult<Option<PinnedExecution>> {
    pin_execution_checked(state, tenant_ctx, task_id, request, true).await
}

/// [`pin_execution`], optionally without holding the request's input to the
/// registration's input schema — for a workflow run that resolves a
/// registered command's pin when the run is admitted, long before the input
/// of the node that invokes it is known.
async fn pin_execution_checked(
    state: &AppState,
    tenant_ctx: &TenantContext,
    task_id: &str,
    request: &CreateOperationRequest,
    check_input: bool,
) -> OpResult<Option<PinnedExecution>> {
    let registry = &state.config.operations;
    Ok(match request {
        CreateOperationRequest::Script(script) => Some(PinnedExecution {
            name: script.asset.path.clone(),
            digest: script.asset.digest.clone(),
            interpreter: Some(script.asset.interpreter.as_str().to_string()),
            idempotent: script.idempotent,
            output_schema: None,
        }),
        CreateOperationRequest::Workflow(workflow) if !executes_locally(state) => {
            Some(pin_hosted_workflow(state, tenant_ctx, task_id, workflow, check_input).await?)
        }
        CreateOperationRequest::Workflow(workflow) => {
            let command = registry.workflow_command(&workflow.command)?;
            if let Some(schema) = command.input_schema.as_ref().filter(|_| check_input) {
                validate_input(schema, workflow.input.as_ref())?;
            }
            Some(command.pin(&workflow.command)?)
        }
        CreateOperationRequest::Integration(effect) => {
            let action = registry.integration_action(&effect.action)?;
            if let Some(schema) = action.input_schema.as_ref() {
                validate_input(schema, effect.input.as_ref())?;
            }
            Some(action.pin(&effect.action))
        }
        CreateOperationRequest::Session(_) | CreateOperationRequest::Wait(_) => None,
    })
}

/// Pin a `workflow` operation's command among the organization's executors
/// (`specs/Graph-Workflows.md`, "Operation executions on an organization's
/// executor"): the executors of the task's fleet register their own commands
/// and advertise them with their programs' digests, and the operation pins
/// the digest the task's own executor advertises — else the first other
/// executor of the fleet that registers the command and could be placed the
/// execution (it satisfies the task's requirements). A command none of them
/// registers is `not_registered`, naming the commands they do register.
///
/// The server's own `[operations.workflow-commands]` is not consulted: its
/// programs would be files on the server and its registry the operator's, and
/// a hosted deployment refuses to start with one.
async fn pin_hosted_workflow(
    state: &AppState,
    tenant_ctx: &TenantContext,
    task_id: &str,
    workflow: &ah_rest_api_contract::workflow::WorkflowOperationRequest,
    check_input: bool,
) -> OpResult<PinnedExecution> {
    let fleet = crate::handlers::sdk::hosted_task_fleet(state, tenant_ctx, task_id).await?;
    let programs = crate::hosted_placement::advertised_operation_programs(
        state,
        tenant_ctx,
        &fleet.query(&[]),
    )
    .await?;
    let mut registered = std::collections::BTreeSet::new();
    for (executor_id, feature) in programs {
        let commands = crate::hosted_placement::advertised_workflow_commands(&feature);
        registered.extend(commands.keys().cloned());
        let Some(command) = commands.get(&workflow.command) else {
            continue;
        };
        let pin = ah_executor_control_proto::workflow_pin(&workflow.command, &command.digest);
        let required = crate::placement::effective_requirements(
            &fleet.task_requires,
            &[crate::hosted_placement::operation_program_requirement(
                Some(&pin),
                None,
            )],
        );
        let query = crate::hosted_placement::PlacementQuery {
            required_executor: Some(&executor_id),
            ..fleet.query(&required)
        };
        if crate::hosted_placement::choose_executor(state, tenant_ctx, &query)
            .await?
            .is_err()
        {
            continue;
        }
        if let Some(schema) = command.input_schema.as_ref().filter(|_| check_input) {
            validate_input(schema, workflow.input.as_ref())?;
        }
        return Ok(crate::operation_registry::pin_advertised(
            &workflow.command,
            command,
        ));
    }
    Err(ContractError::new(
        ContractErrorCode::NotRegistered,
        format!(
            "no executor of this task's fleet registers a workflow command named '{}'; an \
             organization registers workflow commands in its executors' own configuration \
             (the enrollment's operations-config)",
            workflow.command
        ),
    )
    .with_field("command")
    .with_supported(registered.into_iter().collect())
    .into())
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

fn with_etag(status: StatusCode, etag: &str, body: impl serde::Serialize) -> OpResult<Response> {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::ETAG,
        HeaderValue::from_str(etag).map_err(|err| internal("invalid ETag", err))?,
    );
    Ok((status, headers, Json(body)).into_response())
}

fn checked_operation_id(operation_id: &str) -> Result<(), ContractError> {
    if is_operation_id(operation_id) {
        Ok(())
    } else {
        Err(not_found(operation_id))
    }
}

/// The `409` for a key already naming an operation created from other input.
fn key_conflict(
    key: &str,
    existing: &StoredOperation,
    requested_digest: String,
) -> OperationFailure {
    let id = existing.record.id.clone();
    let mut error = ContractError::new(
        ContractErrorCode::OperationKeyConflict,
        format!(
            "key '{key}' already names operation {id}, created from different input; use a new \
             key for different work"
        ),
    )
    .with_field("key")
    .with_operation(id);
    error.context.existing_input_digest = Some(existing.record.input_digest.clone());
    error.context.requested_input_digest = Some(requested_digest);
    error.into()
}

/// `POST /api/v1/tasks/{taskId}/operations` — start (or replay) an operation.
///
/// `201` with `disposition: created` the first time a key is used; `200` with
/// `disposition: existing` and the SAME record for every retry with the same
/// input; `409 operation_key_conflict` for the same key with different input.
/// A placement or budget refusal is still `201`: the intent is durable, the
/// operation is `blocked`/`deferred`, and `resume` re-attempts it.
pub async fn create_operation(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(sdk): Extension<SdkAuthContext>,
    State(state): State<AppState>,
    Path(task_id): Path<String>,
    Json(body): Json<Value>,
) -> Result<Response, OperationFailure> {
    ensure_sdk_task(&sdk, &task_id)?;
    require_mutating_role(&sdk, "startOperation")?;
    // A kind this deployment can never execute has no record to replay, so it
    // is refused at once.
    let request = parse_request(body, &deployment_kinds(&state))?;
    if let Some(run_id) = request.scope().run_id.as_deref().filter(|id| is_workflow_run_id(id)) {
        // A workflow run's node operations are the run's own: only the run
        // creates them, and records the run's nested-workflow path on them
        // ([`StoredOperation::nesting`]). One created ahead of the run by
        // another caller would carry that caller's path into the node.
        return Err(ContractError::new(
            ContractErrorCode::PolicyViolation,
            format!(
                "scope.runId '{run_id}' names a workflow run; a run's operations are created \
                 only by the run"
            ),
        )
        .with_field("scope.runId")
        .into());
    }
    let ctx = OperationContext::new(&state, &tenant_ctx, &task_id).await?;
    let creator = OperationCreator {
        caller: OperationCaller {
            role: sdk.role.clone(),
            subject: sdk.subject.clone(),
        },
        nesting: caller_nesting(&state, &tenant_ctx, &task_id, sdk.origin.as_ref()).await?,
    };
    let (disposition, stored) = start_operation_in(&ctx, creator, request).await?;
    let etag = stored.etag();
    let status = match disposition {
        OperationDisposition::Created => StatusCode::CREATED,
        OperationDisposition::Existing => StatusCode::OK,
    };
    let id = stored.record.id.clone();
    let mut response = with_etag(
        status,
        &etag,
        CreateOperationResponse {
            disposition,
            operation: stored.record,
        },
    )?;
    if disposition == OperationDisposition::Created {
        if let Ok(location) =
            HeaderValue::from_str(&format!("/api/v1/tasks/{task_id}/operations/{id}"))
        {
            response.headers_mut().insert(header::LOCATION, location);
        }
    }
    Ok(response)
}

/// Answer a create that named an operation which already exists: `409` for
/// different input, otherwise the same record as a replay — brought up to
/// date first (settled or not), because the replay may be the call that finds
/// a dispatch a stopped server left in doubt, or the session of one that lost
/// the race to record it.
async fn replay(
    ctx: &OperationContext<'_>,
    existing: StoredOperation,
    key: &str,
    requested_digest: String,
) -> OpResult<(OperationDisposition, StoredOperation)> {
    if existing.record.input_digest != requested_digest {
        return Err(key_conflict(key, &existing, requested_digest));
    }
    let existing = ctx.advance(existing, None).await?;
    Ok((OperationDisposition::Existing, existing))
}

/// Start (or replay) one operation in `ctx`'s task, on behalf of `caller`:
/// the ONE admission every operation goes through — a program's request from
/// the wire ([`create_operation`]) and a workflow run's node
/// ([`TaskOperations::start`]) alike. The request is validated, refused if its
/// kind cannot run here now, pinned, recorded exclusively, and brought as far
/// forward as it can go.
fn start_operation_in<'s>(
    ctx: &'s OperationContext<'s>,
    creator: OperationCreator,
    request: CreateOperationRequest,
) -> futures::future::BoxFuture<'s, OpResult<(OperationDisposition, StoredOperation)>> {
    Box::pin(start_operation_inline(ctx, creator, request))
}

async fn start_operation_inline(
    ctx: &OperationContext<'_>,
    creator: OperationCreator,
    request: CreateOperationRequest,
) -> OpResult<(OperationDisposition, StoredOperation)> {
    let (state, tenant_ctx, task_id) = (ctx.state, ctx.tenant_ctx, ctx.task_id);
    validate_request(&request)?;
    let normalized = normalize_request(&request)?;
    let id = operation_id(task_id, request.scope(), request.key());

    if let Some(existing) = ctx.store.load(&id).await? {
        return replay(ctx, existing, request.key(), normalized.digest).await;
    }
    // Whether an execution can be placed right now depends on which of the
    // organization's executors are connected, so it is decided only for a
    // NEW record: a retry of a recorded operation (above) is answered from
    // its record even while no capable executor is connected, as the
    // idempotency contract requires.
    let executable = executable_kinds(state, tenant_ctx, task_id).await?;
    if !executable.contains(&request.kind()) {
        return Err(unsupported_kind(request.kind(), &executable).into());
    }

    let snapshot = ctx.snapshot().await?;
    match &request {
        CreateOperationRequest::Session(session) => {
            validate_session_against_task(state, task_id, &id, session, &snapshot)?;
        }
        CreateOperationRequest::Wait(WaitOperationRequest {
            until: WaitUntil::Operation {
                operation_id: awaited,
            },
            ..
        }) => {
            // A wait names an operation that already exists in this task, so
            // waits form no cycle and none waits forever on nothing.
            if awaited == &id || ctx.store.load(awaited).await?.is_none() {
                return Err(not_found(awaited).with_field("until.operationId").into());
            }
        }
        _ => {}
    }
    let pinned = pin_execution(state, tenant_ctx, task_id, &request).await?;

    let created_at = now();
    let mut stored = new_stored_operation(
        &request,
        &id,
        task_id,
        normalized,
        pinned,
        creator,
        &created_at,
    );
    let adopted = match &request {
        CreateOperationRequest::Session(session) => session.adopt_session_id.clone(),
        _ => None,
    };
    if let Some(adopt) = adopted.as_deref() {
        // Adoption starts nothing, so it is recorded WITH the intent, in the
        // one insert below: the binding is then a column under a unique index,
        // and of two requests adopting one session (on any replicas, under any
        // keys) the database records exactly one. A read of the existing
        // bindings followed by the insert could not decide that — nothing
        // would serialize the read with the other request's insert.
        ctx.adopt(&mut stored, adopt, &snapshot);
        stored.record.execution_contract = ctx.session_contract(adopt).await?;
        ctx.settle(&mut stored, &request, &snapshot).await?;
    }
    let digest = stored.record.input_digest.clone();
    match ctx.store.create(&mut stored).await? {
        Created::Inserted => {}
        // Another request recorded this key between our read and our insert.
        // Its operation is authoritative; answer as a replay of it.
        Created::Existing(existing) => {
            return replay(ctx, *existing, request.key(), digest).await;
        }
        Created::SessionBound(holder) => {
            let adopt = adopted.as_deref().unwrap_or_default();
            tracing::debug!(
                operation_id = %id,
                session_id = adopt,
                holder = %holder,
                "adoption refused: the session is already bound"
            );
            return Err(already_bound(adopt).into());
        }
        Created::LimitReached => {
            return Err(limit_reached().into());
        }
    }

    let stored = ctx.advance(stored, Some(&snapshot)).await?;
    Ok((OperationDisposition::Created, stored))
}

fn limit_reached() -> ContractError {
    ContractError::new(
        ContractErrorCode::OperationLimitExceeded,
        format!("this task already holds {MAX_OPERATIONS_PER_TASK} operations"),
    )
}

/// The record of a new operation's intent, before it is inserted.
fn new_stored_operation(
    request: &CreateOperationRequest,
    id: &str,
    task_id: &str,
    normalized: crate::task_operations::NormalizedRequest,
    pinned: Option<PinnedExecution>,
    creator: OperationCreator,
    created_at: &str,
) -> StoredOperation {
    let mut stored = StoredOperation {
        store_version: STORE_VERSION,
        record: OperationRecord {
            contract_version: request.contract_version(),
            id: id.to_string(),
            task_id: task_id.to_string(),
            key: request.key().to_string(),
            scope: request.scope().clone(),
            kind: request.kind(),
            status: OperationStatus::Pending,
            input_digest: normalized.digest,
            request: normalized.value,
            revision: 0,
            attempts: 0,
            session_id: None,
            execution_contract: None,
            result: None,
            error: None,
            receipts: Vec::new(),
            pinned,
            created_by: creator.caller,
            created_at: created_at.to_string(),
            updated_at: created_at.to_string(),
            settled_at: None,
        },
        events: Vec::new(),
        dispatch_claim: None,
        next_event_seq: 0,
        stored_revision: None,
        execution_report: None,
        effect_nonce: None,
        nesting: creator.nesting,
    };
    stored.push_event(
        OperationEventKind::IntentRecorded,
        created_at,
        None,
        None,
        None,
    );
    stored
}

/// Load one operation and bring it up to date.
///
/// A SETTLED operation is brought up to date too: nothing about it can move,
/// but a session that lost the race to execute it may have been created after
/// it settled, by a replica that stalled past its claim and then stopped, and
/// every read is a chance to stop that session ([`OperationContext::stop_orphans`]).
async fn load_reconciled(
    ctx: &OperationContext<'_>,
    operation_id: &str,
) -> OpResult<StoredOperation> {
    checked_operation_id(operation_id)?;
    let stored = ctx.reload(operation_id).await?;
    ctx.advance(stored, None).await
}

/// `GET /api/v1/tasks/{taskId}/operations/{operationId}`.
pub async fn read_operation(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(sdk): Extension<SdkAuthContext>,
    State(state): State<AppState>,
    Path((task_id, operation_id)): Path<(String, String)>,
) -> Result<Response, OperationFailure> {
    ensure_sdk_task(&sdk, &task_id)?;
    let ctx = OperationContext::new(&state, &tenant_ctx, &task_id).await?;
    let stored = load_reconciled(&ctx, &operation_id).await?;
    let etag = stored.etag();
    with_etag(StatusCode::OK, &etag, stored.record)
}

/// Filters for `GET /operations`.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListOperationsQuery {
    #[serde(default)]
    run_id: Option<String>,
    #[serde(default)]
    status: Option<OperationStatus>,
}

/// `GET /api/v1/tasks/{taskId}/operations` — every operation of the task,
/// each brought up to date (and its orphans stopped) against ONE observation
/// of the task's sessions (a step that writes observes afresh for its next
/// step).
///
/// The status filter applies AFTER that, so an operation is listed by the
/// status it has now, not the one it was stored with.
pub async fn list_operations(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(sdk): Extension<SdkAuthContext>,
    State(state): State<AppState>,
    Path(task_id): Path<String>,
    Query(query): Query<ListOperationsQuery>,
) -> Result<Response, OperationFailure> {
    ensure_sdk_task(&sdk, &task_id)?;
    let ctx = OperationContext::new(&state, &tenant_ctx, &task_id).await?;
    let stored = ctx.store.list(query.run_id.as_deref()).await?;
    let mut operations = Vec::with_capacity(stored.len());
    let shared = if stored.is_empty() {
        None
    } else {
        Some(ctx.snapshot().await?)
    };
    for operation in stored {
        // The shared observation serves the first step of every operation;
        // one that writes observes afresh for its next step.
        let operation = ctx.advance(operation, shared.as_ref()).await?;
        if query.status.is_none_or(|status| operation.record.status == status) {
            operations.push(operation.record);
        }
    }
    Ok(Json(OperationList { operations }).into_response())
}

/// `?timeoutMs=` for `wait`.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WaitQuery {
    #[serde(default)]
    timeout_ms: Option<u64>,
}

/// `GET /api/v1/tasks/{taskId}/operations/{operationId}/wait` — hold the
/// request until the operation is SETTLED (terminal, blocked or deferred) or
/// the timeout passes, then return its record.
///
/// A timeout is not an error: the record comes back with whatever status it
/// has, and a client waits again. Holding a request open costs a socket, not
/// an agent process, and holds no lock: each poll re-reads the database.
pub async fn wait_operation(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(sdk): Extension<SdkAuthContext>,
    State(state): State<AppState>,
    Path((task_id, operation_id)): Path<(String, String)>,
    Query(query): Query<WaitQuery>,
) -> Result<Response, OperationFailure> {
    ensure_sdk_task(&sdk, &task_id)?;
    let timeout =
        Duration::from_millis(query.timeout_ms.unwrap_or(DEFAULT_WAIT_MILLIS).min(MAX_WAIT_MILLIS));
    let deadline = tokio::time::Instant::now() + timeout;
    let ctx = OperationContext::new(&state, &tenant_ctx, &task_id).await?;
    loop {
        let stored = load_reconciled(&ctx, &operation_id).await?;
        if stored.record.status.is_settled() || tokio::time::Instant::now() >= deadline {
            let etag = stored.etag();
            return with_etag(StatusCode::OK, &etag, stored.record);
        }
        tokio::time::sleep(
            WAIT_POLL_INTERVAL.min(deadline.saturating_duration_since(tokio::time::Instant::now())),
        )
        .await;
    }
}

/// `GET /api/v1/tasks/{taskId}/operations/{operationId}/events`.
pub async fn operation_events(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(sdk): Extension<SdkAuthContext>,
    State(state): State<AppState>,
    Path((task_id, operation_id)): Path<(String, String)>,
) -> Result<Response, OperationFailure> {
    ensure_sdk_task(&sdk, &task_id)?;
    let ctx = OperationContext::new(&state, &tenant_ctx, &task_id).await?;
    let stored = load_reconciled(&ctx, &operation_id).await?;
    Ok(Json(OperationEventList {
        operation_id: stored.record.id,
        events: stored.events,
    })
    .into_response())
}

/// Check `If-Match` for a lifecycle mutation.
fn require_if_match(headers: &HeaderMap, stored: &StoredOperation) -> Result<(), ContractError> {
    let current = stored.etag();
    let Some(if_match) = headers.get(header::IF_MATCH).and_then(|value| value.to_str().ok()) else {
        return Err(ContractError::new(
            ContractErrorCode::PreconditionFailed,
            format!(
                "lifecycle actions require an If-Match header (the operation's ETag, currently \
                 {current}, or *)"
            ),
        )
        .with_operation(stored.record.id.clone()));
    };
    if if_match_satisfied(if_match, &current) {
        Ok(())
    } else {
        Err(ContractError::new(
            ContractErrorCode::PreconditionFailed,
            format!(
                "If-Match {} does not match the operation's current ETag {current}",
                if_match.trim()
            ),
        )
        .with_operation(stored.record.id.clone()))
    }
}

/// `POST /api/v1/tasks/{taskId}/operations/{operationId}/cancel`.
///
/// Settles the operation `cancelled` and stops its execution if it has one
/// (withdrawing a human-response wait's feedback request). A terminal
/// operation cannot be cancelled after the fact — that would rewrite a
/// success or failure — and answers `409 invalid_lifecycle_transition`.
///
/// The cancel is recorded (by compare-and-swap) BEFORE anything is stopped,
/// so a cancel that loses to a concurrent change stops nothing. A dispatch in
/// flight on another replica loses its own swap to this one and then stops
/// the session it created as an orphan (or records the receipt of the effect
/// it performed).
pub async fn cancel_operation(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(sdk): Extension<SdkAuthContext>,
    State(state): State<AppState>,
    Path((task_id, operation_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, OperationFailure> {
    ensure_sdk_task(&sdk, &task_id)?;
    require_mutating_role(&sdk, "cancelOperation")?;
    checked_operation_id(&operation_id)?;
    let ctx = OperationContext::new(&state, &tenant_ctx, &task_id).await?;
    let stored = cancel_operation_in(&ctx, &operation_id, &sdk.role, Some(&headers)).await?;
    let etag = stored.etag();
    with_etag(StatusCode::OK, &etag, stored.record)
}

/// Cancel one operation of `ctx`'s task on behalf of `role` — the lifecycle
/// action of [`cancel_operation`], and what a workflow run does to an
/// operation of a node it no longer needs. `if_match` is the request's
/// precondition; an internal cancel has none.
fn cancel_operation_in<'s>(
    ctx: &'s OperationContext<'s>,
    operation_id: &'s str,
    role: &'s str,
    if_match: Option<&'s HeaderMap>,
) -> futures::future::BoxFuture<'s, OpResult<StoredOperation>> {
    Box::pin(cancel_operation_inline(ctx, operation_id, role, if_match))
}

async fn cancel_operation_inline(
    ctx: &OperationContext<'_>,
    operation_id: &str,
    role: &str,
    if_match: Option<&HeaderMap>,
) -> OpResult<StoredOperation> {
    let state = ctx.state;
    let operation_id = operation_id.to_string();
    for _ in 0..MAX_SWAP_ROUNDS {
        let mut stored = ctx.reload(&operation_id).await?;
        if let Some(headers) = if_match {
            require_if_match(headers, &stored)?;
        }
        let request = typed_request(&stored.record)?;

        // Fold in what already happened first: an execution that finished
        // before the cancel arrived is a finished operation, not a cancelled
        // one. A dispatch in doubt is resolved by label here WITHOUT
        // dispatching — cancelling must never be the thing that starts work.
        let snapshot = ctx.snapshot().await?;
        if stored.record.status == OperationStatus::Running
            && is_session_like(stored.record.kind)
            && ctx.settle(&mut stored, &request, &snapshot).await?
            && !ctx.store.swap(&mut stored).await?
        {
            continue;
        }
        if !cancel_allowed(stored.record.status) {
            return Err(ContractError::new(
                ContractErrorCode::InvalidLifecycleTransition,
                format!(
                    "operation {operation_id} is already {}; only an unfinished operation can be \
                     cancelled",
                    stored.record.status
                ),
            )
            .with_operation(operation_id)
            .into());
        }
        let now = now();
        if stored.record.status == OperationStatus::Pending {
            if let Some(claim) = stored.dispatch_claim.take() {
                if is_session_like(stored.record.kind) {
                    if let Some(session_id) = snapshot.recovered(&stored.record.id, claim.attempt) {
                        stored.record.attempts = claim.attempt;
                        stored.record.session_id = Some(session_id.clone());
                        stored.push_receipt(
                            OperationReceiptKind::SessionRecovered,
                            &session_id,
                            claim.attempt,
                            &now,
                        );
                    }
                }
            }
        }
        stored.push_event(
            OperationEventKind::CancelRequested,
            &now,
            None,
            stored.record.session_id.clone(),
            None,
        );
        let error = ContractError::new(
            ContractErrorCode::Cancelled,
            format!("cancelled through the operation lifecycle by role '{role}'"),
        );
        stored.settle(OperationStatus::Cancelled, Some(error), &now);
        stored.push_event(
            OperationEventKind::Cancelled,
            &now,
            None,
            stored.record.session_id.clone(),
            None,
        );
        if !ctx.store.swap(&mut stored).await? {
            continue;
        }
        // Observe AFTER the cancel is durable. A dispatch that was in flight
        // when the decision above was made may have created its session since;
        // either it is in this observation and is stopped here, or it was
        // created later, and its replica — whose own write now loses to this
        // one — stops it, or the next read or sweep does if that replica
        // stopped too.
        let settled = ctx.snapshot().await?;
        if let Some(session_id) = stored.record.session_id.as_deref() {
            if settled.is_live(session_id) {
                stop_execution(state, state.session_store.as_ref(), session_id).await?;
            }
        }
        ctx.cleanup(&stored, &settled).await?;
        return Ok(stored);
    }
    Err(contention(&operation_id))
}

/// Stop a session that is executing an operation.
///
/// The controller is asked to stop the process when one exists; the
/// `cancelled` status EVENT is what makes the outcome durable either way,
/// because the event log — not the session row — is what every observer reads
/// first ([`observe_task_sessions`]).
async fn stop_execution(
    state: &AppState,
    session_store: &dyn SessionStore,
    session_id: &str,
) -> OpResult<()> {
    if let Some(controller) = state.task_controller.as_ref() {
        if let Err(error) = controller.cancel_task(session_id).await {
            tracing::warn!(session_id, %error, "operation cancel: the task controller could not stop the session");
        }
    }
    session_store
        .add_session_event(
            session_id,
            SessionEvent::status(
                SessionStatus::Cancelled,
                chrono::Utc::now().timestamp_millis() as u64,
            ),
        )
        .await
        .map_err(|err| internal("record session cancellation", err))
}

/// Record an execution session whose executor stopped renewing its lease as
/// failed (`execution_interrupted`). The controller is asked to stop it too,
/// in case the run is on this replica's executor and only stalled: a stalled
/// run must not finish after its operation moved on.
async fn mark_interrupted(
    state: &AppState,
    session_store: &dyn SessionStore,
    session_id: &str,
) -> OpResult<()> {
    if let Some(controller) = state.task_controller.as_ref() {
        if let Err(error) = controller.cancel_task(session_id).await {
            tracing::debug!(session_id, %error, "interrupted execution: nothing to stop on this replica");
        }
    }
    session_store
        .add_session_event(
            session_id,
            SessionEvent::log(
                ah_rest_api_contract::SessionLogLevel::Warn,
                "execution_interrupted: the executor stopped renewing this run's lease before it \
                 reported an outcome"
                    .to_string(),
                None,
                chrono::Utc::now().timestamp_millis() as u64,
            ),
        )
        .await
        .map_err(|err| internal("record interrupted execution", err))?;
    session_store
        .add_session_event(
            session_id,
            SessionEvent::status(
                SessionStatus::Failed,
                chrono::Utc::now().timestamp_millis() as u64,
            ),
        )
        .await
        .map_err(|err| internal("record interrupted execution", err))
}

/// One pass of the orphan sweep: stop every live session, of any task of any
/// organization, that carries an operation's server-owned label but is not
/// that operation's execution ([`is_orphan`]). Returns how many it stopped.
///
/// The read paths stop the orphans of the operation they read
/// ([`OperationContext::stop_orphans`]); this pass exists for the orphan whose
/// operation nobody reads. Its source is a replica that stalled past its
/// dispatch claim and then stopped right after creating its session: by then
/// the operation was settled by the takeover's session or by a cancel, and the
/// replica that would have stopped the session itself is gone. Every replica
/// runs this pass ([`spawn_orphan_sweeper`]) — the controller pattern of
/// `specs/Durable-Execution-State-and-HA.md` §3, a startup pass and a periodic
/// pass, with no leader: stopping is idempotent and the predicate is
/// re-evaluated against the database on every pass, so two replicas sweeping
/// at once stop each orphan at most twice and never stop an execution.
///
/// It reads from the session side, because orphans are exactly the live
/// sessions carrying an operation label — a small set — while operations
/// accumulate. Everything runs on the background database and session store
/// — on hosted PostgreSQL the product background login,
/// `ah_session_delivery_worker`, never a signed request transaction: it lists
/// every organization's sessions and appends their status events through the
/// worker authority it already holds, and reads each candidate's operation
/// through its one SELECT policy on `task_operations`, which admits only
/// operations past `pending` — and of them only the identifying, status and
/// bound-session columns, never the document ([`TaskOperationSweepReader`]). Each lookup
/// names the session's own organization, so a session only ever resolves to
/// an operation of the organization it belongs to.
pub async fn sweep_orphaned_sessions(state: &AppState) -> anyhow::Result<usize> {
    let session_store = state.background_session_store.as_ref();
    let candidates = TaskOperationSweepReader::new(state.background_db.as_ref())
        .live_sessions_labelled(OPERATION_LABEL)
        .await?;
    if candidates.is_empty() {
        return Ok(0);
    }
    // The stored status can lag the event log, which is what a stop writes;
    // the latest status EVENT decides, exactly as the read paths read it.
    let ids: Vec<String> = candidates.iter().map(|session| session.session_id.clone()).collect();
    let mut events = session_store.get_session_events_batch(&ids).await?;
    let mut stopped = 0;
    let mut failures = Vec::new();
    for session in &candidates {
        let ended = events
            .remove(&session.session_id)
            .and_then(|events| crate::handlers::tasks::latest_session_status(&events))
            .is_some_and(|status| status.is_terminal());
        if ended {
            continue;
        }
        // One candidate's failure must not shield the others from the pass.
        match sweep_one(state, session_store, session).await {
            Ok(true) => stopped += 1,
            Ok(false) => {}
            Err(error) => failures.push(format!("{}: {error:#}", session.session_id)),
        }
    }
    if failures.is_empty() {
        Ok(stopped)
    } else {
        Err(anyhow::anyhow!(
            "orphan sweep stopped {stopped} session(s) but could not decide or stop {}: {}",
            failures.len(),
            failures.join("; ")
        ))
    }
}

/// Decide one labelled live session, and stop it if it is an orphan.
async fn sweep_one(
    state: &AppState,
    session_store: &dyn SessionStore,
    session: &LabelledSession,
) -> anyhow::Result<bool> {
    let (org_id, operation_id, session_id) =
        (&session.org_id, &session.label_value, &session.session_id);
    // Validated before it reaches SQL: on PostgreSQL the organization column
    // is a uuid, and a session row naming anything else is not one this
    // server wrote.
    let org_id = TenantId::new(org_id)?;
    let Some(operation) = TaskOperationSweepReader::new(state.background_db.as_ref())
        .find_past_pending(org_id.as_str(), operation_id)
        .await?
    else {
        // Still `pending` (its labelled session may be the one recovery binds
        // next), or gone with its task: nothing here to decide.
        return Ok(false);
    };
    if !is_swept_orphan(
        &operation.status,
        operation.session_id.as_deref(),
        session_id,
    ) {
        return Ok(false);
    }
    tracing::warn!(
        operation_id = %operation.operation_id,
        session_id = %session_id,
        "orphan sweep: stopping a session that lost the race to execute its operation"
    );
    stop_execution(state, session_store, session_id)
        .await
        .map_err(|failure| anyhow::anyhow!("{failure:?}"))?;
    Ok(true)
}

/// Run [`sweep_orphaned_sessions`] once at startup and then every
/// [`crate::config::ServerConfig::operation_orphan_sweep_interval`], for the
/// life of the server. A failed pass is logged and the next one retries.
pub fn spawn_orphan_sweeper(state: AppState) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(state.config.operation_orphan_sweep_interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            // The first tick completes at once: that is the startup pass.
            ticker.tick().await;
            match sweep_orphaned_sessions(&state).await {
                Ok(0) => {}
                Ok(stopped) => tracing::info!(stopped, "orphan sweep stopped operation sessions"),
                Err(error) => tracing::warn!(error = %error, "orphan sweep failed; retrying"),
            }
        }
    })
}

// ---------------------------------------------------------------------------
// The progress driver
// ---------------------------------------------------------------------------

/// What one pass of [`drive_unsettled_operations`] did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ProgressReport {
    /// Unsettled operations the pass looked at.
    pub examined: usize,
    /// Operations the pass moved (a write of its own landed).
    pub advanced: usize,
}

/// How many operations one page of a progress pass reads.
const PROGRESS_PAGE: usize = 256;

/// One pass of the operation progress driver: bring every unsettled
/// operation, of every task of every organization, as far forward as it can
/// go now — exactly what a read of it would do.
///
/// Reading an operation advances it ([`OperationContext::advance`]), but
/// nothing may wait for a client to read: a wait's deadline and timeout, a
/// buffered event and the wait registered first for it, the human-response
/// question that must close when its wait times out, a dispatch claim a
/// stopped replica left, an execution whose executor stopped renewing its
/// lease and an effect whose answer was lost all become due on their own.
/// Every replica runs this pass ([`spawn_progress_driver`]) — the controller
/// pattern of `specs/Durable-Execution-State-and-HA.md` §3, with no leader:
/// every write it makes is the same compare-and-swap a request makes, every
/// effect it performs is claimed first with a lease, an event is consumed
/// by one conditional update that serves the earliest-registered wait, and a
/// question is withdrawn only while it is still pending. Two replicas passing
/// at once, or a pass racing a request, therefore converge: the loser of
/// each write re-reads and finds the work done.
///
/// The pass has two halves with two authorities, as the hosted
/// organization-deletion sweeper and the executor auto-stop pass have
/// (`specs/Hosted-Tenant-Isolation.md`, `org_deletion_jobs` and
/// `instance_leases`):
///
/// 1. **A read-only scan across organizations**, on the background database
///    ([`TaskOperationSweepReader::unsettled_after`]): which operations of
///    which task of which organization are unsettled. On a real-hosted
///    deployment that is the product background login, which reads
///    `task_operations` through one SELECT-only policy over unsettled rows
///    and writes nothing anywhere in this pass.
/// 2. **Every write on the request database, signed for the operation's own
///    organization** ([`OperationBackend::for_request`] under that
///    organization's [`TenantContext`]): the operation is advanced exactly
///    as a request of that organization reading it would advance it — it may
///    dispatch a session, perform an effect, raise or withdraw a question,
///    consume an event — under the forced tenant floor, so the pass can never
///    write another organization's rows.
///
/// One operation's failure never shields the others from the pass.
pub async fn drive_unsettled_operations(state: &AppState) -> anyhow::Result<ProgressReport> {
    let backend = OperationBackend::for_request(state);
    let reader = TaskOperationSweepReader::new(state.background_db.as_ref());
    let mut report = ProgressReport::default();
    let mut failures = Vec::new();
    let mut after: Option<UnsettledOperation> = None;
    loop {
        let page = reader.unsettled_after(after.as_ref(), PROGRESS_PAGE).await?;
        for operation in &page {
            report.examined += 1;
            match drive_one(state, &backend, operation).await {
                Ok(true) => report.advanced += 1,
                Ok(false) => {}
                Err(error) => failures.push(format!(
                    "{} (task {}, organization {}): {error:#}",
                    operation.operation_id, operation.task_id, operation.org_id
                )),
            }
        }
        if page.len() < PROGRESS_PAGE {
            break;
        }
        after = page.last().cloned();
    }
    if failures.is_empty() {
        Ok(report)
    } else {
        Err(anyhow::anyhow!(
            "operation progress pass advanced {} of {} operation(s) but could not advance {}: {}",
            report.advanced,
            report.examined,
            failures.len(),
            failures.join("; ")
        ))
    }
}

/// Advance one unsettled operation, with request authority for its own
/// organization. Returns whether it moved.
async fn drive_one(
    state: &AppState,
    backend: &OperationBackend,
    operation: &UnsettledOperation,
) -> anyhow::Result<bool> {
    // Validated before it reaches SQL: on PostgreSQL the organization column
    // is a uuid, and a row naming anything else is not one this server wrote.
    let tenant = TenantContext::new(TenantId::new(&operation.org_id)?);
    let ctx =
        OperationContext::for_known_task(state, &tenant, &operation.task_id, 0, backend.clone());
    let stored = ctx
        .store
        .load(&operation.operation_id)
        .await
        .map_err(|failure| anyhow::anyhow!("{failure:?}"))?;
    // Settled (or gone with its task) since it was listed: nothing to do.
    let Some(stored) = stored.filter(|stored| !stored.record.status.is_settled()) else {
        return Ok(false);
    };
    if unclaimed_intent_is_fresh(&stored, state.config.operation_dispatch_lease)? {
        return Ok(false);
    }
    let before = stored.record.revision;
    let advanced = ctx
        .advance(stored, None)
        .await
        .map_err(|failure| anyhow::anyhow!("{failure:?}"))?;
    Ok(advanced.record.revision != before)
}

/// Whether `stored` is a `pending` intent nobody has claimed yet that was
/// recorded (or returned to `pending` by a resume or reconcile) less than one
/// dispatch lease ago.
///
/// The request that records an intent performs its first step itself, at
/// once — it claims the dispatch, raises the question, registers the wait —
/// and answers with what that step did. A pass that got there first would
/// make that request find its own work claimed by someone else and answer
/// `pending`. So a pass leaves a fresh unclaimed intent to its request, and
/// takes over only one that stayed unclaimed for a whole lease: its request
/// stopped before claiming. (A claimed intent needs no such grace: its lease
/// already says when it may be taken over.)
fn unclaimed_intent_is_fresh(stored: &StoredOperation, lease: Duration) -> anyhow::Result<bool> {
    if stored.record.status != OperationStatus::Pending || stored.dispatch_claim.is_some() {
        return Ok(false);
    }
    let touched = parse_instant(&stored.record.updated_at).map_err(anyhow::Error::msg)?;
    let lease = chrono::Duration::from_std(lease).unwrap_or(chrono::Duration::MAX);
    Ok(touched.checked_add_signed(lease).is_none_or(|until| chrono::Utc::now() < until))
}

/// Run [`drive_unsettled_operations`] once at startup and then every
/// [`crate::config::ServerConfig::operation_progress_interval`], for the life
/// of the server. A failed pass is logged and the next one retries.
pub fn spawn_progress_driver(state: AppState) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(state.config.operation_progress_interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            // The first tick completes at once: that is the startup pass.
            ticker.tick().await;
            match drive_unsettled_operations(&state).await {
                Ok(report) if report.advanced > 0 => tracing::debug!(
                    examined = report.examined,
                    advanced = report.advanced,
                    "operation progress pass advanced operations"
                ),
                Ok(_) => {}
                Err(error) => {
                    tracing::warn!(error = %error, "operation progress pass failed; retrying")
                }
            }
            // Then the workflow runs those operations belong to: a run whose
            // operations settled moves on to its next nodes, round, gate and
            // outcome with nobody reading it (GW4).
            match crate::handlers::workflow_runs::drive_unsettled_runs(&state).await {
                Ok(report) if report.advanced > 0 => tracing::debug!(
                    examined = report.examined,
                    advanced = report.advanced,
                    "workflow run pass advanced runs"
                ),
                Ok(_) => {}
                Err(error) => {
                    tracing::warn!(error = %error, "workflow run pass failed; retrying")
                }
            }
        }
    })
}

/// `POST /api/v1/tasks/{taskId}/operations/{operationId}/resume`.
///
/// Re-attempts admission for a `deferred` (budget) operation or one `blocked`
/// for placement — work that was refused before anything started and may fit
/// now. A failed operation is NOT resumable: outward work defaults to no
/// automatic retry, and re-running it is a decision for a new key. An
/// operation blocked on an AMBIGUOUS effect is not resumable either; it is
/// `reconcile`d.
pub async fn resume_operation(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(sdk): Extension<SdkAuthContext>,
    State(state): State<AppState>,
    Path((task_id, operation_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, OperationFailure> {
    ensure_sdk_task(&sdk, &task_id)?;
    require_mutating_role(&sdk, "resumeOperation")?;
    checked_operation_id(&operation_id)?;
    let ctx = OperationContext::new(&state, &tenant_ctx, &task_id).await?;
    for _ in 0..MAX_SWAP_ROUNDS {
        let mut stored = ctx.reload(&operation_id).await?;
        require_if_match(&headers, &stored)?;
        if !resume_allowed(&stored) {
            let hint = if reconcile_allowed(&stored) {
                "; it is blocked on an ambiguous effect, which is resolved with reconcile"
            } else {
                ""
            };
            return Err(ContractError::new(
                ContractErrorCode::InvalidLifecycleTransition,
                format!(
                    "operation {operation_id} is {}; only a deferred operation or one blocked \
                     for placement can be resumed{hint}",
                    stored.record.status
                ),
            )
            .with_operation(operation_id)
            .into());
        }
        stored.record.status = OperationStatus::Pending;
        stored.record.error = None;
        stored.record.settled_at = None;
        stored.push_event(
            OperationEventKind::Resumed,
            &now(),
            None,
            None,
            Some(format!("resumed by role '{}'", sdk.role)),
        );
        if !ctx.store.swap(&mut stored).await? {
            continue;
        }
        let stored = ctx.advance(stored, None).await?;
        let etag = stored.etag();
        return with_etag(StatusCode::OK, &etag, stored.record);
    }
    Err(contention(&operation_id))
}

/// `POST /api/v1/tasks/{taskId}/operations/{operationId}/reconcile` — resolve
/// an operation `blocked` on an ambiguous effect.
///
/// The caller has established, outside Agent Harbor, whether the effect
/// happened. `performed` settles the operation `succeeded` with the stated
/// result (validated against its output schema; a result it refuses records
/// nothing); `notPerformed` returns it to `pending`, so the effect — an
/// integration request, a script run — is attempted once more. The decision
/// is a receipt naming the role that made it. Requires the operation's ETag.
pub async fn reconcile_operation(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(sdk): Extension<SdkAuthContext>,
    State(state): State<AppState>,
    Path((task_id, operation_id)): Path<(String, String)>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Result<Response, OperationFailure> {
    ensure_sdk_task(&sdk, &task_id)?;
    require_mutating_role(&sdk, "reconcileOperation")?;
    checked_operation_id(&operation_id)?;
    let decision: ReconcileOperationRequest = serde_json::from_value(body).map_err(|err| {
        ContractError::new(
            ContractErrorCode::InvalidOperation,
            format!("reconcile request is malformed: {err}"),
        )
        .with_field("outcome")
    })?;
    let ctx = OperationContext::new(&state, &tenant_ctx, &task_id).await?;
    for _ in 0..MAX_SWAP_ROUNDS {
        let mut stored = ctx.reload(&operation_id).await?;
        require_if_match(&headers, &stored)?;
        if !reconcile_allowed(&stored) {
            return Err(ContractError::new(
                ContractErrorCode::InvalidLifecycleTransition,
                format!(
                    "operation {operation_id} is {}; only an operation blocked on an ambiguous \
                     effect can be reconciled",
                    stored.record.status
                ),
            )
            .with_operation(operation_id)
            .into());
        }
        let request = typed_request(&stored.record)?;
        let schema = effective_output_schema(&request, &stored.record).cloned();
        apply_reconcile(&mut stored, &decision, schema.as_ref(), &sdk.role, &now())?;
        if !ctx.store.swap(&mut stored).await? {
            continue;
        }
        let stored = ctx.advance(stored, None).await?;
        let etag = stored.etag();
        return with_etag(StatusCode::OK, &etag, stored.record);
    }
    Err(contention(&operation_id))
}

// ---------------------------------------------------------------------------
// The operations of a workflow run
// ---------------------------------------------------------------------------

/// One task's operations as a workflow run drives them
/// (`handlers::workflow_runs`, `specs/Graph-Workflows.md` §"Lowering and
/// durable execution").
///
/// A run's node instances are operations of the task, so a run admits,
/// observes and cancels them through exactly the code a program's requests
/// reach — [`start_operation_in`], [`OperationContext::advance`] and
/// [`cancel_operation_in`] — with request authority for the run's own
/// organization (on hosted PostgreSQL, in transactions signed for it). Its
/// only addition is [`Self::preempt`], which lets a run that no longer needs
/// a node make sure the node's operation can never start, whether or not a
/// stalled replica is about to create it.
pub(crate) struct TaskOperations<'a> {
    ctx: OperationContext<'a>,
}

impl<'a> TaskOperations<'a> {
    /// The operations of `task_id`, which the caller has already found in
    /// `tenant_ctx`'s organization.
    pub(crate) fn new(
        state: &'a AppState,
        tenant_ctx: &'a TenantContext,
        task_id: &'a str,
    ) -> Self {
        Self {
            ctx: OperationContext::for_known_task(
                state,
                tenant_ctx,
                task_id,
                0,
                OperationBackend::for_request(state),
            ),
        }
    }

    /// Every operation scoped to `run_id`, each unsettled one brought as far
    /// forward as a read of it would bring it.
    pub(crate) async fn of_run(&self, run_id: &str) -> OpResult<Vec<StoredOperation>> {
        let stored = self.ctx.store.list(Some(run_id)).await?;
        let shared = if stored.iter().any(|operation| !operation.record.status.is_settled()) {
            Some(self.ctx.snapshot().await?)
        } else {
            None
        };
        let mut operations = Vec::with_capacity(stored.len());
        for operation in stored {
            if operation.record.status.is_settled() {
                operations.push(operation);
            } else {
                operations.push(self.ctx.advance(operation, shared.as_ref()).await?);
            }
        }
        Ok(operations)
    }

    /// Start (or replay) the operation `request` names, on behalf of
    /// `caller` ([`start_operation_in`]).
    pub(crate) async fn start(
        &self,
        creator: OperationCreator,
        request: CreateOperationRequest,
    ) -> OpResult<StoredOperation> {
        start_operation_in(&self.ctx, creator, request).await.map(|(_, stored)| stored)
    }

    /// Cancel `operation_id` on behalf of `role`. An operation that already
    /// ended, or does not exist, has nothing left to cancel.
    pub(crate) async fn cancel(&self, operation_id: &str, role: &str) -> OpResult<()> {
        match cancel_operation_in(&self.ctx, operation_id, role, None).await {
            Ok(_) => Ok(()),
            Err(OperationFailure::Contract(error))
                if matches!(
                    error.error,
                    ContractErrorCode::InvalidLifecycleTransition
                        | ContractErrorCode::OperationNotFound
                ) =>
            {
                Ok(())
            }
            Err(failure) => Err(failure),
        }
    }

    /// Make sure the operation `request` names ends CANCELLED having started
    /// nothing, or is cancelled if something already started it: its intent
    /// is recorded already settled `cancelled` by an exclusive insert, so a
    /// replica that stalled before creating it can only ever replay the
    /// cancelled record — or, when that replica created it first, it is
    /// cancelled through the lifecycle (which stops its session).
    pub(crate) async fn preempt(
        &self,
        creator: OperationCreator,
        request: &CreateOperationRequest,
        role: &str,
    ) -> OpResult<StoredOperation> {
        let ctx = &self.ctx;
        let normalized = normalize_request(request)?;
        let id = operation_id(ctx.task_id, request.scope(), request.key());
        for _ in 0..MAX_SWAP_ROUNDS {
            if let Some(existing) = ctx.store.load(&id).await? {
                if existing.record.status.is_terminal() {
                    return Ok(existing);
                }
                return match cancel_operation_in(ctx, &id, role, None).await {
                    Ok(stored) => Ok(stored),
                    Err(OperationFailure::Contract(error))
                        if error.error == ContractErrorCode::InvalidLifecycleTransition =>
                    {
                        ctx.reload(&id).await
                    }
                    Err(failure) => Err(failure),
                };
            }
            let now = now();
            let mut stored = new_stored_operation(
                request,
                &id,
                ctx.task_id,
                normalized.clone(),
                None,
                creator.clone(),
                &now,
            );
            stored.push_event(
                OperationEventKind::CancelRequested,
                &now,
                None,
                None,
                Some(format!("preempted by role '{role}' before it was started")),
            );
            let error = ContractError::new(
                ContractErrorCode::Cancelled,
                format!(
                    "cancelled by role '{role}' before it started: the workflow run no longer \
                     needs it"
                ),
            );
            stored.settle(OperationStatus::Cancelled, Some(error), &now);
            stored.push_event(OperationEventKind::Cancelled, &now, None, None, None);
            match ctx.store.create(&mut stored).await? {
                Created::Inserted => return Ok(stored),
                // Created meanwhile: cancel that one on the next round.
                Created::Existing(_) => continue,
                Created::SessionBound(holder) => {
                    return Err(internal(
                        "preempt operation",
                        format!("{id} binds no session, yet {holder} was reported bound"),
                    ));
                }
                Created::LimitReached => return Err(limit_reached().into()),
            }
        }
        Err(contention(&id))
    }

    /// The pin a `workflow` operation naming registered command `command`
    /// would record if it were created now ([`pin_execution`]), its input not
    /// considered: `not_registered` when no registry this task's executions
    /// reach registers it.
    pub(crate) async fn pin_command(&self, command: &str) -> OpResult<PinnedExecution> {
        let request = CreateOperationRequest::Workflow(WorkflowOperationRequest {
            contract_version: ah_rest_api_contract::workflow::OPERATIONS_CONTRACT_VERSION,
            key: "pin".to_string(),
            scope: Default::default(),
            command: command.to_string(),
            args: Vec::new(),
            input: None,
            input_schema: None,
            output_schema: None,
            requires: Vec::new(),
            timeout_seconds: None,
            parent_session_ids: Vec::new(),
        });
        pin_execution_checked(
            self.ctx.state,
            self.ctx.tenant_ctx,
            self.ctx.task_id,
            &request,
            false,
        )
        .await?
        .ok_or_else(|| internal("pin command", format!("command '{command}' pinned nothing")))
    }
}

// ---------------------------------------------------------------------------
// Wait events
// ---------------------------------------------------------------------------

fn wait_event_record(row: WaitEventRow) -> OpResult<WaitEventRecord> {
    Ok(WaitEventRecord {
        payload: serde_json::from_str(&row.payload)
            .map_err(|err| internal("stored wait event payload", err))?,
        event_id: row.event_id,
        event: row.event_name,
        correlation: row.correlation,
        received_at: row.received_at,
        consumed_by: row.consumed_by,
        consumed_at: row.consumed_at,
    })
}

/// `POST /api/v1/tasks/{taskId}/wait-events` — deliver an event for the
/// task's `wait` operations.
///
/// The event is buffered durably before the call returns (`201`), whether or
/// not a wait for it exists yet; redelivering the same `eventId` with the
/// same content is recognised (`200`, `disposition: existing`), and with
/// different content refused (`409`). A full buffer is a retryable `429
/// event_buffer_full` that accepted nothing. Events older than the configured
/// retention are purged as part of delivery. Role-gated like
/// `startOperation`: delivering an event decides what a wait proceeds with.
pub async fn deliver_wait_event(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(sdk): Extension<SdkAuthContext>,
    State(state): State<AppState>,
    Path(task_id): Path<String>,
    Json(body): Json<Value>,
) -> Result<Response, OperationFailure> {
    ensure_sdk_task(&sdk, &task_id)?;
    require_mutating_role(&sdk, "deliverWaitEvent")?;
    let version = body
        .get("contractVersion")
        .and_then(Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())
        .ok_or_else(|| {
            ContractError::new(
                ContractErrorCode::InvalidOperation,
                "a wait event must name the contractVersion it was written against",
            )
            .with_field("contractVersion")
        })?;
    negotiate_operations_version(version)?;
    let delivery: DeliverWaitEventRequest = serde_json::from_value(body).map_err(|err| {
        ContractError::new(
            ContractErrorCode::InvalidOperation,
            format!("wait event is malformed: {err}"),
        )
    })?;
    validate_identifier("event", &delivery.event)?;
    validate_identifier("eventId", &delivery.event_id)?;
    if let Some(correlation) = delivery.correlation.as_deref() {
        validate_identifier("correlation", correlation)?;
    }
    let payload = canonical_json(&delivery.payload);
    if payload.len() > MAX_WAIT_EVENT_PAYLOAD_BYTES {
        return Err(ContractError::new(
            ContractErrorCode::InvalidOperation,
            format!(
                "the event payload is {} bytes; the limit is {MAX_WAIT_EVENT_PAYLOAD_BYTES}",
                payload.len()
            ),
        )
        .with_field("payload")
        .into());
    }
    task_record(&state, &tenant_ctx, &task_id).await?;
    let received = chrono::Utc::now();
    let retention = chrono::Duration::from_std(state.config.operations.wait_event_retention)
        .unwrap_or(chrono::Duration::days(7));
    let row = WaitEventRow {
        task_id: task_id.clone(),
        event_id: delivery.event_id.clone(),
        event_name: delivery.event.clone(),
        correlation: delivery.correlation.clone(),
        payload,
        received_at: wait_event_timestamp(received),
        consumed_by: None,
        consumed_at: None,
    };
    let outcome = TaskWaitEventStore::new(state.db.as_ref(), &tenant_ctx)
        .deliver(
            &row,
            state.config.operations.wait_event_buffer,
            &wait_event_timestamp(received - retention),
        )
        .await
        .map_err(|err| internal("deliver wait event", err))?;
    match outcome {
        DeliverOutcome::Accepted => Ok((
            StatusCode::CREATED,
            Json(DeliverWaitEventResponse {
                disposition: OperationDisposition::Created,
                event: wait_event_record(row)?,
            }),
        )
            .into_response()),
        DeliverOutcome::Duplicate(held) => {
            let same = held.event_name == row.event_name
                && held.correlation == row.correlation
                && held.payload == row.payload;
            if !same {
                return Err(ContractError::new(
                    ContractErrorCode::OperationKeyConflict,
                    format!(
                        "event id '{}' was already delivered with different content; a new \
                         event needs a new id",
                        row.event_id
                    ),
                )
                .with_field("eventId")
                .into());
            }
            Ok((
                StatusCode::OK,
                Json(DeliverWaitEventResponse {
                    disposition: OperationDisposition::Existing,
                    event: wait_event_record(*held)?,
                }),
            )
                .into_response())
        }
        DeliverOutcome::BufferFull => Err(ContractError::new(
            ContractErrorCode::EventBufferFull,
            format!(
                "this task already buffers {} unconsumed wait events; nothing was accepted — \
                 deliver again once waits have consumed some",
                state.config.operations.wait_event_buffer
            ),
        )
        .into()),
    }
}

/// `GET /api/v1/tasks/{taskId}/wait-events` — the task's buffered and
/// consumed wait events, oldest first, within the retention horizon. Open to
/// every session of the task.
pub async fn list_wait_events(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(sdk): Extension<SdkAuthContext>,
    State(state): State<AppState>,
    Path(task_id): Path<String>,
) -> Result<Response, OperationFailure> {
    ensure_sdk_task(&sdk, &task_id)?;
    task_record(&state, &tenant_ctx, &task_id).await?;
    let events = TaskWaitEventStore::new(state.db.as_ref(), &tenant_ctx)
        .list(&task_id)
        .await
        .map_err(|err| internal("list wait events", err))?
        .into_iter()
        .map(wait_event_record)
        .collect::<OpResult<Vec<_>>>()?;
    Ok(Json(WaitEventList { events }).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_rest_api_contract::workflow::{
        OPERATIONS_CONTRACT_VERSION, OperationScope, SessionOperationRequest,
    };

    fn run_session(agent: Option<&str>, tier: Option<&str>) -> CreateOperationRequest {
        CreateOperationRequest::Session(SessionOperationRequest {
            contract_version: OPERATIONS_CONTRACT_VERSION,
            key: "n/work/i1".into(),
            scope: OperationScope::default(),
            input: None,
            input_schema: None,
            output_schema: None,
            output_repair_attempts: None,
            role: Some("implementation".into()),
            prompt: Some("Implement it.".into()),
            requires: Vec::new(),
            tier: tier.map(str::to_string),
            timeout_minutes: None,
            parent_session_ids: Vec::new(),
            adopt_session_id: None,
            agent: agent.map(str::to_string),
        })
    }

    /// The agent a workflow run writes on its session operations is held to
    /// what admission would make of it: a known agent name, never beside a
    /// tier, never on an adopting operation — checked on the typed request
    /// the run builds, since the wire refuses `agent` before parsing.
    #[test]
    fn a_run_written_agent_is_a_known_name_and_never_beside_a_tier_or_an_adoption() {
        assert!(validate_request(&run_session(Some("codex"), None)).is_ok());
        assert!(validate_request(&run_session(None, Some("fast"))).is_ok());

        let both = validate_request(&run_session(Some("codex"), Some("fast"))).unwrap_err();
        assert_eq!(both.error, ContractErrorCode::InvalidOperation);
        assert_eq!(both.context.field.as_deref(), Some("agent"));

        let unknown = validate_request(&run_session(Some("claudee"), None)).unwrap_err();
        assert_eq!(unknown.error, ContractErrorCode::InvalidOperation);
        assert!(
            unknown.detail.contains("unknown agent 'claudee'"),
            "{}",
            unknown.detail
        );

        let CreateOperationRequest::Session(mut adopting) = run_session(Some("codex"), None) else {
            unreachable!()
        };
        adopting.adopt_session_id = Some("session-1".into());
        adopting.role = None;
        adopting.prompt = None;
        let adopted = validate_request(&CreateOperationRequest::Session(adopting)).unwrap_err();
        assert_eq!(adopted.context.field.as_deref(), Some("agent"));
    }

    /// A request from the wire naming `agent` is refused as an infrastructure
    /// knob, before typed parsing would have accepted the run-written field.
    #[test]
    fn a_wire_request_naming_an_agent_is_a_policy_violation() {
        let body = serde_json::json!({
            "contractVersion": 1, "kind": "session", "key": "k",
            "role": "implementation", "prompt": "p", "agent": "codex"
        });
        let refused = parse_request(body, &[OperationKind::Session]).unwrap_err();
        assert_eq!(refused.error, ContractErrorCode::PolicyViolation);
        assert_eq!(refused.context.field.as_deref(), Some("agent"));
    }
}
