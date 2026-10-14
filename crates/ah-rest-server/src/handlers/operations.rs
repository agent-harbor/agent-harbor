// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `/api/v1/tasks/{taskId}/operations` — the durable operation API of
//! `specs/Graph-Workflows.md` §"Shared operation API" (milestone GW1).
//!
//! A program (`--loop=program`) and a graph (`--loop=custom`) both start work
//! through these routes, which is what makes them share ONE admission and
//! execution implementation: a `session` operation is admitted through
//! [`crate::handlers::sdk::create_sub_session`] — the same function
//! `spawnSession` and the task-graph scheduler use — so role gates, the
//! placement envelope (`requires`/`tier`), the spend ceiling and parentage are
//! not re-implemented here, and cannot drift from the existing paths.
//!
//! ## What this adds over `spawnSession`
//!
//! **A stable key.** The caller names the work (`verify/round-2`); the server
//! derives the operation id from the task, scope and key
//! ([`ah_rest_api_contract::workflow::operation_id`]). A retry with the same
//! key and the same input returns the same operation and starts nothing; the
//! same key with different input is `409 operation_key_conflict`.
//!
//! **Durable intent before effect.** The operation is recorded (exclusively —
//! a second creator, on this replica or another, loses) before any session
//! exists, and the attempt is claimed durably before the session is created.
//! The session carries server-owned labels naming the operation and attempt,
//! so a server that stopped between creating the session and recording it
//! recovers by FINDING the session rather than creating another. See
//! [`crate::task_operations`] for the crash-window argument.
//!
//! **Typed outcomes.** Placement and budget refusals do not throw the work
//! away: the operation is `blocked` (with `unmet` features) or `deferred` (with
//! the budget numbers) and can be `resume`d. Every refusal of a request is a
//! [`ContractError`] whose code a client discriminates on.
//!
//! ## Storage, and replicas
//!
//! Operations are rows of the `task_operations` table
//! ([`ah_local_db::TaskOperationStore`]) in the server's database — the one
//! source of truth every replica of a fleet reads and writes
//! (`specs/State-Persistence.md`), and out of reach of the task's agents,
//! which can write the task workspace but not the database. Nothing here is
//! serialized by an in-process lock; correctness across replicas comes from
//! the database alone:
//!
//! - creation is a uniqueness-enforced insert on (task, scope, key);
//! - every later change is a compare-and-swap on the operation's revision. A
//!   writer that loses re-reads the operation and decides again from what the
//!   winner did ([`OperationContext::advance`]);
//! - a dispatch attempt is claimed by such a swap, with a lease
//!   ([`crate::config::ServerConfig::operation_dispatch_lease`]). While the
//!   claim is live no other replica starts that attempt
//!   (`specs/Durable-Execution-State-and-HA.md`: no two replicas act on the
//!   same effect); once it lapses, another replica finishes the dispatch;
//! - a session is bound to at most one operation, which the database enforces
//!   with a unique index on the binding: an adopting operation is recorded
//!   already bound, in the insert itself, so of two requests adopting one
//!   session exactly one is recorded and the other is `session_not_adoptable`;
//! - only the session an operation is bound to may run for it. A session that
//!   carries the operation's labels but lost the race to be recorded (its
//!   replica's claim lapsed mid-dispatch, or a cancel settled the operation
//!   first) is an orphan, and is stopped: by the losing replica itself when it
//!   learns it lost, by every read of the operation on any replica settled or
//!   not ([`OperationContext::stop_orphans`]), and by the periodic sweep every
//!   replica runs ([`sweep_orphaned_sessions`]), so an orphan whose replica
//!   stopped right after creating it is stopped whichever replicas survive.
//!
//! ## Authority
//!
//! The routes are SDK routes (`crate::sdk_auth` allowlists them; the token's
//! task must be the path's task). Creating, cancelling and resuming are
//! role-gated to `{manager, supervisor}` exactly as `putGraph` is — an
//! operation is a spawn with a scheduler attached. Reading, listing, waiting
//! and reading events are open to every session of the task, as `readGraph`
//! is.

use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::Duration;

