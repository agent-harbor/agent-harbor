// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `/api/v1/tasks/{taskId}/workflow-runs` — durable workflow-graph runs,
//! `specs/Graph-Workflows.md` §"Lowering and durable execution" (milestone
//! GW4).
//!
//! A run executes one pinned definition on a task. It is lowered into the
//! task graph scheduler's versioned node union and scheduled by that
//! scheduler ([`crate::workflow_run`] over [`crate::task_graph`], both pure);
//! this module gives them storage, effects and callers:
//!
//! - **Admission** ([`start_workflow_run`]): the definition is validated by
//!   the server's validator against the asset bundle the request pins
//!   (`crate::workflow_graph::compile_definition`, GW3), then held to what a
//!   definition alone cannot decide — every node kind executable for this
//!   task now, workspace isolation of concurrent nodes, registered workflow
//!   commands pinned at the revisions the definition names, a registered
//!   command gate, the input schema, and the nested-workflow path depth of
//!   the run, derived from the authenticated originator of the start
//!   ([`caller_nesting`]). Nothing is recorded for a run that fails any of
//!   them.
//! - **Steps** ([`RunContext::advance`]): read the run and its instances,
//!   let the scheduler fold what its operations got to and decide, COMMIT the
//!   decision by compare-and-swap on the run together with every instance it
//!   wrote ([`ah_local_db::WorkflowRunStore::commit_step`]), and only then
//!   perform its effects: create (or replay) the operations of admitted
//!   instances, cancel the ones no longer needed, and preempt the ones that
//!   were admitted but may not exist. Every effect is idempotent — an
//!   admitted instance's operation id is derived from its key and scope, and
//!   the operation API answers a second create as a replay — so a replica
//!   that stops anywhere leaves a run any other replica finishes with no
//!   effect started twice.
//! - **Progress without readers** ([`drive_unsettled_runs`]): every replica's
//!   operation progress driver also advances every run that is running or
//!   blocked, with the same two authorities as the operation pass — a
//!   read-only scan of `workflow_runs` across organizations on the background
//!   database, and every write on the request database in transactions signed
//!   for the run's own organization.
//!
//! Creating and cancelling runs is role-gated to `{manager, supervisor}`, as
//! creating operations is; reading, listing and waiting are open to every
//! session of the task.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Duration;

use ah_local_db::{
    RunInsertOutcome, TenantContext, TenantId, UnsettledRun, WorkflowRunStore,
    WorkflowRunSweepReader,
};
use ah_rest_api_contract::workflow::{
    CompletionPolicy, ContractError, ContractErrorCode, CreateOperationRequest, OperationCaller,
    OperationDisposition, WorkflowNode, content_digest, validate_identifier,
};
use ah_rest_api_contract::workflow_run::{
    NodeInstanceRecord, REVIEW_GATE, RunLineageEntry, StartWorkflowRunRequest,
    StartWorkflowRunResponse, WorkflowRunList, WorkflowRunStatus, WorkflowRunView,
    is_workflow_run_id, negotiate_workflow_run_version, workflow_run_id,
};
use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::error::ServerError;
use crate::handlers::operations::{
    OperationCreator, OperationFailure, TaskOperations, caller_nesting, executable_kinds,
    require_mutating_role,
};
use crate::handlers::sdk::{ensure_sdk_task, task_record, task_sessions};
use crate::sdk_auth::SdkAuthContext;
use crate::state::AppState;
use crate::workflow_run::{
    OperationView, RunStepPoint, StepEffects, StepEnv, StoredInstance, StoredRun, admission_check,
    step,
};

type RunResult<T> = Result<T, OperationFailure>;

/// A run with every node instance it materialized, keyed by instance id.
type LoadedRun = (StoredRun, BTreeMap<String, StoredInstance>);

/// How many steps one advance takes before it returns what it has: each step
/// after the first folds what the previous one's effects did (an operation
/// that settled at once, a refusal). The next read, or the next progress
/// pass, continues from there.
const MAX_STEP_PASSES: usize = 6;
/// How many times a lifecycle request re-reads a run after losing a
/// compare-and-swap before giving up.
const MAX_SWAP_ROUNDS: usize = 16;
/// How often `wait` re-reads a run while it holds the request open.
const WAIT_POLL_INTERVAL: Duration = Duration::from_millis(200);
/// The longest one `waitWorkflowRun` call holds the request open.
pub const MAX_RUN_WAIT_MILLIS: u64 = crate::task_operations::MAX_WAIT_MILLIS;
/// The role a run's own lifecycle actions on its operations are recorded
/// under (cancels and preemptions of nodes it no longer needs).
const RUN_ACTOR_ROLE: &str = "workflow-run";

fn internal(context: &str, err: impl std::fmt::Display) -> OperationFailure {
    OperationFailure::Server(ServerError::Internal(format!("{context}: {err}")))
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339()
}

