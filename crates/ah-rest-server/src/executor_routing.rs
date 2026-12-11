// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Server-side executor-routing layer for the M15 pull-RPC dispatch path.
//!
//! REST handlers like `GET /api/v1/sessions/{id}/diff` consult this module
//! to decide whether to answer from local AgentHarborFS state or forward the
//! request to the executor-resident services (via the enrollment QUIC
//! channel) using [`ah_executor_control_proto`].
//!
//! ## Two-layer design
//!
//! - [`ExecutorSessionRouter`] maps a `session_id` to either
//!   [`ExecutorRoute::Local`] (answer from local AgentHarborFS state) or
//!   [`ExecutorRoute::Executor`] (the named executor owns the workspace).
//!   `None` from the trait means "the router has no opinion": REST
//!   handlers fall back to the existing local-only path.
//!
//! - [`ExecutorPullClient`] is the actual transport. Production wraps a
//!   `quinn::Connection` (one per enrolled executor) and uses
//!   `ah_executor_control_proto::unary_call`; tests inject a mock that
//!   answers from a fixture table without bringing up real QUIC.
//!
//! ## Presence integration
//!
//! When the router returns an [`ExecutorRoute::Executor`], the REST handler
//! consults [`crate::executor_presence::ExecutorPresenceRegistry`] before
//! dispatching:
//!
//! - `Available` / `Degraded` → dispatch the RPC.
//! - `Lost` / `Reaped` → return `503` + body
//!   `{"code":"executor_unreachable","executor":...,"presence":"lost|reaped"}`.
//!
//! ## What's NOT here (M15 scope cuts)
//!
//! - The long-lived `StreamSessionEvents` RPC: deferred — see
//!   `Executor-Enrollment.plan.org §M15 Outstanding Tasks`.
//!
//! Hosted BYO placement uses [`DurableExecutorRouter`], backed by
//! `hosted_executor_assignments` plus the durable command queue. The static
//! router remains for co-resident development and tests.

use std::sync::Arc;

use ah_executor_control_proto::{
    BranchDiffPayload, BranchFilePayload, BranchFileWrittenPayload, BranchStatusPayload,
    BranchesPayload, CodecError, PullRpcError, PullRpcRequest, PullRpcResponse,
    RecordingRpcPayload, SessionDiffPathPayload, SessionDiffPayload, SessionFilePayload,
    SessionLogsPayload,
};
use async_trait::async_trait;
use thiserror::Error;
use tokio::sync::RwLock;

use ah_local_db::{
    AnyPool, CommandState, CommandStore, DEFAULT_CELL_ID, Database, EnqueueCommand,
    HostedExecutorAssignment, HostedExecutorAssignmentStore, TenantContext, shard_id_for,
};

use crate::executor_presence::{ExecutorPresence, ExecutorPresenceRegistry, PresenceScope};

/// Outcome of [`ExecutorSessionRouter::route_session`].
#[derive(Clone)]
pub enum ExecutorRoute {
    /// The session is server-resident; REST handlers answer from local
    /// AgentHarborFS state with the existing code path.
    Local,
    /// The session lives on the named executor. REST handlers must
    /// dispatch a pull-RPC over the bound [`ExecutorPullClient`].
    Executor {
        executor_id: String,
        /// Session id understood by the executor-side workspace service.
        /// This differs from the route key for parent-recording aliases:
        /// REST callers use the parent id, but the VM registered its cwd
        /// under the child session id created by `/vm-sessions/launch`.
        executor_session_id: String,
        client: Arc<dyn ExecutorPullClient>,
    },
}

/// Trait the REST handlers call before dispatching. Production
/// implementation reads from a `sessions.executor_id` lookup combined
/// with the per-executor `ExecutorPullClient` registry; tests inject a
/// fixed map.
#[async_trait]
pub trait ExecutorSessionRouter: Send + Sync {
    /// Resolve `session_id` to either local or a remote executor + client.
    /// Returning `None` means the router has no opinion — REST handlers
    /// must fall back to the existing local-only behavior. (This is
    /// distinct from `Some(ExecutorRoute::Local)`, which is an explicit
    /// "yes, this session is server-resident".)
    async fn route_session(&self, session_id: &str) -> Option<ExecutorRoute>;

    /// Resolve a route under caller-supplied authenticated tenant authority.
    /// Hosted request routers override this to establish signed PostgreSQL
    /// context before reading the assignment. The default preserves the
    /// in-memory/local router contract while refusing a known foreign binding.
    async fn route_session_for_tenant(
        &self,
        tenant: &ah_local_db::TenantContext,
        session_id: &str,
    ) -> Option<ExecutorRoute> {
        let owner = self.route_tenant_id(session_id).await?;
        if owner != tenant.org_id().as_str() {
            return None;
        }
        self.route_session(session_id).await
    }

    /// Resolve a branch_id the same way. The default forwards to
    /// `route_session(branch_id)` because the M15 routing table is keyed
    /// by string; production implementations can override to share a
    /// branch → session lookup with their session table.
    async fn route_branch(&self, branch_id: &str) -> Option<ExecutorRoute> {
        self.route_session(branch_id).await
    }

    /// Tenant-authoritative counterpart of [`Self::route_branch`].
    async fn route_branch_for_tenant(
        &self,
        tenant: &ah_local_db::TenantContext,
        branch_id: &str,
    ) -> Option<ExecutorRoute> {
        self.route_session_for_tenant(tenant, branch_id).await
    }

    /// SC9: register `session_id` as executor-resident on `executor_id`,
    /// bound to the supplied pull-RPC client. The default impl is a
    /// no-op so router implementations that don't support registration
    /// (e.g. a read-only DB-backed router that derives routes from a
    /// `sessions.executor_id` column) can ignore the call without
    /// breaking the production wiring. The
    /// [`StaticExecutorRouter`] used by the in-tree production wiring
    /// overrides this to forward the call into its in-memory map.
    async fn register_executor_route(
        &self,
        _session_id: &str,
        _executor_id: &str,
        _client: Arc<dyn ExecutorPullClient>,
    ) {
    }

    /// Register `route_session_id` as an alias for a canonical executor-side
    /// session. Implementations that do not track aliases fall back to a
    /// regular route, preserving the existing trait contract.
    async fn register_executor_route_alias(
        &self,
        route_session_id: &str,
        _executor_session_id: &str,
        executor_id: &str,
        client: Arc<dyn ExecutorPullClient>,
    ) {
        self.register_executor_route(route_session_id, executor_id, client).await;
    }

    /// Register `route_session_id` as an alias for a canonical executor-side
    /// session and bind the route to the tenant that owns it. Multi-tenant
    /// call sites should prefer this over registering first and binding later
    /// so the route is never observable without tenant ownership metadata.
    async fn register_executor_route_alias_with_tenant(
        &self,
        route_session_id: &str,
        executor_session_id: &str,
        executor_id: &str,
        org_id: &str,
        client: Arc<dyn ExecutorPullClient>,
    ) {
        self.register_executor_route_alias(
            route_session_id,
            executor_session_id,
            executor_id,
            client,
        )
        .await;
        self.bind_route_tenant(route_session_id, org_id).await;
    }

    /// SC9: drop any registered route for `session_id`. Companion to
    /// [`register_executor_route`] — default no-op for the same reason.
    async fn forget_session_route(&self, _session_id: &str) {}

    /// Tell `observer` of every change of the executor a session is routed
    /// to, from now on, and return whether this router reports every route
    /// it serves (Hub Hot-Path Performance L9: the lifecycle feed then names
    /// a session's executor without a lookup per frame). A router whose
    /// routes another process writes (the hosted gateway's, read from the
    /// database) cannot, and returns `false`.
    fn observe_executor_routes(&self, _observer: ExecutorRouteObserver) -> bool {
        false
    }

    /// Drop a route only if it still points at `expected_executor_id`.
    ///
    /// This protects alias routes that can be rebound by a newer child
    /// session: a stale child teardown must not delete the alias if another
    /// live executor already owns it.
    async fn forget_session_route_if_executor_matches(
        &self,
        session_id: &str,
        expected_executor_id: &str,
    ) -> bool {
        match self.route_session(session_id).await {
            Some(ExecutorRoute::Executor { executor_id, .. })
                if executor_id == expected_executor_id =>
            {
                self.forget_session_route(session_id).await;
                true
            }
            _ => false,
        }
    }

    /// Drop a route only if it still points at the exact executor binding
    /// that registered it.
    ///
    /// Parent-recording aliases can move between child sessions on the same
    /// executor. Checking only `executor_id` is not enough in that case: a
    /// stale child teardown must not remove an alias that now forwards to a
    /// newer child session on the same VM.
    async fn forget_session_route_if_executor_binding_matches(
        &self,
        session_id: &str,
        expected_executor_id: &str,
        expected_executor_session_id: &str,
    ) -> bool {
        match self.route_session(session_id).await {
            Some(ExecutorRoute::Executor {
                executor_id,
                executor_session_id,
                ..
            }) if executor_id == expected_executor_id
                && executor_session_id == expected_executor_session_id =>
            {
                self.forget_session_route(session_id).await;
                true
            }
            _ => false,
        }
    }

