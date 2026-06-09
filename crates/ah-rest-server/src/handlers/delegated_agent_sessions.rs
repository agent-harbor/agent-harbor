// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Delegated Agent Layer REST surface for sessions + audit log
//! (Phase F.4).
//!
//! Exposes the read side of the session lifecycle (F.4) and the
//! audit-log read path (F.4 + F.12).  All endpoints are tenant-scoped
//! via the rest-server's standard tenant middleware (the same path
//! the F.2 CRUD endpoints use).
//!
//! # Endpoints
//!
//! - `GET    /api/v1/delegated-agents/{agent_id}/sessions`
//!   `?state=active` — list non-terminal sessions for the agent.
//! - `GET    /api/v1/delegated-agents/{agent_id}/sessions/{session_id}`
//!   — full session payload.
//! - `POST   /api/v1/delegated-agents/{agent_id}/sessions/{session_id}/terminate`
//!   `{ "reason": "..." }` — operator-driven teardown.  Calls
//!   [`SessionManager::terminate`] with `TerminationReason::OperatorRequested`.
//! - `GET    /api/v1/delegated-agents/{agent_id}/sessions/{session_id}/audit-log`
//!   `?since=&until=&kind=&limit=&page=` — per-session audit log.
//! - `GET    /api/v1/delegated-agents/{agent_id}/audit-log`
//!   `?since=&until=&kind=&limit=&page=` — per-agent audit log (all
//!   sessions).
//!
//! # Tenant scoping
//!
//! Every handler verifies the requested agent belongs to the
//! requesting tenant via `DelegatedAgentsStore::get_agent`.  An
//! unknown / cross-tenant agent surfaces `404 Not Found`, never
//! `403`, so the existence of cross-tenant rows is not disclosed.
//!
//! # Session manager availability
//!
//! The terminate endpoint requires
//! [`AppState::delegated_agent_session_runtime`] to be populated.
//! Production deployments populate this once the real
//! [`SandboxProvisioner`] is wired (a follow-up milestone after F.4).
//! Until then the terminate endpoint surfaces
//! `503 Service Unavailable`.  The read endpoints work without the
//! runtime because they only consult the persistence store.

use ah_delegated_agent_session::{SessionError, TerminationReason};
use ah_domain_types::delegated_agent::SessionState;
use ah_local_db::{
    AUDIT_LOG_DEFAULT_LIMIT, AUDIT_LOG_MAX_LIMIT, AuditLogFilter, DelegatedAgentsStore,
    TenantContext,
};
use axum::{
    Json,
    extract::{Extension, Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::state::AppState;

// ---------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------

fn store(state: &AppState) -> DelegatedAgentsStore<'_> {
    DelegatedAgentsStore::new(state.db.pool())
}

fn db_error(err: ah_local_db::Error) -> axum::response::Response {
    tracing::warn!(error = %err, "delegated-agent-sessions store error");
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({
            "error": "store_error",
            "detail": err.to_string(),
        })),
    )
        .into_response()
}

fn session_error(err: SessionError) -> axum::response::Response {
    tracing::warn!(error = %err, "delegated-agent-sessions runtime error");
    let status = match &err {
        SessionError::SessionNotFound { .. } => StatusCode::NOT_FOUND,
        SessionError::AgentNotFound => StatusCode::NOT_FOUND,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    };
    (
        status,
        Json(json!({
            "error": "session_error",
            "detail": err.to_string(),
        })),
    )
        .into_response()
}

fn not_found_for(kind: &str, id: &str) -> axum::response::Response {
    (
        StatusCode::NOT_FOUND,
        Json(json!({
            "error": format!("{kind}_not_found"),
            "id": id,
        })),
    )
        .into_response()
}

/// Verify the given `agent_id` belongs to the requesting tenant.
/// Returns `Ok(())` if so, or an early-return `404`-shaped response
/// otherwise.
async fn require_agent_in_tenant(
    state: &AppState,
    tenant_ctx: &TenantContext,
    agent_id: &str,
) -> Result<(), axum::response::Response> {
    match store(state).get_agent(agent_id, tenant_ctx.tenant_id().as_str()).await {
        Ok(Some(_)) => Ok(()),
        Ok(None) => Err(not_found_for("delegated_agent", agent_id)),
        Err(e) => Err(db_error(e)),
    }
}