fn run_not_found(run_id: &str) -> ContractError {
    ContractError::new(
        ContractErrorCode::RunNotFound,
        format!("this task has no workflow run '{run_id}'"),
    )
}

fn checked_run_id(run_id: &str) -> Result<(), ContractError> {
    if is_workflow_run_id(run_id) {
        Ok(())
    } else {
        Err(run_not_found(run_id))
    }
}

fn with_etag(status: StatusCode, etag: &str, body: impl serde::Serialize) -> RunResult<Response> {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::ETAG,
        HeaderValue::from_str(etag).map_err(|err| internal("invalid ETag", err))?,
    );
    Ok((status, headers, Json(body)).into_response())
}

/// A run and its instances, as the wire serves them.
fn view(run: &StoredRun, instances: &BTreeMap<String, StoredInstance>) -> WorkflowRunView {
    let mut ordered: Vec<&StoredInstance> = instances.values().collect();
    ordered.sort_by_key(|instance| instance.meta.seq);
    let nodes: Vec<NodeInstanceRecord> = ordered.into_iter().map(StoredInstance::record).collect();
    WorkflowRunView {
        graph_schema_version: crate::task_graph::EXTENDED_GRAPH_SCHEMA_VERSION,
        run: run.record.clone(),
        nodes,
    }
}

/// The operation caller a run's operations are recorded as created by: the
/// run's own creator's role, and the run as the subject.
/// The creator of the operation of `run`'s node instance `instance_id`
/// (`node_id`): the run, acting with the role it was started under, and the
/// nested-workflow path that node's execution acts within — the run's own
/// path plus the node ([`crate::task_operations::StoredOperation::nesting`]),
/// so a run the node's command or router starts is nested one level below
/// this run.
fn run_creator(run: &StoredRun, instance_id: &str, node_id: &str) -> OperationCreator {
    let mut nesting = run.record.lineage.clone();
    nesting.push(RunLineageEntry {
        task_id: run.record.task_id.clone(),
        run_id: run.record.id.clone(),
        node_id: node_id.to_string(),
        instance_id: instance_id.to_string(),
    });
    OperationCreator {
        caller: OperationCaller {
            role: run.record.created_by.role.clone(),
            subject: format!("workflow-run:{}", run.record.id),
        },
        nesting,
    }
}

/// One task's runs, with request authority for the task's organization.
struct RunContext<'a> {
    state: &'a AppState,
    tenant: &'a TenantContext,
    task_id: &'a str,
    operations: TaskOperations<'a>,
}

impl<'a> RunContext<'a> {
    fn new(state: &'a AppState, tenant: &'a TenantContext, task_id: &'a str) -> Self {
        Self {
            state,
            tenant,
            task_id,
            operations: TaskOperations::new(state, tenant, task_id),
        }
    }