    /// Look up the org_id that owns the executor route for `id`.
    /// Returns `None` when the router does not track tenant bindings
    /// or the id is not registered.
    ///
    /// Multi-tenant REST handlers MUST consult this before dispatching
    /// a request to an executor-resident resource: returning `None`
    /// (no recorded binding) is the contract for "I cannot prove
    /// tenant ownership of this id" and the handler MUST refuse to
    /// forward the request. Otherwise an authenticated tenant could
    /// ride the QUIC channel of another tenant's executor by guessing
    /// or learning a routed id.
    async fn route_tenant_id(&self, _id: &str) -> Option<String> {
        None
    }

    /// Record the org_id that owns the executor route for `id`.
    /// Default is a no-op so DB-backed read-only routers can ignore
    /// the call. Routers that maintain tenant scope must persist
    /// `(id, org_id)` so subsequent [`route_tenant_id`] calls
    /// surface it.
    async fn bind_route_tenant(&self, _id: &str, _tenant_id: &str) {}
}

/// Errors from the pull-client transport. The REST handlers map these
/// onto either a structured `executor_unreachable` 503 (transport-level
/// failure) or a `ServerError` (protocol-level error from the responder).
#[derive(Debug, Error)]
pub enum PullClientError {
    /// The transport itself failed (the QUIC stream was closed, the
    /// codec rejected the frame, etc.). The caller should mark the
    /// executor unreachable.
    #[error("executor transport failed: {0}")]
    Transport(String),
    /// The responder returned a structured error envelope. Carries the
    /// stable `code` from [`ah_executor_control_proto::PullRpcError`].
    #[error("executor returned an error: {code}: {message}")]
    Responder { code: String, message: String },
    /// The responder returned a response variant the caller didn't
    /// expect (e.g. `BranchFile` in response to `GetSessionDiff`).
    /// Treated as a protocol bug.
    #[error("executor returned mismatched response variant for {method}")]
    UnexpectedVariant { method: &'static str },
}

impl From<CodecError> for PullClientError {
    fn from(value: CodecError) -> Self {
        PullClientError::Transport(value.to_string())
    }
}

impl From<PullRpcError> for PullClientError {
    fn from(value: PullRpcError) -> Self {
        PullClientError::Responder {
            code: value.code,
            message: value.message,
        }
    }
}

/// Transport for the pull-RPC protocol. Production wraps a live
/// `quinn::Connection`; tests inject a synthetic implementation that
/// answers from a fixture map.
#[async_trait]
pub trait ExecutorPullClient: Send + Sync {
    /// Issue one unary RPC against the executor.
    async fn call(&self, request: PullRpcRequest) -> Result<PullRpcResponse, PullClientError>;
}

/// How long a durable `ExecuteAgent` command may wait for its result: the
/// command's TTL, the lifetime of its credential grant, and the lifetime of
/// the credentials minted for it (`hosted_placement::dispatch_request`).
pub const EXECUTE_AGENT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);

/// The value a finished `ExecuteAgent` command keeps in place of the
/// credential reference (or any credential value) it carried.
const REDACTED_CREDENTIAL: &str = "<redacted: delivered>";

/// `request` with its credential reference and any credential value removed:
/// what a durable command keeps once it no longer needs to deliver them.
fn without_credential_values(request: &PullRpcRequest) -> PullRpcRequest {
    let mut redacted = request.clone();
    match &mut redacted {
        PullRpcRequest::ExecuteAgent {
            credential_env,
            credential_files,
            credential_reference,
            ..
        } => {
            for entry in credential_env.iter_mut() {
                entry.value = REDACTED_CREDENTIAL.to_string();
            }
            for file in credential_files.iter_mut() {
                file.contents_utf8 = REDACTED_CREDENTIAL.to_string();
            }
            if credential_reference.is_some() {
                *credential_reference = Some(REDACTED_CREDENTIAL.to_string());
            }
        }
        PullRpcRequest::ExecuteOperation(execution) => {
            for entry in execution.credential_env.iter_mut() {
                entry.value = REDACTED_CREDENTIAL.to_string();
            }
            if execution.credential_reference.is_some() {
                execution.credential_reference = Some(REDACTED_CREDENTIAL.to_string());
            }
        }
        PullRpcRequest::ResumeAgent(resume) => {
            for entry in resume.credential_env.iter_mut() {
                entry.value = REDACTED_CREDENTIAL.to_string();
            }
            if resume.credential_reference.is_some() {
                resume.credential_reference = Some(REDACTED_CREDENTIAL.to_string());
            }
        }
        _ => {}
    }
    redacted
}

/// Move a durable `ExecuteAgent`'s credentials behind a single-use reference
/// (`specs/Durable-Execution-State-and-HA.md` §4, "No long-lived secrets in
/// durable payloads").
///
/// Every `credential_env` and `credential_files` value leaves the request:
/// they are sealed into a grant bound to `binding` (the command, its executor
/// and organization) with the deployment's executor credential key, and the
/// request carries only the grant's reference, which the executor redeems over
/// its own SVID-authenticated connection when the run starts. A request with
/// no credential is returned unchanged with no grant. A credentialed request
/// without a configured key is refused: a durable command never carries a
/// credential value.
///
/// An `ExecuteOperation` is sealed the same way: a registered command's
/// execution carries the SDK token bound to its operation (Graph-Workflows
/// GW4), which a durable command must not hold either. So is a `ResumeAgent`:
/// the continuation of a Manager session carries the Manager's credential
/// (FM23 step 5).
pub fn seal_execute_agent_credentials(
    mut request: PullRpcRequest,
    key: Option<&ah_local_db::ExecutorCredentialKey>,
    binding: &ah_local_db::GrantBinding<'_>,
) -> Result<(PullRpcRequest, Option<ah_local_db::SealedCredentialGrant>), PullClientError> {
    let mut no_files = Vec::new();
    let (credential_env, credential_files, credential_reference) = match &mut request {
        PullRpcRequest::ExecuteAgent {
            credential_env,
            credential_files,
            credential_reference,
            ..
        } => (credential_env, credential_files, credential_reference),
        PullRpcRequest::ExecuteOperation(execution) => (
            &mut execution.credential_env,
            &mut no_files,
            &mut execution.credential_reference,
        ),
        PullRpcRequest::ResumeAgent(resume) => (
            &mut resume.credential_env,
            &mut no_files,
            &mut resume.credential_reference,
        ),
        _ => return Ok((request, None)),
    };
    if credential_env.is_empty() && credential_files.is_empty() {
        return Ok((request, None));
    }
    let key = key.ok_or_else(|| {
        PullClientError::Transport(
            "this server has no executor credential key, and a durable command never carries \
             a credential value; refusing to dispatch a credentialed command"
                .to_string(),
        )
    })?;
    let bundle = ah_executor_control_proto::CredentialBundle {
        credential_env: std::mem::take(credential_env),
        credential_files: std::mem::take(credential_files),
    };
    let plaintext = serde_json::to_vec(&bundle).map_err(|err| {
        PullClientError::Transport(format!("encode the executor credential bundle: {err}"))
    })?;
    let sealed = ah_local_db::seal_credential_grant(key, binding, &plaintext)
        .map_err(|err| PullClientError::Transport(err.to_string()))?;
    *credential_reference = Some(sealed.reference.clone());
    Ok((request, Some(sealed)))
}

/// Production router for the split hosted HTTP/gateway topology.
///
/// A route lookup is a database read; an RPC is a durable command enqueue plus
/// bounded result wait. The executor may reconnect to another gateway while a
/// caller is waiting without invalidating the route or duplicating the command.
pub struct DurableExecutorRouter {
    pool: AnyPool,
    request_database: Option<Arc<Database>>,
    command_timeout: std::time::Duration,
    execution_timeout: std::time::Duration,
    credential_key: Option<ah_local_db::ExecutorCredentialKey>,
}

impl DurableExecutorRouter {
    pub fn new(pool: AnyPool) -> Self {
        Self {
            pool,
            request_database: None,
            command_timeout: std::time::Duration::from_secs(120),
            execution_timeout: EXECUTE_AGENT_TIMEOUT,
            credential_key: None,
        }
    }

    /// Construct the hosted HTTP request router. Unlike [`Self::new`], every
    /// assignment/command operation requires an authenticated tenant supplied
    /// to [`ExecutorSessionRouter::route_session_for_tenant`]. Calling the
    /// legacy ID-only route methods on this router fails closed.
    pub fn for_database(database: Arc<Database>) -> Self {
        Self {
            pool: database.pool().clone(),
            request_database: Some(database),
            command_timeout: std::time::Duration::from_secs(120),
            execution_timeout: EXECUTE_AGENT_TIMEOUT,
            credential_key: None,
        }
    }

    /// Seal the credentials of every `ExecuteAgent` this router dispatches
    /// with `key` (the deployment's `AH_EXECUTOR_CREDENTIAL_KEY`). Without a
    /// key a credentialed `ExecuteAgent` is refused.
    pub fn with_credential_key(mut self, key: Option<ah_local_db::ExecutorCredentialKey>) -> Self {
        self.credential_key = key;
        self
    }