use ah_local_db::{
    InsertOutcome, LabelledSession, TaskOperationFilter, TaskOperationStore,
    TaskOperationSweepReader, TenantContext, TenantId,
};
use ah_rest_api_contract::workflow::{
    BudgetShortfall, ContractError, ContractErrorCode, CreateOperationRequest,
    CreateOperationResponse, OperationCaller, OperationDisposition, OperationEventKind,
    OperationEventList, OperationKind, OperationList, OperationReceiptKind, OperationRecord,
    OperationStatus, SessionOperationRequest, UnmetRequirement, operation_id,
    peek_operation_header, validate_identifier,
};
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
    SpawnSubSessionRequest, create_sub_session_admitted, ensure_sdk_task, observe_task_sessions,
    resolve_envelope_agent, task_record, task_sessions, validate_sub_session_role,
};
use crate::models::SessionStore;
use crate::sdk_auth::SdkAuthContext;
use crate::state::AppState;
use crate::task_operations::{
    DEFAULT_WAIT_MILLIS, DispatchPoint, MAX_OPERATIONS_PER_TASK, MAX_WAIT_MILLIS,
    OPERATION_ATTEMPT_LABEL, OPERATION_KEY_LABEL, OPERATION_LABEL, ObservedExecution,
    STORE_VERSION, StoredOperation, cancel_allowed, claim_is_live, contract_violations,
    find_recovered_session, if_match_satisfied, is_orphan, new_claim, normalize_request,
    resume_allowed, settle_from_session,
};

/// The operation kinds this server can execute, advertised by `GET /sdk` as
/// `contracts.operations.kinds`. Every other kind of the contract vocabulary is
/// refused before anything is recorded.
pub(crate) const EXECUTABLE_KINDS: &[OperationKind] = &[OperationKind::Session];

/// The roles that may create, cancel or resume operations — the same allowlist
/// `putGraph` enforces, for the same reason.
pub(crate) const OPERATION_MUTATING_ROLES: &[&str] = &["manager", "supervisor"];

/// How often `wait` re-reads an operation while it holds the request open.
const WAIT_POLL_INTERVAL: Duration = Duration::from_millis(200);

/// How many times one request re-reads an operation after losing a
/// compare-and-swap before it gives up. Each loss means another writer made
/// progress, so the bound is only reached under sustained contention on one
/// operation — far beyond what a task's own programs and graphs generate.
const MAX_SWAP_ROUNDS: usize = 16;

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
                (status, Json(error)).into_response()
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

/// The role gate, as a TYPED refusal: a client must be able to tell "my role
/// may not do this" from "this token cannot reach this task", and both are 403.
fn require_mutating_role(sdk: &SdkAuthContext, capability: &str) -> Result<(), ContractError> {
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

/// One task's operations, in the database.
struct OperationStore<'a> {
    state: &'a AppState,
    tenant_ctx: &'a TenantContext,
    task_id: &'a str,
}

impl<'a> OperationStore<'a> {
    fn rows(&self) -> TaskOperationStore<'a> {
        TaskOperationStore::new(self.state.db.as_ref(), self.tenant_ctx)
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
    async fn load(state: &AppState, tenant_ctx: &TenantContext, task_id: &str) -> OpResult<Self> {
        let sessions = task_sessions(state, tenant_ctx, task_id).await?;
        let observed = observe_task_sessions(state, &sessions).await;
        Ok(Self { sessions, observed })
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

/// Everything a handler needs to act on one task's operations.
struct OperationContext<'a> {
    state: &'a AppState,
    tenant_ctx: &'a TenantContext,
    task_id: &'a str,
    store: OperationStore<'a>,
}

impl<'a> OperationContext<'a> {
    /// The context for a task this tenant can see; `404` for any other.
    async fn new(
        state: &'a AppState,
        tenant_ctx: &'a TenantContext,
        task_id: &'a str,
    ) -> OpResult<Self> {
        task_record(state, tenant_ctx, task_id).await?;
        Ok(Self {
            state,
            tenant_ctx,
            task_id,
            store: OperationStore {
                state,
                tenant_ctx,
                task_id,
            },
        })
    }