    fn store(&self) -> WorkflowRunStore<'_> {
        WorkflowRunStore::new(self.state.db.as_ref(), self.tenant)
    }

    async fn load(&self, run_id: &str) -> RunResult<Option<LoadedRun>> {
        let Some(row) = self
            .store()
            .get(self.task_id, run_id)
            .await
            .map_err(|err| internal("read workflow run", err))?
        else {
            return Ok(None);
        };
        let run = StoredRun::from_row(row).map_err(|err| internal("stored workflow run", err))?;
        let rows = self
            .store()
            .instances(self.task_id, run_id)
            .await
            .map_err(|err| internal("read node instances", err))?;
        let mut instances = BTreeMap::new();
        for row in rows {
            let instance = StoredInstance::from_row(row)
                .map_err(|err| internal("stored node instance", err))?;
            instances.insert(instance.node.id.clone(), instance);
        }
        Ok(Some((run, instances)))
    }

    /// What every operation of the run has got to, each unsettled one brought
    /// up to date first (as a read of it would).
    async fn operation_views(&self, run_id: &str) -> RunResult<HashMap<String, OperationView>> {
        Ok(self
            .operations
            .of_run(run_id)
            .await?
            .into_iter()
            .map(|operation| {
                (
                    operation.record.id.clone(),
                    OperationView {
                        status: operation.record.status,
                        result: operation.record.result.clone(),
                        error: operation.record.error.clone(),
                        attempts: operation.record.attempts,
                        session_id: operation.record.session_id.clone(),
                    },
                )
            })
            .collect())
    }

    /// The model tokens the run's sessions have spent — or, while a session
    /// is live, reserved (its estimate, if larger) — measured from their
    /// event logs exactly as the task's spend ceiling measures them.
    async fn cost_used(&self, instances: &BTreeMap<String, StoredInstance>) -> RunResult<f64> {
        let session_ids: HashSet<&str> = instances
            .values()
            .filter(|instance| instance.meta.kind == "session")
            .filter_map(|instance| instance.state.session_id.as_deref())
            .collect();
        if session_ids.is_empty() {
            return Ok(0.0);
        }
        let sessions: Vec<_> = task_sessions(self.state, self.tenant, self.task_id)
            .await?
            .into_iter()
            .filter(|session| session_ids.contains(session.id.as_str()))
            .collect();
        let spends = crate::handlers::sdk::session_spends(
            self.state,
            &sessions,
            crate::budget::BudgetUnit::Tokens,
        )
        .await;
        Ok(spends
            .into_iter()
            .map(|(spend, _)| {
                if spend.terminal {
                    spend.actual
                } else {
                    spend.actual.max(spend.estimate)
                }
            })
            .sum())
    }

    /// Commit a step: the run by compare-and-swap, with every instance the
    /// step materialized or changed, in one transaction. `false` when another
    /// writer advanced the run first.
    async fn commit(
        &self,
        run: &mut StoredRun,
        instances: &mut BTreeMap<String, StoredInstance>,
    ) -> RunResult<bool> {
        let expected = run
            .stored_revision
            .ok_or_else(|| internal("commit run", format!("{} was never read", run.record.id)))?;
        run.record.revision = expected + 1;
        run.record.updated_at = now();
        let row = run.to_row().map_err(|err| internal("commit run", err))?;
        let mut inserts = Vec::new();
        let mut updates = Vec::new();
        for instance in instances.values() {
            match instance.stored_revision {
                None => inserts.push(
                    instance
                        .to_row(self.task_id)
                        .map_err(|err| internal("commit instance", err))?,
                ),
                Some(stored) if instance.meta.revision > stored => updates.push(
                    instance
                        .to_row(self.task_id)
                        .map_err(|err| internal("commit instance", err))?,
                ),
                Some(_) => {}
            }
        }
        let expected =
            i64::try_from(expected).map_err(|_| internal("commit run", "revision out of range"))?;
        let committed = self
            .store()
            .commit_step(&row, expected, &inserts, &updates)
            .await
            .map_err(|err| internal("commit run", err))?;
        if committed {
            run.stored_revision = Some(run.record.revision);
            for instance in instances.values_mut() {
                instance.stored_revision = Some(instance.meta.revision);
            }
        }
        Ok(committed)
    }

    /// Perform a committed step's effects. Returns the refusals of operations
    /// the operation API would not create (keyed by instance), and whether
    /// any effect made progress the next step can fold.
    async fn perform(
        &self,
        run: &StoredRun,
        instances: &BTreeMap<String, StoredInstance>,
        effects: &StepEffects,
    ) -> RunResult<(HashMap<String, ContractError>, bool)> {
        let mut refusals = HashMap::new();
        let mut progressed = false;
        for instance_id in &effects.ensure {
            let Some(instance) = instances.get(instance_id) else {
                continue;
            };
            let Some(request) = instance.control.request.clone() else {
                return Err(internal(
                    "start node operation",
                    format!("instance {instance_id} was admitted without a request"),
                ));
            };
            if let Some(refusal) = self.check_pin(run, instance, &request).await? {
                refusals.insert(instance_id.clone(), refusal);
                continue;
            }
            let creator = run_creator(run, instance_id, &instance.meta.node_id);
            match self.operations.start(creator, request).await {
                Ok(_) => progressed = true,
                Err(OperationFailure::Contract(refusal)) => {
                    refusals.insert(instance_id.clone(), refusal);
                }
                Err(failure) => return Err(failure),
            }
            self.probe(
                RunStepPoint::OperationStarted,
                &run.record.id,
                Some(instance_id),
            )
            .await?;
        }
        for operation_id in &effects.cancel {
            self.operations.cancel(operation_id, RUN_ACTOR_ROLE).await?;
            progressed = true;
        }
        for instance_id in &effects.preempt {
            let Some(instance) = instances.get(instance_id) else {
                continue;
            };
            let Some(request) = instance.control.request.clone() else {
                continue;
            };
            let creator = run_creator(run, instance_id, &instance.meta.node_id);
            match self.operations.preempt(creator, &request, RUN_ACTOR_ROLE).await {
                Ok(_) => progressed = true,
                Err(OperationFailure::Contract(refusal)) => {
                    refusals.insert(instance_id.clone(), refusal);
                }
                Err(failure) => return Err(failure),
            }
        }
        Ok((refusals, progressed))
    }

    /// A `workflow` node invokes the registered command its definition names
    /// AT the revision it names: the command's program digest. A command
    /// whose registered program has changed since is refused before
    /// anything runs (`asset_unavailable`), as a changed script is.
    async fn check_pin(
        &self,
        run: &StoredRun,
        instance: &StoredInstance,
        request: &CreateOperationRequest,
    ) -> RunResult<Option<ContractError>> {
        let CreateOperationRequest::Workflow(workflow) = request else {
            return Ok(None);
        };
        // Where this server cannot run workflow commands for the task now,
        // there is no pin to read: creating the operation is refused as such
        // (`unsupported_operation_kind`), and the instance waits for a
        // replica — or an executor — that can.
        let executable = executable_kinds(self.state, self.tenant, self.task_id).await?;
        if !executable.contains(&ah_rest_api_contract::workflow::OperationKind::Workflow) {
            return Ok(None);
        }
        let Some(WorkflowNode::Workflow {
            workflow: reference,
            ..
        }) = run
            .definition
            .nodes()
            .into_iter()
            .find(|node| node.id() == instance.meta.node_id)
        else {
            return Ok(None);
        };
        match self.operations.pin_command(&workflow.command).await {
            Ok(pin) if pin.digest == reference.revision => Ok(None),
            Ok(pin) => Ok(Some(
                revision_mismatch(&instance.meta.node_id, &reference.name, &reference.revision)
                    .with_supported(vec![pin.digest]),
            )),
            Err(OperationFailure::Contract(refusal)) => Ok(Some(refusal)),
            Err(failure) => Err(failure),
        }
    }

    /// Let a test hold or abandon a step at one of its points
    /// ([`crate::workflow_run::WorkflowRunProbe`]).
    #[cfg(feature = "test-support")]
    async fn probe(
        &self,
        point: RunStepPoint,
        run_id: &str,
        instance_id: Option<&str>,
    ) -> RunResult<()> {
        use crate::task_operations::DispatchProbeAction;
        let Some(probe) = self.state.config.workflow_run_probe.as_ref() else {
            return Ok(());
        };
        match probe.reached(point, run_id, instance_id).await {
            DispatchProbeAction::Continue => Ok(()),
            DispatchProbeAction::Abandon => Err(internal(
                "workflow run step",
                format!("run {run_id} abandoned at {point:?}, as by a server that stopped there"),
            )),
        }
    }

    #[cfg(not(feature = "test-support"))]
    async fn probe(
        &self,
        _point: RunStepPoint,
        _run_id: &str,
        _instance_id: Option<&str>,
    ) -> RunResult<()> {
        Ok(())
    }

    /// Bring a run as far forward as its durable state allows, and return
    /// it. Boxed, like the operation chain it drives (`handlers::operations`),
    /// so a caller's frame holds only a pointer to it.
    fn advance<'s>(
        &'s self,
        run_id: &'s str,
    ) -> futures::future::BoxFuture<'s, RunResult<Option<LoadedRun>>> {
        Box::pin(self.advance_inline(run_id))
    }

    async fn advance_inline(&self, run_id: &str) -> RunResult<Option<LoadedRun>> {
        let mut refusals: HashMap<String, ContractError> = HashMap::new();
        for _ in 0..MAX_STEP_PASSES {
            let Some((mut run, mut instances)) = self.load(run_id).await? else {
                return Ok(None);
            };
            if run.record.status.is_terminal() {
                return Ok(Some((run, instances)));
            }
            let operations = self.operation_views(run_id).await?;
            let cost_tokens_used = match run.definition.policies.resources.max_cost_tokens {
                Some(_) => Some(self.cost_used(&instances).await?),
                None => None,
            };
            let env = StepEnv {
                now: chrono::Utc::now(),
                operations: &operations,
                refusals: &refusals,
                cost_tokens_used,
            };
            let outcome = step(&mut run, &mut instances, &env);
            if outcome.changed {
                self.probe(RunStepPoint::Decided, run_id, None).await?;
                if !self.commit(&mut run, &mut instances).await? {
                    // Another replica (or request) committed a step of this
                    // run first; decide again from what it wrote.
                    continue;
                }
                self.probe(RunStepPoint::Committed, run_id, None).await?;
            }
            let (new_refusals, progressed) =
                self.perform(&run, &instances, &outcome.effects).await?;
            let refusals_changed = new_refusals != refusals;
            refusals = new_refusals;
            if !progressed && !refusals_changed && !outcome.changed {
                return Ok(Some((run, instances)));
            }
            if !progressed && !refusals_changed && outcome.effects.ensure.is_empty() {
                // A committed decision with nothing performed: nothing new to
                // fold until an operation moves.
                return Ok(Some((run, instances)));
            }
        }
        self.load(run_id).await
    }
}