    pub fn with_command_timeout(mut self, command_timeout: std::time::Duration) -> Self {
        self.command_timeout = command_timeout;
        self
    }

    pub fn with_execution_timeout(mut self, execution_timeout: std::time::Duration) -> Self {
        self.execution_timeout = execution_timeout;
        self
    }

    fn executor_route(&self, assignment: HostedExecutorAssignment) -> ExecutorRoute {
        ExecutorRoute::Executor {
            executor_id: assignment.executor_id.clone(),
            executor_session_id: assignment.executor_session_id.clone(),
            client: Arc::new(DurableExecutorPullClient {
                pool: self.pool.clone(),
                request_database: self.request_database.clone(),
                assignment,
                command_timeout: self.command_timeout,
                execution_timeout: self.execution_timeout,
                credential_key: self.credential_key.clone(),
            }),
        }
    }
}

struct DurableExecutorPullClient {
    pool: AnyPool,
    request_database: Option<Arc<Database>>,
    assignment: HostedExecutorAssignment,
    command_timeout: std::time::Duration,
    execution_timeout: std::time::Duration,
    credential_key: Option<ah_local_db::ExecutorCredentialKey>,
}

#[async_trait]
impl ExecutorPullClient for DurableExecutorPullClient {
    async fn call(&self, request: PullRpcRequest) -> Result<PullRpcResponse, PullClientError> {
        // A command that can carry a credential reference keeps, once
        // finished, a payload without it.
        let execute_agent = matches!(
            &request,
            PullRpcRequest::ExecuteAgent { .. }
                | PullRpcRequest::ExecuteOperation(_)
                | PullRpcRequest::ResumeAgent(_)
        );
        // An agent or an operation's program: the placement's own launch.
        let launch = request.is_launch();
        let timeout = if launch {
            self.execution_timeout
        } else {
            self.command_timeout
        };
        let command_id = if launch {
            // One durable non-idempotent launch identity is allocated together
            // with the hosted assignment. Re-entering this call after an HTTP
            // replica restart observes/enqueues the same command rather than
            // launching the agent or the program twice.
            self.assignment.command_id.clone()
        } else {
            uuid::Uuid::new_v4().to_string()
        };
        // A workspace write, snapshot or fork is not idempotent either, and
        // the executor runs it behind its command journal.
        let idempotent = request.is_idempotent();
        let verb = request.method_name().to_string();
        // The command never carries a credential value: an `ExecuteAgent`'s
        // credentials are sealed into a grant bound to this command and its
        // executor, and the command carries the grant's single-use reference.
        let (request, grant) = seal_execute_agent_credentials(
            request,
            self.credential_key.as_ref(),
            &ah_local_db::GrantBinding {
                org_id: &self.assignment.org_id,
                executor_id: &self.assignment.executor_id,
                command_id: &command_id,
            },
        )?;
        let payload = serde_json::json!({ "request": request }).to_string();
        // What the command keeps once it is finished: not even the spent
        // reference.
        let finished_payload = execute_agent.then(|| {
            serde_json::json!({ "request": without_credential_values(&request) }).to_string()
        });
        let store = if let Some(database) = self.request_database.as_deref() {
            CommandStore::for_database(database, &self.assignment.org_id)
        } else {
            CommandStore::new(&self.pool)
        };
        let command = EnqueueCommand {
            command_id: command_id.clone(),
            executor_id: self.assignment.executor_id.clone(),
            cell_id: DEFAULT_CELL_ID.to_string(),
            shard_id: shard_id_for(
                &self.assignment.org_id,
                "session",
                &self.assignment.session_id,
            ),
            org_id: self.assignment.org_id.clone(),
            // A session id is immutable and receives exactly one workflow
            // owner in this first BYO release. The executor persists the
            // accepted epoch and therefore fences any older redelivery.
            shard_epoch: 1,
            verb,
            payload: Some(payload.clone()),
            idempotent,
            priority: 0,
            expires_in_secs: Some(timeout.as_secs() as i64),
        };
        if let Some(grant) = grant.as_ref() {
            // The launch identity is stable, so an `ExecuteAgent` re-entered
            // after a restart finds its command already enqueued. While it
            // still waits for delivery, its payload and grant become this
            // dispatch's (a fresh reference, and the credentials this dispatch
            // minted), atomically; once claimed or delivered, the executor may
            // already hold the earlier reference, so both are kept.
            let installed = store
                .enqueue_with_credential_grant(
                    &command,
                    &ah_local_db::NewCredentialGrant {
                        secret_sha256: &grant.secret_sha256,
                        sealed_bundle: &grant.sealed_bundle,
                    },
                )
                .await
                .map_err(|err| PullClientError::Transport(err.to_string()))?;
            tracing::debug!(
                command_id = %command_id,
                installed = ?installed,
                "enqueued a credentialed command behind a single-use credential reference"
            );
        } else {
            store
                .enqueue(&command)
                .await
                .map_err(|err| PullClientError::Transport(err.to_string()))?;
            if launch {
                // A re-entered launch whose command still waits for delivery
                // carries this dispatch's payload.
                if let Err(err) = store.replace_queued_payload(&command_id, &payload).await {
                    tracing::warn!(
                        command_id = %command_id,
                        error = %err,
                        "failed to refresh a queued command with this dispatch's payload"
                    );
                }
            }
        }

        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let state = store
                .state_of(&command_id)
                .await
                .map_err(|err| PullClientError::Transport(err.to_string()))?;
            if let (Some(state), Some(finished_payload)) =
                (state.as_ref(), finished_payload.as_ref())
            {
                if state.is_terminal() {
                    // A finished command delivers nothing more: keep neither
                    // its spent reference nor its grant
                    // (Durable-Execution-State-and-HA.md §4, "No long-lived
                    // secrets in durable payloads"). A grant is unredeemable
                    // once its command is finished in any case.
                    if let Err(err) =
                        store.redact_finished_payload(&command_id, finished_payload).await
                    {
                        tracing::warn!(
                            command_id = %command_id,
                            error = %err,
                            "failed to remove the credential reference from a finished command"
                        );
                    }
                    if grant.is_some() {
                        if let Err(err) = ah_local_db::ExecutorCredentialGrantStore::new(&self.pool)
                            .revoke(&command_id)
                            .await
                        {
                            tracing::warn!(
                                command_id = %command_id,
                                error = %err,
                                "failed to delete the credential grant of a finished command"
                            );
                        }
                    }
                }
            }
            match state {
                Some(CommandState::Succeeded) => {
                    let result = store
                        .result_of(&command_id)
                        .await
                        .map_err(|err| PullClientError::Transport(err.to_string()))?
                        .ok_or_else(|| {
                            PullClientError::Transport(
                                "durable executor command succeeded without a result".to_string(),
                            )
                        })?;
                    return serde_json::from_str(&result).map_err(|err| {
                        PullClientError::Transport(format!(
                            "decode durable executor command result: {err}"
                        ))
                    });
                }
                Some(state) if state.is_terminal() => {
                    let detail = store
                        .result_of(&command_id)
                        .await
                        .ok()
                        .flatten()
                        .unwrap_or_else(|| state.as_str().to_string());
                    return Err(PullClientError::Responder {
                        code: state.as_str().to_string(),
                        message: detail,
                    });
                }
                None => {
                    return Err(PullClientError::Transport(
                        "durable executor command disappeared".to_string(),
                    ));
                }
                _ => {}
            }

            if tokio::time::Instant::now() >= deadline {
                return Err(PullClientError::Transport(format!(
                    "durable executor command timed out after {} seconds",
                    timeout.as_secs()
                )));
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    }
}

#[async_trait]
impl ExecutorSessionRouter for DurableExecutorRouter {
    async fn route_session(&self, session_id: &str) -> Option<ExecutorRoute> {
        if self.request_database.is_some() {
            return None;
        }
        let assignment = HostedExecutorAssignmentStore::new(&self.pool)
            .get(session_id)
            .await
            .ok()
            .flatten()?;
        Some(self.executor_route(assignment))
    }

    async fn route_session_for_tenant(
        &self,
        tenant: &TenantContext,
        session_id: &str,
    ) -> Option<ExecutorRoute> {
        let database = self.request_database.as_deref()?;
        let assignment = HostedExecutorAssignmentStore::for_database(database, tenant)
            .get(session_id)
            .await
            .ok()
            .flatten()?;
        Some(self.executor_route(assignment))
    }

    async fn route_tenant_id(&self, id: &str) -> Option<String> {
        if self.request_database.is_some() {
            return None;
        }
        HostedExecutorAssignmentStore::new(&self.pool)
            .get(id)
            .await
            .ok()
            .flatten()
            .map(|assignment| assignment.org_id)
    }
}

/// Typed wrapper around [`ExecutorPullClient::call`] for callers that
/// want a strongly-typed payload back. Returns
/// [`PullClientError::UnexpectedVariant`] if the responder returned the
/// wrong variant.
pub struct TypedPullClient<'a> {
    pub inner: &'a dyn ExecutorPullClient,
}

