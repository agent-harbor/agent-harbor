// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The continuations of a recorded session resumed from its archived
//! recording (`specs/Fleet-Session-Archive.md` §5, "Archived session on any
//! executor"; milestone FSA7):
//!
//! * `POST /api/v1/sessions/{id}/continuations` registers a continuation an
//!   executor already ran. `ah session resume <id> --agent <agent>` on that
//!   executor downloads the session's `events.ahr`
//!   (`GET …/recording?format=ahr`), writes a native session from it, runs
//!   the agent's resume under `ah agent record`, and then registers the run
//!   here;
//! * `POST /api/v1/sessions/{id}/continuations/launch`
//!   ([`launch_continuation`]) asks one of the caller's enrolled executors to
//!   do all of that over the enrollment control channel;
//! * `POST /api/v1/native-sessions/resume` ([`resume_native_session`],
//!   FSA7b) asks the enrolled executor whose store holds an agent-native
//!   session Agent Harbor never recorded to resume it in place, over the same
//!   channel; that continuation continues no session of the server.
//!
//! Either way the continuation is an ordinary recorded session:
//!
//! * a new `sessions` row whose `continues_from` is `{id}` (the same column a
//!   compaction continuation and an imported `continued-in` link use), in
//!   `{id}`'s team (none for an organization-level source), so whoever
//!   reaches the source through its team reaches the continuation too. A
//!   registered one has the terminal status of the run's outcome and no
//!   placement, so no executor claims it and nothing launches it — the run
//!   already happened; a launched one is placed on its executor;
//! * a `task_launch_params` row: an empty prompt for a registered one, as an
//!   imported session has (the conversation is the recording); the turn it
//!   takes for a launched one;
//! * its recording uploads through the standard `recording/append` and
//!   `recording/finalize` routes ([`crate::handlers::recording`]).
//!
//! The rows are written in one signed tenant transaction, in the tenant of
//! the request, and only when `{id}` is a session the caller may address
//! (`404` naming it otherwise), so a continuation never links across tenants
//! or teams.