    async fn snapshot(&self) -> OpResult<TaskSnapshot> {
        TaskSnapshot::load(self.state, self.tenant_ctx, self.task_id).await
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
    async fn advance(
        &self,
        mut stored: StoredOperation,
        mut first: Option<&TaskSnapshot>,
    ) -> OpResult<StoredOperation> {
        let mut fresh: Option<TaskSnapshot> = None;
        for _ in 0..MAX_SWAP_ROUNDS {
            let snapshot: &TaskSnapshot = match first.take() {
                Some(snapshot) => snapshot,
                None => fresh.insert(self.snapshot().await?),
            };
            match self.step(&mut stored, snapshot).await? {
                Step::Idle => {
                    self.stop_orphans(&stored, snapshot).await?;
                    return Ok(stored);
                }
                Step::Wrote => {}
                Step::Lost => stored = self.reload(&stored.record.id).await?,
            }
        }
        Err(contention(&stored.record.id))
    }

    /// One decision about an unsettled operation.
    async fn step(&self, stored: &mut StoredOperation, snapshot: &TaskSnapshot) -> OpResult<Step> {
        match stored.record.status {
            OperationStatus::Pending => {
                let request = typed_request(&stored.record)?;
                let CreateOperationRequest::Session(session) = &request;
                if session.adopt_session_id.is_some() {
                    // An adopting operation is recorded already bound, in its
                    // insert (`create_operation`), so that the database's
                    // unique binding decides between two adopters. One that is
                    // pending was not written by this server; binding it here
                    // would bypass that decision.
                    return Err(internal(
                        "stored operation",
                        format!(
                            "adopting operation {} is pending, but adoption is recorded with its \
                             intent",
                            stored.record.id
                        ),
                    ));
                }
                if let Some(claim) = stored.dispatch_claim.clone() {
                    if let Some(session_id) = snapshot.recovered(&stored.record.id, claim.attempt) {
                        // The claimed attempt's session exists: whoever
                        // created it, it IS the attempt. Bind it.
                        self.bind_recovered(stored, &session_id, claim.attempt);
                        stored.record.execution_contract =
                            self.session_contract(&session_id).await?;
                        self.settle(stored, snapshot)?;
                        return self.write(stored).await;
                    }
                    let live = claim_is_live(&claim, chrono::Utc::now())
                        .map_err(|err| internal("dispatch claim", err))?;
                    if live {
                        // A replica holds the attempt and may be creating its
                        // session right now. Starting it here could start it
                        // twice; the holder records it, or its lease lapses.
                        return Ok(Step::Idle);
                    }
                    // The holder stopped or stalled past its lease, and the
                    // attempt demonstrably created nothing: take it over.
                    return self.dispatch(stored, session, claim.attempt).await;
                }
                let attempt = stored.record.attempts + 1;
                self.dispatch(stored, session, attempt).await
            }
            OperationStatus::Running => {
                if self.settle(stored, snapshot)? {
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

    fn settle(&self, stored: &mut StoredOperation, snapshot: &TaskSnapshot) -> OpResult<bool> {
        let Some(session_id) = stored.record.session_id.clone() else {
            return Ok(false);
        };
        let Some(observed) = snapshot.observed.get(&session_id) else {
            return Ok(false);
        };
        let request = typed_request(&stored.record)?;
        let CreateOperationRequest::Session(session) = &request;
        Ok(settle_from_session(
            stored,
            session.output_schema.as_ref(),
            observed,
            &now(),
        ))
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
        request: &SessionOperationRequest,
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

        let spawn = spawn_request(&stored.record, request, attempt);
        let outcome =
            create_sub_session_admitted(self.state, self.tenant_ctx, self.task_id, spawn).await;
        if outcome.is_ok() {
            self.probe(DispatchPoint::SessionCreated, &stored.record.id, attempt).await?;
        }
        let now = now();
        match outcome {
            Ok((info, contract)) => {
                stored.dispatch_claim = None;
                stored.record.attempts = attempt;
                stored.record.session_id = Some(info.id.clone());
                // The contract the session was admitted and launches under.
                stored.record.execution_contract = contract;
                stored.record.status = OperationStatus::Running;
                stored.record.error = None;
                stored.record.settled_at = None;
                stored.push_receipt(
                    OperationReceiptKind::SessionDispatched,
                    &info.id,
                    attempt,
                    &now,
                );
                stored.push_event(
                    OperationEventKind::Dispatched,
                    &now,
                    Some(attempt),
                    Some(info.id),
                    None,
                );
            }
            // UNFUNDED: the spend ceiling would not cover it. Nothing started.
            Err(ServerError::BudgetExhausted(refusal)) => {
                stored.dispatch_claim = None;
                let error =
                    ContractError::new(ContractErrorCode::BudgetExhausted, refusal.detail.clone())
                        .with_budget(BudgetShortfall {
                            unit: refusal.unit.to_string(),
                            remaining: Some(refusal.remaining),
                            reserved: refusal.reserved,
                            available: Some(refusal.available),
                            required: refusal.required,
                        });
                stored.settle(OperationStatus::Deferred, Some(error), &now);
                stored.push_event(
                    OperationEventKind::AdmissionDeferred,
                    &now,
                    Some(attempt),
                    None,
                    Some(refusal.detail),
                );
            }
            // UNPLACEABLE: no executor in the task's fleet satisfies the
            // requirements. Named by FEATURE, never by executor.
            Err(ServerError::NoMatchingExecutor { unmet }) => {
                stored.dispatch_claim = None;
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
                stored.settle(OperationStatus::Blocked, Some(error), &now);
                stored.push_event(
                    OperationEventKind::PlacementBlocked,
                    &now,
                    Some(attempt),
                    None,
                    Some(detail),
                );
            }
            // IN DOUBT: an internal failure may have happened after the
            // session row was written. The durable claim stays, so the next
            // touch reconciles by label before it considers starting anything.
            Err(err @ (ServerError::Internal(_) | ServerError::Database(_))) => {
                return Err(err.into());
            }
            Err(err) => {
                stored.dispatch_claim = None;
                let detail = format!("the session could not be started: {err}");
                let error = ContractError::new(ContractErrorCode::DispatchFailed, detail.clone());
                stored.settle(OperationStatus::Failed, Some(error), &now);
                stored.push_event(
                    OperationEventKind::DispatchFailed,
                    &now,
                    Some(attempt),
                    None,
                    Some(detail),
                );
            }
        }
        // Losing this swap means another writer moved the operation while the
        // session was being created — a cancel, or a replica that took over a
        // lapsed claim. The re-read decides: the session is adopted by its
        // labels if the operation is still unbound, and stopped as an orphan
        // if the operation is bound elsewhere or settled.
        self.write(stored).await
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
    async fn stop_orphans(
        &self,
        stored: &StoredOperation,
        snapshot: &TaskSnapshot,
    ) -> OpResult<()> {
        for session in &snapshot.sessions {
            let labelled = session.task.labels.get(OPERATION_LABEL) == Some(&stored.record.id);
            if labelled && is_orphan(stored, &session.id) && snapshot.is_live(&session.id) {
                tracing::warn!(
                    operation_id = %stored.record.id,
                    session_id = %session.id,
                    "stopping a session that lost the race to execute its operation"
                );
                stop_execution(self.state, self.state.session_store.as_ref(), &session.id).await?;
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

/// The `spawnSession` request a session operation dispatches.
///
/// The operation's identity rides as SERVER-OWNED labels, which
/// `create_sub_session` applies after stripping the caller's labels — the
/// recovery path trusts them, so nothing but this function may write them.
fn spawn_request(
    record: &OperationRecord,
    request: &SessionOperationRequest,
    attempt: u32,
) -> SpawnSubSessionRequest {
    let server_labels = HashMap::from([
        (OPERATION_LABEL.to_string(), record.id.clone()),
        (OPERATION_KEY_LABEL.to_string(), record.key.clone()),
        (OPERATION_ATTEMPT_LABEL.to_string(), attempt.to_string()),
    ]);
    SpawnSubSessionRequest::for_operation(
        request.role.clone().unwrap_or_default(),
        request.prompt.clone().unwrap_or_default(),
        request.parent_session_ids.clone(),
        json!({
            "operation": {
                "id": record.id,
                "key": record.key,
                "input": request.input.clone().unwrap_or(Value::Null),
            }
        }),
        request.timeout_minutes,
        request.output_schema.clone(),
        request.output_repair_attempts,
        request.requires.clone(),
        request.tier.clone(),
        server_labels,
    )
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
fn parse_request(body: Value) -> Result<CreateOperationRequest, ContractError> {
    let header = peek_operation_header(&body)?;
    if !EXECUTABLE_KINDS.contains(&header.kind) {
        return Err(ContractError::new(
            ContractErrorCode::UnsupportedOperationKind,
            format!(
                "this server cannot execute '{}' operations; check contracts.operations.kinds in \
                 GET /sdk before submitting one",
                header.kind
            ),
        )
        .with_field("kind")
        .with_supported(EXECUTABLE_KINDS.iter().map(|kind| kind.as_str().to_string()).collect()));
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
    validate_identifier("key", request.key())?;
    if let Some(run_id) = request.scope().run_id.as_deref() {
        validate_identifier("scope.runId", run_id)?;
    }
    if let Some(revision) = request.scope().definition_revision.as_deref() {
        validate_identifier("scope.definitionRevision", revision)?;
    }
    let CreateOperationRequest::Session(session) = &request;
    validate_session_shape(session)?;
    Ok(request)
}

/// The checks of a session operation that need nothing but the request.
fn validate_session_shape(request: &SessionOperationRequest) -> Result<(), ContractError> {
    if request.adopt_session_id.is_some() {
        for (field, present) in [
            ("role", request.role.is_some()),
            ("prompt", request.prompt.is_some()),
            ("requires", !request.requires.is_empty()),
            ("tier", request.tier.is_some()),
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
        if request.output_repair_attempts.is_some() && request.output_schema.is_none() {
            return Err(ContractError::new(
                ContractErrorCode::InvalidOperation,
                "outputRepairAttempts has no meaning without an outputSchema",
            )
            .with_field("outputRepairAttempts"));
        }
    }
    for (field, schema) in [
        ("inputSchema", request.input_schema.as_ref()),
        ("outputSchema", request.output_schema.as_ref()),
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
    if let Some(schema) = request.input_schema.as_ref() {
        let input = request.input.clone().unwrap_or(Value::Null);
        crate::output_schema::validate(schema, &input).map_err(|violations| {
            ContractError::new(
                ContractErrorCode::InputSchemaViolation,
                "the operation's input does not satisfy its inputSchema",
            )
            .with_field("input")
            .with_violations(contract_violations(violations))
        })?;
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

/// The checks that need the task: the tier must resolve inside the task's
/// envelope, and an adopted session must be adoptable.
fn validate_against_task(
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
    if ah_rest_api_contract::workflow::is_operation_id(operation_id) {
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
) -> OpResult<Response> {
    if existing.record.input_digest != requested_digest {
        return Err(key_conflict(key, &existing, requested_digest));
    }
    let existing = ctx.advance(existing, None).await?;
    let etag = existing.etag();
    with_etag(
        StatusCode::OK,
        &etag,
        CreateOperationResponse {
            disposition: OperationDisposition::Existing,
            operation: existing.record,
        },
    )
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
    let request = parse_request(body)?;
    let normalized = normalize_request(&request)?;
    let id = operation_id(&task_id, request.scope(), request.key());

    let ctx = OperationContext::new(&state, &tenant_ctx, &task_id).await?;
    if let Some(existing) = ctx.store.load(&id).await? {
        return replay(&ctx, existing, request.key(), normalized.digest).await;
    }

    let snapshot = ctx.snapshot().await?;
    let CreateOperationRequest::Session(session) = &request;
    validate_against_task(&state, &task_id, &id, session, &snapshot)?;

    let created_at = now();
    let mut stored = StoredOperation {
        store_version: STORE_VERSION,
        record: OperationRecord {
            contract_version: request.contract_version(),
            id: id.clone(),
            task_id: task_id.clone(),
            key: request.key().to_string(),
            scope: request.scope().clone(),
            kind: request.kind(),
            status: OperationStatus::Pending,
            input_digest: normalized.digest.clone(),
            request: normalized.value,
            revision: 0,
            attempts: 0,
            session_id: None,
            execution_contract: None,
            result: None,
            error: None,
            receipts: Vec::new(),
            created_by: OperationCaller {
                role: sdk.role.clone(),
                subject: sdk.subject.clone(),
            },
            created_at: created_at.clone(),
            updated_at: created_at.clone(),
            settled_at: None,
        },
        events: Vec::new(),
        dispatch_claim: None,
        next_event_seq: 0,
        stored_revision: None,
    };
    stored.push_event(
        OperationEventKind::IntentRecorded,
        &created_at,
        None,
        None,
        None,
    );
    if let Some(adopt) = session.adopt_session_id.as_deref() {
        // Adoption starts nothing, so it is recorded WITH the intent, in the
        // one insert below: the binding is then a column under a unique index,
        // and of two requests adopting one session (on any replicas, under any
        // keys) the database records exactly one. A read of the existing
        // bindings followed by the insert could not decide that — nothing
        // would serialize the read with the other request's insert.
        ctx.adopt(&mut stored, adopt, &snapshot);
        stored.record.execution_contract = ctx.session_contract(adopt).await?;
        ctx.settle(&mut stored, &snapshot)?;
    }
    match ctx.store.create(&mut stored).await? {
        Created::Inserted => {}
        // Another request recorded this key between our read and our insert.
        // Its operation is authoritative; answer as a replay of it.
        Created::Existing(existing) => {
            return replay(&ctx, *existing, request.key(), normalized.digest).await;
        }
        Created::SessionBound(holder) => {
            let adopt = session.adopt_session_id.as_deref().unwrap_or_default();
            tracing::debug!(
                operation_id = %id,
                session_id = adopt,
                holder = %holder,
                "adoption refused: the session is already bound"
            );
            return Err(already_bound(adopt).into());
        }
        Created::LimitReached => {
            return Err(ContractError::new(
                ContractErrorCode::OperationLimitExceeded,
                format!("this task already holds {MAX_OPERATIONS_PER_TASK} operations"),
            )
            .into());
        }
    }

    let stored = ctx.advance(stored, Some(&snapshot)).await?;
    let etag = stored.etag();
    let mut response = with_etag(
        StatusCode::CREATED,
        &etag,
        CreateOperationResponse {
            disposition: OperationDisposition::Created,
            operation: stored.record,
        },
    )?;
    if let Ok(location) = HeaderValue::from_str(&format!("/api/v1/tasks/{task_id}/operations/{id}"))
    {
        response.headers_mut().insert(header::LOCATION, location);
    }
    Ok(response)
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
/// Settles the operation `cancelled` and stops its execution if it has one.
/// A terminal operation cannot be cancelled after the fact — that would
/// rewrite a success or failure — and answers `409 invalid_lifecycle_transition`.
///
/// The cancel is recorded (by compare-and-swap) BEFORE the session is
/// stopped, so a cancel that loses to a concurrent change stops nothing. A
/// dispatch in flight on another replica loses its own swap to this one and
/// then stops the session it created as an orphan.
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
    for _ in 0..MAX_SWAP_ROUNDS {
        let mut stored = ctx.reload(&operation_id).await?;
        require_if_match(&headers, &stored)?;

        // Fold in what already happened first: an execution that finished
        // before the cancel arrived is a finished operation, not a cancelled
        // one. A dispatch in doubt is resolved by label here WITHOUT
        // dispatching — cancelling must never be the thing that starts work.
        let snapshot = ctx.snapshot().await?;
        if stored.record.status == OperationStatus::Running
            && ctx.settle(&mut stored, &snapshot)?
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
        stored.push_event(
            OperationEventKind::CancelRequested,
            &now,
            None,
            stored.record.session_id.clone(),
            None,
        );
        let error = ContractError::new(
            ContractErrorCode::Cancelled,
            format!(
                "cancelled through the operation lifecycle by role '{}'",
                sdk.role
            ),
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
                stop_execution(&state, state.session_store.as_ref(), session_id).await?;
            }
        }
        ctx.stop_orphans(&stored, &settled).await?;
        let etag = stored.etag();
        return with_etag(StatusCode::OK, &etag, stored.record);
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
/// operations past `pending` ([`TaskOperationSweepReader`]). Each lookup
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
    let Some(row) = TaskOperationSweepReader::new(state.background_db.as_ref())
        .find_past_pending(org_id.as_str(), operation_id)
        .await?
    else {
        // Still `pending` (its labelled session may be the one recovery binds
        // next), or gone with its task: nothing here to decide.
        return Ok(false);
    };
    let stored = StoredOperation::from_row(row).map_err(anyhow::Error::msg)?;
    if !is_orphan(&stored, session_id) {
        return Ok(false);
    }
    tracing::warn!(
        operation_id = %stored.record.id,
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

/// `POST /api/v1/tasks/{taskId}/operations/{operationId}/resume`.
///
/// Re-attempts admission for a `blocked` (placement) or `deferred` (budget)
/// operation — work that was refused before anything started and may fit now.
/// A failed operation is NOT resumable: outward work defaults to no automatic
/// retry, and re-running it is a decision for a new key.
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
        if !resume_allowed(stored.record.status) {
            return Err(ContractError::new(
                ContractErrorCode::InvalidLifecycleTransition,
                format!(
                    "operation {operation_id} is {}; only a blocked or deferred operation can be \
                     resumed",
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
