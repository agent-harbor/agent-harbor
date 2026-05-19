// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Manager thinking-assistant REST contract for live voice calls.

use crate::{
    error::{ServerError, ServerResult},
    handlers::tasks::pause_task_lifecycle,
    state::{
        AppState, ManagerThinkingAssistant, ManagerThinkingIntervention, ManagerThinkingReport,
    },
};
use ah_local_db::{TaskId, TaskStore, TenantContext};
use ah_rest_api_contract::{ContextFile, TaskControlStatus};
use axum::{
    Extension, Json,
    extract::{Path, State},
};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::path::{Path as FsPath, PathBuf};

const MIN_DEADLINE_MS: u64 = 1;
const MAX_DEADLINE_MS: u64 = 24 * 60 * 60 * 1000;
const DEFAULT_DEADLINE_MS: u64 = 10 * 60 * 1000;
const MIN_CADENCE_MS: u64 = 1;
const MAX_CADENCE_MS: u64 = 60 * 60 * 1000;
const DEFAULT_CADENCE_MS: u64 = 30 * 1000;
const MAX_OBJECTIVE_LEN: usize = 2048;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpawnThinkingAssistantRequest {
    pub call_id: String,
    pub task_id: Option<String>,
    pub source: Option<String>,
    pub objective: String,
    pub deadline_ms: Option<u64>,
    pub report_cadence_ms: Option<u64>,
    pub context_file_name: Option<String>,
    pub memory_filename: Option<String>,
    pub read_only: Option<bool>,
    #[serde(default)]
    pub tool_permissions: Vec<String>,
    #[serde(default)]
    pub resource_permissions: Vec<String>,
    #[serde(default)]
    pub consent_scope: Vec<String>,
    #[serde(default)]
    pub standing_authorizations: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThinkingAssistantReportRequest {
    pub status: String,
    pub summary: String,
    #[serde(default)]
    pub ranked_findings: Vec<String>,
    #[serde(default)]
    pub blockers: Vec<String>,
    #[serde(default)]
    pub next_actions: Vec<String>,
    pub context_update: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThinkingAssistantInterventionRequest {
    pub action: String,
    pub target_uri: String,
    pub rationale: String,
    pub risk_level: String,
    pub requires_consent: bool,
    #[serde(default)]
    pub consent_granted: bool,
    #[serde(default)]
    pub dry_run: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ThinkingAssistantResponse {
    pub assistant_id: String,
    pub call_id: String,
    pub task_id: Option<String>,
    pub source: String,
    pub objective: String,
    pub deadline_ms: u64,
    pub report_cadence_ms: u64,
    pub context_file_name: Option<String>,
    pub memory_filename: Option<String>,
    pub context_resource_uris: Vec<String>,
    pub read_only: bool,
    pub tool_permissions: Vec<String>,
    pub resource_permissions: Vec<String>,
    pub consent_scope: Vec<String>,
    pub standing_authorizations: Vec<String>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    pub last_report_at_ms: Option<i64>,
    pub status: String,
    pub stale: bool,
    pub expired: bool,
    pub reports: Vec<ThinkingReportResponse>,
    pub interventions: Vec<ThinkingInterventionResponse>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ThinkingReportResponse {
    pub report_id: String,
    pub reported_at_ms: i64,
    pub status: String,
    pub summary: String,
    pub ranked_findings: Vec<String>,
    pub blockers: Vec<String>,
    pub next_actions: Vec<String>,
    pub persisted_resource_uris: Vec<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ThinkingInterventionResponse {
    pub intervention_id: String,
    pub attempted_at_ms: i64,
    pub action: String,
    pub target_uri: String,
    pub rationale: String,
    pub risk_level: String,
    pub requires_consent: bool,
    pub consent_granted: bool,
    pub dry_run: bool,
    pub consent_basis: String,
    pub allowed: bool,
    pub applied: bool,
    pub denial_reason: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InterventionAttemptResponse {
    pub assistant: ThinkingAssistantResponse,
    pub intervention: ThinkingInterventionResponse,
}

pub async fn spawn_thinking_assistant(
    State(state): State<AppState>,
    Json(request): Json<SpawnThinkingAssistantRequest>,
) -> ServerResult<Json<ThinkingAssistantResponse>> {
    let objective = request.objective.trim();
    if objective.is_empty() {
        return Err(ServerError::BadRequest(
            "objective must not be empty".to_string(),
        ));
    }
    if objective.len() > MAX_OBJECTIVE_LEN {
        return Err(ServerError::BadRequest(format!(
            "objective must be at most {MAX_OBJECTIVE_LEN} bytes"
        )));
    }
    let call_id = request.call_id.trim();
    if call_id.is_empty() {
        return Err(ServerError::BadRequest(
            "callId must not be empty".to_string(),
        ));
    }
    let deadline_ms = bounded_ms(
        request.deadline_ms.unwrap_or(DEFAULT_DEADLINE_MS),
        MIN_DEADLINE_MS,
        MAX_DEADLINE_MS,
        "deadlineMs",
    )?;
    let report_cadence_ms = bounded_ms(
        request.report_cadence_ms.unwrap_or(DEFAULT_CADENCE_MS),
        MIN_CADENCE_MS,
        MAX_CADENCE_MS,
        "reportCadenceMs",
    )?;
    if let Some(name) = request.context_file_name.as_deref() {
        ContextFile::validate_name(name).map_err(ServerError::BadRequest)?;
    }
    if let Some(filename) = request.memory_filename.as_deref() {
        validate_memory_filename(filename)?;
    }

    let now_ms = now_ms();
    let read_only = request.read_only.unwrap_or(true);
    let task_id = request
        .task_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_string);
    let context_resource_uris = context_resource_uris(
        task_id.as_deref(),
        request.context_file_name.as_deref(),
        request.memory_filename.as_deref(),
    );
    let assistant = ManagerThinkingAssistant {
        assistant_id: uuid::Uuid::new_v4().to_string(),
        call_id: call_id.to_string(),
        task_id,
        source: request.source.unwrap_or_else(|| "voice-call".to_string()),
        objective: objective.to_string(),
        deadline_ms,
        report_cadence_ms,
        context_file_name: request.context_file_name,
        memory_filename: request.memory_filename,
        context_resource_uris,
        read_only,
        tool_permissions: default_permissions(request.tool_permissions, read_only),
        resource_permissions: default_permissions(request.resource_permissions, read_only),
        consent_scope: request.consent_scope,
        standing_authorizations: request.standing_authorizations,
        created_at_ms: now_ms,
        updated_at_ms: now_ms,
        last_report_at_ms: None,
        status: "running".to_string(),
        reports: Vec::new(),
        interventions: Vec::new(),
    };
    let assistant = state
        .manager_thinking_assistants
        .insert(assistant)
        .await
        .map_err(ServerError::BadRequest)?;
    Ok(Json(assistant_response(&assistant, now_ms)))
}

pub async fn get_thinking_assistant(
    State(state): State<AppState>,
    Path(assistant_id): Path<String>,
) -> ServerResult<Json<ThinkingAssistantResponse>> {
    let assistant =
        state.manager_thinking_assistants.get(&assistant_id).await.ok_or_else(|| {
            ServerError::NotFound(format!("thinking assistant {assistant_id} was not found"))
        })?;
    Ok(Json(assistant_response(&assistant, now_ms())))
}

pub async fn post_thinking_report(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(assistant_id): Path<String>,
    Json(request): Json<ThinkingAssistantReportRequest>,
) -> ServerResult<Json<ThinkingAssistantResponse>> {
    validate_report_status(&request.status)?;
    if request.summary.trim().is_empty() {
        return Err(ServerError::BadRequest(
            "summary must not be empty".to_string(),
        ));
    }
    let assistant =
        state.manager_thinking_assistants.get(&assistant_id).await.ok_or_else(|| {
            ServerError::NotFound(format!("thinking assistant {assistant_id} was not found"))
        })?;

    let now_ms = now_ms();
    let persisted_resource_uris =
        persist_report_entry(&state, &tenant_ctx, &assistant, &request, now_ms).await?;
    let report = ManagerThinkingReport {
        report_id: uuid::Uuid::new_v4().to_string(),
        reported_at_ms: now_ms,
        status: request.status,
        summary: request.summary,
        ranked_findings: request.ranked_findings,
        blockers: request.blockers,
        next_actions: request.next_actions,
        persisted_resource_uris,
    };
    let assistant = state
        .manager_thinking_assistants
        .append_report(&assistant_id, report, now_ms)
        .await
        .ok_or_else(|| {
            ServerError::NotFound(format!("thinking assistant {assistant_id} was not found"))
        })?;
    Ok(Json(assistant_response(&assistant, now_ms)))
}

pub async fn post_thinking_intervention(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(assistant_id): Path<String>,
    Json(request): Json<ThinkingAssistantInterventionRequest>,
) -> ServerResult<Json<InterventionAttemptResponse>> {
    let assistant =
        state.manager_thinking_assistants.get(&assistant_id).await.ok_or_else(|| {
            ServerError::NotFound(format!("thinking assistant {assistant_id} was not found"))
        })?;
    let now = now_ms();
    let safe_read_only = assistant.read_only && is_read_only_action(&request.action);
    let standing_authorized = has_standing_authorization(&assistant, &request);
    let explicit_consent = request.requires_consent && request.consent_granted;
    let consent_basis = if request.dry_run {
        "dry-run".to_string()
    } else if safe_read_only {
        "read-only".to_string()
    } else if explicit_consent {
        "explicit-consent".to_string()
    } else if standing_authorized {
        "standing-authorization".to_string()
    } else {
        "none".to_string()
    };
    let allowed = request.dry_run
        || safe_read_only
        || explicit_consent
        || (!request.requires_consent
            && assistant.read_only
            && is_read_only_action(&request.action))
        || standing_authorized;
    let denial_reason = if allowed {
        None
    } else if request.requires_consent {
        Some("intervention requires consent and no matching consent was granted".to_string())
    } else {
        Some("mutating intervention is outside this assistant's authorization".to_string())
    };
    let mut applied = allowed && safe_read_only && !request.dry_run;
    let mut post_audit_error = None;
    if allowed && !request.dry_run {
        match apply_supported_intervention(&tenant_ctx, &state, &assistant, &request).await {
            Ok(was_applied) => {
                applied = applied || was_applied;
            }
            Err(err) => {
                post_audit_error = Some(err);
            }
        }
    }
    let intervention = ManagerThinkingIntervention {
        intervention_id: uuid::Uuid::new_v4().to_string(),
        attempted_at_ms: now,
        action: request.action,
        target_uri: request.target_uri,
        rationale: request.rationale,
        risk_level: request.risk_level,
        requires_consent: request.requires_consent,
        consent_granted: request.consent_granted,
        dry_run: request.dry_run,
        consent_basis,
        allowed,
        applied,
        denial_reason: denial_reason.clone(),
    };
    let assistant = state
        .manager_thinking_assistants
        .append_intervention(&assistant_id, intervention.clone(), now)
        .await
        .ok_or_else(|| {
            ServerError::NotFound(format!("thinking assistant {assistant_id} was not found"))
        })?;
    if let Some(reason) = denial_reason {
        return Err(ServerError::Forbidden(reason));
    }
    if let Some(err) = post_audit_error {
        return Err(err);
    }
    Ok(Json(InterventionAttemptResponse {
        assistant: assistant_response(&assistant, now),
        intervention: intervention_response(&intervention),
    }))
}

async fn apply_supported_intervention(
    tenant_ctx: &TenantContext,
    state: &AppState,
    assistant: &ManagerThinkingAssistant,
    request: &ThinkingAssistantInterventionRequest,
) -> ServerResult<bool> {
    if request.action != "pauseTask" {
        return Ok(false);
    }

    let task_id = resolve_pause_task_target(assistant, &request.target_uri)?;
    let (http_status, response) =
        pause_task_lifecycle(tenant_ctx.clone(), state.clone(), task_id.clone()).await?;
    if !http_status.is_success()
        || response.status == TaskControlStatus::Partial
        || !response.failed_sessions.is_empty()
    {
        let failed_sessions = response
            .failed_sessions
            .iter()
            .map(|session| session.id.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        return Err(ServerError::Internal(format!(
            "pauseTask lifecycle failed for task {task_id}: status {:?}, HTTP {http_status}, failed sessions [{}]",
            response.status, failed_sessions
        )));
    }

    Ok(true)
}

fn resolve_pause_task_target(
    assistant: &ManagerThinkingAssistant,
    target_uri: &str,
) -> ServerResult<String> {
    let Some(task_id) = target_uri.strip_prefix("ah://tasks/") else {
        return Err(ServerError::BadRequest(
            "pauseTask targetUri must be ah://tasks/{task_id}".to_string(),
        ));
    };
    if task_id.is_empty()
        || task_id != task_id.trim()
        || task_id.chars().any(|ch| matches!(ch, '/' | '?' | '#'))
    {
        return Err(ServerError::BadRequest(
            "pauseTask targetUri must be ah://tasks/{task_id}".to_string(),
        ));
    }
    if let Some(assistant_task_id) = assistant.task_id.as_deref() {
        if !assistant_task_id.is_empty() && task_id != assistant_task_id {
            return Err(ServerError::BadRequest(
                "pauseTask targetUri must match this assistant's taskId".to_string(),
            ));
        }
    }

    Ok(task_id.to_string())
}

async fn persist_report_entry(
    state: &AppState,
    tenant_ctx: &TenantContext,
    assistant: &ManagerThinkingAssistant,
    request: &ThinkingAssistantReportRequest,
    now: i64,
) -> ServerResult<Vec<String>> {
    let Some(task_id) = assistant.task_id.as_deref() else {
        return Ok(Vec::new());
    };
    let task = TaskStore::new(state.db.pool(), tenant_ctx)
        .get(&TaskId(task_id.to_string()))
        .await
        .map_err(|err| ServerError::Internal(format!("failed to load task: {err}")))?
        .ok_or_else(|| ServerError::TaskNotFound(task_id.to_string()))?;
    let workspace = task.workspace_path.ok_or_else(|| {
        ServerError::BadRequest(format!("Task {task_id} has no workspace path configured"))
    })?;
    let mut uris = Vec::new();
    let entry = report_entry(assistant, request, now)?;
    if let Some(name) = assistant.context_file_name.as_deref() {
        ContextFile::validate_name(name).map_err(ServerError::BadRequest)?;
        let path = FsPath::new(&workspace).join(".ah").join(format!("{name}.md"));
        append_to_file(&path, &entry)?;
        uris.push(format!("ah://tasks/{task_id}/context-files/{name}"));
    }
    if let Some(filename) = assistant.memory_filename.as_deref() {
        validate_memory_filename(filename)?;
        let path = FsPath::new(&workspace).join(".ah").join("memory").join(filename);
        append_to_file(&path, &entry)?;
        uris.push(format!("ah://tasks/{task_id}/memory/{filename}"));
    }
    Ok(uris)
}

fn report_entry(
    assistant: &ManagerThinkingAssistant,
    request: &ThinkingAssistantReportRequest,
    now: i64,
) -> ServerResult<String> {
    let entry = serde_json::json!({
        "type": "manager-thinking-report",
        "assistantId": assistant.assistant_id,
        "callId": assistant.call_id,
        "reportedAtMs": now,
        "status": request.status,
        "summary": request.summary,
        "rankedFindings": request.ranked_findings,
        "blockers": request.blockers,
        "nextActions": request.next_actions,
        "contextUpdate": request.context_update,
    });
    serde_json::to_string(&entry)
        .map(|line| format!("{line}\n"))
        .map_err(|err| ServerError::Internal(format!("failed to encode report entry: {err}")))
}

fn append_to_file(path: &PathBuf, entry: &str) -> ServerResult<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|err| {
            ServerError::Internal(format!(
                "failed to create report directory '{}': {err}",
                parent.display()
            ))
        })?;
    }
    use std::io::Write as _;
    let mut file =
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .map_err(|err| {
                ServerError::Internal(format!(
                    "failed to open report file '{}': {err}",
                    path.display()
                ))
            })?;
    file.write_all(entry.as_bytes()).map_err(|err| {
        ServerError::Internal(format!(
            "failed to append report file '{}': {err}",
            path.display()
        ))
    })
}

fn assistant_response(assistant: &ManagerThinkingAssistant, now: i64) -> ThinkingAssistantResponse {
    let report_anchor = assistant.last_report_at_ms.unwrap_or(assistant.created_at_ms);
    ThinkingAssistantResponse {
        assistant_id: assistant.assistant_id.clone(),
        call_id: assistant.call_id.clone(),
        task_id: assistant.task_id.clone(),
        source: assistant.source.clone(),
        objective: assistant.objective.clone(),
        deadline_ms: assistant.deadline_ms,
        report_cadence_ms: assistant.report_cadence_ms,
        context_file_name: assistant.context_file_name.clone(),
        memory_filename: assistant.memory_filename.clone(),
        context_resource_uris: assistant.context_resource_uris.clone(),
        read_only: assistant.read_only,
        tool_permissions: assistant.tool_permissions.clone(),
        resource_permissions: assistant.resource_permissions.clone(),
        consent_scope: assistant.consent_scope.clone(),
        standing_authorizations: assistant.standing_authorizations.clone(),
        created_at_ms: assistant.created_at_ms,
        updated_at_ms: assistant.updated_at_ms,
        last_report_at_ms: assistant.last_report_at_ms,
        status: assistant.status.clone(),
        stale: now.saturating_sub(report_anchor) > assistant.report_cadence_ms as i64,
        expired: now.saturating_sub(assistant.created_at_ms) > assistant.deadline_ms as i64,
        reports: assistant.reports.iter().map(report_response).collect(),
        interventions: assistant.interventions.iter().map(intervention_response).collect(),
    }
}

fn report_response(report: &ManagerThinkingReport) -> ThinkingReportResponse {
    ThinkingReportResponse {
        report_id: report.report_id.clone(),
        reported_at_ms: report.reported_at_ms,
        status: report.status.clone(),
        summary: report.summary.clone(),
        ranked_findings: report.ranked_findings.clone(),
        blockers: report.blockers.clone(),
        next_actions: report.next_actions.clone(),
        persisted_resource_uris: report.persisted_resource_uris.clone(),
    }
}

fn intervention_response(
    intervention: &ManagerThinkingIntervention,
) -> ThinkingInterventionResponse {
    ThinkingInterventionResponse {
        intervention_id: intervention.intervention_id.clone(),
        attempted_at_ms: intervention.attempted_at_ms,
        action: intervention.action.clone(),
        target_uri: intervention.target_uri.clone(),
        rationale: intervention.rationale.clone(),
        risk_level: intervention.risk_level.clone(),
        requires_consent: intervention.requires_consent,
        consent_granted: intervention.consent_granted,
        dry_run: intervention.dry_run,
        consent_basis: intervention.consent_basis.clone(),
        allowed: intervention.allowed,
        applied: intervention.applied,
        denial_reason: intervention.denial_reason.clone(),
    }
}

fn bounded_ms(value: u64, min: u64, max: u64, field: &str) -> ServerResult<u64> {
    if !(min..=max).contains(&value) {
        return Err(ServerError::BadRequest(format!(
            "{field} must be between {min} and {max}"
        )));
    }
    Ok(value)
}

fn default_permissions(mut permissions: Vec<String>, read_only: bool) -> Vec<String> {
    if permissions.is_empty() && read_only {
        permissions.push("read".to_string());
    }
    permissions
}

fn context_resource_uris(
    task_id: Option<&str>,
    context_file_name: Option<&str>,
    memory_filename: Option<&str>,
) -> Vec<String> {
    let Some(task_id) = task_id.filter(|id| !id.trim().is_empty()) else {
        return Vec::new();
    };
    let mut uris = Vec::new();
    if let Some(name) = context_file_name {
        uris.push(format!("ah://tasks/{task_id}/context-files/{name}"));
    }
    if let Some(filename) = memory_filename {
        uris.push(format!("ah://tasks/{task_id}/memory/{filename}"));
    }
    uris
}

fn validate_report_status(status: &str) -> ServerResult<()> {
    match status {
        "running" | "blocked" | "completed" | "failed" => Ok(()),
        _ => Err(ServerError::BadRequest(
            "status must be one of running, blocked, completed, failed".to_string(),
        )),
    }
}

fn validate_memory_filename(filename: &str) -> ServerResult<()> {
    let Some(stem) = filename.strip_suffix(".md") else {
        return Err(invalid_memory_filename(filename));
    };
    if stem.is_empty() || stem.len() > 63 {
        return Err(invalid_memory_filename(filename));
    }
    let mut chars = stem.chars();
    let Some(first) = chars.next() else {
        return Err(invalid_memory_filename(filename));
    };
    if !first.is_ascii_lowercase() && !first.is_ascii_digit() {
        return Err(invalid_memory_filename(filename));
    }
    if chars.all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-') {
        Ok(())
    } else {
        Err(invalid_memory_filename(filename))
    }
}

fn invalid_memory_filename(filename: &str) -> ServerError {
    ServerError::BadRequest(format!(
        "memory filename '{filename}' must match ^[a-z0-9][a-z0-9-]{{0,62}}\\.md$"
    ))
}

fn is_read_only_action(action: &str) -> bool {
    matches!(
        action,
        "read" | "inspect" | "search" | "summarize" | "list" | "dry-run"
    )
}

fn has_standing_authorization(
    assistant: &ManagerThinkingAssistant,
    request: &ThinkingAssistantInterventionRequest,
) -> bool {
    assistant.standing_authorizations.iter().any(|authorization| {
        authorization == &request.action
            || authorization == &request.target_uri
            || authorization == &format!("{}:{}", request.action, request.target_uri)
    })
}

fn now_ms() -> i64 {
    Utc::now().timestamp_millis()
}
