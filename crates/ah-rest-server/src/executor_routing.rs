// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Server-side executor-routing layer for the M15 pull-RPC dispatch path.
//!
//! REST handlers like `GET /api/v1/sessions/{id}/diff` consult this module
//! to decide whether to answer from local AgentFS state or forward the
//! request to the executor-resident services (via the enrollment QUIC
//! channel) using [`ah_executor_control_proto`].
//!
//! ## Two-layer design
//!
//! - [`ExecutorSessionRouter`] maps a `session_id` to either
//!   [`ExecutorRoute::Local`] (answer from local AgentFS state) or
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
//! - A persistent `sessions.executor_id` column: M15's wiring goes through
//!   the in-memory [`ExecutorSessionRouter`] trait. Persisting the
//!   association across server restarts is a follow-up to land alongside
//!   the production placement layer.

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

use crate::executor_presence::{ExecutorPresence, ExecutorPresenceRegistry};

/// Outcome of [`ExecutorSessionRouter::route_session`].
#[derive(Clone)]
pub enum ExecutorRoute {
    /// The session is server-resident; REST handlers answer from local
    /// AgentFS state with the existing code path.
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

    /// Resolve a branch_id the same way. The default forwards to
    /// `route_session(branch_id)` because the M15 routing table is keyed
    /// by string; production implementations can override to share a
    /// branch → session lookup with their session table.
    async fn route_branch(&self, branch_id: &str) -> Option<ExecutorRoute> {
        self.route_session(branch_id).await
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
        tenant_id: &str,
        client: Arc<dyn ExecutorPullClient>,
    ) {
        self.register_executor_route_alias(
            route_session_id,
            executor_session_id,
            executor_id,
            client,
        )
        .await;
        self.bind_route_tenant(route_session_id, tenant_id).await;
    }

    /// SC9: drop any registered route for `session_id`. Companion to
    /// [`register_executor_route`] — default no-op for the same reason.
    async fn forget_session_route(&self, _session_id: &str) {}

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

    /// Look up the tenant_id that owns the executor route for `id`.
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

    /// Record the tenant_id that owns the executor route for `id`.
    /// Default is a no-op so DB-backed read-only routers can ignore
    /// the call. Routers that maintain tenant scope must persist
    /// `(id, tenant_id)` so subsequent [`route_tenant_id`] calls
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
}

#[derive(Clone)]
struct RouteEntry {
    executor_id: Option<String>,
    executor_session_id: Option<String>,
    client: Option<Arc<dyn ExecutorPullClient>>,
    /// Tenant_id that owns the route, when known. `None` means
    /// "no tenant binding recorded"; consumers in multi-tenant mode
    /// must refuse to dispatch when this is `None` because they
    /// cannot prove the caller owns the route.
    tenant_id: Option<String>,
}

impl StaticExecutorRouter {
    pub fn new() -> Self {
        Self {
            routes: RwLock::new(std::collections::HashMap::new()),
        }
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
        let previous_tenant =
            routes.get(&route_session_id).and_then(|entry| entry.tenant_id.clone());
        routes.insert(
            route_session_id,
            RouteEntry {
                executor_id: Some(executor_id),
                executor_session_id: Some(executor_session_id),
                client: Some(client),
                tenant_id: previous_tenant,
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
        tenant_id: impl Into<String>,
        client: Arc<dyn ExecutorPullClient>,
    ) {
        self.routes.write().await.insert(
            route_session_id.into(),
            RouteEntry {
                executor_id: Some(executor_id.into()),
                executor_session_id: Some(executor_session_id.into()),
                client: Some(client),
                tenant_id: Some(tenant_id.into()),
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
        tenant_id: impl Into<String>,
        client: Arc<dyn ExecutorPullClient>,
    ) {
        let session_id = session_id.into();
        self.set_executor_route_alias_with_tenant(
            session_id.clone(),
            session_id,
            executor_id,
            tenant_id,
            client,
        )
        .await;
    }

    /// Explicitly mark `session_id` as server-resident.
    pub async fn set_local_route(&self, session_id: impl Into<String>) {
        self.routes.write().await.insert(
            session_id.into(),
            RouteEntry {
                executor_id: None,
                executor_session_id: None,
                client: None,
                tenant_id: None,
            },
        );
    }

    /// SC22 D1: drop every route whose `executor_id` matches
    /// `executor_id`. Invoked by the fleet QUIC accept loop after an
    /// executor's enrollment connection tears down (Goodbye or
    /// `accept_bi` failure) so a session_id that was last routed to
    /// the now-gone executor doesn't keep pointing at a stale
    /// `ExecutorPullClient` handle. Returns the count of routes
    /// removed for log/metrics purposes.
    ///
    /// Server-resident routes (`set_local_route`) are left alone —
    /// they have no executor binding.
    pub async fn forget_routes_for_executor(&self, executor_id: &str) -> usize {
        let mut routes = self.routes.write().await;
        let mut victims: Vec<String> = Vec::new();
        for (session_id, entry) in routes.iter() {
            if entry.executor_id.as_deref() == Some(executor_id) {
                victims.push(session_id.clone());
            }
        }
        let count = victims.len();
        for victim in victims {
            routes.remove(&victim);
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
        tenant_id: &str,
        client: Arc<dyn ExecutorPullClient>,
    ) {
        self.set_executor_route_alias_with_tenant(
            route_session_id.to_string(),
            executor_session_id.to_string(),
            executor_id.to_string(),
            tenant_id.to_string(),
            client,
        )
        .await;
    }

    async fn forget_session_route(&self, session_id: &str) {
        self.routes.write().await.remove(session_id);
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
        self.routes.read().await.get(id).and_then(|entry| entry.tenant_id.clone())
    }

    async fn bind_route_tenant(&self, id: &str, tenant_id: &str) {
        let mut routes = self.routes.write().await;
        if let Some(entry) = routes.get_mut(id) {
            entry.tenant_id = Some(tenant_id.to_string());
        } else {
            routes.insert(
                id.to_string(),
                RouteEntry {
                    executor_id: None,
                    executor_session_id: None,
                    client: None,
                    tenant_id: Some(tenant_id.to_string()),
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

/// Helper that looks up `executor_id` in the presence registry, returning
/// the current `ExecutorPresence` value or `None` if absent.
pub async fn current_presence(
    registry: &ExecutorPresenceRegistry,
    executor_id: &str,
) -> Option<ExecutorPresence> {
    registry.snapshot(executor_id).await.map(|rec| rec.state.presence)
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
    wait: std::time::Duration,
) -> Result<(), &'static str> {
    // Fast-path: already up.
    if let Some(p) = current_presence(registry, executor_id).await {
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
        if let Some(p) = current_presence(registry, executor_id).await {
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
    use ah_executor_control_proto::SessionDiffPayload;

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
    async fn router_returns_none_for_unknown_session() {
        let router = StaticExecutorRouter::new();
        assert!(router.route_session("no-such-session").await.is_none());
    }

    /// SC22 D1: `forget_routes_for_executor` drops every executor
    /// route that mentions the given `executor_id` and leaves
    /// unrelated routes (other executors + server-resident routes)
    /// alone. The return value is the number of routes removed.
    #[tokio::test]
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

        let removed = router.forget_routes_for_executor("doomed-exec").await;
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
        let removed_again = router.forget_routes_for_executor("doomed-exec").await;
        assert_eq!(removed_again, 0);
    }

    #[tokio::test]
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
}