// ---------------------------------------------------------------------
// GET /delegated-agents/{agent_id}/sessions
// ---------------------------------------------------------------------

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ListSessionsQuery {
    /// `?state=active` is the only documented value for now.  When
    /// absent, returns all non-terminal sessions.  Other values are
    /// accepted but result in an empty list (forward-compat for
    /// future state filters without breaking older callers).
    #[serde(default)]
    pub state: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
struct SessionListBody {
    items: Vec<ah_domain_types::delegated_agent::DelegatedAgentSession>,
}

/// `GET /api/v1/delegated-agents/{agent_id}/sessions`
pub async fn list_sessions(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(agent_id): Path<String>,
    Query(query): Query<ListSessionsQuery>,
) -> impl IntoResponse {
    if let Err(resp) = require_agent_in_tenant(&state, &tenant_ctx, &agent_id).await {
        return resp;
    }
    // F.4 only ships the "active" (non-terminal) filter.  Any other
    // value falls through to an empty list so older clients pinned
    // to "active" cannot regress when newer ones grow filters.
    let want_active = matches!(query.state.as_deref(), None | Some("active"));
    if !want_active {
        return (
            StatusCode::OK,
            Json(serde_json::to_value(SessionListBody { items: vec![] }).unwrap()),
        )
            .into_response();
    }
    match store(&state).list_active_sessions(&agent_id).await {
        Ok(items) => (
            StatusCode::OK,
            Json(serde_json::to_value(SessionListBody { items }).unwrap()),
        )
            .into_response(),
        Err(e) => db_error(e),
    }
}

// ---------------------------------------------------------------------
// GET /delegated-agents/{agent_id}/sessions/{session_id}
// ---------------------------------------------------------------------

/// `GET /api/v1/delegated-agents/{agent_id}/sessions/{session_id}`
pub async fn get_session(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path((agent_id, session_id)): Path<(String, String)>,
) -> impl IntoResponse {
    if let Err(resp) = require_agent_in_tenant(&state, &tenant_ctx, &agent_id).await {
        return resp;
    }
    match store(&state).get_session(&session_id).await {
        Ok(Some(s)) if s.delegated_agent_id == agent_id => {
            (StatusCode::OK, Json(serde_json::to_value(s).unwrap())).into_response()
        }
        // A session for a different agent (or no session at all) both
        // surface as 404: we already proved the agent belongs to the
        // tenant, so leaking "this session belongs to a different
        // agent" would still be safe — but uniform 404 is simpler and
        // matches the F.2 handler shape.
        Ok(_) => not_found_for("delegated_agent_session", &session_id),
        Err(e) => db_error(e),
    }
}

// ---------------------------------------------------------------------
// POST /delegated-agents/{agent_id}/sessions/{session_id}/terminate
// ---------------------------------------------------------------------

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TerminateSessionBody {
    /// Free-form reason from the operator (audit-log only).  Optional
    /// — callers may POST an empty body.
    #[serde(default)]
    pub reason: Option<String>,
}

/// `POST /api/v1/delegated-agents/{agent_id}/sessions/{session_id}/terminate`
pub async fn terminate_session(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path((agent_id, session_id)): Path<(String, String)>,
    body: Option<Json<TerminateSessionBody>>,
) -> impl IntoResponse {
    if let Err(resp) = require_agent_in_tenant(&state, &tenant_ctx, &agent_id).await {
        return resp;
    }
    // Verify the session exists + belongs to this agent before we
    // hand it to the runtime.  Without this check the runtime would
    // surface a generic SessionNotFound for cross-agent ids; we want
    // a clean 404 with the agent-relative id in scope.
    match store(&state).get_session(&session_id).await {
        Ok(Some(s)) if s.delegated_agent_id == agent_id => {}
        Ok(_) => return not_found_for("delegated_agent_session", &session_id),
        Err(e) => return db_error(e),
    }

    let runtime = match &state.delegated_agent_session_runtime {
        Some(rt) => rt.clone(),
        None => {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({
                    "error": "session_runtime_unavailable",
                    "detail": "delegated-agent session runtime is not configured on this host",
                })),
            )
                .into_response();
        }
    };

    let reason = body.and_then(|Json(b)| b.reason);
    if let Err(err) = runtime
        .terminate(
            &session_id,
            TerminationReason::OperatorRequested {
                reason: reason.clone(),
            },
            None,
        )
        .await
    {
        return session_error(err);
    }

    // Re-fetch to return the now-terminal session row.
    match store(&state).get_session(&session_id).await {
        Ok(Some(s)) => (StatusCode::OK, Json(serde_json::to_value(s).unwrap())).into_response(),
        Ok(None) => not_found_for("delegated_agent_session", &session_id),
        Err(e) => db_error(e),
    }
}