impl<'a> TypedPullClient<'a> {
    pub fn new(inner: &'a dyn ExecutorPullClient) -> Self {
        Self { inner }
    }

    pub async fn session_diff(
        &self,
        session_id: String,
    ) -> Result<SessionDiffPayload, PullClientError> {
        match self.inner.call(PullRpcRequest::GetSessionDiff { session_id }).await? {
            PullRpcResponse::SessionDiff(p) => Ok(p),
            PullRpcResponse::Error(e) => Err(e.into()),
            _ => Err(PullClientError::UnexpectedVariant {
                method: "get_session_diff",
            }),
        }
    }

    pub async fn session_diff_path(
        &self,
        session_id: String,
        path: String,
    ) -> Result<SessionDiffPathPayload, PullClientError> {
        match self.inner.call(PullRpcRequest::GetSessionDiffPath { session_id, path }).await? {
            PullRpcResponse::SessionDiffPath(p) => Ok(p),
            PullRpcResponse::Error(e) => Err(e.into()),
            _ => Err(PullClientError::UnexpectedVariant {
                method: "get_session_diff_path",
            }),
        }
    }

    pub async fn read_session_file(
        &self,
        session_id: String,
        path: String,
    ) -> Result<SessionFilePayload, PullClientError> {
        match self.inner.call(PullRpcRequest::ReadSessionFile { session_id, path }).await? {
            PullRpcResponse::SessionFile(p) => Ok(p),
            PullRpcResponse::Error(e) => Err(e.into()),
            _ => Err(PullClientError::UnexpectedVariant {
                method: "read_session_file",
            }),
        }
    }

    pub async fn list_branches(
        &self,
        workspace_path: Option<String>,
    ) -> Result<BranchesPayload, PullClientError> {
        match self.inner.call(PullRpcRequest::ListBranches { workspace_path }).await? {
            PullRpcResponse::Branches(p) => Ok(p),
            PullRpcResponse::Error(e) => Err(e.into()),
            _ => Err(PullClientError::UnexpectedVariant {
                method: "list_branches",
            }),
        }
    }

    pub async fn branch_status(
        &self,
        branch_id: String,
    ) -> Result<BranchStatusPayload, PullClientError> {
        match self.inner.call(PullRpcRequest::BranchStatus { branch_id }).await? {
            PullRpcResponse::BranchStatus(p) => Ok(p),
            PullRpcResponse::Error(e) => Err(e.into()),
            _ => Err(PullClientError::UnexpectedVariant {
                method: "branch_status",
            }),
        }
    }

    pub async fn branch_diff(
        &self,
        branch_id: String,
        against: Option<String>,
    ) -> Result<BranchDiffPayload, PullClientError> {
        match self.inner.call(PullRpcRequest::BranchDiff { branch_id, against }).await? {
            PullRpcResponse::BranchDiff(p) => Ok(p),
            PullRpcResponse::Error(e) => Err(e.into()),
            _ => Err(PullClientError::UnexpectedVariant {
                method: "branch_diff",
            }),
        }
    }

    pub async fn read_branch_file(
        &self,
        branch_id: String,
        path: String,
    ) -> Result<BranchFilePayload, PullClientError> {
        match self.inner.call(PullRpcRequest::ReadBranchFile { branch_id, path }).await? {
            PullRpcResponse::BranchFile(p) => Ok(p),
            PullRpcResponse::Error(e) => Err(e.into()),
            _ => Err(PullClientError::UnexpectedVariant {
                method: "read_branch_file",
            }),
        }
    }

    pub async fn write_branch_file(
        &self,
        branch_id: String,
        path: String,
        bytes_b64: String,
    ) -> Result<BranchFileWrittenPayload, PullClientError> {
        match self
            .inner
            .call(PullRpcRequest::WriteBranchFile {
                branch_id,
                path,
                bytes_b64,
            })
            .await?
        {
            PullRpcResponse::BranchFileWritten(p) => Ok(p),
            PullRpcResponse::Error(e) => Err(e.into()),
            _ => Err(PullClientError::UnexpectedVariant {
                method: "write_branch_file",
            }),
        }
    }

    /// Session-Sharing M15: fetch the executor-rendered recording moment
    /// index for `session_id`.
    pub async fn recording_moments(
        &self,
        session_id: String,
    ) -> Result<RecordingRpcPayload, PullClientError> {
        match self.inner.call(PullRpcRequest::GetRecordingMoments { session_id }).await? {
            PullRpcResponse::RecordingMoments(p) => Ok(p),
            PullRpcResponse::Error(e) => Err(e.into()),
            _ => Err(PullClientError::UnexpectedVariant {
                method: "get_recording_moments",
            }),
        }
    }

    /// Session-Sharing M15: seek-at-moment against the executor's recording.
    /// `request_json` is a serialized `RecordingSeekRequest`.
    pub async fn recording_seek(
        &self,
        session_id: String,
        request_json: String,
    ) -> Result<RecordingRpcPayload, PullClientError> {
        match self
            .inner
            .call(PullRpcRequest::RecordingSeek {
                session_id,
                request_json,
            })
            .await?
        {
            PullRpcResponse::RecordingSeek(p) => Ok(p),
            PullRpcResponse::Error(e) => Err(e.into()),
            _ => Err(PullClientError::UnexpectedVariant {
                method: "recording_seek",
            }),
        }
    }

    /// Session-Sharing M15: bounded history range from the executor's
    /// recording. `query_json` is a serialized `RecordingHistoryQuery`.
    pub async fn recording_history(
        &self,
        session_id: String,
        query_json: String,
    ) -> Result<RecordingRpcPayload, PullClientError> {
        match self
            .inner
            .call(PullRpcRequest::GetRecordingHistory {
                session_id,
                query_json,
            })
            .await?
        {
            PullRpcResponse::RecordingHistory(p) => Ok(p),
            PullRpcResponse::Error(e) => Err(e.into()),
            _ => Err(PullClientError::UnexpectedVariant {
                method: "get_recording_history",
            }),
        }
    }

    pub async fn session_logs(
        &self,
        session_id: String,
        since: Option<u64>,
        until: Option<u64>,
        limit: Option<u32>,
    ) -> Result<SessionLogsPayload, PullClientError> {
        match self
            .inner
            .call(PullRpcRequest::GetSessionLogs {
                session_id,
                since,
                until,
                limit,
            })
            .await?
        {
            PullRpcResponse::SessionLogs(p) => Ok(p),
            PullRpcResponse::Error(e) => Err(e.into()),
            _ => Err(PullClientError::UnexpectedVariant {
                method: "get_session_logs",
            }),
        }
    }
}

// =============================================================================
// Static (in-memory) router — used by tests and the M15 dev wiring
// =============================================================================

/// Simple `Arc<RwLock<HashMap<session_id, ExecutorRoute>>>`-backed
/// implementation of [`ExecutorSessionRouter`]. Tests build one of these,
/// install routes, and inject it into `AppState`. Production wiring of
/// this trait will pull from `sessions.executor_id` once the persistent
/// column lands.
pub struct StaticExecutorRouter {
    routes: RwLock<std::collections::HashMap<String, RouteEntry>>,
    /// Told of every change of a session's executor
    /// ([`ExecutorSessionRouter::observe_executor_routes`]), under the
    /// routes' lock, so a session's changes reach it in order.
    observer: std::sync::OnceLock<ExecutorRouteObserver>,
    /// Told of every route with its full binding, in the same order
    /// ([`Self::observe_route_rows`]): a hub replica records them so its peers
    /// can reach the session's executor (FHA-M9 G2).
    row_observer: std::sync::OnceLock<RouteRowObserver>,
}

/// A session's route as a peer replica needs it (FHA-M9 G2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteRow {
    pub executor_id: String,
    pub executor_session_id: String,
    /// The route's tenant binding, when it has one.
    pub org_id: Option<String>,
}

/// Told that the router now routes a session (the first argument) as the
/// second says (`None`: to no executor).
pub type RouteRowObserver = Arc<dyn Fn(&str, Option<&RouteRow>) + Send + Sync>;

/// Told that the router now routes a session (the first argument) to an
/// enrolled executor (the second; `None`: to none).
pub type ExecutorRouteObserver = Arc<dyn Fn(&str, Option<&str>) + Send + Sync>;

#[derive(Clone)]
struct RouteEntry {
    executor_id: Option<String>,
    executor_session_id: Option<String>,
    client: Option<Arc<dyn ExecutorPullClient>>,
    /// Tenant_id that owns the route, when known. `None` means
    /// "no tenant binding recorded"; consumers in multi-tenant mode
    /// must refuse to dispatch when this is `None` because they
    /// cannot prove the caller owns the route.
    org_id: Option<String>,
}

impl StaticExecutorRouter {
    pub fn new() -> Self {
        Self {
            routes: RwLock::new(std::collections::HashMap::new()),
            observer: std::sync::OnceLock::new(),
            row_observer: std::sync::OnceLock::new(),
        }
    }