use crate::error::ServerError;
use crate::middleware::tenant::AuthenticatedTenantPrincipal;
use crate::state::AppState;
use ah_executor_control_proto::{PullRpcRequest, ResumeAgentRequest, ResumeSource};
use ah_local_db::{
    SessionRecord, SessionStore, TaskLaunchParamsRecord, TaskLaunchParamsStore, TeamContext,
    TeamId, TenantContext,
};
use ah_rest_api_contract::{
    CONTINUATION_NATIVE_SOURCE_LABEL, NATIVE_SESSION_RESUME_UNAVAILABLE,
    NativeSessionResumeRequest, NativeSessionResumeResponse, SessionContinuationLaunchRequest,
    SessionContinuationLaunchResponse, SessionContinuationRequest, SessionContinuationResponse,
};
use axum::{
    Extension, Json,
    extract::{Path, State},
    http::StatusCode,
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
    let allow_unscoped = state.config.deployment_mode == crate::config::DeploymentMode::SingleUser;
    let team = source_team(&state, &org_id, &source_session_id, allow_unscoped).await?;
    let session_id = uuid::Uuid::new_v4().to_string();
    let record = session_record(&session_id, &source_session_id, &request);
    let launch_params = empty_launch_params(&session_id);
    let mut tx = state.db.begin_tenant_tx(&org_id).await?;
    SessionStore::new(state.db.pool(), &tenant_ctx)
        .with_team(team.clone())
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
        team_id = team.as_ref().map(TeamId::as_str).unwrap_or("<org-level>"),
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
        origin_front_end: Default::default(),
        workspace_facts: None,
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

/// The agents an enrolled executor resumes an archived session in.
const LAUNCH_AGENTS: [&str; 2] = ["claude-code", "codex"];

/// Bound of the turn a launched continuation takes.
const MAX_PROMPT_LEN: usize = 64 * 1024;

/// `POST /api/v1/sessions/{id}/continuations/launch`: resume `{id}`'s archived
/// recording on one of the caller's enrolled executors
/// (Fleet-Session-Archive.md §5, "Executor targeting").
///
/// The continuation is placed on the executor through the path every placed
/// session takes ([`crate::hosted_placement::place_session`]): its row (with
/// `continues_from = {id}` and `{id}`'s team), its launch parameters and its
/// assignment in one signed tenant transaction. Its job then sends the
/// executor a `ResumeAgent` over the enrollment control channel, whose
/// durable command identity is the placement's own, so neither a replica
/// restart nor a redelivery runs the agent twice. The executor downloads
/// `{id}`'s recording with its credential for the continuation, which the hub
/// admits for that one source only
/// ([`crate::recording_upload_auth::authorize_continuation_source_download`]),
/// and uploads the continuation's recording. The run's outcome is recorded on
/// the continuation (`agentHarbor.continuation.*` labels).
///
/// Refusals, in order: `400` for a malformed body; `404` naming `{id}` when it
/// is not a session the caller may address (another tenant's, another team's);
/// `503` when this server places no sessions on enrolled executors; `409`
/// naming the executor when it is not one of the caller's connected executors
/// or does not advertise `sessions.resume` for this source (an executor built
/// before `ResumeAgent`; the connected ones are listed with what each
/// advertises), or when `continuation_id` already names
/// another session. A repeated request with the same `continuation_id` and
/// source answers that continuation (`202`) instead of placing another.
pub async fn launch_continuation(
    Extension(tenant_ctx): Extension<TenantContext>,
    principal: Option<Extension<AuthenticatedTenantPrincipal>>,
    State(state): State<AppState>,
    Path(source_session_id): Path<String>,
    Json(request): Json<SessionContinuationLaunchRequest>,
) -> Result<(StatusCode, Json<SessionContinuationLaunchResponse>), ServerError> {
    validate_launch_request(&request)?;
    super::sessions::require_tenant_session_row(&state, &tenant_ctx, &source_session_id).await?;
    // A session that leaves repositories of its starting point out is not
    // started in this release, and neither is a continuation of one.
    Box::pin(crate::admission::refuse_source_leaving_repositories_out(
        state.db.as_ref(),
        &tenant_ctx,
        &source_session_id,
    ))
    .await?;
    require_executor_placement(
        &state,
        "resuming an archived session",
        "run `ah session resume <id> --agent <agent>` on that executor instead",
    )?;
    let org_id = tenant_ctx.org_id().as_str().to_string();
    let allow_unscoped = state.config.deployment_mode == crate::config::DeploymentMode::SingleUser;
    // A session that ran under a tool allow-list is not resumed on an
    // executor: the executor's resume launches the agent with no list, so the
    // continuation would hold every tool the source was denied
    // (`specs/REST-Service/API.md` § "Per-task tool allow-list").
    let source_session = state
        .session_store
        .get_session_for_tenant(&source_session_id, &org_id, allow_unscoped)
        .await
        .map_err(|error| ServerError::Internal(format!("{error:#}")))?;
    refuse_resuming_an_allow_listed_session(source_session.as_ref().map(|s| &s.session))?;

    let continuation_id = request
        .continuation_id
        .clone()
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    if let Some(existing) = state
        .session_store
        .get_session_for_tenant(&continuation_id, &org_id, allow_unscoped)
        .await
        .map_err(|error| ServerError::Internal(format!("{error:#}")))?
    {
        let executor =
            crate::hosted_placement::placed_executor(&state, &tenant_ctx, &continuation_id).await?;
        return replayed_launch(existing, executor, &source_session_id, &continuation_id);
    }
    // A new continuation is not placed for a source whose sandbox asks for a
    // restriction the executor's resume does not carry; a replay above
    // returns a continuation already placed, which every dispatch judges
    // again.
    crate::hosted_placement::refuse_restrictions_a_placed_launch_drops(
        source_session.as_ref().and_then(|s| s.session.sandbox.as_ref()),
        "run `ah session resume <id> --agent <agent>` on that executor instead",
    )
    .map_err(ServerError::BadRequest)?;
    // Nor for a source whose task has a limit the resume does not carry
    // (`crate::task_limits`).
    let source_record =
        ah_local_db::models::SessionStore::for_database(state.db.as_ref(), &tenant_ctx)
            .get(&source_session_id)
            .await?;
    if let Some(record) = source_record.as_ref() {
        Box::pin(crate::task_limits::refuse_work_without_the_tasks_limits(
            &state.db,
            &state.db,
            &tenant_ctx,
            record.task_id.as_deref(),
            crate::task_limits::Entry::Continuation(record),
        ))
        .await?;
    }

    // The continuation belongs where its source does: a team-owned source's
    // continuation is that team's, so whoever reaches the source through the
    // team reaches the continuation and its recording too.
    let team = source_team(&state, &org_id, &source_session_id, allow_unscoped).await?;
    let owner_user = principal.as_ref().and_then(|Extension(principal)| principal.user_id.clone());
    let source = ResumeSource::Archived {
        session_id: source_session_id.clone(),
    };
    // Only an executor that says it resumes this kind of source is a
    // candidate: one built before `ResumeAgent` could not decode it, so it is
    // refused here, naming it, rather than sent a request it would fail.
    let mut required_features = vec![crate::hosted_placement::session_resume_requirement(
        source.kind(),
    )];
    // A source that ran with an assembled prompt (Enabled-Practices EP2) is
    // resumed with it: the continuation records the source's snapshot when it
    // is placed and its `ResumeAgent` carries it, so only an executor that
    // delivers one is a candidate. An executor built before the field would
    // resume the agent without the system text its source ran with.
    if crate::session_prompt::recorded_prompt_snapshot(
        state.db.as_ref(),
        &org_id,
        &source_session_id,
    )
    .await
    .map_err(|error| ServerError::Internal(format!("{error:#}")))?
    .is_some()
    {
        required_features.push(crate::hosted_placement::prompt_snapshot_requirement());
    }
    let query = crate::hosted_placement::PlacementQuery {
        team: team.as_ref().map(TeamId::as_str),
        required_executor: Some(&request.executor),
        required_features: &required_features,
        owner_user: owner_user.as_deref(),
        ..Default::default()
    };
    let executor_id =
        match crate::hosted_placement::choose_executor(&state, &tenant_ctx, &query).await? {
            Ok(executor_id) => executor_id,
            Err(refusal) => {
                return Err(crate::hosted_placement::single_user_refusal(
                    &state,
                    &tenant_ctx,
                    &query,
                    refusal,
                )
                .await);
            }
        };

    let internal = continuation_session(
        &continuation_id,
        Some(&source_session_id),
        &request.agent,
        &request.prompt,
        request.cwd.as_deref(),
        std::collections::HashMap::new(),
    );
    let mut record = crate::models::DatabaseSessionStore::record_for_insert(&internal, None)
        .map_err(|error| ServerError::Internal(format!("{error:#}")))?;
    record.continues_from = Some(source_session_id.clone());
    record.workspace_path = request.cwd.clone();
    let launch_params = TaskLaunchParamsRecord {
        prompt: request.prompt.clone(),
        ..empty_launch_params(&continuation_id)
    };
    let execute = PullRpcRequest::ResumeAgent(ResumeAgentRequest {
        session_id: continuation_id.clone(),
        agent: request.agent.clone(),
        source,
        prompt: request.prompt.clone(),
        cwd: request.cwd.clone(),
        // Filled in at dispatch from the source's snapshot, which
        // `place_session` records for the continuation.
        prompt_snapshot: None,
        // Minted at dispatch for the continuation of a Manager session and
        // never stored with the placement (FM23 step 5).
        credential_env: Vec::new(),
        credential_reference: None,
    });
    let job = crate::hosted_placement::place_session(
        &state,
        &tenant_ctx,
        crate::hosted_placement::PlacedSession {
            internal,
            record,
            launch_params: Some(launch_params),
            task_id: None,
            team,
            executor_id: executor_id.clone(),
            request: execute,
            extensions_request: None,
            workspace_uid: None,
        },
    )
    .await
    .map_err(|error| match error {
        // Two requests raced with one continuation id: the loser names a
        // session the winner already created.
        ServerError::Database(ah_local_db::Error::Conflict(_)) => {
            ServerError::Conflict(format!("continuation {continuation_id} already exists"))
        }
        other => other,
    })?;
    crate::hosted_placement::spawn_jobs(&state, &tenant_ctx, vec![job]);
    info!(
        target: "ah_audit",
        event = "session_continuation_launched",
        org_id = %org_id,
        session_id = %continuation_id,
        continues_from = %source_session_id,
        executor_id = %executor_id,
        agent = %request.agent,
        "placed the continuation of an archived session on an enrolled executor"
    );
    Ok((
        StatusCode::ACCEPTED,
        Json(SessionContinuationLaunchResponse {
            session_id: continuation_id,
            continues_from: source_session_id,
            executor: executor_id,
            status: "queued".to_string(),
        }),
    ))
}

/// The answer to a launch request whose `continuation_id` names an existing
/// session: that continuation when it continues the same source, a conflict
/// otherwise.
fn replayed_launch(
    existing: crate::models::InternalSession,
    executor: Option<String>,
    source_session_id: &str,
    continuation_id: &str,
) -> Result<(StatusCode, Json<SessionContinuationLaunchResponse>), ServerError> {
    let Some(executor) =
        executor.filter(|_| existing.session.continues_from.as_deref() == Some(source_session_id))
    else {
        return Err(ServerError::Conflict(format!(
            "continuation id {continuation_id} already names another session"
        )));
    };
    let status = serde_json::to_value(&existing.session.status)
        .ok()
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_default();
    Ok((
        StatusCode::ACCEPTED,
        Json(SessionContinuationLaunchResponse {
            session_id: continuation_id.to_string(),
            continues_from: source_session_id.to_string(),
            executor,
            status,
        }),
    ))
}

fn validate_launch_request(request: &SessionContinuationLaunchRequest) -> Result<(), ServerError> {
    validate_launch_fields(
        &request.executor,
        &request.agent,
        "an archived session",
        &request.prompt,
        request.continuation_id.as_deref(),
    )?;
    if let Some(cwd) = request.cwd.as_deref() {
        if cwd.len() > MAX_TEXT_LEN || cwd.chars().any(char::is_control) || cwd.trim().is_empty() {
            return Err(ServerError::BadRequest(format!(
                "cwd must be 1 to {MAX_TEXT_LEN} bytes without control characters"
            )));
        }
    }
    Ok(())
}

/// The fields every placed resume carries: an executor id, one of the
/// [`LAUNCH_AGENTS`] (for resuming `what`), the agent's turn and an optional
/// client-chosen continuation UUID.
fn validate_launch_fields(
    executor: &str,
    agent: &str,
    what: &str,
    prompt: &str,
    continuation_id: Option<&str>,
) -> Result<(), ServerError> {
    let bad = |message: String| Err(ServerError::BadRequest(message));
    let executor_ok = !executor.trim().is_empty()
        && executor.len() <= MAX_ID_LEN
        && !executor.contains('/')
        && !executor.chars().any(char::is_control);
    if !executor_ok {
        return bad(format!(
            "executor must be an executor id of 1 to {MAX_ID_LEN} bytes without '/' or control \
             characters"
        ));
    }
    if !LAUNCH_AGENTS.contains(&agent) {
        return bad(format!(
            "agent '{agent}' cannot resume {what} on an executor; use {}",
            LAUNCH_AGENTS.join(" or ")
        ));
    }
    if prompt.trim().is_empty() || prompt.len() > MAX_PROMPT_LEN {
        return bad(format!(
            "prompt must be the resumed agent's turn, 1 to {MAX_PROMPT_LEN} bytes"
        ));
    }
    if let Some(id) = continuation_id {
        if uuid::Uuid::parse_str(id).is_err() {
            return bad("continuation_id must be a UUID".to_string());
        }
    }
    Ok(())
}

/// `503` unless this server places sessions on enrolled executors, which only
/// a single-user hub with BYO executors does (Fleet-Session-Archive.md §5,
/// "Executor targeting"). `doing` names the operation, `instead` what the
/// caller can do instead.
fn require_executor_placement(
    state: &AppState,
    doing: &str,
    instead: &str,
) -> Result<(), ServerError> {
    if crate::hosted_placement::single_user_places_on_enrolled_executor(
        &state.config,
        true,
        true,
        &[],
    ) {
        return Ok(());
    }
    Err(ServerError::ServiceUnavailable(
        match crate::hosted_placement::session_execution(&state.config) {
            crate::hosted_placement::SessionExecution::OrgExecutor => format!(
                "{doing} on an executor is not available in a hosted deployment yet: an \
                 executor's recording credential is accepted by a single-user hub only \
                 (Self-Hosted-Fleet.md §3.5)"
            ),
            _ => format!(
                "this server places no sessions on enrolled executors (it has no fleet listener \
                 with BYO executors enabled), so {doing} on one is not possible here; {instead}"
            ),
        },
    ))
}

/// `503`: this release resumes no agent-native session in place
/// (Fleet-Session-Archive.md §5, "Native session in place"). The entrance of
/// [`resume_native_session`] asks it before it looks at the request, so
/// nothing is looked up, recorded or placed.
fn refuse_native_resume_in_this_release() -> Result<(), ServerError> {
    Err(ServerError::ServiceUnavailable(
        NATIVE_SESSION_RESUME_UNAVAILABLE.to_string(),
    ))
}

/// `POST /api/v1/native-sessions/resume`: resume, in place, an agent-native
/// session that Agent Harbor never recorded, on the enrolled executor whose
/// store holds it (`ah session resume --native <agent>:<id> --executor <e>`;
/// Fleet-Session-Archive.md §5, "Native session in place";
/// Federated-Session-Search.md §7.1; milestone FSA7b).
///
/// The continuation is placed on the executor exactly as a launched archived
/// continuation is ([`launch_continuation`]), and its job sends a
/// `ResumeAgent` whose source is [`ResumeSource::Native`]: the executor finds
/// the session in the agent's own store, refuses it when a live process owns
/// it, and runs one turn of the agent's own resume in the session's recorded
/// working directory under `ah agent record`, uploading the continuation's
/// recording. The hub holds no session the run continues, so the
/// continuation's `continuesFrom` is empty and it names its source in the
/// [`CONTINUATION_NATIVE_SOURCE_LABEL`] label; it belongs to the caller's
/// selected team (none: organization-level), as any new session does.
///
/// Not available in this release: every request that reaches it answers `503`
/// ([`refuse_native_resume_in_this_release`]). The rest describes the route
/// where it is.
///
/// Refusals, in order: `400` for a malformed body (a native id that is not a
/// UUID among them); `503` when this server places no sessions on enrolled
/// executors; `409` naming the executor when it is not one of the caller's
/// connected executors or does not advertise `sessions.resume` with `native`
/// in its `sources` (an executor built before FSA7b; the connected ones are
/// listed), or when `continuation_id` names another session. A repeated
/// request with the same `continuation_id` and native session answers that
/// continuation (`202`) instead of placing another. Whether the executor holds
/// the session, and whether a live process owns it, only the executor can
/// tell: those refusals end the continuation `failed` with
/// `resume_source_not_found` or `resume_source_in_use`.
pub async fn resume_native_session(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(team_ctx): Extension<TeamContext>,
    principal: Option<Extension<AuthenticatedTenantPrincipal>>,
    State(state): State<AppState>,
    Json(request): Json<NativeSessionResumeRequest>,
) -> Result<(StatusCode, Json<NativeSessionResumeResponse>), ServerError> {
    refuse_native_resume_in_this_release()?;
    validate_launch_fields(
        &request.executor,
        &request.agent,
        "a native session",
        &request.prompt,
        request.continuation_id.as_deref(),
    )?;
    let native_session_id = canonical_native_session_id(&request.native_session_id)?;
    require_executor_placement(
        &state,
        "resuming a native session",
        "run the agent's own resume on that executor instead",
    )?;
    let org_id = tenant_ctx.org_id().as_str().to_string();
    let allow_unscoped = state.config.deployment_mode == crate::config::DeploymentMode::SingleUser;
    let native_source = format!("{}:{native_session_id}", request.agent);
    let answer = |session_id: String, executor: String, status: String| {
        (
            StatusCode::ACCEPTED,
            Json(NativeSessionResumeResponse {
                session_id,
                executor,
                agent: request.agent.clone(),
                native_session_id: native_session_id.clone(),
                status,
            }),
        )
    };

    let continuation_id = request
        .continuation_id
        .clone()
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    if let Some(existing) = state
        .session_store
        .get_session_for_tenant(&continuation_id, &org_id, allow_unscoped)
        .await
        .map_err(|error| ServerError::Internal(format!("{error:#}")))?
    {
        // A retry of the same request answers the continuation it placed;
        // any other session under that id is not this request's.
        let executor =
            crate::hosted_placement::placed_executor(&state, &tenant_ctx, &continuation_id).await?;
        let same_source = existing
            .session
            .task
            .labels
            .get(CONTINUATION_NATIVE_SOURCE_LABEL)
            .is_some_and(|source| *source == native_source);
        let Some(executor) = executor.filter(|_| same_source) else {
            return Err(ServerError::Conflict(format!(
                "continuation id {continuation_id} already names another session"
            )));
        };
        let status = serde_json::to_value(&existing.session.status)
            .ok()
            .and_then(|value| value.as_str().map(str::to_string))
            .unwrap_or_default();
        return Ok(answer(continuation_id, executor, status));
    }

    let team = team_ctx.team().cloned();
    let owner_user = principal.as_ref().and_then(|Extension(principal)| principal.user_id.clone());
    let source = ResumeSource::Native {
        native_session_id: native_session_id.clone(),
    };
    // Only an executor that resumes native sessions is a candidate: one built
    // before FSA7b advertises `archived` only and could not decode the source.
    let required_features = [crate::hosted_placement::session_resume_requirement(
        source.kind(),
    )];
    let query = crate::hosted_placement::PlacementQuery {
        team: team.as_ref().map(TeamId::as_str),
        required_executor: Some(&request.executor),
        required_features: &required_features,
        owner_user: owner_user.as_deref(),
        ..Default::default()
    };
    let executor_id =
        match crate::hosted_placement::choose_executor(&state, &tenant_ctx, &query).await? {
            Ok(executor_id) => executor_id,
            Err(refusal) => {
                return Err(crate::hosted_placement::single_user_refusal(
                    &state,
                    &tenant_ctx,
                    &query,
                    refusal,
                )
                .await);
            }
        };

    let labels = std::collections::HashMap::from([(
        CONTINUATION_NATIVE_SOURCE_LABEL.to_string(),
        native_source.clone(),
    )]);
    let internal = continuation_session(
        &continuation_id,
        None,
        &request.agent,
        &request.prompt,
        None,
        labels.clone(),
    );
    let mut record = crate::models::DatabaseSessionStore::record_for_insert(&internal, None)
        .map_err(|error| ServerError::Internal(format!("{error:#}")))?;
    record.continues_from = None;
    record.workspace_path = None;
    let launch_params = TaskLaunchParamsRecord {
        prompt: request.prompt.clone(),
        labels: serde_json::to_string(&labels).ok(),
        ..empty_launch_params(&continuation_id)
    };
    let execute = PullRpcRequest::ResumeAgent(ResumeAgentRequest {
        session_id: continuation_id.clone(),
        agent: request.agent.clone(),
        source,
        prompt: request.prompt.clone(),
        // The session's own recorded working directory, which the executor
        // reads from the transcript.
        cwd: None,
        // A native session the hub never recorded has no snapshot: the agent's
        // own resume runs with what its store kept.
        prompt_snapshot: None,
        // A native session is no Manager session of the hub: no credential.
        credential_env: Vec::new(),
        credential_reference: None,
    });
    let job = crate::hosted_placement::place_session(
        &state,
        &tenant_ctx,
        crate::hosted_placement::PlacedSession {
            internal,
            record,
            launch_params: Some(launch_params),
            task_id: None,
            team: team.clone(),
            executor_id: executor_id.clone(),
            request: execute,
            extensions_request: None,
            workspace_uid: None,
        },
    )
    .await
    .map_err(|error| match error {
        ServerError::Database(ah_local_db::Error::Conflict(_)) => {
            ServerError::Conflict(format!("continuation {continuation_id} already exists"))
        }
        other => other,
    })?;
    crate::hosted_placement::spawn_jobs(&state, &tenant_ctx, vec![job]);
    info!(
        target: "ah_audit",
        event = "native_session_resume_launched",
        org_id = %org_id,
        session_id = %continuation_id,
        native_source = %native_source,
        executor_id = %executor_id,
        team_id = team.as_ref().map(TeamId::as_str).unwrap_or("<org-level>"),
        "placed the in-place resume of a native session on an enrolled executor"
    );
    Ok(answer(continuation_id, executor_id, "queued".to_string()))
}

/// The native session id a request names, as the agent's store spells it: a
/// UUID in its canonical lower-case hyphenated form (Claude Code session ids
/// and Codex thread ids both are). Any other spelling would never match a
/// store file, and a value that is not a UUID could name a path, so either is
/// `400`.
fn canonical_native_session_id(id: &str) -> Result<String, ServerError> {
    match uuid::Uuid::parse_str(id) {
        Ok(parsed) if parsed.hyphenated().to_string() == id => Ok(id.to_string()),
        _ => Err(ServerError::BadRequest(format!(
            "native_session_id must be the agent's session id, a lower-case hyphenated UUID; \
             '{}' is not",
            id.chars().take(MAX_ID_LEN).collect::<String>()
        ))),
    }
}

/// The team `session_id` belongs to (`None`: organization-level).
async fn source_team(
    state: &AppState,
    org_id: &str,
    session_id: &str,
    allow_unscoped: bool,
) -> Result<Option<TeamId>, ServerError> {
    let scope = state
        .session_store
        .session_team_scope_for_tenant(session_id, org_id, allow_unscoped)
        .await
        .map_err(|error| ServerError::Internal(format!("{error:#}")))?;
    scope
        .flatten()
        .map(|team| {
            TeamId::new(team).map_err(|error| {
                ServerError::Internal(format!("the source session's team is invalid: {error}"))
            })
        })
        .transpose()
}

/// The empty-prompt launch parameters of a continuation.
fn empty_launch_params(session_id: &str) -> TaskLaunchParamsRecord {
    TaskLaunchParamsRecord {
        id: 0,
        session_id: session_id.to_string(),
        // A registered continuation was not launched from a prompt of Agent
        // Harbor's; its conversation is its recording.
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
    }
}

/// The served session of a launched continuation, `queued` until its job
/// dispatches it: it continues `continues_from` (none for a native session
/// resumed in place), runs `agent` with the turn `prompt` in `cwd` (when the
/// caller named one) and carries `labels`.
/// A minimal claude session record, for tests elsewhere in the crate.
#[cfg(test)]
pub(crate) fn tests_support_session() -> ah_rest_api_contract::Session {
    tests_support_internal_session().session
}

/// [`tests_support_session`] with its server-side wrapper.
#[cfg(test)]
pub(crate) fn tests_support_internal_session() -> crate::models::InternalSession {
    continuation_session("test-session", None, "claude", "", None, Default::default())
}

/// Refuse to launch a continuation of a session that ran under a tool
/// allow-list (`Session::allowed_tools`): the executor's resume carries no
/// list. A registered continuation (a run that already happened) is a record
/// and is not affected.
fn refuse_resuming_an_allow_listed_session(
    source: Option<&ah_rest_api_contract::Session>,
) -> Result<(), ServerError> {
    if source.is_some_and(|session| session.allowed_tools.is_some()) {
        return Err(ServerError::BadRequest(
            "this session ran under a tool allow-list (allowedTools), which a continuation \
             launched on an executor does not carry; it cannot be resumed there"
                .to_string(),
        ));
    }
    Ok(())
}

fn continuation_session(
    session_id: &str,
    continues_from: Option<&str>,
    agent: &str,
    prompt: &str,
    cwd: Option<&str>,
    labels: std::collections::HashMap<String, String>,
) -> crate::models::InternalSession {
    use ah_rest_api_contract::{
        AgentChoice, RuntimeConfig, RuntimeType, Session, SessionEvent, SessionLinks,
        SessionStatus, TaskInfo, VcsInfo, WorkspaceInfo,
    };
    let now = chrono::Utc::now();
    let software = ah_domain_types::AgentSoftware::from_str_flexible(agent)
        .unwrap_or(ah_domain_types::AgentSoftware::Claude);
    crate::models::InternalSession {
        created_from_request: true,
        extensions_request: None,
        manager_request: None,
        provisioned_workspace_cleanup: None,
        session: Session {
            cost: None,
            id: session_id.to_string(),
            org_id: None,
            project_id: None,
            task: TaskInfo {
                prompt: prompt.to_string(),
                attachments: Default::default(),
                labels,
            },
            agent: AgentChoice {
                agent: ah_domain_types::AgentSoftwareBuild {
                    software,
                    version: "unknown".to_string(),
                },
                model: String::new(),
                count: 1,
                settings: Default::default(),
                display_name: None,
                acp_stdio_launch_command: None,
                tier: None,
            },
            runtime: RuntimeConfig {
                runtime_type: RuntimeType::Local,
                devcontainer_path: None,
                resources: None,
            },
            workspace: WorkspaceInfo {
                branch_id: None,
                continuous_snapshots: Some(ah_rest_api_contract::ContinuousSnapshots::Off),
                transport: None,
                snapshot_provider: "in_place".to_string(),
                snapshot_preference: Vec::new(),
                mount_path: cwd.unwrap_or(".").to_string(),
                host: None,
                devcontainer_details: None,

                bound_clone: None,
            },
            vcs: VcsInfo {
                repo_url: None,
                branch: None,
                commit: None,
            },
            sandbox: None,
            llm_provider: None,
            status: SessionStatus::Queued,
            created_at: now,
            updated_at: now,
            started_at: None,
            ended_at: None,
            parent_session_ids: Vec::new(),
            continues_from: continues_from.map(str::to_string),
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
            links: SessionLinks {
                self_link: format!("/api/v1/sessions/{session_id}"),
                events: format!("/api/v1/sessions/{session_id}/events"),
                logs: format!("/api/v1/sessions/{session_id}/logs"),
            },
            priority: Default::default(),
            origin_front_end: Default::default(),
            allowed_tools: None,
        },
        logs: Vec::new(),
        events: vec![SessionEvent::status(
            SessionStatus::Queued,
            now.timestamp_millis() as u64,
        )],
        observed_timeline: None,
        output: None,
        fleet_assignment: None,
        completion_criteria: None,
    }
}

#[cfg(test)]
mod tests {

    /// A continuation of a session that ran under a tool allow-list is not
    /// launched on an executor, whose resume carries no list.
    #[test]
    fn a_continuation_of_an_allow_listed_session_is_refused() {
        let mut internal =
            continuation_session("cont", Some("src"), "claude", "", None, Default::default());
        assert!(refuse_resuming_an_allow_listed_session(Some(&internal.session)).is_ok());
        assert!(refuse_resuming_an_allow_listed_session(None).is_ok());
        internal.session.allowed_tools = Some(vec!["Read".to_string()]);
        let refused = refuse_resuming_an_allow_listed_session(Some(&internal.session))
            .expect_err("an allow-listed source is refused");
        assert!(refused.to_string().contains("tool allow-list"), "{refused}");
    }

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

    /// A native session id is accepted only as the store spells it: a
    /// lower-case hyphenated UUID. Another spelling would match no store
    /// file, and anything else could name a path.
    #[test]
    #[serial_test::parallel(env)]
    fn a_native_session_id_is_a_canonical_uuid() {
        let id = "019a0000-0000-7000-8000-00000000000a";
        assert_eq!(canonical_native_session_id(id).expect("canonical"), id);
        for broken in [
            "019A0000-0000-7000-8000-00000000000A",
            "{019a0000-0000-7000-8000-00000000000a}",
            "019a0000000070008000000000000000a",
            "../11111111-2222-4333-8444-555555555555",
            "",
            "not-a-uuid",
        ] {
            assert!(
                matches!(
                    canonical_native_session_id(broken),
                    Err(ServerError::BadRequest(_))
                ),
                "{broken}"
            );
        }
    }
}
