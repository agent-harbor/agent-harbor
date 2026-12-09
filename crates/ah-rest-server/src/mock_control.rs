// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Mock Control API for E2E Testing
//!
//! Provides programmable mock server capabilities where tests can configure
//! request/response expectations, initialize stateful resources, and verify
//! captured requests. Supports tenant/project isolation for parallel test execution.
//!
//! # Concurrency Design
//!
//! This module uses `DashMap` for per-tenant fine-grained locking, eliminating
//! global lock contention that previously serialized all tenant operations.
//! Additionally, a global session index provides O(1) session-to-tenant lookups,
//! replacing the previous O(T×S) linear search.

use ah_domain_types::DraftTask;
use ah_local_db::DEFAULT_TENANT_ID;
use ah_rest_api_contract::*;
use axum::{
    Router,
    body::{Body, to_bytes},
    extract::{Query, Request, State},
    http::{HeaderMap, Method, StatusCode, Uri, header},
    middleware::Next,
    response::{IntoResponse, Json, Response as AxumResponse},
    routing::{delete, get, post},
};
use dashmap::DashMap;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use tokio::sync::broadcast;
use tracing::{debug, info};
use uuid::Uuid;

/// Mock server state shared across requests.
///
/// Uses DashMap for per-tenant fine-grained locking, allowing concurrent
/// operations on different tenants without global lock contention.
#[derive(Clone)]
pub struct MockControlState {
    /// Per-tenant state with fine-grained locking.
    /// Each tenant's data can be accessed/modified independently.
    tenants: Arc<DashMap<TenantKey, TenantMockState>>,
    /// Global session index: session_id -> TenantKey.
    /// Enables O(1) session lookups instead of O(T×S) linear search.
    session_index: Arc<DashMap<String, TenantKey>>,
    /// Live-terminal (M8) bridge shared with the mock `TaskController` so the
    /// `/__mock__/push-pty` and `/__mock__/terminal-input` endpoints feed and
    /// read the same PTY fan-out the `/sessions/{id}/terminal` WS relays.
    terminal_bridge: Arc<MockTerminalBridge>,
    /// The clock of the fleet scenario the mock plays, when it plays one
    /// (`GET /__mock__/state`, `specs/Scenario-Format.md` § Fleet scenarios).
    fleet_clock: crate::mock_fleet::SharedFleetClock,
}

impl Default for MockControlState {
    fn default() -> Self {
        Self {
            tenants: Arc::new(DashMap::new()),
            session_index: Arc::new(DashMap::new()),
            terminal_bridge: Arc::new(MockTerminalBridge::default()),
            fleet_clock: Default::default(),
        }
    }
}

impl MockControlState {
    /// The fleet clock this mock reports, which the scenario store that
    /// plays a fleet sets.
    pub fn fleet_clock(&self) -> &crate::mock_fleet::SharedFleetClock {
        &self.fleet_clock
    }
}

/// A single inbound terminal frame captured by the mock `TaskController`, so the
/// E2E can prove a browser keystroke reached the agent (the `InjectInput`
/// boundary the mock stands in for).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum InjectedTerminalFrame {
    Bytes { data: String },
    Resize { cols: u16, rows: u16 },
}

/// Shared PTY fan-out + inbound-capture used by the mock live-terminal path.
///
/// Backed by the same [`TaskSocketHub`] production uses, so `/sessions/{id}/pty`
/// SSE and the `/sessions/{id}/terminal` WS both stream the frames pushed via
/// `POST /__mock__/push-pty`, and the mock `TaskController`'s injected input is
/// recorded here for `GET /__mock__/terminal-input` to verify.
#[derive(Default)]
pub struct MockTerminalBridge {
    hub: crate::task_socket::TaskSocketHub,
    injected: tokio::sync::Mutex<HashMap<String, Vec<InjectedTerminalFrame>>>,
}

impl MockTerminalBridge {
    pub async fn push_pty(
        &self,
        session_id: &str,
        msg: ah_core::task_manager_wire::TaskManagerMessage,
    ) {
        self.hub.record(session_id, msg).await;
    }

    pub async fn subscribe_pty(
        &self,
        session_id: &str,
    ) -> (
        Vec<ah_core::task_manager_wire::TaskManagerMessage>,
        broadcast::Receiver<ah_core::task_manager_wire::TaskManagerMessage>,
    ) {
        self.hub.subscribe(session_id).await
    }

    pub async fn record_bytes(&self, session_id: &str, bytes: &[u8]) {
        use base64::Engine as _;
        self.injected.lock().await.entry(session_id.to_string()).or_default().push(
            InjectedTerminalFrame::Bytes {
                data: base64::engine::general_purpose::STANDARD.encode(bytes),
            },
        );
    }

    pub async fn record_resize(&self, session_id: &str, cols: u16, rows: u16) {
        self.injected
            .lock()
            .await
            .entry(session_id.to_string())
            .or_default()
            .push(InjectedTerminalFrame::Resize { cols, rows });
    }

    pub async fn injected(&self, session_id: &str) -> Vec<InjectedTerminalFrame> {
        self.injected.lock().await.get(session_id).cloned().unwrap_or_default()
    }
}

impl MockControlState {
    pub fn new() -> Self {
        Self::default()
    }

    /// The shared live-terminal bridge (M8); handed to the mock `TaskController`
    /// so pushed PTY output and captured input flow through one place.
    pub fn terminal_bridge(&self) -> Arc<MockTerminalBridge> {
        Arc::clone(&self.terminal_bridge)
    }

    /// Get or create tenant state, returning a mutable reference guard.
    /// The guard provides scoped access and releases the lock when dropped.
    pub fn get_or_create_tenant(
        &self,
        key: TenantKey,
    ) -> dashmap::mapref::one::RefMut<'_, TenantKey, TenantMockState> {
        self.tenants.entry(key).or_default()
    }

    /// Get read-only access to a tenant's state.
    pub fn get_tenant(
        &self,
        key: &TenantKey,
    ) -> Option<dashmap::mapref::one::Ref<'_, TenantKey, TenantMockState>> {
        self.tenants.get(key)
    }

    /// Get mutable access to a tenant's state.
    pub fn get_tenant_mut(
        &self,
        key: &TenantKey,
    ) -> Option<dashmap::mapref::one::RefMut<'_, TenantKey, TenantMockState>> {
        self.tenants.get_mut(key)
    }

    /// Remove a tenant and return its state.
    pub fn remove_tenant(&self, key: &TenantKey) -> Option<TenantMockState> {
        self.tenants.remove(key).map(|(_, state)| state)
    }

    /// List all tenant keys.
    pub fn list_tenant_keys(&self) -> Vec<TenantKey> {
        self.tenants.iter().map(|e| e.key().clone()).collect()
    }

    // Session index methods for O(1) lookups

    /// Register a session in the global index for O(1) lookups.
    pub fn register_session(&self, session_id: String, tenant_key: TenantKey) {
        self.session_index.insert(session_id, tenant_key);
    }

    /// Remove a session from the global index.
    pub fn unregister_session(&self, session_id: &str) {
        self.session_index.remove(session_id);
    }

    /// Get the tenant key for a session via O(1) index lookup.
    pub fn get_tenant_key_for_session(&self, session_id: &str) -> Option<TenantKey> {
        self.session_index.get(session_id).map(|r| r.value().clone())
    }

    /// Get a session by ID using the global index for O(1) lookup.
    /// Returns the session along with its tenant key.
    pub fn get_session_by_id(&self, session_id: &str) -> Option<(TenantKey, Session)> {
        let tenant_key = self.get_tenant_key_for_session(session_id)?;
        let tenant = self.get_tenant(&tenant_key)?;
        tenant.sessions.get(session_id).map(|session| (tenant_key, session.clone()))
    }

    /// Get a session with its broadcaster by ID using the global index.
    pub fn get_session_with_broadcaster(
        &self,
        session_id: &str,
    ) -> Option<(TenantKey, Session, Option<broadcast::Sender<SessionEvent>>)> {
        let tenant_key = self.get_tenant_key_for_session(session_id)?;
        let tenant = self.get_tenant(&tenant_key)?;
        let session = tenant.sessions.get(session_id)?.clone();
        let broadcaster = tenant.broadcasters.get(session_id).cloned();
        Some((tenant_key, session, broadcaster))
    }

    /// Unregister all sessions belonging to a tenant from the global index.
    fn unregister_tenant_sessions(&self, tenant: &TenantMockState) {
        for session_id in tenant.sessions.keys() {
            self.session_index.remove(session_id);
        }
    }
}