fn revision_mismatch(node_id: &str, name: &str, revision: &str) -> ContractError {
    ContractError::new(
        ContractErrorCode::AssetUnavailable,
        format!(
            "workflow node '{node_id}' invokes '{name}' at revision {revision}, but the \
             registered command '{name}' is not at that revision; a run executes exactly the \
             revision its definition pins"
        ),
    )
    .with_node(node_id)
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

/// `POST /api/v1/tasks/{taskId}/workflow-runs` — start (or replay) a run.
///
/// `201` with `disposition: created` the first time a key is used; `200` with
/// the same run for a retry with the same request; `409
/// operation_key_conflict` for the same key with a different definition,
/// bundle or input. Every refusal records nothing.
pub async fn start_workflow_run(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(sdk): Extension<SdkAuthContext>,
    State(state): State<AppState>,
    Path(task_id): Path<String>,
    Json(body): Json<Value>,
) -> Result<Response, OperationFailure> {
    ensure_sdk_task(&sdk, &task_id)?;
    require_mutating_role(&sdk, "startWorkflowRun")?;
    let version = body
        .get("contractVersion")
        .and_then(Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())
        .ok_or_else(|| {
            ContractError::new(
                ContractErrorCode::InvalidOperation,
                "a workflow-run request must name the contractVersion it was written against",
            )
            .with_field("contractVersion")
        })?;
    negotiate_workflow_run_version(version)?;
    let request: StartWorkflowRunRequest = serde_json::from_value(body).map_err(|err| {
        ContractError::new(
            ContractErrorCode::InvalidOperation,
            format!("workflow-run request is malformed: {err}"),
        )
    })?;
    validate_identifier("key", &request.key)?;
    task_record(&state, &tenant_ctx, &task_id).await?;
    let run_id = workflow_run_id(&task_id, &request.key);

    // The definition, validated by the server's validator against the bundle
    // the request pins; every bundled asset must be one the definition lists.
    let bundle: BTreeMap<String, Vec<u8>> = request
        .assets
        .iter()
        .map(|(path, content)| (path.clone(), content.as_bytes().to_vec()))
        .collect();
    let compiled = crate::workflow_graph::compile_definition(&request.definition, Some(&bundle))?;
    let definition = compiled.definition;
    if let Some(path) = request
        .assets
        .keys()
        .find(|path| !definition.assets.iter().any(|asset| &asset.path == *path))
    {
        return Err(ContractError::new(
            ContractErrorCode::InvalidOperation,
            format!("the bundle carries '{path}', which the definition does not list"),
        )
        .with_field(format!("assets.{path}"))
        .into());
    }
    let input = request.input.clone().unwrap_or(Value::Null);
    if let Some(agent) = request.agent.as_deref() {
        // A bare agent name, as `spawnSession` takes one. Checked here so a
        // misspelt agent is refused before anything is recorded, rather than
        // when the first session node is admitted; admission resolves it
        // again for each session ([`crate::handlers::sdk::resolve_envelope_agent`]).
        if ah_domain_types::AgentSoftware::from_str_flexible(agent).is_none() {
            return Err(ContractError::new(
                ContractErrorCode::InvalidOperation,
                format!("the run names an unknown agent '{agent}'"),
            )
            .with_field("agent")
            .into());
        }
    }
    let mut identity = json!({
        "key": request.key,
        "definitionDigest": compiled.digest,
        "assets": request.assets,
        "input": input,
    });
    // Only when named, so the identity of a run that names no agent is what
    // it was before runs could name one.
    if let Some(agent) = &request.agent {
        identity["agent"] = json!(agent);
    }
    let request_digest = content_digest(&identity);

    let ctx = RunContext::new(&state, &tenant_ctx, &task_id);
    if let Some(existing) = ctx
        .store()
        .get(&task_id, &run_id)
        .await
        .map_err(|err| internal("read run", err))?
    {
        return replay(
            &ctx,
            &run_id,
            &request.key,
            &existing.request_digest,
            request_digest,
        )
        .await;
    }

    if let Some(schema) = &definition.input_schema {
        crate::output_schema::validate(schema, &input).map_err(|violations| {
            ContractError::new(
                ContractErrorCode::InputSchemaViolation,
                "the run's input does not satisfy the workflow's inputSchema",
            )
            .with_field("input")
            .with_violations(crate::task_operations::contract_violations(violations))
        })?;
    }
    let executable = executable_kinds(&state, &tenant_ctx, &task_id).await?;
    let sessions = task_sessions(&state, &tenant_ctx, &task_id).await?;
    // A sub-session that names no working copy inherits the task's first
    // session's (`handlers::sdk::create_sub_session`): the task's sessions are
    // isolated from each other unless that is in place.
    let sessions_isolated = sessions
        .iter()
        .min_by(|a, b| a.created_at.cmp(&b.created_at).then_with(|| a.id.cmp(&b.id)))
        .is_some_and(|first| first.workspace.snapshot_provider != "in_place");
    admission_check(&definition, &executable, sessions_isolated)?;
    for node in definition.nodes() {
        if let WorkflowNode::Workflow {
            id,
            workflow: reference,
            ..
        } = node
        {
            match ctx.operations.pin_command(&reference.name).await {
                Ok(pin) if pin.digest == reference.revision => {}
                Ok(pin) => {
                    return Err(revision_mismatch(id, &reference.name, &reference.revision)
                        .with_supported(vec![pin.digest])
                        .into());
                }
                Err(OperationFailure::Contract(refusal)) => {
                    return Err(refusal.with_node(id.clone()).into());
                }
                Err(failure) => return Err(failure),
            }
        }
    }
    if let Some(CompletionPolicy::CommandGate { gate }) = &definition.policies.completion {
        if gate != REVIEW_GATE {
            match ctx.operations.pin_command(gate).await {
                Ok(_) => {}
                Err(OperationFailure::Contract(refusal)) => {
                    return Err(refusal.with_field("policies.completion.gate").into());
                }
                Err(failure) => return Err(failure),
            }
        }
    }
    // The nested-workflow path, from the AUTHENTICATED ORIGINATOR of the
    // start: the path the calling execution's operation recorded, or none for
    // a caller holding no execution's token ([`caller_nesting`]).
    let lineage = caller_nesting(&state, &tenant_ctx, &task_id, sdk.origin.as_ref()).await?;
    let depth = u32::try_from(lineage.len() + 1).unwrap_or(u32::MAX);
    if depth as usize > crate::task_graph::MAX_GRAPH_DEPTH {
        return Err(ContractError::new(
            ContractErrorCode::PolicyViolation,
            format!(
                "this run would be nested {depth} workflows deep (through {}); a run's \
                 nested-workflow path is at most graphDepth ({}) long, including graphs started \
                 through commands and routers",
                lineage
                    .iter()
                    .map(|entry| format!("{}/{}", entry.run_id, entry.node_id))
                    .collect::<Vec<_>>()
                    .join(" -> "),
                crate::task_graph::MAX_GRAPH_DEPTH
            ),
        )
        .with_field("definition")
        .into());
    }

    let stored = StoredRun::new(
        &task_id,
        &request.key,
        definition,
        compiled.digest.clone(),
        request_digest.clone(),
        request.assets.clone(),
        input,
        request.agent.clone(),
        lineage,
        OperationCaller {
            role: sdk.role.clone(),
            subject: sdk.subject.clone(),
        },
        &now(),
    );
    let row = stored.to_row().map_err(|err| internal("record run", err))?;
    match ctx
        .store()
        .insert(&row, crate::workflow_run::MAX_RUNS_PER_TASK)
        .await
        .map_err(|err| internal("record run", err))?
    {
        RunInsertOutcome::Inserted => {}
        RunInsertOutcome::Exists(existing) => {
            return replay(
                &ctx,
                &run_id,
                &request.key,
                &existing.request_digest,
                request_digest,
            )
            .await;
        }
        RunInsertOutcome::LimitReached => {
            return Err(ContractError::new(
                ContractErrorCode::OperationLimitExceeded,
                format!(
                    "this task already holds {} workflow runs",
                    crate::workflow_run::MAX_RUNS_PER_TASK
                ),
            )
            .into());
        }
    }
    let (run, instances) = ctx
        .advance(&run_id)
        .await?
        .ok_or_else(|| internal("start run", format!("{run_id} vanished after its insert")))?;
    let etag = run.etag();
    let view = view(&run, &instances);
    let mut response = with_etag(
        StatusCode::CREATED,
        &etag,
        StartWorkflowRunResponse {
            disposition: OperationDisposition::Created,
            graph_schema_version: view.graph_schema_version,
            run: view.run,
            nodes: view.nodes,
        },
    )?;
    if let Ok(location) =
        HeaderValue::from_str(&format!("/api/v1/tasks/{task_id}/workflow-runs/{run_id}"))
    {
        response.headers_mut().insert(header::LOCATION, location);
    }
    Ok(response)
}

/// Answer a start that named a run which already exists: `409` for a
/// different request, otherwise the same run, brought up to date.
async fn replay(
    ctx: &RunContext<'_>,
    run_id: &str,
    key: &str,
    existing_digest: &str,
    requested_digest: String,
) -> Result<Response, OperationFailure> {
    if existing_digest != requested_digest {
        let mut error = ContractError::new(
            ContractErrorCode::OperationKeyConflict,
            format!(
                "key '{key}' already names workflow run {run_id}, started with a different \
                 definition, bundle or input; use a new key for different work"
            ),
        )
        .with_field("key")
        .with_operation(run_id.to_string());
        error.context.existing_input_digest = Some(existing_digest.to_string());
        error.context.requested_input_digest = Some(requested_digest);
        return Err(error.into());
    }
    let (run, instances) = ctx.advance(run_id).await?.ok_or_else(|| run_not_found(run_id))?;
    let etag = run.etag();
    let view = view(&run, &instances);
    with_etag(
        StatusCode::OK,
        &etag,
        StartWorkflowRunResponse {
            disposition: OperationDisposition::Existing,
            graph_schema_version: view.graph_schema_version,
            run: view.run,
            nodes: view.nodes,
        },
    )
}

/// `GET /api/v1/tasks/{taskId}/workflow-runs/{runId}` — the run and its node
/// instances, brought up to date.
pub async fn read_workflow_run(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(sdk): Extension<SdkAuthContext>,
    State(state): State<AppState>,
    Path((task_id, run_id)): Path<(String, String)>,
) -> Result<Response, OperationFailure> {
    ensure_sdk_task(&sdk, &task_id)?;
    checked_run_id(&run_id)?;
    task_record(&state, &tenant_ctx, &task_id).await?;
    let ctx = RunContext::new(&state, &tenant_ctx, &task_id);
    let (run, instances) = ctx.advance(&run_id).await?.ok_or_else(|| run_not_found(&run_id))?;
    let etag = run.etag();
    with_etag(StatusCode::OK, &etag, view(&run, &instances))
}

/// `GET /api/v1/tasks/{taskId}/workflow-runs` — every run of the task, each
/// brought up to date.
pub async fn list_workflow_runs(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(sdk): Extension<SdkAuthContext>,
    State(state): State<AppState>,
    Path(task_id): Path<String>,
) -> Result<Response, OperationFailure> {
    ensure_sdk_task(&sdk, &task_id)?;
    task_record(&state, &tenant_ctx, &task_id).await?;
    let ctx = RunContext::new(&state, &tenant_ctx, &task_id);
    let rows = ctx.store().list(&task_id).await.map_err(|err| internal("list runs", err))?;
    let mut runs = Vec::with_capacity(rows.len());
    for row in rows {
        let terminal =
            WorkflowRunStatus::parse(&row.status).is_some_and(WorkflowRunStatus::is_terminal);
        let run = if terminal {
            StoredRun::from_row(row).map_err(|err| internal("stored workflow run", err))?
        } else {
            let run_id = row.run_id.clone();
            match ctx.advance(&run_id).await? {
                Some((run, _)) => run,
                None => continue,
            }
        };
        runs.push(run.record);
    }
    Ok(Json(WorkflowRunList { runs }).into_response())
}

/// `?timeoutMs=` for `wait`.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WaitQuery {
    #[serde(default)]
    timeout_ms: Option<u64>,
}

