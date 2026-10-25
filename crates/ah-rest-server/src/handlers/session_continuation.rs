// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `POST /api/v1/sessions/{id}/continuations`: register the continuation of a
//! recorded session that an executor ran by resuming its archived recording
//! (`specs/Fleet-Session-Archive.md` §5, "Archived session on any executor";
//! milestone FSA7).
//!
//! `ah session resume <id> --agent <agent>` downloads the session's
//! `events.ahr` (`GET …/recording?format=ahr`), writes a native session from
//! it, runs the agent's resume under `ah agent record`, and then registers
//! the run here. The continuation is an ordinary recorded session:
//!
//! * a new `sessions` row whose `continues_from` is `{id}` (the same column a
//!   compaction continuation and an imported `continued-in` link use), with
//!   the terminal status of the run's outcome and no placement, so no
//!   executor claims it and nothing launches it — the run already happened;
//! * a `task_launch_params` row with an empty prompt, as an imported session
//!   has: the conversation is the recording;
//! * its recording uploads through the standard `recording/append` and
//!   `recording/finalize` routes ([`crate::handlers::recording`]).
//!
//! Both rows are written in one signed tenant transaction, in the tenant of
//! the request, and only when `{id}` is a session of that tenant (`404`
//! naming it otherwise), so a continuation never links across tenants.

use crate::error::ServerError;
use crate::state::AppState;
use ah_local_db::{
    SessionRecord, SessionStore, TaskLaunchParamsRecord, TaskLaunchParamsStore, TenantContext,
};
use ah_rest_api_contract::{SessionContinuationRequest, SessionContinuationResponse};
use axum::{
    Extension, Json,
    extract::{Path, State},
};
use tracing::info;

/// Bounds of the text fields a registration carries.
const MAX_ID_LEN: usize = 512;
const MAX_TEXT_LEN: usize = 4096;
const MAX_AGENT_LEN: usize = 64;

/// `POST /api/v1/sessions/{id}/continuations`.
pub async fn register_continuation(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(source_session_id): Path<String>,
    Json(request): Json<SessionContinuationRequest>,
) -> Result<Json<SessionContinuationResponse>, ServerError> {
    validate_request(&request)?;
    super::sessions::require_tenant_session_row(&state, &tenant_ctx, &source_session_id).await?;

    let org_id = tenant_ctx.org_id().as_str().to_string();
    let session_id = uuid::Uuid::new_v4().to_string();
    let record = session_record(&session_id, &source_session_id, &request);
    let launch_params = TaskLaunchParamsRecord {
        id: 0,
        session_id: session_id.clone(),
        // The continuation was not launched from a prompt of Agent Harbor's;
        // its conversation is its recording.
        prompt: String::new(),
        repo_url: None,
        branch: None,
        commit: None,
        delivery: None,
        instances: None,
        labels: None,
        browser_automation: 0,
        browser_profile: None,
        chatgpt_username: None,
        codex_workspace: None,
    };
    let mut tx = state.db.begin_tenant_tx(&org_id).await?;
    SessionStore::new(state.db.pool(), &tenant_ctx)
        .insert_on(tx.as_mut(), &record)
        .await?;
    TaskLaunchParamsStore::new(state.db.pool(), &tenant_ctx)
        .insert_on(tx.as_mut(), &launch_params)
        .await?;
    tx.commit().await.map_err(|error| ServerError::Database(error.into()))?;

    info!(
        target: "ah_audit",
        event = "session_continuation_registered",
        org_id = %org_id,
        session_id = %session_id,
        continues_from = %source_session_id,
        agent = %request.agent,
        "registered the continuation of an archived session"
    );
    Ok(Json(SessionContinuationResponse {
        session_id,
        continues_from: source_session_id,
    }))
}