/// Tenant key for isolation
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TenantKey {
    pub org_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
}

impl TenantKey {
    pub fn new(org_id: String, project_id: Option<String>) -> Self {
        Self { org_id, project_id }
    }
}

/// Per-tenant mock state.
///
/// Sessions are stored in a HashMap for O(1) lookup by session ID.
/// Broadcasters are co-located with sessions to eliminate dual-lock acquisition.
#[derive(Default)]
pub struct TenantMockState {
    /// Sessions indexed by session ID for O(1) lookup.
    pub sessions: HashMap<String, Session>,
    /// Per-session event broadcasters for live subscription.
    /// Co-located with sessions to enable single-lock event pushing.
    pub broadcasters: HashMap<String, broadcast::Sender<SessionEvent>>,
    /// Per-session stored events for historical retrieval.
    /// Events are stored when pushed so SSE clients connecting late can
    /// still receive all events (solves race condition with fast tasks).
    pub events: HashMap<String, Vec<SessionEvent>>,
    /// Task ownership for sessions created through the REST task API.
    ///
    /// The mock-control store is not backed by the SQLite session table, so it
    /// must mirror `sessions.task_id` in memory for task-scoped list endpoints.
    pub session_task_ids: HashMap<String, String>,
    /// Draft tasks for this tenant.
    pub drafts: HashMap<String, DraftTask>,
    /// Captured requests for verification.
    pub captured_requests: Vec<CapturedRequest>,
    /// Request/response expectations.
    pub expectations: Vec<Expectation>,
    /// Mock-control contexts (one per E2E `TestContext`) holding state here.
    ///
    /// Well-known tenants — notably the `"default"` fallback that
    /// [`tenant_key_candidates_from_uri`] serves `?org_id=`-less requests from —
    /// are seeded concurrently by several specs, because WebUI routes such as
    /// `/tasks/:id` never propagate a tenant. Teardown must therefore be
    /// per-owner: a spec may only drop what it registered, or it silently wipes a
    /// peer's fixtures mid-run. See `specs/Mock-Server-Design.md` design
    /// principle 5 ("Parallel Safety").
    pub owners: HashSet<String>,
    /// For each seeded session id, every owner that registered it. Two specs can
    /// seed byte-identical fixtures into a shared tenant (the two M66 Task
    /// Details specs do), so a session must outlive all but its last owner.
    pub session_owners: HashMap<String, HashSet<String>>,
    /// Same multi-owner bookkeeping for drafts.
    pub draft_owners: HashMap<String, HashSet<String>>,
}

impl TenantMockState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a single session and return its ID.
    pub fn add_session(&mut self, session: Session) -> String {
        let session_id = session.id.clone();
        self.sessions.insert(session_id.clone(), session);
        session_id
    }

    /// Add multiple sessions, returning their IDs.
    pub fn add_sessions(&mut self, sessions: Vec<Session>) -> Vec<String> {
        sessions.into_iter().map(|s| self.add_session(s)).collect()
    }

    /// Add a broadcaster for a session.
    pub fn add_broadcaster(&mut self, session_id: String, tx: broadcast::Sender<SessionEvent>) {
        self.broadcasters.insert(session_id, tx);
    }

    /// Record that a session belongs to a task.
    pub fn associate_session_with_task(&mut self, session_id: String, task_id: String) {
        self.session_task_ids.insert(session_id, task_id);
    }

    /// Return the task associated with a session, if one was registered.
    pub fn task_id_for_session(&self, session_id: &str) -> Option<&str> {
        self.session_task_ids.get(session_id).map(String::as_str)
    }

    /// Get a session by ID.
    pub fn get_session(&self, session_id: &str) -> Option<&Session> {
        self.sessions.get(session_id)
    }

    /// Get a mutable session by ID.
    pub fn get_session_mut(&mut self, session_id: &str) -> Option<&mut Session> {
        self.sessions.get_mut(session_id)
    }

    /// Remove a session and its broadcaster.
    pub fn remove_session(&mut self, session_id: &str) -> Option<Session> {
        self.broadcasters.remove(session_id);
        self.session_task_ids.remove(session_id);
        self.sessions.remove(session_id)
    }

    /// Add draft tasks.
    pub fn add_drafts(&mut self, drafts: Vec<DraftTask>) {
        for draft in drafts {
            self.drafts.insert(draft.id.clone(), draft);
        }
    }

    /// Record that `owner` has registered state in this tenant.
    pub fn register_owner(&mut self, owner: Option<&str>) {
        if let Some(owner) = owner {
            self.owners.insert(owner.to_string());
        }
    }

    /// Attribute already-added session ids to `owner`.
    pub fn claim_sessions(&mut self, owner: Option<&str>, session_ids: &[String]) {
        let Some(owner) = owner else { return };
        for session_id in session_ids {
            self.session_owners
                .entry(session_id.clone())
                .or_default()
                .insert(owner.to_string());
        }
    }

    /// Attribute already-added draft ids to `owner`.
    pub fn claim_drafts(&mut self, owner: Option<&str>, draft_ids: &[String]) {
        let Some(owner) = owner else { return };
        for draft_id in draft_ids {
            self.draft_owners.entry(draft_id.clone()).or_default().insert(owner.to_string());
        }
    }

    /// Owners that still hold fixtures in this tenant.
    pub fn owner_count(&self) -> usize {
        self.owners.len()
    }

    /// Drop everything `owner` registered, leaving every other owner's
    /// expectations, sessions and drafts intact. Sessions/drafts a peer also
    /// registered are released by that peer's own reset, not this one.
    pub fn remove_owner(&mut self, owner: &str) -> OwnerRemoval {
        self.owners.remove(owner);

        let before = self.expectations.len();
        self.expectations
            .retain(|expectation| expectation.owner.as_deref() != Some(owner));
        let expectations_removed = before - self.expectations.len();

        let released_session_ids = release_owned_ids(&mut self.session_owners, owner);
        for session_id in &released_session_ids {
            self.remove_session(session_id);
            self.events.remove(session_id);
        }
        let released_draft_ids = release_owned_ids(&mut self.draft_owners, owner);
        for draft_id in &released_draft_ids {
            self.drafts.remove(draft_id);
        }

        OwnerRemoval {
            expectations_removed,
            sessions_removed: released_session_ids.len(),
            drafts_removed: released_draft_ids.len(),
            released_session_ids,
        }
    }

    /// Get sessions, optionally filtered by status.
    pub fn get_sessions(&self, status_filter: Option<&str>) -> Vec<Session> {
        if let Some(status) = status_filter {
            self.sessions
                .values()
                .filter(|s| ah_rest_api_contract::session_status_filter_matches(status, &s.status))
                .cloned()
                .collect()
        } else {
            self.sessions.values().cloned().collect()
        }
    }

    /// Get all drafts.
    pub fn get_drafts(&self) -> Vec<DraftTask> {
        self.drafts.values().cloned().collect()
    }

    /// Capture a request for later verification.
    pub fn capture_request(&mut self, request: CapturedRequest) {
        self.captured_requests.push(request);
    }

    /// Push an event to a session's broadcast channel and store it for historical retrieval.
    /// Returns true if the event was sent (even if no receivers).
    pub fn push_event(&mut self, session_id: &str, event: SessionEvent) -> bool {
        // Store the event for historical retrieval (solves race condition with fast tasks)
        self.events.entry(session_id.to_string()).or_default().push(event.clone());

        if let Some(tx) = self.broadcasters.get(session_id) {
            // send() returns Err only if there are no receivers, which is fine
            let _ = tx.send(event);
            true
        } else {
            false
        }
    }

    /// Get all stored events for a session.
    pub fn get_events(&self, session_id: &str) -> Vec<SessionEvent> {
        self.events.get(session_id).cloned().unwrap_or_default()
    }

    /// Subscribe to a session's event stream.
    pub fn subscribe(&self, session_id: &str) -> Option<broadcast::Receiver<SessionEvent>> {
        self.broadcasters.get(session_id).map(|tx| tx.subscribe())
    }
}

/// What an owner-scoped [`TenantMockState::remove_owner`] dropped.
#[derive(Debug, Default)]
pub struct OwnerRemoval {
    pub expectations_removed: usize,
    pub sessions_removed: usize,
    pub drafts_removed: usize,
    /// Session ids no live owner references any more, so the caller can drop
    /// them from the global session index.
    pub released_session_ids: Vec<String>,
}