    /// Tell the observers that `session_id` is now routed as `row` says.
    fn report(&self, session_id: &str, row: Option<&RouteRow>) {
        if let Some(observer) = self.observer.get() {
            observer(session_id, row.map(|row| row.executor_id.as_str()));
        }
        if let Some(observer) = self.row_observer.get() {
            observer(session_id, row);
        }
    }

    /// Be told of every route with its full binding, under the routes' lock
    /// so a session's changes arrive in order. One observer; `false` when one
    /// is already set.
    pub fn observe_route_rows(&self, observer: RouteRowObserver) -> bool {
        self.row_observer.set(observer).is_ok()
    }

    /// Mark `session_id` as executor-resident on `executor_id`, with
    /// `client` as the pull-RPC transport.
    pub async fn set_executor_route(
        &self,
        session_id: impl Into<String>,
        executor_id: impl Into<String>,
        client: Arc<dyn ExecutorPullClient>,
    ) {
        let session_id = session_id.into();
        self.set_executor_route_alias(session_id.clone(), session_id, executor_id, client)
            .await;
    }

    /// Mark `route_session_id` as executor-resident while forwarding RPCs
    /// with `executor_session_id`.
    pub async fn set_executor_route_alias(
        &self,
        route_session_id: impl Into<String>,
        executor_session_id: impl Into<String>,
        executor_id: impl Into<String>,
        client: Arc<dyn ExecutorPullClient>,
    ) {
        let route_session_id = route_session_id.into();
        let executor_session_id = executor_session_id.into();
        let executor_id = executor_id.into();
        let mut routes = self.routes.write().await;
        let previous_tenant = routes.get(&route_session_id).and_then(|entry| entry.org_id.clone());
        self.report(
            &route_session_id,
            Some(&RouteRow {
                executor_id: executor_id.clone(),
                executor_session_id: executor_session_id.clone(),
                org_id: previous_tenant.clone(),
            }),
        );
        routes.insert(
            route_session_id,
            RouteEntry {
                executor_id: Some(executor_id),
                executor_session_id: Some(executor_session_id),
                client: Some(client),
                org_id: previous_tenant,
            },
        );
    }

    /// Mark `route_session_id` as executor-resident while forwarding RPCs
    /// with `executor_session_id`, recording the owning tenant atomically.
    pub async fn set_executor_route_alias_with_tenant(
        &self,
        route_session_id: impl Into<String>,
        executor_session_id: impl Into<String>,
        executor_id: impl Into<String>,
        org_id: impl Into<String>,
        client: Arc<dyn ExecutorPullClient>,
    ) {
        let route_session_id = route_session_id.into();
        let executor_id = executor_id.into();
        let executor_session_id = executor_session_id.into();
        let org_id = org_id.into();
        let mut routes = self.routes.write().await;
        self.report(
            &route_session_id,
            Some(&RouteRow {
                executor_id: executor_id.clone(),
                executor_session_id: executor_session_id.clone(),
                org_id: Some(org_id.clone()),
            }),
        );
        routes.insert(
            route_session_id,
            RouteEntry {
                executor_id: Some(executor_id),
                executor_session_id: Some(executor_session_id),
                client: Some(client),
                org_id: Some(org_id),
            },
        );
    }

    /// Mark `session_id` as executor-resident on `executor_id` with the
    /// tenant binding baked in. Multi-tenant call sites should prefer
    /// this over [`set_executor_route`] + a separate
    /// [`bind_route_tenant`] so the route is never reachable without an
    /// owning tenant recorded.
    pub async fn set_executor_route_with_tenant(
        &self,
        session_id: impl Into<String>,
        executor_id: impl Into<String>,
        org_id: impl Into<String>,
        client: Arc<dyn ExecutorPullClient>,
    ) {
        let session_id = session_id.into();
        self.set_executor_route_alias_with_tenant(
            session_id.clone(),
            session_id,
            executor_id,
            org_id,
            client,
        )
        .await;
    }

    /// Explicitly mark `session_id` as server-resident.
    pub async fn set_local_route(&self, session_id: impl Into<String>) {
        let session_id = session_id.into();
        let mut routes = self.routes.write().await;
        self.report(&session_id, None);
        routes.insert(
            session_id,
            RouteEntry {
                executor_id: None,
                executor_session_id: None,
                client: None,
                org_id: None,
            },
        );
    }

    /// SC22 D1: drop every route to `org_id`'s executor `executor_id`.
    /// Invoked by the fleet QUIC accept loop after an executor's
    /// enrollment connection tears down (Goodbye or `accept_bi` failure)
    /// so a session_id that was last routed to the now-gone executor
    /// doesn't keep pointing at a stale `ExecutorPullClient` handle.
    /// Returns the count of routes removed for log/metrics purposes.
    ///
    /// `org_id` is the organization the closed connection's SVID
    /// authorized. An executor id is not unique across organizations, so a
    /// route bound to another organization stays: that organization's
    /// executor under the same id may still be connected. A route bound to
    /// no organization (a single-user or development route) under the id
    /// goes too, since it cannot prove it belongs to a connection that is
    /// still up; dropping a route only makes the next dispatch resolve it
    /// afresh. Server-resident routes (`set_local_route`) are left alone —
    /// they have no executor binding.
    pub async fn forget_routes_for_executor(&self, executor_id: &str, org_id: &str) -> usize {
        let mut routes = self.routes.write().await;
        let mut victims: Vec<String> = Vec::new();
        for (session_id, entry) in routes.iter() {
            if entry.executor_id.as_deref() == Some(executor_id)
                && entry.org_id.as_deref().is_none_or(|route_org| route_org == org_id)
            {
                victims.push(session_id.clone());
            }
        }
        let count = victims.len();
        for victim in victims {
            routes.remove(&victim);
            self.report(&victim, None);
        }
        count
    }

    pub async fn forget_session_route_if_executor_matches(
        &self,
        session_id: &str,
        expected_executor_id: &str,
    ) -> bool {
        let mut routes = self.routes.write().await;
        let should_remove = routes.get(session_id).and_then(|entry| entry.executor_id.as_deref())
            == Some(expected_executor_id);
        if should_remove {
            routes.remove(session_id);
            self.report(session_id, None);
        }
        should_remove
    }

    pub async fn forget_session_route_if_executor_binding_matches(
        &self,
        session_id: &str,
        expected_executor_id: &str,
        expected_executor_session_id: &str,
    ) -> bool {
        let mut routes = self.routes.write().await;
        let should_remove = routes.get(session_id).is_some_and(|entry| {
            entry.executor_id.as_deref() == Some(expected_executor_id)
                && entry.executor_session_id.as_deref().unwrap_or(session_id)
                    == expected_executor_session_id
        });
        if should_remove {
            routes.remove(session_id);
            self.report(session_id, None);
        }
        should_remove
    }
}

impl Default for StaticExecutorRouter {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl ExecutorSessionRouter for StaticExecutorRouter {
    async fn route_session(&self, session_id: &str) -> Option<ExecutorRoute> {
        let entry = self.routes.read().await.get(session_id).cloned()?;
        match (entry.executor_id, entry.client) {
            (Some(executor_id), Some(client)) => Some(ExecutorRoute::Executor {
                executor_session_id: entry
                    .executor_session_id
                    .unwrap_or_else(|| session_id.to_string()),
                executor_id,
                client,
            }),
            _ => Some(ExecutorRoute::Local),
        }
    }

    async fn register_executor_route(
        &self,
        session_id: &str,
        executor_id: &str,
        client: Arc<dyn ExecutorPullClient>,
    ) {
        self.set_executor_route(session_id.to_string(), executor_id.to_string(), client)
            .await;
    }

    async fn register_executor_route_alias(
        &self,
        route_session_id: &str,
        executor_session_id: &str,
        executor_id: &str,
        client: Arc<dyn ExecutorPullClient>,
    ) {
        self.set_executor_route_alias(
            route_session_id.to_string(),
            executor_session_id.to_string(),
            executor_id.to_string(),
            client,
        )
        .await;
    }

    async fn register_executor_route_alias_with_tenant(
        &self,
        route_session_id: &str,
        executor_session_id: &str,
        executor_id: &str,
        org_id: &str,
        client: Arc<dyn ExecutorPullClient>,
    ) {
        self.set_executor_route_alias_with_tenant(
            route_session_id.to_string(),
            executor_session_id.to_string(),
            executor_id.to_string(),
            org_id.to_string(),
            client,
        )
        .await;
    }

    async fn forget_session_route(&self, session_id: &str) {
        let mut routes = self.routes.write().await;
        if routes.remove(session_id).is_some() {
            self.report(session_id, None);
        }
    }

    fn observe_executor_routes(&self, observer: ExecutorRouteObserver) -> bool {
        // One observer: the server's lifecycle journal. A second server on
        // the same router is not told, and looks executors up per frame.
        self.observer.set(observer).is_ok()
    }

    async fn forget_session_route_if_executor_matches(
        &self,
        session_id: &str,
        expected_executor_id: &str,
    ) -> bool {
        Self::forget_session_route_if_executor_matches(self, session_id, expected_executor_id).await
    }