/// `GET /api/v1/tasks/{taskId}/workflow-runs/{runId}/wait` — hold the request
/// until the run is settled (terminal or blocked) or the timeout passes, then
/// return it. A timeout is not an error; the client waits again.
pub async fn wait_workflow_run(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(sdk): Extension<SdkAuthContext>,
    State(state): State<AppState>,
    Path((task_id, run_id)): Path<(String, String)>,
    Query(query): Query<WaitQuery>,
) -> Result<Response, OperationFailure> {
    ensure_sdk_task(&sdk, &task_id)?;
    checked_run_id(&run_id)?;
    task_record(&state, &tenant_ctx, &task_id).await?;
    let timeout = Duration::from_millis(
        query
            .timeout_ms
            .unwrap_or(crate::task_operations::DEFAULT_WAIT_MILLIS)
            .min(MAX_RUN_WAIT_MILLIS),
    );
    let deadline = tokio::time::Instant::now() + timeout;
    let ctx = RunContext::new(&state, &tenant_ctx, &task_id);
    loop {
        let (run, instances) = ctx.advance(&run_id).await?.ok_or_else(|| run_not_found(&run_id))?;
        if run.record.status.is_settled() || tokio::time::Instant::now() >= deadline {
            let etag = run.etag();
            return with_etag(StatusCode::OK, &etag, view(&run, &instances));
        }
        tokio::time::sleep(
            WAIT_POLL_INTERVAL.min(deadline.saturating_duration_since(tokio::time::Instant::now())),
        )
        .await;
    }
}