/// Drop `owner` from every entry of an id -> owners map, returning the ids whose
/// last owner just released them.
fn release_owned_ids(
    owners_by_id: &mut HashMap<String, HashSet<String>>,
    owner: &str,
) -> Vec<String> {
    let mut released = Vec::new();
    owners_by_id.retain(|id, owners| {
        if !owners.remove(owner) {
            return true;
        }
        if owners.is_empty() {
            released.push(id.clone());
            false
        } else {
            true
        }
    });
    released
}

pub struct Expectation {
    pub id: String,
    /// The mock-control context that registered this expectation, when the
    /// caller supplied one. Owner-scoped resets remove only their own.
    pub owner: Option<String>,
    pub matcher: RequestMatcher,
    pub response: MockResponse,
    pub times_matched: usize,
}

pub struct RequestMatcher {
    pub method: Option<String>,
    pub url_pattern: String,
}

pub struct MockResponse {
    pub status: u16,
    pub body: serde_json::Value,
    pub headers: HashMap<String, String>,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct CapturedRequest {
    pub method: String,
    pub url: String,
    pub headers: HashMap<String, String>,
    pub body: Option<String>,
    pub timestamp: chrono::DateTime<chrono::Utc>,
}

// API Request/Response Types

#[derive(Deserialize)]
pub struct ExpectRequestBody {
    pub org_id: String,
    pub project_id: Option<String>,
    /// Opaque id of the registering mock-control context. Supplied by the E2E
    /// helper so `DELETE /__mock__/reset?owner=...` tears down only this
    /// context's fixtures when the tenant is shared.
    #[serde(default)]
    pub owner: Option<String>,
    pub method: Option<String>,
    pub url_pattern: String,
    pub response: MockResponseConfig,
}

#[derive(Deserialize)]
pub struct MockResponseConfig {
    pub status: u16,
    pub body: serde_json::Value,
    #[serde(default)]
    pub headers: HashMap<String, String>,
}

#[derive(Serialize)]
pub struct ExpectResponse {
    pub expectation_id: String,
    pub status: String,
}

#[derive(Deserialize)]
pub struct StateRequestBody {
    pub org_id: String,
    pub project_id: Option<String>,
    /// Opaque id of the registering mock-control context. Supplied by the E2E
    /// helper so `DELETE /__mock__/reset?owner=...` tears down only this
    /// context's fixtures when the tenant is shared.
    #[serde(default)]
    pub owner: Option<String>,
    #[serde(default)]
    pub sessions: Vec<Session>,
    #[serde(default)]
    pub drafts: Vec<DraftTask>,
}

#[derive(Serialize)]
pub struct StateResponse {
    pub sessions_created: usize,
    pub drafts_created: usize,
}

/// Body for `POST /__mock__/emit-link-spans` (`specs/Clickable-Identifiers.md`
/// § "Where the one filter sits").
///
/// Stands in for the recorder: runs the REAL annotation stage
/// (`ah_recorder::annotation_stage`) over `text` as a thought against the
/// workspace at `workspace_dir`, then pushes the batches it yields
/// (`SessionEvent::LinkSpans` of the file marks, then
/// `SessionEvent::IdentifierSpans`) onto the session's event stream — what
/// the production recorder writes after a thought, exercised end-to-end so the
/// WebUI receives a stage-produced source map (not a hand-authored one).
#[derive(Deserialize)]
pub struct EmitLinkSpansBody {
    pub org_id: String,
    pub project_id: Option<String>,
    pub session_id: String,
    /// A real directory containing the cited files (the workspace the resolver
    /// indexes). The E2E harness creates this on the shared host filesystem.
    pub workspace_dir: String,
    /// The activity text (e.g. the thought) whose paths are resolved.
    pub text: String,
    /// Workspace-relative paths to mark as session-modified (drives the WebUI
    /// diff-vs-read-only open decision).
    #[serde(default)]
    pub modified_paths: Vec<String>,
}

#[derive(Serialize)]
pub struct EmitLinkSpansResponse {
    /// How many activity spans the resolver produced.
    pub spans_emitted: usize,
    /// The resolved target paths (flattened across spans), for test diagnostics.
    pub targets: Vec<String>,
    /// The resolver-produced source map (wire shape), so a caller can also
    /// deliver it verbatim over the session-event stream. This is the exact
    /// spans the executor would emit — not hand-authored.
    pub spans: serde_json::Value,
}

#[derive(Deserialize)]
pub struct ResetQuery {
    pub org_id: String,
    pub project_id: Option<String>,
    /// Opaque id of the registering mock-control context. Supplied by the E2E
    /// helper so `DELETE /__mock__/reset?owner=...` tears down only this
    /// context's fixtures when the tenant is shared.
    #[serde(default)]
    pub owner: Option<String>,
}

#[derive(Serialize)]
pub struct ResetResponse {
    pub expectations_removed: usize,
    pub sessions_removed: usize,
    pub drafts_removed: usize,
    /// True when the reset dropped the whole tenant (its last owner left).
    pub tenant_removed: bool,
    /// Owners that still hold fixtures in this tenant after the reset.
    pub owners_remaining: usize,
}

#[derive(Deserialize)]
pub struct RequestsQuery {
    pub org_id: String,
    pub project_id: Option<String>,
    #[serde(default)]
    pub url_pattern: Option<String>,
    #[serde(default)]
    pub method: Option<String>,
}

#[derive(Serialize)]
pub struct RequestsResponse {
    pub requests: Vec<CapturedRequest>,
}

struct MatchedMockResponse {
    status: u16,
    body: serde_json::Value,
    headers: HashMap<String, String>,
}

const MOCK_EXPECTATION_BODY_LIMIT_BYTES: usize = 1024 * 1024;

/// Middleware that lets the mock-control `expectRequest` API override regular
/// API routes.
///
/// This is mounted only by the mock server. It keeps the mock-control API useful
/// for browser/CLI-driven tests where Playwright `page.route` interception is
/// not available, while falling through to the real mock handlers whenever no
/// expectation matches.
pub async fn mock_expectation_middleware(
    State(state): State<MockControlState>,
    req: Request,
    next: Next,
) -> AxumResponse {
    if !req.uri().path().starts_with("/api/v1/") {
        return next.run(req).await;
    }

    let (parts, body) = req.into_parts();
    let body_bytes = match to_bytes(body, MOCK_EXPECTATION_BODY_LIMIT_BYTES).await {
        Ok(bytes) => bytes,
        Err(err) => {
            return (
                StatusCode::BAD_REQUEST,
                format!("failed to read mock-observed request body: {err}"),
            )
                .into_response();
        }
    };
    let method = parts.method.clone();
    let uri = parts.uri.clone();
    let headers = headers_to_hash_map(&parts.headers);
    let body_text = if body_bytes.is_empty() {
        None
    } else {
        Some(String::from_utf8_lossy(&body_bytes).to_string())
    };
    let observed = CapturedRequest {
        method: method.to_string(),
        url: uri_path_and_query(&uri),
        headers,
        body: body_text,
        timestamp: chrono::Utc::now(),
    };
    let tenant_candidates = tenant_key_candidates_from_uri(&uri);

    if let Some(response) = match_mock_expectation(&state, &tenant_candidates, &method, &observed) {
        return mock_response_into_axum(response);
    }

    if method == Method::GET && uri.path() == "/api/v1/drafts" {
        if let Some(response) = mock_drafts_response(&state, &tenant_candidates) {
            return response;
        }
    }

    // Publish the caller's requested mock namespace for the rest of this
    // request so SingleUser E2E fixtures can partition their cache writes.
    // The URL wins when present; otherwise fall back to the body, which is the
    // only place `POST /api/v1/tasks` records it. See
    // `REQUESTED_MOCK_NAMESPACE`.
    let requested_namespace =
        explicit_scope_from_uri(&uri).or_else(|| explicit_scope_from_body(&body_bytes));

    let request = Request::from_parts(parts, Body::from(body_bytes));
    REQUESTED_MOCK_NAMESPACE.scope(requested_namespace, next.run(request)).await
}

/// Serve `GET /api/v1/drafts` from per-test seeded mock state.
///
/// Sessions do not need this: `AppState::session_store` is an
/// `Arc<dyn SessionStore>` that the mock server swaps for
/// [`crate::mock_control_store::MockControlSessionStore`]. Drafts have no such
/// seam — `handlers::drafts::list_drafts` builds a concrete
/// `DraftStore::for_database` — so drafts seeded per-test via `__mock__/state`
/// were never reachable through the REST surface at all. The dashboard got
/// `{"items":[]}` back and fell through to the WebUI's own
/// `createFallbackDraft()`, which meant every dashboard draft spec silently
/// exercised the fallback draft instead of the fixture it had just seeded.
///
/// Short-circuiting here keeps the fix inside the mock surface instead of
/// introducing a `DraftStore` trait seam in production code (that seam may
/// still be worth having on its own merits, but it is far more than a
/// test-isolation fix warrants).
///
/// Falls through when the resolved tenant seeded nothing, so specs that create
/// drafts through `POST /api/v1/drafts` keep exercising the real database path.
fn mock_drafts_response(
    state: &MockControlState,
    tenant_candidates: &[TenantKey],
) -> Option<AxumResponse> {
    for key in tenant_candidates {
        let seeded = {
            let Some(tenant) = state.get_tenant(key) else {
                continue;
            };
            // Clone out and drop the DashMap guard before doing any further work.
            tenant.get_drafts()
        };
        if seeded.is_empty() {
            continue;
        }

        let mut items = Vec::with_capacity(seeded.len());
        for draft in seeded {
            match draft_task_from_mock(draft) {
                Ok(item) => items.push(item),
                Err(err) => {
                    // A malformed fixture must be loud: silently serving a short
                    // list would surface as a baffling assertion failure in the
                    // spec that seeded it.
                    return Some(
                        (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            format!("seeded mock draft could not be projected: {err}"),
                        )
                            .into_response(),
                    );
                }
            }
        }

        items.sort_by(|left, right| left.id.cmp(&right.id));
        return Some(Json(crate::handlers::drafts::DraftsListResponse { items }).into_response());
    }

    None
}

/// Project a mock-control draft fixture onto the REST `DraftTask` contract.
///
/// `__mock__/state` accepts `ah_domain_types::DraftTask` (the flat
/// `repository`/`branch` record shape the E2E helper sends), while the REST
/// contract exposes the nested `repo: { mode, url, branch }` form. Reuses
/// `handlers::drafts::legacy_draft` so the mapping — in particular that an
/// empty `repository` means `repo.mode = "none"` — cannot drift from the
/// database path.
fn draft_task_from_mock(mock: DraftTask) -> Result<ah_rest_api_contract::DraftTask, String> {
    let record = ah_local_db::DraftRecord {
        id: mock.id,
        description: mock.description,
        repository: mock.repository,
        branch: if mock.branch.is_empty() {
            None
        } else {
            Some(mock.branch)
        },
        // `legacy_draft` takes the agents directly, so the encoded `models`
        // column it would otherwise decode is unused here.
        models: String::new(),
        created_at: mock.created_at.clone(),
        updated_at: mock.created_at,
        repository_id: mock.repository_id,
    };

    let draft = crate::handlers::drafts::legacy_draft(&record, mock.selected_agents)
        .map_err(|err| format!("{err:?}"))?;

    Ok(ah_rest_api_contract::DraftTask {
        draft,
        id: record.id,
        created_at: record.created_at,
        updated_at: record.updated_at,
    })
}

fn match_mock_expectation(
    state: &MockControlState,
    tenant_candidates: &[TenantKey],
    method: &Method,
    observed: &CapturedRequest,
) -> Option<MatchedMockResponse> {
    for key in tenant_candidates {
        let Some(mut tenant) = state.get_tenant_mut(key) else {
            continue;
        };
        if let Some(index) = tenant
            .expectations
            .iter()
            .position(|expectation| expectation_matches(expectation, method, &observed.url))
        {
            let (status, body, headers) = {
                let expectation = &mut tenant.expectations[index];
                expectation.times_matched += 1;
                (
                    expectation.response.status,
                    expectation.response.body.clone(),
                    expectation.response.headers.clone(),
                )
            };
            tenant.capture_request(observed.clone());
            return Some(MatchedMockResponse {
                status,
                body,
                headers,
            });
        }
    }

    for key in tenant_candidates {
        if let Some(mut tenant) = state.get_tenant_mut(key) {
            tenant.capture_request(observed.clone());
            return None;
        }
    }

    if let Some(key) = tenant_candidates.first() {
        let mut tenant = state.get_or_create_tenant(key.clone());
        tenant.capture_request(observed.clone());
    }
    None
}

fn expectation_matches(expectation: &Expectation, method: &Method, url: &str) -> bool {
    let method_matches = expectation
        .matcher
        .method
        .as_deref()
        .map(|expected| expected.eq_ignore_ascii_case(method.as_str()))
        .unwrap_or(true);
    method_matches && url.contains(&expectation.matcher.url_pattern)
}

fn mock_response_into_axum(response: MatchedMockResponse) -> AxumResponse {
    let status = StatusCode::from_u16(response.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let mut builder = AxumResponse::builder().status(status);
    let mut has_content_type = false;
    let mut content_type = None;
    for (name, value) in response.headers {
        if name.eq_ignore_ascii_case(header::CONTENT_TYPE.as_str()) {
            has_content_type = true;
            content_type = Some(value.clone());
        }
        builder = builder.header(name, value);
    }
    if !has_content_type {
        builder = builder.header(header::CONTENT_TYPE, "application/json");
    }
    let body = if has_content_type
        && !content_type
            .as_deref()
            .is_some_and(|value| value.to_ascii_lowercase().contains("json"))
    {
        response
            .body
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| response.body.to_string())
    } else {
        response.body.to_string()
    };
    builder.body(Body::from(body)).unwrap_or_else(|err| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("failed to build mock response: {err}"),
        )
            .into_response()
    })
}