    async fn forget_session_route_if_executor_binding_matches(
        &self,
        session_id: &str,
        expected_executor_id: &str,
        expected_executor_session_id: &str,
    ) -> bool {
        Self::forget_session_route_if_executor_binding_matches(
            self,
            session_id,
            expected_executor_id,
            expected_executor_session_id,
        )
        .await
    }

    async fn route_tenant_id(&self, id: &str) -> Option<String> {
        self.routes.read().await.get(id).and_then(|entry| entry.org_id.clone())
    }

    async fn bind_route_tenant(&self, id: &str, org_id: &str) {
        let mut routes = self.routes.write().await;
        if let Some(entry) = routes.get_mut(id) {
            entry.org_id = Some(org_id.to_string());
            // The route's binding changed: its row follows (FHA-M9 G2).
            if let (Some(executor_id), Some(executor_session_id)) =
                (entry.executor_id.clone(), entry.executor_session_id.clone())
            {
                let row = RouteRow {
                    executor_id,
                    executor_session_id,
                    org_id: entry.org_id.clone(),
                };
                self.report(id, Some(&row));
            }
        } else {
            routes.insert(
                id.to_string(),
                RouteEntry {
                    executor_id: None,
                    executor_session_id: None,
                    client: None,
                    org_id: Some(org_id.to_string()),
                },
            );
        }
    }
}

// =============================================================================
// Presence resolution — used by REST handlers to decide between dispatch
// and `503 + executor_unreachable`.
// =============================================================================

/// Decision returned by [`resolve_executor_dispatch`]: the REST handler
/// either gets a typed client to use, or a `503` payload to surface.
pub enum DispatchDecision<'a> {
    /// Forward the RPC; presence is `Available` or `Degraded`.
    Dispatch {
        executor_id: String,
        executor_session_id: String,
        client: TypedPullClient<'a>,
    },
    /// Return `503` with the structured body. `presence` is the
    /// machine-readable presence state ("lost" or "reaped").
    Unreachable {
        executor_id: String,
        presence: &'static str,
    },
    /// Fall through to the existing local-only handler — no router
    /// opinion, or the router said explicit `Local`.
    LocalFallback,
}

/// Resolve a session_id against the router + presence registry. The
/// caller passes `route` (the result of
/// [`ExecutorSessionRouter::route_session`]) so it can reuse the borrow
/// for the typed client.
pub fn resolve_executor_dispatch<'a>(
    route: &'a ExecutorRoute,
    presence: Option<&ExecutorPresence>,
) -> DispatchDecision<'a> {
    match route {
        ExecutorRoute::Local => DispatchDecision::LocalFallback,
        ExecutorRoute::Executor {
            executor_id,
            executor_session_id,
            client,
        } => match presence {
            Some(ExecutorPresence::Lost) => DispatchDecision::Unreachable {
                executor_id: executor_id.clone(),
                presence: "lost",
            },
            Some(ExecutorPresence::Reaped) => DispatchDecision::Unreachable {
                executor_id: executor_id.clone(),
                presence: "reaped",
            },
            // Available, Degraded, or no presence row — try to dispatch.
            // The actual transport will surface a transport error if the
            // executor is unreachable mid-flight.
            _ => DispatchDecision::Dispatch {
                executor_id: executor_id.clone(),
                executor_session_id: executor_session_id.clone(),
                client: TypedPullClient::new(client.as_ref()),
            },
        },
    }
}

/// Helper that looks up the executor `scope` resolves `executor_id` to in the
/// presence registry, returning the current `ExecutorPresence` value or `None`
/// if absent. A request passes its own organization's scope
/// ([`PresenceScope::for_request`]): another organization's executor under the
/// same id never decides whether this organization's session is reachable.
pub async fn current_presence(
    registry: &ExecutorPresenceRegistry,
    executor_id: &str,
    scope: &PresenceScope,
) -> Option<ExecutorPresence> {
    registry.snapshot_in(executor_id, scope).await.map(|rec| rec.state.presence)
}

/// LR1 helper: when the dispatcher is about to forward to `executor_id`
/// but the presence registry says the executor is not currently
/// `Available` (or `Degraded`, which still has the connection up),
/// invoke the `ServiceActivator` and poll the presence registry for
/// the executor to come online.
///
/// Returns `Ok(())` if the executor is or becomes `Available` /
/// `Degraded` within `wait`. Returns `Err(presence_tag)` if it never
/// does — the caller surfaces the existing `503 executor_unreachable`
/// response with `presence_tag` as the body's `presence` field
/// (typically `"lost"`, `"reaped"`, or `"unknown"`).
pub async fn ensure_executor_available(
    registry: &ExecutorPresenceRegistry,
    activator: &dyn crate::service_activator::ServiceActivator,
    executor_id: &str,
    scope: &PresenceScope,
    wait: std::time::Duration,
) -> Result<(), &'static str> {
    // Fast-path: already up.
    if let Some(p) = current_presence(registry, executor_id, scope).await {
        if matches!(p, ExecutorPresence::Available | ExecutorPresence::Degraded) {
            return Ok(());
        }
    }

    // Request the wake-up; log and continue even on error — the executor
    // may still come back on its own (e.g. a slow socket-activated
    // launch).
    if let Err(err) = activator.activate(executor_id).await {
        tracing::warn!(
            component = "executor-activation",
            executor_id = %executor_id,
            error = %err,
            "service activator returned an error; will still wait for presence"
        );
    } else {
        tracing::info!(
            component = "executor-activation",
            executor_id = %executor_id,
            "requested activation; waiting for executor to come online"
        );
    }

    // Poll the presence registry for the executor to become Available
    // (or Degraded — heartbeats may have skipped during the warm-up).
    let deadline = tokio::time::Instant::now() + wait;
    let poll = std::time::Duration::from_millis(50);
    loop {
        if let Some(p) = current_presence(registry, executor_id, scope).await {
            match p {
                ExecutorPresence::Available | ExecutorPresence::Degraded => return Ok(()),
                ExecutorPresence::Lost => {
                    if tokio::time::Instant::now() >= deadline {
                        return Err("lost");
                    }
                }
                ExecutorPresence::Reaped => {
                    if tokio::time::Instant::now() >= deadline {
                        return Err("reaped");
                    }
                }
            }
        } else if tokio::time::Instant::now() >= deadline {
            return Err("unknown");
        }
        if tokio::time::Instant::now() >= deadline {
            return Err("unknown");
        }
        tokio::time::sleep(poll).await;
    }
}

// =============================================================================
// QUIC-backed production client
// =============================================================================

/// [`ExecutorPullClient`] backed by a live `quinn::Connection`. Each
/// `call()` opens a fresh bidi stream, sends the JSON-encoded request,
/// reads the response, and returns. Stream-level errors are mapped onto
/// `PullClientError::Transport`.
pub struct QuicPullClient {
    conn: quinn::Connection,
}

impl QuicPullClient {
    pub fn new(conn: quinn::Connection) -> Self {
        Self { conn }
    }
}

#[async_trait]
impl ExecutorPullClient for QuicPullClient {
    async fn call(&self, request: PullRpcRequest) -> Result<PullRpcResponse, PullClientError> {
        let response = ah_executor_control_proto::unary_call(&self.conn, &request)
            .await
            .map_err(PullClientError::from)?;
        Ok(response)
    }
}

impl std::fmt::Debug for ExecutorRoute {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ExecutorRoute::Local => f.write_str("ExecutorRoute::Local"),
            ExecutorRoute::Executor {
                executor_id,
                executor_session_id,
                ..
            } => f
                .debug_struct("ExecutorRoute::Executor")
                .field("executor_id", executor_id)
                .field("executor_session_id", executor_session_id)
                .finish(),
        }
    }
}

#[cfg(test)]
#[allow(clippy::items_after_test_module)]
mod tests {
    use super::*;
    use ah_executor_control_proto::{AgentExitPayload, SessionDiffPayload};
    use ah_local_db::{
        Database, NewHostedExecutorAssignment, OwnedExecutor, SessionRecord, SessionStore,
        TenantContext,
    };

    struct StubClient {
        diff: SessionDiffPayload,
    }

