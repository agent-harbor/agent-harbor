// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Mock Control API for E2E Testing
//!
//! Provides programmable mock server capabilities where tests can configure
//! request/response expectations, initialize stateful resources, and verify
//! captured requests. Supports tenant/project isolation for parallel test execution.

use ah_domain_types::DraftTask;
use ah_rest_api_contract::*;
use axum::{
    extract::{Query, State},
    http::StatusCode,
    response::Json,
    routing::{delete, get, post},
    Router,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::RwLock;
use tracing::{debug, info};
use uuid::Uuid;

/// Mock server state shared across requests
#[derive(Clone)]
pub struct MockControlState {
    pub store: Arc<RwLock<MockStore>>,
}

impl MockControlState {
    pub fn new() -> Self {
        Self {
            store: Arc::new(RwLock::new(MockStore::new())),
        }
    }
}

/// Root mock store with per-tenant isolation
#[derive(Default)]
pub struct MockStore {
    /// Per-tenant mock configurations
    tenants: HashMap<TenantKey, TenantMockState>,
}

impl MockStore {
    pub fn new() -> Self {
        Self {
            tenants: HashMap::new(),
        }
    }

    pub fn get_or_create_tenant(&mut self, key: TenantKey) -> &mut TenantMockState {
        self.tenants
            .entry(key)
            .or_insert_with(TenantMockState::new)
    }

    pub fn get_tenant(&self, key: &TenantKey) -> Option<&TenantMockState> {
        self.tenants.get(key)
    }

    pub fn get_tenant_mut(&mut self, key: &TenantKey) -> Option<&mut TenantMockState> {
        self.tenants.get_mut(key)
    }

    pub fn remove_tenant(&mut self, key: &TenantKey) -> Option<TenantMockState> {
        self.tenants.remove(key)
    }

    pub fn list_tenants(&self) -> Vec<TenantKey> {
        self.tenants.keys().cloned().collect()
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

/// Per-tenant mock state
pub struct TenantMockState {
    pub sessions: Vec<Session>,
    pub drafts: Vec<DraftTask>,
    pub captured_requests: Vec<CapturedRequest>,
    pub expectations: Vec<Expectation>,
}

impl TenantMockState {
    pub fn new() -> Self {
        Self {
            sessions: Vec::new(),
            drafts: Vec::new(),
            captured_requests: Vec::new(),
            expectations: Vec::new(),
        }
    }

    pub fn add_sessions(&mut self, sessions: Vec<Session>) {
        self.sessions.extend(sessions);
    }

    pub fn add_drafts(&mut self, drafts: Vec<DraftTask>) {
        self.drafts.extend(drafts);
    }

    pub fn get_sessions(&self, status_filter: Option<&str>) -> Vec<Session> {
        if let Some(status) = status_filter {
            self.sessions
                .iter()
                .filter(|s| s.status.to_string().to_lowercase() == status.to_lowercase())
                .cloned()
                .collect()
        } else {
            self.sessions.clone()
        }
    }

    pub fn get_drafts(&self) -> Vec<DraftTask> {
        self.drafts.clone()
    }

    pub fn capture_request(&mut self, request: CapturedRequest) {
        self.captured_requests.push(request);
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

async fn expect_request(
    State(state): State<MockControlState>,
    Json(body): Json<ExpectRequestBody>,
) -> Result<Json<ExpectResponse>, (StatusCode, String)> {
    let key = TenantKey::new(body.tenant_id, body.project_id);
    let expectation_id = Uuid::new_v4().to_string();

    let mut store = state.store.write().await;
    let tenant = store.get_or_create_tenant(key.clone());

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

async fn set_state(
    State(state): State<MockControlState>,
    Json(body): Json<StateRequestBody>,
) -> Result<Json<StateResponse>, (StatusCode, String)> {
    let key = TenantKey::new(body.tenant_id, body.project_id);
    let sessions_count = body.sessions.len();
    let drafts_count = body.drafts.len();

    let mut store = state.store.write().await;
    let tenant = store.get_or_create_tenant(key.clone());

    tenant.add_sessions(body.sessions);
    tenant.add_drafts(body.drafts);

    info!(tenant_id = %key.tenant_id, sessions = sessions_count, drafts = drafts_count, "Initialized mock state");

    Ok(Json(StateResponse {
        sessions_created: sessions_count,
        drafts_created: drafts_count,
    }))
}

async fn reset_tenant(
    State(state): State<MockControlState>,
    Query(query): Query<ResetQuery>,
) -> Result<Json<ResetResponse>, (StatusCode, String)> {
    let key = TenantKey::new(query.tenant_id, query.project_id);
    let mut store = state.store.write().await;

    if let Some(tenant_state) = store.remove_tenant(&key) {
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

async fn get_requests(
    State(state): State<MockControlState>,
    Query(query): Query<RequestsQuery>,
) -> Result<Json<RequestsResponse>, (StatusCode, String)> {
    let key = TenantKey::new(query.tenant_id, query.project_id);
    let store = state.store.read().await;

    if let Some(tenant) = store.get_tenant(&key) {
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