fn headers_to_hash_map(headers: &HeaderMap) -> HashMap<String, String> {
    headers
        .iter()
        .filter_map(|(name, value)| {
            value.to_str().ok().map(|value| (name.as_str().to_string(), value.to_string()))
        })
        .collect()
}

fn uri_path_and_query(uri: &Uri) -> String {
    uri.path_and_query()
        .map(|path_and_query| path_and_query.as_str().to_string())
        .unwrap_or_else(|| uri.path().to_string())
}

tokio::task_local! {
    /// Mock namespace explicitly requested by the in-flight request, if any.
    ///
    /// Set by [`mock_expectation_middleware`] for the duration of each request
    /// so a SingleUser [`crate::mock_control_store::MockControlSessionStore`]
    /// can partition cache writes and existing-ID reconciliation by the E2E
    /// context that issued the request.
    ///
    /// Why this exists: in `DeploymentMode::SingleUser` the tenant middleware
    /// forces every unauthenticated request to tenant zero — a deliberate
    /// security guarantee we must not relax — and the hardened `create_task`
    /// handler overwrites `CreateTaskRequest::org_id` with that value before
    /// the store ever sees it. The caller's *intended* scope is therefore lost
    /// by the time a session is persisted, which is why the mock store used to
    /// fold the whole default tenant into every scoped read. That made parallel
    /// Playwright specs mutually visible: a spec asserting on its own three
    /// seeded sessions saw thirteen, the extra ten belonging to whichever
    /// `complete-rest-*` specs happened to be running beside it.
    ///
    /// This value is client-controlled and is NOT tenant authority. A
    /// MultiTenant mock store must ignore it for both reads and writes, using
    /// the middleware-resolved org instead. It exists only to retain SingleUser
    /// mock fixture partitioning.
    static REQUESTED_MOCK_NAMESPACE: Option<TenantKey>;
}

/// Client-requested mock namespace, or `None` outside a mock request or when the
/// caller did not name one. This is never authentication or tenant authority.
pub fn current_requested_mock_namespace() -> Option<TenantKey> {
    REQUESTED_MOCK_NAMESPACE.try_with(|scope| scope.clone()).ok().flatten()
}

#[cfg(test)]
/// Run a unit-test future with the same namespace context the middleware sets.
pub(crate) async fn with_requested_mock_namespace<T>(
    namespace: Option<TenantKey>,
    future: impl std::future::Future<Output = T>,
) -> T {
    REQUESTED_MOCK_NAMESPACE.scope(namespace, future).await
}

/// Extract an explicitly requested mock namespace from a request's URL query.
///
/// Unlike [`tenant_key_candidates_from_uri`] this never falls back to a default
/// tenant: absence of `org_id` means "caller named no scope", which the caller
/// must be able to distinguish from "caller asked for the default tenant".
fn explicit_scope_from_uri(uri: &Uri) -> Option<TenantKey> {
    let mut org_id = None;
    let mut project_id = None;
    if let Some(query) = uri.query() {
        for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
            match key.as_ref() {
                "org_id" if !value.is_empty() => org_id = Some(value.into_owned()),
                "project_id" if !value.is_empty() => project_id = Some(value.into_owned()),
                _ => {}
            }
        }
    }
    org_id.map(|org_id| TenantKey::new(org_id, project_id))
}