// ---------------------------------------------------------------------
// GET /delegated-agents/{agent_id}/sessions/{session_id}/audit-log
// GET /delegated-agents/{agent_id}/audit-log
// ---------------------------------------------------------------------

#[derive(Debug, Clone, Default, Deserialize)]
pub struct AuditLogQuery {
    /// Lower bound on `ts` (inclusive).  RFC3339.
    #[serde(default)]
    pub since: Option<DateTime<Utc>>,
    /// Upper bound on `ts` (exclusive).  RFC3339.
    #[serde(default)]
    pub until: Option<DateTime<Utc>>,
    /// Filter by `kind` value.
    #[serde(default)]
    pub kind: Option<String>,
    /// Page size.  Defaults to `AUDIT_LOG_DEFAULT_LIMIT`; clamped to
    /// `[1, AUDIT_LOG_MAX_LIMIT]` by the store.
    #[serde(default)]
    pub limit: Option<u32>,
    /// Opaque page cursor from a previous response.
    #[serde(default)]
    pub page: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
struct AuditLogResponseBody {
    items: Vec<ah_domain_types::delegated_agent::AuditLogEntry>,
    next_page_cursor: Option<String>,
}

async fn list_audit_log_impl(
    state: &AppState,
    tenant_ctx: &TenantContext,
    agent_id: &str,
    session_id: Option<&str>,
    query: &AuditLogQuery,
) -> axum::response::Response {
    if let Err(resp) = require_agent_in_tenant(state, tenant_ctx, agent_id).await {
        return resp;
    }
    if let Some(sid) = session_id {
        // Verify the session exists + belongs to this agent.  Same
        // shape as the GET session detail endpoint.
        match store(state).get_session(sid).await {
            Ok(Some(s)) if s.delegated_agent_id == agent_id => {}
            Ok(_) => return not_found_for("delegated_agent_session", sid),
            Err(e) => return db_error(e),
        }
    }
    let limit = query.limit.unwrap_or(AUDIT_LOG_DEFAULT_LIMIT).min(AUDIT_LOG_MAX_LIMIT);
    let filter = AuditLogFilter {
        delegated_agent_id: agent_id.to_string(),
        session_id: session_id.map(|s| s.to_string()),
        since: query.since,
        until: query.until,
        kind: query.kind.clone(),
        limit,
        page_cursor: query.page.clone(),
    };
    match store(state).list_audit_log(&filter).await {
        Ok(page) => (
            StatusCode::OK,
            Json(
                serde_json::to_value(AuditLogResponseBody {
                    items: page.entries,
                    next_page_cursor: page.next_page_cursor,
                })
                .unwrap(),
            ),
        )
            .into_response(),
        Err(e) => db_error(e),
    }
}

/// `GET /api/v1/delegated-agents/{agent_id}/sessions/{session_id}/audit-log`
pub async fn list_session_audit_log(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path((agent_id, session_id)): Path<(String, String)>,
    Query(query): Query<AuditLogQuery>,
) -> impl IntoResponse {
    list_audit_log_impl(&state, &tenant_ctx, &agent_id, Some(&session_id), &query).await
}

/// `GET /api/v1/delegated-agents/{agent_id}/audit-log`
pub async fn list_agent_audit_log(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(agent_id): Path<String>,
    Query(query): Query<AuditLogQuery>,
) -> impl IntoResponse {
    list_audit_log_impl(&state, &tenant_ctx, &agent_id, None, &query).await
}

// Re-export `SessionState` for the OpenAPI doc generator (the
// `items` JSON serializes through `DelegatedAgentSession`, which
// in turn carries a `SessionState`).
#[allow(dead_code)]
fn _docs_marker() -> SessionState {
    SessionState::Active
}