fn validate_request(request: &SessionContinuationRequest) -> Result<(), ServerError> {
    let bad = |message: String| Err(ServerError::BadRequest(message));
    let agent_ok = !request.agent.is_empty()
        && request.agent.len() <= MAX_AGENT_LEN
        && request
            .agent
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if !agent_ok {
        return bad(format!(
            "agent must be 1 to {MAX_AGENT_LEN} ASCII letters, digits, '-', '_' or '.'"
        ));
    }
    if request.native_session_id.as_deref().is_some_and(|id| {
        id.trim().is_empty() || id.len() > MAX_ID_LEN || id.chars().any(char::is_control)
    }) {
        return bad(format!(
            "native_session_id must be 1 to {MAX_ID_LEN} bytes without control characters"
        ));
    }
    for (field, value) in [
        ("agent_version", request.agent_version.as_deref()),
        ("cwd", request.cwd.as_deref()),
        ("origin_host", request.origin_host.as_deref()),
    ] {
        if value.is_some_and(|value| value.len() > MAX_TEXT_LEN) {
            return bad(format!("{field} is longer than {MAX_TEXT_LEN} bytes"));
        }
    }
    if let (Some(started), Some(ended)) = (request.started_at, request.ended_at) {
        if ended < started {
            return bad("ended_at is before started_at".to_string());
        }
    }
    Ok(())
}

/// The `sessions` row of a continuation.
fn session_record(
    session_id: &str,
    continues_from: &str,
    request: &SessionContinuationRequest,
) -> SessionRecord {
    let started_at = request.started_at.unwrap_or_else(chrono::Utc::now);
    SessionRecord {
        id: session_id.to_string(),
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
        status: request.outcome.status().to_string(),
        log_path: None,
        workspace_path: request.cwd.clone(),
        started_at: started_at.to_rfc3339(),
        ended_at: Some(request.ended_at.unwrap_or(started_at).to_rfc3339()),
        agent_config: agent_config(request),
        runtime_config: None,
        parent_session_ids: None,
        continues_from: Some(continues_from.to_string()),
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
        governing_data_sources: Vec::new(),
    }
}

/// The session's `agent_config`, so the API's `Session.agent` names the agent
/// that ran the continuation; `None` for an agent the server does not know by
/// that name.
fn agent_config(request: &SessionContinuationRequest) -> Option<String> {
    let software = ah_domain_types::AgentSoftware::from_str_flexible(&request.agent)?;
    let choice = ah_domain_types::AgentChoice {
        agent: ah_domain_types::AgentSoftwareBuild {
            software,
            version: request.agent_version.clone().unwrap_or_else(|| "unknown".to_string()),
        },
        model: String::new(),
        count: 1,
        settings: Default::default(),
        display_name: None,
        acp_stdio_launch_command: None,
        tier: None,
    };
    serde_json::to_string(&choice).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_rest_api_contract::SessionContinuationOutcome;

    fn request() -> SessionContinuationRequest {
        SessionContinuationRequest {
            agent: "claude-code".to_string(),
            agent_version: Some("2.1.300".to_string()),
            cwd: Some("/w".to_string()),
            native_session_id: Some("n".to_string()),
            origin_host: Some("host".to_string()),
            started_at: None,
            ended_at: None,
            outcome: SessionContinuationOutcome::Failed,
        }
    }

    /// The row links `continues_from`, takes the outcome's terminal status
    /// (never `queued`, which an executor would claim) and names the agent.
    #[test]
    #[serial_test::parallel(env)]
    fn the_row_is_terminal_and_links_its_source() {
        let record = session_record("new", "source", &request());
        assert_eq!(record.continues_from.as_deref(), Some("source"));
        assert_eq!(record.status, "failed");
        assert_eq!(record.workspace_path.as_deref(), Some("/w"));
        assert!(record.ended_at.is_some());
        assert!(record.agent_config.as_deref().is_some_and(|c| c.contains("2.1.300")));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn malformed_registrations_are_refused() {
        assert!(validate_request(&request()).is_ok());
        for broken in [
            SessionContinuationRequest {
                agent: String::new(),
                ..request()
            },
            SessionContinuationRequest {
                agent: "claude code".to_string(),
                ..request()
            },
            SessionContinuationRequest {
                native_session_id: Some(" ".to_string()),
                ..request()
            },
            SessionContinuationRequest {
                cwd: Some("x".repeat(MAX_TEXT_LEN + 1)),
                ..request()
            },
            SessionContinuationRequest {
                started_at: Some(chrono::Utc::now()),
                ended_at: Some(chrono::Utc::now() - chrono::Duration::hours(1)),
                ..request()
            },
        ] {
            assert!(
                matches!(validate_request(&broken), Err(ServerError::BadRequest(_))),
                "{broken:?}"
            );
        }
    }
}