/// Extract an explicitly requested mock namespace from a JSON request body.
///
/// `POST /api/v1/tasks` carries no query string (neither `RestClient::create_task`
/// nor the E2E `postApi` helpers add one), so for writes the body's `org_id` is
/// the only record of the caller's SingleUser fixture namespace before the
/// tenant middleware and `create_task` rewrite ownership to tenant zero. A
/// MultiTenant store never consumes this value. Non-object or non-JSON bodies
/// simply yield `None`.
fn explicit_scope_from_body(body: &[u8]) -> Option<TenantKey> {
    let value: serde_json::Value = serde_json::from_slice(body).ok()?;
    let object = value.as_object()?;
    let org_id = object.get("org_id")?.as_str().filter(|value| !value.is_empty())?;
    let project_id = object
        .get("project_id")
        .and_then(|value| value.as_str())
        .filter(|value| !value.is_empty())
        .map(ToString::to_string);
    Some(TenantKey::new(org_id.to_string(), project_id))
}

fn tenant_key_candidates_from_uri(uri: &Uri) -> Vec<TenantKey> {
    let mut org_id = None;
    let mut project_id = None;
    if let Some(query) = uri.query() {
        for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
            match key.as_ref() {
                "org_id" if !value.is_empty() => org_id = Some(value.into_owned()),
                "project_id" if !value.is_empty() => project_id = Some(value.into_owned()),
                _ => {}
            }
        }
    }

    if let Some(org_id) = org_id {
        return vec![TenantKey::new(org_id, project_id)];
    }

    vec![
        TenantKey::new(DEFAULT_TENANT_ID.to_string(), None),
        TenantKey::new("default".to_string(), None),
    ]
}

// API Handlers

/// Handler for creating mock expectations.
/// Uses DashMap entry API for lock-free per-tenant access.
async fn expect_request(
    State(state): State<MockControlState>,
    Json(body): Json<ExpectRequestBody>,
) -> Result<Json<ExpectResponse>, (StatusCode, String)> {
    let key = TenantKey::new(body.org_id, body.project_id);
    let expectation_id = Uuid::new_v4().to_string();
    let owner = body.owner.clone();

    // DashMap provides per-entry locking, no global lock needed
    {
        let mut tenant = state.get_or_create_tenant(key.clone());
        tenant.register_owner(owner.as_deref());
        tenant.expectations.push(Expectation {
            id: expectation_id.clone(),
            owner: owner.clone(),
            matcher: RequestMatcher {
                method: body.method,
                url_pattern: body.url_pattern,
            },
            response: MockResponse {
                status: body.response.status,
                body: body.response.body,
                headers: body.response.headers,
            },
            times_matched: 0,
        });
    }

    info!(
        org_id = %key.org_id,
        owner = owner.as_deref().unwrap_or("-"),
        expectation_id = %expectation_id,
        "Created mock expectation"
    );

    Ok(Json(ExpectResponse {
        expectation_id,
        status: "created".to_string(),
    }))
}

/// Handler for setting initial mock state (sessions and drafts).
/// Registers sessions in the global index for O(1) lookups.
/// `GET /__mock__/state`: what a test waits on. `fleet` is the fleet clock
/// of the fleet scenario being played (`specs/Scenario-Format.md` § Fleet
/// scenarios), absent when none is, so a test can wait for a point in the
/// fleet rather than for wall time.
async fn get_state(State(state): State<MockControlState>) -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "fleet": state.fleet_clock.get().map(|clock| clock.state()),
    }))
}

async fn set_state(
    State(state): State<MockControlState>,
    Json(body): Json<StateRequestBody>,
) -> Result<Json<StateResponse>, (StatusCode, String)> {
    let key = TenantKey::new(body.org_id, body.project_id);
    let sessions_count = body.sessions.len();
    let drafts_count = body.drafts.len();

    // Extract session/draft IDs before the payload is moved into the tenant
    let session_ids: Vec<String> = body.sessions.iter().map(|s| s.id.clone()).collect();
    let draft_ids: Vec<String> = body.drafts.iter().map(|d| d.id.clone()).collect();
    let owner = body.owner.clone();

    // DashMap provides per-entry locking
    {
        let mut tenant = state.get_or_create_tenant(key.clone());
        tenant.register_owner(owner.as_deref());
        tenant.add_sessions(body.sessions);
        tenant.add_drafts(body.drafts);
        tenant.claim_sessions(owner.as_deref(), &session_ids);
        tenant.claim_drafts(owner.as_deref(), &draft_ids);
    }

    // Register all sessions in the global index for O(1) lookups
    for session_id in session_ids {
        state.register_session(session_id, key.clone());
    }

    info!(org_id = %key.org_id, sessions = sessions_count, drafts = drafts_count, "Initialized mock state");

    Ok(Json(StateResponse {
        sessions_created: sessions_count,
        drafts_created: drafts_count,
    }))
}

/// Handler for `POST /__mock__/emit-link-spans`.
///
/// This is the E2E activation seam for clickable identifiers
/// (`specs/Clickable-Identifiers.md`): it runs the same
/// annotation stage the production recorder installs and emits its real
/// batches onto the session's `/events` stream, so a WebUI client linkifies a
/// stage-produced source map.
async fn emit_link_spans(
    State(state): State<MockControlState>,
    Json(body): Json<EmitLinkSpansBody>,
) -> Result<Json<EmitLinkSpansResponse>, (StatusCode, String)> {
    let key = TenantKey::new(body.org_id, body.project_id);

    let mut stage = ah_recorder::AnnotationStage::new(ah_recorder::StageConfig::for_workspace(
        &body.workspace_dir,
    ))
    .map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            format!("failed to index workspace {}: {e}", body.workspace_dir),
        )
    })?;
    for path in &body.modified_paths {
        stage.mark_modified(path);
    }
    let thought = SessionEvent::thought(
        body.text.clone(),
        None,
        chrono::Utc::now().timestamp_millis() as u64,
    );
    let batches = stage.annotate_event(&thought);
    let spans: Vec<ah_rest_api_contract::LinkSpan> = batches
        .iter()
        .filter_map(|event| match event {
            SessionEvent::LinkSpans(batch) => Some(batch.spans.clone()),
            _ => None,
        })
        .flatten()
        .collect();
    let targets: Vec<String> =
        spans.iter().flat_map(|s| s.targets.iter().map(|t| t.path_str())).collect();
    let spans_emitted = spans.len();
    let spans_json = serde_json::to_value(&spans).unwrap_or(serde_json::Value::Null);

    if spans_emitted > 0 {
        let Some(mut tenant) = state.get_tenant_mut(&key) else {
            return Err((
                StatusCode::NOT_FOUND,
                format!("tenant not found: {}", key.org_id),
            ));
        };
        // Ensure a live broadcaster exists so an active SSE subscriber receives
        // the event (history replay covers subscribers that connect afterwards).
        if !tenant.broadcasters.contains_key(&body.session_id) {
            let (tx, _rx) = broadcast::channel(64);
            tenant.add_broadcaster(body.session_id.clone(), tx);
        }
        for event in batches {
            tenant.push_event(&body.session_id, event);
        }
    }

    info!(
        org_id = %key.org_id,
        session_id = %body.session_id,
        spans_emitted,
        "Emitted resolver-produced link spans for session"
    );
    Ok(Json(EmitLinkSpansResponse {
        spans_emitted,
        targets,
        spans: spans_json,
    }))
}

/// Body for `POST /__mock__/push-events` (Inbox Prioritization M5): append
/// timeline events to a seeded session, in order, as a recorder reports them
/// (`session_awaiting_input`, `agent_question`, `llm_request`, ...). The
/// server's own folds read them like any other session's history, so the
/// WebUI E2E tests drive the inbox order and the warmth estimate through the
/// real code paths.
#[derive(Deserialize)]
pub struct PushEventsBody {
    pub org_id: String,
    pub project_id: Option<String>,
    pub session_id: String,
    pub events: Vec<SessionEvent>,
}

#[derive(Serialize)]
pub struct PushEventsResponse {
    pub events_pushed: usize,
}

