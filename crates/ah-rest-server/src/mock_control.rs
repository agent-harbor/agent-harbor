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
use ah_rest_api_contract::*;
use axum::{
    Router,
    extract::{Query, State},
    http::StatusCode,
    response::Json,
    routing::{delete, get, post},
};
use dashmap::DashMap;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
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
}

impl Default for MockControlState {
    fn default() -> Self {
        Self {
            tenants: Arc::new(DashMap::new()),
            session_index: Arc::new(DashMap::new()),
        }
    }
}

impl MockControlState {
    pub fn new() -> Self {
        Self::default()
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
    pub tenant_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
}

impl TenantKey {
    pub fn new(tenant_id: String, project_id: Option<String>) -> Self {
        Self {
            tenant_id,
            project_id,
        }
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

    /// Get sessions, optionally filtered by status.
    pub fn get_sessions(&self, status_filter: Option<&str>) -> Vec<Session> {
        if let Some(status) = status_filter {
            self.sessions
                .values()
                .filter(|s| s.status.to_string().to_lowercase() == status.to_lowercase())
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

pub struct Expectation {
    pub id: String,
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
    pub tenant_id: String,
    pub project_id: Option<String>,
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
    pub tenant_id: String,
    pub project_id: Option<String>,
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

#[derive(Deserialize)]
pub struct ResetQuery {
    pub tenant_id: String,
    pub project_id: Option<String>,
}

#[derive(Serialize)]
pub struct ResetResponse {
    pub expectations_removed: usize,
    pub sessions_removed: usize,
    pub drafts_removed: usize,
}

#[derive(Deserialize)]
pub struct RequestsQuery {
    pub tenant_id: String,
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

// API Handlers

/// Handler for creating mock expectations.
/// Uses DashMap entry API for lock-free per-tenant access.
async fn expect_request(
    State(state): State<MockControlState>,
    Json(body): Json<ExpectRequestBody>,
) -> Result<Json<ExpectResponse>, (StatusCode, String)> {
    let key = TenantKey::new(body.tenant_id, body.project_id);
    let expectation_id = Uuid::new_v4().to_string();

    // DashMap provides per-entry locking, no global lock needed
    let mut tenant = state.get_or_create_tenant(key.clone());

    tenant.expectations.push(Expectation {
        id: expectation_id.clone(),
        matcher: RequestMatcher {
            method: None,
            url_pattern: body.url_pattern,
        },
        response: MockResponse {
            status: body.response.status,
            body: body.response.body,
            headers: body.response.headers,
        },
        times_matched: 0,
    });

    info!(tenant_id = %key.tenant_id, expectation_id = %expectation_id, "Created mock expectation");

    Ok(Json(ExpectResponse {
        expectation_id,
        status: "created".to_string(),
    }))
}

/// Handler for setting initial mock state (sessions and drafts).
/// Registers sessions in the global index for O(1) lookups.
async fn set_state(
    State(state): State<MockControlState>,
    Json(body): Json<StateRequestBody>,
) -> Result<Json<StateResponse>, (StatusCode, String)> {
    let key = TenantKey::new(body.tenant_id, body.project_id);
    let sessions_count = body.sessions.len();
    let drafts_count = body.drafts.len();

    // Extract session IDs before adding them
    let session_ids: Vec<String> = body.sessions.iter().map(|s| s.id.clone()).collect();

    // DashMap provides per-entry locking
    {
        let mut tenant = state.get_or_create_tenant(key.clone());
        tenant.add_sessions(body.sessions);
        tenant.add_drafts(body.drafts);
    }

    // Register all sessions in the global index for O(1) lookups
    for session_id in session_ids {
        state.register_session(session_id, key.clone());
    }

    info!(tenant_id = %key.tenant_id, sessions = sessions_count, drafts = drafts_count, "Initialized mock state");

    Ok(Json(StateResponse {
        sessions_created: sessions_count,
        drafts_created: drafts_count,
    }))
}

/// Handler for resetting a tenant's mock state.
/// Removes all sessions from the global index.
async fn reset_tenant(
    State(state): State<MockControlState>,
    Query(query): Query<ResetQuery>,
) -> Result<Json<ResetResponse>, (StatusCode, String)> {
    let key = TenantKey::new(query.tenant_id, query.project_id);

    if let Some(tenant_state) = state.remove_tenant(&key) {
        // Unregister all sessions from the global index
        state.unregister_tenant_sessions(&tenant_state);

        let response = ResetResponse {
            expectations_removed: tenant_state.expectations.len(),
            sessions_removed: tenant_state.sessions.len(),
            drafts_removed: tenant_state.drafts.len(),
        };

        info!(tenant_id = %key.tenant_id, "Reset tenant mock state");
        Ok(Json(response))
    } else {
        debug!(tenant_id = %key.tenant_id, "Tenant not found for reset");
        Ok(Json(ResetResponse {
            expectations_removed: 0,
            sessions_removed: 0,
            drafts_removed: 0,
        }))
    }
}

/// Handler for retrieving captured requests.
async fn get_requests(
    State(state): State<MockControlState>,
    Query(query): Query<RequestsQuery>,
) -> Result<Json<RequestsResponse>, (StatusCode, String)> {
    let key = TenantKey::new(query.tenant_id, query.project_id);

    if let Some(tenant) = state.get_tenant(&key) {
        let mut requests = tenant.captured_requests.clone();

        if let Some(pattern) = query.url_pattern {
            requests.retain(|r| r.url.contains(&pattern));
        }
        if let Some(method) = query.method {
            requests.retain(|r| r.method.eq_ignore_ascii_case(&method));
        }

        debug!(tenant_id = %key.tenant_id, count = requests.len(), "Retrieved captured requests");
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
        .route("/__mock__/state", post(set_state))
        .route("/__mock__/reset", delete(reset_tenant))
        .route("/__mock__/requests", get(get_requests))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::broadcast;

    /// Helper to create a test Session with minimal required fields.
    fn make_test_session(
        session_id: &str,
        tenant_id: &str,
        project_id: Option<&str>,
    ) -> ah_rest_api_contract::Session {
        ah_rest_api_contract::Session {
            id: session_id.to_string(),
            tenant_id: Some(tenant_id.to_string()),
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
            },
            runtime: ah_rest_api_contract::RuntimeConfig {
                runtime_type: ah_rest_api_contract::RuntimeType::Local,
                devcontainer_path: None,
                resources: None,
            },
            workspace: ah_rest_api_contract::WorkspaceInfo {
                snapshot_provider: "git".to_string(),
                mount_path: "/tmp".to_string(),
                host: None,
                devcontainer_details: None,
            },
            vcs: ah_rest_api_contract::VcsInfo {
                repo_url: None,
                branch: None,
                commit: None,
            },
            sandbox: None,
            llm_provider: None,
            status: ah_rest_api_contract::SessionStatus::Queued,
            started_at: None,
            ended_at: None,
            parent_session_ids: vec![],
            continues_from: None,
            forked_from: None,
            agentfs_branch_id: None,
            base_snapshot: None,
            starting_point_selection: None,
            starting_point_fallback_reason: None,
            head_snapshot: None,
            links: ah_rest_api_contract::SessionLinks {
                self_link: format!("/api/v1/sessions/{}", session_id),
                events: format!("/api/v1/sessions/{}/events", session_id),
                logs: format!("/api/v1/sessions/{}/logs", session_id),
            },
        }
    }

    /// Stress test for concurrent tenant operations.
    ///
    /// Verifies that the DashMap-based implementation handles 100+ concurrent
    /// tasks operating on unique tenants without deadlocks or data corruption.
    #[tokio::test]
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

    /// Test that global session index provides O(1) lookups.
    #[tokio::test]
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
        assert_eq!(tenant_key.tenant_id, "tenant-5");
        assert_eq!(session.id, "session-5-3");

        // Verify non-existent session returns None
        assert!(state.get_session_by_id("nonexistent").is_none());
    }

    /// Test tenant removal cleans up session index.
    #[tokio::test]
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
}