    #[async_trait]
    impl ExecutorPullClient for StubClient {
        async fn call(&self, request: PullRpcRequest) -> Result<PullRpcResponse, PullClientError> {
            match request {
                PullRpcRequest::GetSessionDiff { .. } => {
                    Ok(PullRpcResponse::SessionDiff(self.diff.clone()))
                }
                _ => Ok(PullRpcResponse::Error(PullRpcError::not_implemented(
                    "stub",
                ))),
            }
        }
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn typed_client_unwraps_session_diff() {
        let client: Arc<dyn ExecutorPullClient> = Arc::new(StubClient {
            diff: SessionDiffPayload {
                session_id: "s".into(),
                from_snapshot_id: "a".into(),
                to_snapshot_id: "b".into(),
                diff: "".into(),
                stat: "".into(),
                files_changed: 0,
                lines_added: 0,
                lines_removed: 0,
                files: Vec::new(),
            },
        });
        let typed = TypedPullClient::new(client.as_ref());
        let payload = typed.session_diff("s".into()).await.expect("session diff");
        assert_eq!(payload.session_id, "s");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn durable_router_reuses_stable_execute_command_across_replica_reentry() {
        let db = Database::open_in_memory().await.expect("database");
        let tenant = TenantContext::default();
        SessionStore::new(db.pool(), &tenant)
            .insert(&SessionRecord {
                id: "hosted-session".to_string(),
                task_id: None,
                role: None,
                project_id: None,
                repo_id: None,
                workspace_id: None,
                agent_id: None,
                runtime_id: None,
                multiplexer_kind: None,
                mux_session: None,
                mux_window: None,
                pane_left: None,
                pane_right: None,
                pid_agent: None,
                status: "queued".to_string(),
                log_path: None,
                workspace_path: Some("/workspace".to_string()),
                started_at: "2026-07-19T00:00:00Z".to_string(),
                ended_at: None,
                agent_config: None,
                runtime_config: None,
                parent_session_ids: None,
                continues_from: None,
                forked_from_session_id: None,
                forked_from_moment_id: None,
                forked_from_snapshot_id: None,
                agentharborfs_branch_id: None,
                base_snapshot_id: None,
                head_snapshot_id: None,
                starting_point_selection_kind: None,
                starting_point_artifact_identity: None,
                starting_point_fallback_reason: None,
                associated_account: None,
                associated_provider: None,
                account_lineage: Vec::new(),
                effective_allowed_providers: None,
                effective_allowed_accounts: None,
                history_exposed_repositories: Vec::new(),
                priority: Default::default(),
                origin_front_end: Default::default(),
                workspace_facts: None,
                governing_data_sources: Vec::new(),
            })
            .await
            .expect("session");
        HostedExecutorAssignmentStore::new(db.pool())
            .assign(NewHostedExecutorAssignment {
                session_id: "hosted-session",
                org_id: tenant.org_id().as_ref(),
                team_id: None,
                executor_id: "executor-a",
                executor_session_id: "hosted-session",
                command_id: "stable-execute-command",
                request_payload: r#"{"method":"execute_agent"}"#,
            })
            .await
            .expect("assignment");

        let router = DurableExecutorRouter::new(db.pool().clone())
            .with_execution_timeout(std::time::Duration::from_secs(5));
        let Some(ExecutorRoute::Executor { client, .. }) =
            router.route_session("hosted-session").await
        else {
            panic!("durable route missing");
        };
        let request = PullRpcRequest::ExecuteAgent {
            session_id: Some("hosted-session".to_string()),
            agent: "codex".to_string(),
            prompt: Some("ship it".to_string()),
            cwd: Some("/workspace".to_string()),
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
        let first_client = client.clone();
        let first_request = request.clone();
        let first = tokio::spawn(async move { first_client.call(first_request).await });

        let commands = CommandStore::new(db.pool());
        // The local gateway binds the connection to the local fleet's tenant,
        // the org the assignment stamped on the command.
        let owned = [OwnedExecutor::in_org(
            "executor-a",
            tenant.org_id().as_ref(),
        )];
        let claimed = tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                if let Some(claimed) =
                    commands.claim_next_for("gateway-a", &owned, 60).await.expect("claim")
                {
                    break claimed;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("command enqueued");
        assert_eq!(claimed.command_id, "stable-execute-command");
        commands.mark_sent(&claimed.command_id, "gateway-a").await.expect("mark sent");
        let response = PullRpcResponse::AgentExited(AgentExitPayload {
            exit_code: 0,
            stdout: "completed once".to_string(),
            stderr: String::new(),
            output_files: Vec::new(),
        });
        commands
            .mark_succeeded(
                &claimed.command_id,
                Some(&serde_json::to_string(&response).unwrap()),
                "gateway-a",
            )
            .await
            .expect("mark succeeded");

        assert_eq!(first.await.unwrap().unwrap(), response);
        assert_eq!(
            client.call(request).await.expect("replica reentry result"),
            response,
            "a restarted HTTP workflow must observe the stored result instead of allocating another execution identity"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn static_router_returns_executor_route() {
        let router = StaticExecutorRouter::new();
        let client: Arc<dyn ExecutorPullClient> = Arc::new(StubClient {
            diff: SessionDiffPayload {
                session_id: "s".into(),
                from_snapshot_id: "a".into(),
                to_snapshot_id: "b".into(),
                diff: "".into(),
                stat: "".into(),
                files_changed: 0,
                lines_added: 0,
                lines_removed: 0,
                files: Vec::new(),
            },
        });
        router.set_executor_route("sess-1", "exec-1", client).await;
        match router.route_session("sess-1").await {
            Some(ExecutorRoute::Executor { executor_id, .. }) => {
                assert_eq!(executor_id, "exec-1");
            }
            other => panic!("unexpected route: {other:?}"),
        }
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn router_returns_none_for_unknown_session() {
        let router = StaticExecutorRouter::new();
        assert!(router.route_session("no-such-session").await.is_none());
    }

    /// SC22 D1: `forget_routes_for_executor` drops every executor
    /// route that mentions the given `executor_id` and leaves
    /// unrelated routes (other executors + server-resident routes)
    /// alone. The return value is the number of routes removed.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn forget_routes_for_executor_drops_matching_routes() {
        let router = StaticExecutorRouter::new();
        let stub: Arc<dyn ExecutorPullClient> = Arc::new(StubClient {
            diff: SessionDiffPayload {
                session_id: "ignored".into(),
                from_snapshot_id: "a".into(),
                to_snapshot_id: "b".into(),
                diff: "".into(),
                stat: "".into(),
                files_changed: 0,
                lines_added: 0,
                lines_removed: 0,
                files: Vec::new(),
            },
        });

        // Two sessions on the doomed executor, one on a survivor,
        // one server-resident.
        router.set_executor_route("sess-a", "doomed-exec", stub.clone()).await;
        router.set_executor_route("sess-b", "doomed-exec", stub.clone()).await;
        router.set_executor_route("sess-c", "other-exec", stub.clone()).await;
        router.set_local_route("sess-local").await;

        let removed = router.forget_routes_for_executor("doomed-exec", "org").await;
        assert_eq!(removed, 2, "should report two doomed routes removed");

        // Routes for the doomed executor are gone.
        assert!(router.route_session("sess-a").await.is_none());
        assert!(router.route_session("sess-b").await.is_none());

        // Routes for the other executor + the server-resident route
        // survive untouched.
        match router.route_session("sess-c").await {
            Some(ExecutorRoute::Executor { executor_id, .. }) => {
                assert_eq!(executor_id, "other-exec");
            }
            other => panic!("survivor executor route corrupted: {other:?}"),
        }
        match router.route_session("sess-local").await {
            Some(ExecutorRoute::Local) => (),
            other => panic!("local route corrupted: {other:?}"),
        }

        // A second call is a no-op (idempotent).
        let removed_again = router.forget_routes_for_executor("doomed-exec", "org").await;
        assert_eq!(removed_again, 0);
    }

    /// Hub Hot-Path Performance L9: the router tells its observer of every
    /// change of the executor a session is routed to, so the lifecycle feed
    /// names it without a lookup per frame; a second observer is refused
    /// (that server keeps looking executors up).
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn the_static_router_reports_every_route_change() {
        let router = StaticExecutorRouter::new();
        let stub: Arc<dyn ExecutorPullClient> = Arc::new(StubClient {
            diff: SessionDiffPayload {
                session_id: "ignored".into(),
                from_snapshot_id: "a".into(),
                to_snapshot_id: "b".into(),
                diff: "".into(),
                stat: "".into(),
                files_changed: 0,
                lines_added: 0,
                lines_removed: 0,
                files: Vec::new(),
            },
        });
        let reported = Arc::new(std::sync::Mutex::new(Vec::<(String, Option<String>)>::new()));
        let seen = Arc::clone(&reported);
        assert!(
            router.observe_executor_routes(Arc::new(move |session, executor| {
                seen.lock()
                    .expect("reports")
                    .push((session.to_string(), executor.map(str::to_string)));
            }))
        );
        assert!(
            !router.observe_executor_routes(Arc::new(|_, _| {})),
            "one observer"
        );

        router.set_executor_route("s-a", "exec-1", stub.clone()).await;
        router
            .set_executor_route_alias_with_tenant("s-b", "child-b", "exec-2", "org", stub.clone())
            .await;
        router
            .set_executor_route_with_tenant("s-c", "exec-3", "org", stub.clone())
            .await;
        router.set_local_route("s-a").await;
        router.set_executor_route("s-a", "exec-1", stub.clone()).await;
        assert!(!router.forget_session_route_if_executor_matches("s-b", "exec-9").await);
        assert!(router.forget_session_route_if_executor_matches("s-b", "exec-2").await);
        assert!(
            router
                .forget_session_route_if_executor_binding_matches("s-c", "exec-3", "s-c")
                .await
        );
        router.forget_routes_for_executor("exec-1", "org").await;
        ExecutorSessionRouter::forget_session_route(&router, "s-gone").await;

        let some = |session: &str, executor: Option<&str>| {
            (session.to_string(), executor.map(str::to_string))
        };
        assert_eq!(
            *reported.lock().expect("reports"),
            vec![
                some("s-a", Some("exec-1")),
                some("s-b", Some("exec-2")),
                some("s-c", Some("exec-3")),
                some("s-a", None),
                some("s-a", Some("exec-1")),
                some("s-b", None),
                some("s-c", None),
                some("s-a", None),
            ],
            "each change once, a refused forget and an unknown session not at all"
        );
    }

    /// Hosted-Tenant-Isolation Batch 11d: two organizations' executors under
    /// one id hold their own session routes. When org B's connection closes,
    /// only org B's routes (and a route bound to no organization) under the
    /// id are dropped; org A's route keeps resolving to its executor.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn forget_routes_for_executor_keeps_another_orgs_routes_under_the_same_id() {
        let router = StaticExecutorRouter::new();
        let stub: Arc<dyn ExecutorPullClient> = Arc::new(StubClient {
            diff: SessionDiffPayload {
                session_id: "ignored".into(),
                from_snapshot_id: "a".into(),
                to_snapshot_id: "b".into(),
                diff: "".into(),
                stat: "".into(),
                files_changed: 0,
                lines_added: 0,
                lines_removed: 0,
                files: Vec::new(),
            },
        });
        router
            .set_executor_route_with_tenant("sess-a", "i-shared", "org-a", stub.clone())
            .await;
        router
            .set_executor_route_with_tenant("sess-b", "i-shared", "org-b", stub.clone())
            .await;
        router.set_executor_route("sess-unbound", "i-shared", stub.clone()).await;

        let removed = router.forget_routes_for_executor("i-shared", "org-b").await;
        let routed = |route: Option<ExecutorRoute>| match route {
            Some(ExecutorRoute::Executor { executor_id, .. }) => Some(executor_id),
            _ => None,
        };
        assert_eq!(
            (
                removed,
                routed(router.route_session("sess-a").await),
                routed(router.route_session("sess-b").await),
                routed(router.route_session("sess-unbound").await),
                router.route_tenant_id("sess-a").await,
            ),
            (
                2,
                Some("i-shared".to_string()),
                None,
                None,
                Some("org-a".to_string())
            ),
            "org B's disconnect must leave org A's route under the shared id"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn alias_route_with_tenant_records_executor_session_and_tenant() {
        let router = StaticExecutorRouter::new();
        let stub: Arc<dyn ExecutorPullClient> = Arc::new(StubClient {
            diff: SessionDiffPayload {
                session_id: "ignored".into(),
                from_snapshot_id: "a".into(),
                to_snapshot_id: "b".into(),
                diff: "".into(),
                stat: "".into(),
                files_changed: 0,
                lines_added: 0,
                lines_removed: 0,
                files: Vec::new(),
            },
        });

        router
            .set_executor_route_alias_with_tenant(
                "parent-session",
                "vm-child-session",
                "executor-1",
                "tenant-a",
                stub,
            )
            .await;

        match router.route_session("parent-session").await {
            Some(ExecutorRoute::Executor {
                executor_id,
                executor_session_id,
                ..
            }) => {
                assert_eq!(executor_id, "executor-1");
                assert_eq!(executor_session_id, "vm-child-session");
            }
            other => panic!("unexpected route: {other:?}"),
        }
        assert_eq!(
            router.route_tenant_id("parent-session").await.as_deref(),
            Some("tenant-a")
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn conditional_forget_preserves_alias_rebound_to_new_executor() {
        let router = StaticExecutorRouter::new();
        let stub: Arc<dyn ExecutorPullClient> = Arc::new(StubClient {
            diff: SessionDiffPayload {
                session_id: "ignored".into(),
                from_snapshot_id: "a".into(),
                to_snapshot_id: "b".into(),
                diff: "".into(),
                stat: "".into(),
                files_changed: 0,
                lines_added: 0,
                lines_removed: 0,
                files: Vec::new(),
            },
        });

        router
            .set_executor_route_alias("parent-session", "vm-child-a", "executor-a", stub.clone())
            .await;
        router
            .set_executor_route_alias("parent-session", "vm-child-b", "executor-b", stub)
            .await;

        assert!(
            !router
                .forget_session_route_if_executor_matches("parent-session", "executor-a")
                .await,
            "stale child teardown must not remove a rebound parent alias"
        );
        match router.route_session("parent-session").await {
            Some(ExecutorRoute::Executor {
                executor_id,
                executor_session_id,
                ..
            }) => {
                assert_eq!(executor_id, "executor-b");
                assert_eq!(executor_session_id, "vm-child-b");
            }
            other => panic!("rebound alias corrupted: {other:?}"),
        }

        assert!(
            router
                .forget_session_route_if_executor_matches("parent-session", "executor-b")
                .await,
            "current owner teardown should remove the alias"
        );
        assert!(router.route_session("parent-session").await.is_none());
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn exact_binding_forget_preserves_alias_rebound_to_new_child_on_same_executor() {
        let router = StaticExecutorRouter::new();
        let stub: Arc<dyn ExecutorPullClient> = Arc::new(StubClient {
            diff: SessionDiffPayload {
                session_id: "ignored".into(),
                from_snapshot_id: "a".into(),
                to_snapshot_id: "b".into(),
                diff: "".into(),
                stat: "".into(),
                files_changed: 0,
                lines_added: 0,
                lines_removed: 0,
                files: Vec::new(),
            },
        });

        router
            .set_executor_route_alias("parent-session", "vm-child-a", "executor-a", stub.clone())
            .await;
        router
            .set_executor_route_alias("parent-session", "vm-child-b", "executor-a", stub)
            .await;

        assert!(
            !router
                .forget_session_route_if_executor_binding_matches(
                    "parent-session",
                    "executor-a",
                    "vm-child-a"
                )
                .await,
            "stale child teardown must not remove a parent alias rebound on the same executor"
        );
        match router.route_session("parent-session").await {
            Some(ExecutorRoute::Executor {
                executor_id,
                executor_session_id,
                ..
            }) => {
                assert_eq!(executor_id, "executor-a");
                assert_eq!(executor_session_id, "vm-child-b");
            }
            other => panic!("same-executor rebound alias corrupted: {other:?}"),
        }

        assert!(
            router
                .forget_session_route_if_executor_binding_matches(
                    "parent-session",
                    "executor-a",
                    "vm-child-b"
                )
                .await,
            "current child teardown should remove the alias"
        );
        assert!(router.route_session("parent-session").await.is_none());
    }

    /// Batch S2: every credential value of an `ExecuteAgent` moves behind the
    /// single-use reference; a request without credentials is unchanged; a
    /// credentialed request without a key is refused rather than carried.
    #[test]
    #[serial_test::parallel(env)]
    fn credentials_move_behind_a_reference_or_the_dispatch_is_refused() {
        let key = ah_local_db::ExecutorCredentialKey::from_bytes(&[0x61; 32]).expect("key");
        let binding = ah_local_db::GrantBinding {
            org_id: "org-1",
            executor_id: "executor-1",
            command_id: "command-1",
        };
        let credentialed = crate::hosted_placement::execute_agent_request(
            "session-1",
            "manager-harness",
            "default",
            "go",
            None,
            None,
            vec![ah_executor_control_proto::AgentCredentialEnv {
                name: "AH_SDK_TOKEN".to_string(),
                value: "sealed-away-token".to_string(),
            }],
        );
        let (sealed_request, grant) =
            seal_execute_agent_credentials(credentialed.clone(), Some(&key), &binding)
                .expect("seal the credentials");
        let grant = grant.expect("a credentialed request gets a grant");
        let encoded = serde_json::to_string(&sealed_request).expect("encode");
        assert!(!encoded.contains("sealed-away-token") && !encoded.contains("AH_SDK_TOKEN"));
        let PullRpcRequest::ExecuteAgent {
            credential_env,
            credential_files,
            credential_reference,
            ..
        } = &sealed_request
        else {
            panic!("still an agent launch");
        };
        assert!(credential_env.is_empty() && credential_files.is_empty());
        assert_eq!(
            credential_reference.as_deref(),
            Some(grant.reference.as_str())
        );
        assert_eq!(
            grant.secret_sha256,
            ah_local_db::reference_sha256(&grant.reference)
        );
        // What the finished command keeps: not even the spent reference.
        let finished =
            serde_json::to_string(&without_credential_values(&sealed_request)).expect("encode");
        assert!(!finished.contains(&grant.reference));

        let plain = crate::hosted_placement::execute_agent_request(
            "session-2",
            "codex",
            "default",
            "go",
            None,
            None,
            Vec::new(),
        );
        let (unchanged, no_grant) =
            seal_execute_agent_credentials(plain.clone(), Some(&key), &binding).expect("plain");
        assert_eq!(unchanged, plain);
        assert!(no_grant.is_none());

        assert!(
            seal_execute_agent_credentials(credentialed, None, &binding).is_err(),
            "a credentialed command without a key must be refused, never carried"
        );
    }
}