async fn push_events(
    State(state): State<MockControlState>,
    Json(body): Json<PushEventsBody>,
) -> Result<Json<PushEventsResponse>, (StatusCode, String)> {
    let key = TenantKey::new(body.org_id, body.project_id);
    let Some(mut tenant) = state.get_tenant_mut(&key) else {
        return Err((
            StatusCode::NOT_FOUND,
            format!("tenant not found: {}", key.org_id),
        ));
    };
    if !tenant.broadcasters.contains_key(&body.session_id) {
        let (tx, _rx) = broadcast::channel(64);
        tenant.add_broadcaster(body.session_id.clone(), tx);
    }
    let events_pushed = body.events.len();
    for event in body.events {
        tenant.push_event(&body.session_id, event);
    }
    Ok(Json(PushEventsResponse { events_pushed }))
}

/// Body for `POST /__mock__/push-pty` (M8 live terminal). Feeds a PTY frame
/// into the shared terminal bridge so `/sessions/{id}/terminal` (WS) and
/// `/sessions/{id}/pty` (SSE) stream it to attached viewers.
#[derive(Deserialize)]
pub struct PushPtyBody {
    pub session_id: String,
    /// `"data"` (base64 `data`) or `"resize"` (`cols`/`rows`).
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub data: Option<String>,
    #[serde(default)]
    pub cols: Option<u16>,
    #[serde(default)]
    pub rows: Option<u16>,
}

#[derive(Serialize)]
pub struct PushPtyResponse {
    pub pushed: bool,
}

/// Handler for `POST /__mock__/push-pty`.
async fn push_pty(
    State(state): State<MockControlState>,
    Json(body): Json<PushPtyBody>,
) -> Result<Json<PushPtyResponse>, (StatusCode, String)> {
    use ah_core::task_manager_wire::TaskManagerMessage;
    let bridge = state.terminal_bridge();
    match body.kind.as_deref().unwrap_or("data") {
        "resize" => {
            let cols = body.cols.unwrap_or(80);
            let rows = body.rows.unwrap_or(24);
            bridge
                .push_pty(
                    &body.session_id,
                    TaskManagerMessage::PtyResize((cols, rows)),
                )
                .await;
        }
        _ => {
            use base64::Engine as _;
            let raw = body.data.unwrap_or_default();
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(raw.as_bytes())
                .unwrap_or_else(|_| raw.into_bytes());
            bridge.push_pty(&body.session_id, TaskManagerMessage::PtyData(bytes)).await;
        }
    }
    Ok(Json(PushPtyResponse { pushed: true }))
}

#[derive(Deserialize)]
pub struct TerminalInputQuery {
    pub session_id: String,
}

#[derive(Serialize)]
pub struct TerminalInputResponse {
    pub frames: Vec<InjectedTerminalFrame>,
}

/// Handler for `GET /__mock__/terminal-input` — the input the mock
/// `TaskController` received over the terminal WS (proof it reached the agent).
async fn terminal_input(
    State(state): State<MockControlState>,
    Query(query): Query<TerminalInputQuery>,
) -> Json<TerminalInputResponse> {
    let frames = state.terminal_bridge().injected(&query.session_id).await;
    Json(TerminalInputResponse { frames })
}

/// Handler for resetting a tenant's mock state.
///
/// With `?owner=<context-id>` the reset is **owner-scoped**: it drops only the
/// expectations/sessions/drafts that context registered, and removes the tenant
/// itself only once its last owner has left. Tenants such as the `"default"`
/// fallback are seeded concurrently by several specs (the WebUI `/tasks/:id`
/// route carries no `?org_id=`, so those specs have nowhere else to put their
/// fixtures); removing the whole tenant on the first cleanup wiped a peer's
/// fixtures mid-run, violating `specs/Mock-Server-Design.md` principle 5
/// ("Parallel Safety"). Without `owner` the legacy whole-tenant wipe is kept for
/// callers that own their tenant exclusively.
async fn reset_tenant(
    State(state): State<MockControlState>,
    Query(query): Query<ResetQuery>,
) -> Result<Json<ResetResponse>, (StatusCode, String)> {
    let key = TenantKey::new(query.org_id, query.project_id);

    if let Some(owner) = query.owner.as_deref() {
        // Scope the tenant guard: DashMap would deadlock if it were still held
        // when remove_tenant() runs below.
        let removal = {
            let Some(mut tenant) = state.get_tenant_mut(&key) else {
                debug!(org_id = %key.org_id, owner, "Tenant not found for owner-scoped reset");
                return Ok(Json(ResetResponse {
                    expectations_removed: 0,
                    sessions_removed: 0,
                    drafts_removed: 0,
                    tenant_removed: false,
                    owners_remaining: 0,
                }));
            };
            tenant.remove_owner(owner)
        };
        for session_id in &removal.released_session_ids {
            state.unregister_session(session_id);
        }

        // The last owner leaving also clears tenant-wide state that has no owner
        // (captured requests), which keeps single-owner teardown — the per-test
        // unique tenants — byte-identical to the previous behaviour.
        let owners_remaining =
            state.get_tenant(&key).map(|tenant| tenant.owner_count()).unwrap_or(0);
        let tenant_removed = if owners_remaining == 0 {
            if let Some(tenant_state) = state.remove_tenant(&key) {
                state.unregister_tenant_sessions(&tenant_state);
            }
            true
        } else {
            false
        };

        info!(
            org_id = %key.org_id,
            owner,
            tenant_removed,
            owners_remaining,
            "Reset owner mock state"
        );
        return Ok(Json(ResetResponse {
            expectations_removed: removal.expectations_removed,
            sessions_removed: removal.sessions_removed,
            drafts_removed: removal.drafts_removed,
            tenant_removed,
            owners_remaining,
        }));
    }

    if let Some(tenant_state) = state.remove_tenant(&key) {
        // Unregister all sessions from the global index
        state.unregister_tenant_sessions(&tenant_state);

        let response = ResetResponse {
            expectations_removed: tenant_state.expectations.len(),
            sessions_removed: tenant_state.sessions.len(),
            drafts_removed: tenant_state.drafts.len(),
            tenant_removed: true,
            owners_remaining: 0,
        };

        info!(org_id = %key.org_id, "Reset tenant mock state");
        Ok(Json(response))
    } else {
        debug!(org_id = %key.org_id, "Tenant not found for reset");
        Ok(Json(ResetResponse {
            expectations_removed: 0,
            sessions_removed: 0,
            drafts_removed: 0,
            tenant_removed: false,
            owners_remaining: 0,
        }))
    }
}

/// Handler for retrieving captured requests.
async fn get_requests(
    State(state): State<MockControlState>,
    Query(query): Query<RequestsQuery>,
) -> Result<Json<RequestsResponse>, (StatusCode, String)> {
    let key = TenantKey::new(query.org_id, query.project_id);

    if let Some(tenant) = state.get_tenant(&key) {
        let mut requests = tenant.captured_requests.clone();

        if let Some(pattern) = query.url_pattern {
            requests.retain(|r| r.url.contains(&pattern));
        }
        if let Some(method) = query.method {
            requests.retain(|r| r.method.eq_ignore_ascii_case(&method));
        }

        debug!(org_id = %key.org_id, count = requests.len(), "Retrieved captured requests");
        Ok(Json(RequestsResponse { requests }))
    } else {
        Ok(Json(RequestsResponse {
            requests: Vec::new(),
        }))
    }
}

