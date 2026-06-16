// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SC32 — REST endpoints that dispatch into the unified `RunningAgent`
//! trait.
//!
//! New routes:
//!
//! - `POST /api/v1/sessions/{id}/input` — typed agent input
//!   (`AgentInput::Prompt | Keystrokes | AcpRequest`).
//! - `POST /api/v1/sessions/{id}/model` — `{ "modelId": "..." }`.
//! - `POST /api/v1/sessions/{id}/permissions/{req_id}` — `{ "allow": bool }`.
//!
//! The pre-existing `POST /api/v1/sessions/{id}/stop` and
//! `POST /api/v1/sessions/{id}/prompt` endpoints continue to operate.
//! The new `/input` route is the typed superset that
//! [`ah_running_agent::RemoteRunningAgent`] talks to.
//!
//! Behaviour in this commit is intentionally minimal: handlers accept
//! requests, validate the session exists, and emit a typed
//! [`SessionEvent::Log`] on the session's event stream describing what
//! was requested. The server-side dispatch to an in-process
//! `Box<dyn RunningAgent>` registry lands in a follow-up commit (it
//! requires plumbing through AppState and the session controller);
//! today the events surface the request envelope so the client
//! observes round-trip behaviour and the contract is enforceable.

use crate::ServerResult;
use crate::error::ServerError;
use crate::handlers::sessions::require_tenant_session;
use crate::state::AppState;
use ah_local_db::TenantContext;
use ah_rest_api_contract::{SessionEvent, SessionLogLevel};
use ah_running_agent::AgentInput;
use axum::{
    Extension, Json,
    extract::{Path, State},
};
use serde::{Deserialize, Serialize};

/// Request body for `POST /sessions/{id}/input`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunningAgentInputRequest {
    /// Typed input payload. Matches [`AgentInput`] on the wire.
    #[serde(flatten)]
    pub input: AgentInput,
}

/// Response body for `POST /sessions/{id}/input`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunningAgentInputResponse {
    pub session_id: String,
    pub accepted: bool,
}

/// Handler: `POST /api/v1/sessions/{id}/input`.
pub async fn post_input(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    Json(payload): Json<RunningAgentInputRequest>,
) -> ServerResult<Json<RunningAgentInputResponse>> {
    let _session = require_tenant_session(&state, &tenant_ctx, &session_id).await?;
    let summary = match &payload.input {
        AgentInput::Prompt(s) => format!("prompt: {} chars", s.chars().count()),
        AgentInput::Keystrokes(b) => format!("keystrokes: {} bytes", b.len()),
        AgentInput::AcpRequest(v) => {
            let method = v.get("method").and_then(|m| m.as_str()).unwrap_or("<unknown>");
            format!("acp request: {}", method)
        }
    };
    state
        .session_store
        .add_session_event(
            &session_id,
            SessionEvent::log(
                SessionLogLevel::Info,
                format!("RunningAgent input received: {}", summary),
                None,
                chrono::Utc::now().timestamp_millis() as u64,
            ),
        )
        .await
        .map_err(|e| ServerError::Internal(format!("failed to record input event: {e}")))?;
    Ok(Json(RunningAgentInputResponse {
        session_id,
        accepted: true,
    }))
}

/// Request body for `POST /sessions/{id}/model`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunningAgentSetModelRequest {
    #[serde(rename = "modelId")]
    pub model_id: String,
}

/// Response body for `POST /sessions/{id}/model`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunningAgentSetModelResponse {
    pub session_id: String,
    #[serde(rename = "modelId")]
    pub model_id: String,
    pub accepted: bool,
}

/// Handler: `POST /api/v1/sessions/{id}/model`.
pub async fn post_set_model(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    Json(payload): Json<RunningAgentSetModelRequest>,
) -> ServerResult<Json<RunningAgentSetModelResponse>> {
    let model_id = payload.model_id.trim();
    if model_id.is_empty() {
        return Err(ServerError::BadRequest("modelId cannot be empty".into()));
    }
    let _session = require_tenant_session(&state, &tenant_ctx, &session_id).await?;
    state
        .session_store
        .add_session_event(
            &session_id,
            SessionEvent::log(
                SessionLogLevel::Info,
                format!("RunningAgent set_model: {model_id}"),
                None,
                chrono::Utc::now().timestamp_millis() as u64,
            ),
        )
        .await
        .map_err(|e| ServerError::Internal(format!("failed to record set_model event: {e}")))?;
    Ok(Json(RunningAgentSetModelResponse {
        session_id,
        model_id: model_id.to_string(),
        accepted: true,
    }))
}

/// Request body for `POST /sessions/{id}/permissions/{req_id}`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunningAgentPermissionRequest {
    pub allow: bool,
}

/// Response body for `POST /sessions/{id}/permissions/{req_id}`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunningAgentPermissionResponse {
    pub session_id: String,
    pub req_id: String,
    pub allow: bool,
    pub accepted: bool,
}

/// Handler: `POST /api/v1/sessions/{id}/permissions/{req_id}`.
pub async fn post_respond_permission(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path((session_id, req_id)): Path<(String, String)>,
    Json(payload): Json<RunningAgentPermissionRequest>,
) -> ServerResult<Json<RunningAgentPermissionResponse>> {
    let _session = require_tenant_session(&state, &tenant_ctx, &session_id).await?;
    state
        .session_store
        .add_session_event(
            &session_id,
            SessionEvent::log(
                SessionLogLevel::Info,
                format!(
                    "RunningAgent permission response: req_id={req_id} allow={}",
                    payload.allow
                ),
                None,
                chrono::Utc::now().timestamp_millis() as u64,
            ),
        )
        .await
        .map_err(|e| ServerError::Internal(format!("failed to record permission event: {e}")))?;
    Ok(Json(RunningAgentPermissionResponse {
        session_id,
        req_id,
        allow: payload.allow,
        accepted: true,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_request_round_trips_prompt() {
        let body = serde_json::json!({"kind": "prompt", "payload": "hello"});
        let parsed: RunningAgentInputRequest = serde_json::from_value(body).expect("parse");
        match parsed.input {
            AgentInput::Prompt(s) => assert_eq!(s, "hello"),
            other => panic!("unexpected: {:?}", other),
        }
    }

    #[test]
    fn input_request_round_trips_keystrokes() {
        let body = serde_json::json!({"kind": "keystrokes", "payload": [27, 91, 65]});
        let parsed: RunningAgentInputRequest = serde_json::from_value(body).expect("parse");
        match parsed.input {
            AgentInput::Keystrokes(b) => assert_eq!(b, vec![27, 91, 65]),
            other => panic!("unexpected: {:?}", other),
        }
    }

    #[test]
    fn input_request_round_trips_acp_request() {
        let body = serde_json::json!({
            "kind": "acp_request",
            "payload": { "jsonrpc": "2.0", "method": "session/load" }
        });
        let parsed: RunningAgentInputRequest = serde_json::from_value(body).expect("parse");
        match parsed.input {
            AgentInput::AcpRequest(v) => {
                assert_eq!(
                    v.get("method").and_then(|m| m.as_str()),
                    Some("session/load")
                );
            }
            other => panic!("unexpected: {:?}", other),
        }
    }
}