/// `POST /api/v1/tasks/{taskId}/workflow-runs/{runId}/cancel` — cancel a run
/// (`If-Match` its ETag). The cancel is recorded first; the run then stops
/// every node it still has in flight through the operation lifecycle and
/// settles `cancelled` once none can act. A terminal run cannot be cancelled
/// after the fact (`409 invalid_lifecycle_transition`).
pub async fn cancel_workflow_run(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(sdk): Extension<SdkAuthContext>,
    State(state): State<AppState>,
    Path((task_id, run_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, OperationFailure> {
    ensure_sdk_task(&sdk, &task_id)?;
    require_mutating_role(&sdk, "cancelWorkflowRun")?;
    checked_run_id(&run_id)?;
    task_record(&state, &tenant_ctx, &task_id).await?;
    let ctx = RunContext::new(&state, &tenant_ctx, &task_id);
    let mut recorded = false;
    for _ in 0..MAX_SWAP_ROUNDS {
        let (mut run, mut instances) =
            ctx.load(&run_id).await?.ok_or_else(|| run_not_found(&run_id))?;
        let current = run.etag();
        let Some(if_match) = headers.get(header::IF_MATCH).and_then(|value| value.to_str().ok())
        else {
            return Err(ContractError::new(
                ContractErrorCode::PreconditionFailed,
                format!(
                    "lifecycle actions require an If-Match header (the run's ETag, currently \
                     {current}, or *)"
                ),
            )
            .into());
        };
        if !crate::task_operations::if_match_satisfied(if_match, &current) {
            return Err(ContractError::new(
                ContractErrorCode::PreconditionFailed,
                format!(
                    "If-Match {} does not match the run's current ETag {current}",
                    if_match.trim()
                ),
            )
            .into());
        }
        if run.record.status.is_terminal() {
            return Err(ContractError::new(
                ContractErrorCode::InvalidLifecycleTransition,
                format!(
                    "workflow run {run_id} is already {}; only an unfinished run can be cancelled",
                    run.record.status
                ),
            )
            .into());
        }
        if run.control.cancel_requested_by.is_some() {
            recorded = true;
            break;
        }
        run.control.cancel_requested_by = Some(sdk.role.clone());
        if ctx.commit(&mut run, &mut instances).await? {
            recorded = true;
            break;
        }
    }
    if !recorded {
        return Err(internal(
            "cancel run",
            format!("run {run_id} changed under this request {MAX_SWAP_ROUNDS} times in a row"),
        ));
    }
    let (run, instances) = ctx.advance(&run_id).await?.ok_or_else(|| run_not_found(&run_id))?;
    let etag = run.etag();
    with_etag(StatusCode::OK, &etag, view(&run, &instances))
}

// ---------------------------------------------------------------------------
// The progress driver's run pass
// ---------------------------------------------------------------------------

/// What one run pass of the progress driver did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RunProgressReport {
    /// Runs (running or blocked) the pass looked at.
    pub examined: usize,
    /// Runs the pass moved.
    pub advanced: usize,
}

/// How many runs one page of a pass reads.
const RUN_PROGRESS_PAGE: usize = 128;

/// One run pass of the progress driver: bring every run that is running or
/// blocked, of every task of every organization, as far forward as a read of
/// it would — so a run whose operations settle moves on to its next nodes,
/// its next round, its gate and its outcome with no client reading it.
///
/// As the operation pass ([`crate::handlers::operations::drive_unsettled_operations`])
/// does, it has two halves with two authorities: a read-only scan across
/// organizations on the background database ([`WorkflowRunSweepReader`]; on
/// a real-hosted deployment the product background login, through one
/// SELECT-only policy and a column-level SELECT of the scan's columns), and
/// every read and write of a run on the request database in transactions
/// signed for the run's own organization. Every write is the compare-and-swap
/// a request makes and every effect is idempotent, so passes on several
/// replicas, and requests racing them, converge. One run's failure never
/// shields the others from the pass.
pub async fn drive_unsettled_runs(state: &AppState) -> anyhow::Result<RunProgressReport> {
    let reader = WorkflowRunSweepReader::new(state.background_db.as_ref());
    let mut report = RunProgressReport::default();
    let mut failures = Vec::new();
    let mut after: Option<UnsettledRun> = None;
    loop {
        let page = reader.unsettled_after(after.as_ref(), RUN_PROGRESS_PAGE).await?;
        for run in &page {
            report.examined += 1;
            match drive_run(state, run).await {
                Ok(true) => report.advanced += 1,
                Ok(false) => {}
                Err(error) => failures.push(format!(
                    "{} (task {}, organization {}): {error:#}",
                    run.run_id, run.task_id, run.org_id
                )),
            }
        }
        if page.len() < RUN_PROGRESS_PAGE {
            break;
        }
        after = page.last().cloned();
    }
    if failures.is_empty() {
        Ok(report)
    } else {
        Err(anyhow::anyhow!(
            "workflow run pass advanced {} of {} run(s) but could not advance {}: {}",
            report.advanced,
            report.examined,
            failures.len(),
            failures.join("; ")
        ))
    }
}

async fn drive_run(state: &AppState, run: &UnsettledRun) -> anyhow::Result<bool> {
    // Validated before it reaches SQL: on PostgreSQL the organization column
    // is a uuid, and a row naming anything else is not one this server wrote.
    let tenant = TenantContext::new(TenantId::new(&run.org_id)?);
    let ctx = RunContext::new(state, &tenant, &run.task_id);
    let before = ctx
        .load(&run.run_id)
        .await
        .map_err(|failure| anyhow::anyhow!("{failure:?}"))?
        .map(|(stored, _)| stored.record.revision);
    let Some(before) = before else {
        return Ok(false);
    };
    let after = ctx
        .advance(&run.run_id)
        .await
        .map_err(|failure| anyhow::anyhow!("{failure:?}"))?
        .map(|(stored, _)| stored.record.revision);
    Ok(after != Some(before))
}