pub fn mock_control_router() -> Router<MockControlState> {
    Router::new()
        .route("/__mock__/expect", post(expect_request))
        .route("/__mock__/state", post(set_state).get(get_state))
        .route("/__mock__/emit-link-spans", post(emit_link_spans))
        .route("/__mock__/push-events", post(push_events))
        .route("/__mock__/push-pty", post(push_pty))
        .route("/__mock__/terminal-input", get(terminal_input))
        .route("/__mock__/reset", delete(reset_tenant))
        .route("/__mock__/requests", get(get_requests))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
    use axum::body::{Body, to_bytes};
    use axum::routing::get;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::{fs, path::PathBuf};
    use tokio::sync::broadcast;
    use tower::ServiceExt;

    fn test_log_path(test_name: &str) -> PathBuf {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-logs")
            .join("mock-control");
        fs::create_dir_all(&dir).expect("create mock-control test log dir");
        let path = dir.join(format!(
            "{}-{}-{}.log",
            test_name,
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        fs::write(&path, format!("test={test_name}\n")).expect("write mock-control test log");
        path
    }

    /// Helper to create a test Session with minimal required fields.
    /// Two specs must be able to share the well-known `default` tenant — the
    /// WebUI `/tasks/:id` route carries no `?org_id=`, so its API calls resolve
    /// there — and one finishing must NOT wipe the other's fixtures.
    ///
    /// This is the M66 Task Details race: `reset` dropped the whole tenant, so
    /// the first spec to finish deleted a concurrently-running peer's
    /// starting-points expectation, the route rendered not-found, and the peer's
    /// 60s wait for `[data-testid="task-details"]` timed out with
    /// SELECTOR_NOT_FOUND. Spec: `specs/Mock-Server-Design.md`
    /// principle 5 ("Parallel Safety").
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn owner_scoped_reset_leaves_a_peers_fixtures_in_a_shared_tenant() {
        let log_path = test_log_path("owner_scoped_reset_leaves_a_peers_fixtures");
        let state = MockControlState::new();
        let shared = "default".to_string();
        // Both owners seed the SAME session id, as the two M66 specs do (they
        // call the same seeding helper), so ownership must be multi-owner.
        let session = make_test_session("m66-focused-review-session", &shared, None);

        for owner in ["owner-a", "owner-b"] {
            set_state(
                State(state.clone()),
                Json(StateRequestBody {
                    org_id: shared.clone(),
                    project_id: None,
                    owner: Some(owner.to_string()),
                    sessions: vec![session.clone()],
                    drafts: Vec::new(),
                }),
            )
            .await
            .map(|_| ())
            .expect("seed state");

            expect_request(
                State(state.clone()),
                Json(ExpectRequestBody {
                    org_id: shared.clone(),
                    project_id: None,
                    owner: Some(owner.to_string()),
                    method: Some("GET".to_string()),
                    url_pattern: format!("/api/v1/tasks/task-{owner}/sessions"),
                    response: MockResponseConfig {
                        status: 200,
                        body: serde_json::json!({ "total": 2 }),
                        headers: HashMap::new(),
                    },
                }),
            )
            .await
            .map(|_| ())
            .expect("seed expectation");
        }

        let key = TenantKey::new(shared.clone(), None);
        assert_eq!(
            state.get_tenant(&key).expect("tenant").expectations.len(),
            2,
            "both owners' expectations should be registered; log={}",
            log_path.display()
        );

        // owner-a finishes first and cleans up.
        let reset = reset_tenant(
            State(state.clone()),
            Query(ResetQuery {
                org_id: shared.clone(),
                project_id: None,
                owner: Some("owner-a".to_string()),
            }),
        )
        .await
        .expect("owner-scoped reset");
        assert_eq!(
            reset.0.expectations_removed,
            1,
            "log={}",
            log_path.display()
        );
        // The shared session is still needed by owner-b, so it is NOT released.
        assert_eq!(reset.0.sessions_removed, 0, "log={}", log_path.display());
        assert!(!reset.0.tenant_removed, "log={}", log_path.display());
        assert_eq!(reset.0.owners_remaining, 1, "log={}", log_path.display());

        // owner-b's fixtures survive — this is the assertion that fails without
        // owner scoping.
        let tenant = state.get_tenant(&key).expect("tenant must survive");
        assert_eq!(tenant.expectations.len(), 1, "log={}", log_path.display());
        assert_eq!(
            tenant.expectations[0].matcher.url_pattern,
            "/api/v1/tasks/task-owner-b/sessions",
            "the surviving expectation must be owner-b's; log={}",
            log_path.display()
        );
        drop(tenant);
        assert!(
            state.get_session_by_id("m66-focused-review-session").is_some(),
            "the shared session must still resolve; log={}",
            log_path.display()
        );

        // owner-b's own cleanup then removes everything, index included.
        let reset = reset_tenant(
            State(state.clone()),
            Query(ResetQuery {
                org_id: shared.clone(),
                project_id: None,
                owner: Some("owner-b".to_string()),
            }),
        )
        .await
        .expect("owner-scoped reset");
        assert_eq!(
            reset.0.expectations_removed,
            1,
            "log={}",
            log_path.display()
        );
        assert_eq!(reset.0.sessions_removed, 1, "log={}", log_path.display());
        assert!(reset.0.tenant_removed, "log={}", log_path.display());
        assert!(
            state.get_tenant(&key).is_none(),
            "log={}",
            log_path.display()
        );
        assert!(
            state.get_session_by_id("m66-focused-review-session").is_none(),
            "log={}",
            log_path.display()
        );
    }

    fn make_test_session(
        session_id: &str,
        org_id: &str,
        project_id: Option<&str>,
    ) -> ah_rest_api_contract::Session {
        ah_rest_api_contract::Session {
            cost: None,
            id: session_id.to_string(),
            org_id: Some(org_id.to_string()),
            project_id: project_id.map(String::from),
            task: ah_rest_api_contract::TaskInfo {
                prompt: "Test prompt".to_string(),
                attachments: HashMap::new(),
                labels: HashMap::new(),
            },
            agent: AgentChoice {
                agent: AgentSoftwareBuild {
                    software: AgentSoftware::Claude,
                    version: "latest".to_string(),
                },
                model: "sonnet".to_string(),
                count: 1,
                settings: HashMap::new(),
                display_name: None,
                acp_stdio_launch_command: None,
                tier: None,
            },
            runtime: ah_rest_api_contract::RuntimeConfig {
                runtime_type: ah_rest_api_contract::RuntimeType::Local,
                devcontainer_path: None,
                resources: None,
            },
            workspace: ah_rest_api_contract::WorkspaceInfo {
                branch_id: None,
                continuous_snapshots: None,
                transport: None,
                snapshot_provider: "git".to_string(),
                snapshot_preference: Vec::new(),
                mount_path: "/tmp".to_string(),
                host: None,
                devcontainer_details: None,

                bound_clone: None,
            },
            vcs: ah_rest_api_contract::VcsInfo {
                repo_url: None,
                branch: None,
                commit: None,
            },
            sandbox: None,
            llm_provider: None,
            status: ah_rest_api_contract::SessionStatus::Queued,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
            started_at: None,
            ended_at: None,
            parent_session_ids: vec![],
            continues_from: None,
            forked_from: None,
            agentharborfs_branch_id: None,
            base_snapshot: None,
            starting_point_selection: None,
            starting_point_fallback_reason: None,
            head_snapshot: None,
            activity: Default::default(),
            description: None,
            handle: None,
            withheld: Vec::new(),
            manager: None,
            links: ah_rest_api_contract::SessionLinks {
                self_link: format!("/api/v1/sessions/{}", session_id),
                events: format!("/api/v1/sessions/{}/events", session_id),
                logs: format!("/api/v1/sessions/{}/logs", session_id),
            },
            priority: Default::default(),
            origin_front_end: Default::default(),
            allowed_tools: None,
        }
    }

    /// Stress test for concurrent tenant operations.
    ///
    /// Verifies that the DashMap-based implementation handles 100+ concurrent
    /// tasks operating on unique tenants without deadlocks or data corruption.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn concurrent_tenant_stress() {
        let state = MockControlState::new();
        let num_tasks = 100;
        let completed = Arc::new(AtomicUsize::new(0));

        // Spawn 100 concurrent tasks, each operating on a unique tenant
        let mut handles = Vec::new();
        for i in 0..num_tasks {
            let state = state.clone();
            let completed = completed.clone();

            handles.push(tokio::spawn(async move {
                let tenant_key =
                    TenantKey::new(format!("tenant-{}", i), Some(format!("project-{}", i)));
                let session_id = format!("session-{}", i);
                let session = make_test_session(
                    &session_id,
                    &format!("tenant-{}", i),
                    Some(&format!("project-{}", i)),
                );

                // Add session and broadcaster
                let (tx, _rx) = broadcast::channel(16);
                {
                    let mut tenant = state.get_or_create_tenant(tenant_key.clone());
                    tenant.add_session(session);
                    tenant.add_broadcaster(session_id.clone(), tx);
                }

                // Register in global index
                state.register_session(session_id.clone(), tenant_key.clone());

                // Verify session can be looked up via O(1) index
                let result = state.get_session_by_id(&session_id);
                assert!(result.is_some(), "Session {} should exist", session_id);

                let (found_tenant_key, found_session) = result.unwrap();
                assert_eq!(found_tenant_key, tenant_key);
                assert_eq!(found_session.id, session_id);

                // Update session status
                {
                    if let Some(mut tenant) = state.get_tenant_mut(&tenant_key) {
                        if let Some(s) = tenant.get_session_mut(&session_id) {
                            s.status = ah_rest_api_contract::SessionStatus::Running;
                        }
                    }
                }

                // Push an event
                {
                    if let Some(mut tenant) = state.get_tenant_mut(&tenant_key) {
                        tenant.push_event(
                            &session_id,
                            ah_rest_api_contract::SessionEvent::status(
                                ah_rest_api_contract::SessionStatus::Running,
                                chrono::Utc::now().timestamp_millis() as u64,
                            ),
                        );
                    }
                }

                // Cleanup
                state.unregister_session(&session_id);

                completed.fetch_add(1, Ordering::SeqCst);
            }));
        }

        // Wait for all tasks to complete
        for handle in handles {
            handle.await.expect("Task panicked");
        }

        // Verify all tasks completed
        assert_eq!(completed.load(Ordering::SeqCst), num_tasks);
    }

    /// Clickable identifiers (`specs/Clickable-Identifiers.md`): the
    /// `/__mock__/emit-link-spans` endpoint runs the REAL
    /// annotation stage over the activity text and stores a genuine
    /// `SessionEvent::LinkSpans` on the session's event stream (stage-produced,
    /// not hand-authored). This guards the WebUI E2E's real-emission requirement.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn emit_link_spans_produces_real_resolver_spans() {
        let state = MockControlState::new();
        let key = TenantKey::new("t".to_string(), Some("p".to_string()));
        let session_id = "sess-emit";
        {
            let mut tenant = state.get_or_create_tenant(key.clone());
            tenant.add_session(make_test_session(session_id, "t", Some("p")));
        }
        state.register_session(session_id.to_string(), key.clone());

        // Real workspace with the cited file for the resolver to index.
        let dir = std::env::temp_dir().join(format!(
            "m6-emit-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(dir.join("src").join("foo.rs"), "fn main() {}").unwrap();

        let body = EmitLinkSpansBody {
            org_id: "t".to_string(),
            project_id: Some("p".to_string()),
            session_id: session_id.to_string(),
            workspace_dir: dir.to_string_lossy().into_owned(),
            text: "Edited src/foo.rs now".to_string(),
            modified_paths: vec!["src/foo.rs".to_string()],
        };
        let resp = emit_link_spans(State(state.clone()), Json(body)).await.expect("emit ok");
        assert_eq!(resp.0.spans_emitted, 1);
        assert!(resp.0.targets.iter().any(|t| t == "src/foo.rs"));

        // A resolver-produced LinkSpans event is now on the session stream.
        let tenant = state.get_tenant(&key).unwrap();
        let events = tenant.get_events(session_id);
        let link_event = events
            .iter()
            .find(|e| matches!(e, SessionEvent::LinkSpans(_)))
            .expect("a LinkSpans event was stored");
        if let SessionEvent::LinkSpans(ev) = link_event {
            assert_eq!(ev.source, SPAN_ACTIVITY);
            assert!(
                ev.spans.iter().any(|s| s.targets.iter().any(|t| t.path_str() == "src/foo.rs")),
                "the resolver resolved the cited path"
            );
        }

        fs::remove_dir_all(&dir).ok();
    }

    /// Test that global session index provides O(1) lookups.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn session_index_lookup() {
        let state = MockControlState::new();

        // Create multiple tenants with sessions
        for tenant_idx in 0..10 {
            let tenant_key = TenantKey::new(format!("tenant-{}", tenant_idx), None);

            for session_idx in 0..5 {
                let session_id = format!("session-{}-{}", tenant_idx, session_idx);
                let session =
                    make_test_session(&session_id, &format!("tenant-{}", tenant_idx), None);

                {
                    let mut tenant = state.get_or_create_tenant(tenant_key.clone());
                    tenant.add_session(session);
                }
                state.register_session(session_id, tenant_key.clone());
            }
        }

        // Verify O(1) lookup for any session
        let result = state.get_session_by_id("session-5-3");
        assert!(result.is_some());
        let (tenant_key, session) = result.unwrap();
        assert_eq!(tenant_key.org_id, "tenant-5");
        assert_eq!(session.id, "session-5-3");

        // Verify non-existent session returns None
        assert!(state.get_session_by_id("nonexistent").is_none());
    }

    /// Test tenant removal cleans up session index.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn tenant_removal_cleans_session_index() {
        let state = MockControlState::new();
        let tenant_key = TenantKey::new("test-tenant".to_string(), None);

        // Add sessions
        let session_ids: Vec<String> = (0..5).map(|i| format!("session-{}", i)).collect();
        for session_id in &session_ids {
            let session = make_test_session(session_id, "test-tenant", None);

            {
                let mut tenant = state.get_or_create_tenant(tenant_key.clone());
                tenant.add_session(session);
            }
            state.register_session(session_id.clone(), tenant_key.clone());
        }

        // Verify sessions exist
        for session_id in &session_ids {
            assert!(state.get_session_by_id(session_id).is_some());
        }

        // Remove tenant
        let removed = state.remove_tenant(&tenant_key);
        assert!(removed.is_some());

        // Clean up session index
        state.unregister_tenant_sessions(&removed.unwrap());

        // Verify sessions are no longer in index
        for session_id in &session_ids {
            assert!(state.get_session_by_id(session_id).is_none());
        }
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn expectation_overlay_serves_registered_api_response_and_captures_request() {
        let log_path = test_log_path(
            "expectation_overlay_serves_registered_api_response_and_captures_request",
        );
        let state = MockControlState::new();
        let tenant_key = TenantKey::new(DEFAULT_TENANT_ID.to_string(), None);
        {
            let mut tenant = state.get_or_create_tenant(tenant_key.clone());
            tenant.expectations.push(Expectation {
                id: "expect-starting-point-gc".to_string(),
                owner: None,
                matcher: RequestMatcher {
                    method: Some("GET".to_string()),
                    url_pattern: "/api/v1/starting-points/gc/status".to_string(),
                },
                response: MockResponse {
                    status: 200,
                    body: serde_json::json!({
                        "activeImageArtifactCount": 2,
                        "status": "from-expectation"
                    }),
                    headers: HashMap::new(),
                },
                times_matched: 0,
            });
            let mut event_headers = HashMap::new();
            event_headers.insert("Content-Type".to_string(), "text/event-stream".to_string());
            tenant.expectations.push(Expectation {
                id: "expect-session-events".to_string(),
                owner: None,
                matcher: RequestMatcher {
                    method: Some("GET".to_string()),
                    url_pattern: "/api/v1/sessions/session-1/events".to_string(),
                },
                response: MockResponse {
                    status: 200,
                    body: serde_json::Value::String(String::new()),
                    headers: event_headers,
                },
                times_matched: 0,
            });
        }

        let app = Router::new()
            .route(
                "/api/v1/starting-points/gc/status",
                get(|| async { Json(serde_json::json!({ "status": "fallback" })) }),
            )
            .route(
                "/api/v1/sessions/session-1/events",
                get(|| async { "fallback" }),
            )
            .layer(axum::middleware::from_fn_with_state(
                state.clone(),
                mock_expectation_middleware,
            ));

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/starting-points/gc/status")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "log={}",
            log_path.display()
        );
        let body = to_bytes(response.into_body(), 1024 * 1024).await.expect("body");
        let json: serde_json::Value = serde_json::from_slice(&body).expect("json");
        assert_eq!(
            json["status"],
            "from-expectation",
            "log={}",
            log_path.display()
        );
        assert_eq!(
            json["activeImageArtifactCount"],
            2,
            "log={}",
            log_path.display()
        );

        let response = app
            .oneshot(
                Request::builder()
                    .uri("/api/v1/sessions/session-1/events")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "log={}",
            log_path.display()
        );
        assert_eq!(
            response
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok()),
            Some("text/event-stream"),
            "log={}",
            log_path.display()
        );
        let body = to_bytes(response.into_body(), 1024 * 1024).await.expect("body");
        assert!(body.is_empty(), "log={}", log_path.display());

        let tenant = state.get_tenant(&tenant_key).expect("tenant");
        assert_eq!(
            tenant.expectations[0].times_matched,
            1,
            "log={}",
            log_path.display()
        );
        assert_eq!(
            tenant.expectations[1].times_matched,
            1,
            "log={}",
            log_path.display()
        );
        assert_eq!(
            tenant.captured_requests.len(),
            2,
            "log={}",
            log_path.display()
        );
        assert_eq!(
            tenant.captured_requests[0].url,
            "/api/v1/starting-points/gc/status",
            "log={}",
            log_path.display()
        );
        assert_eq!(
            tenant.captured_requests[1].url,
            "/api/v1/sessions/session-1/events",
            "log={}",
            log_path.display()
        );
    }
}
