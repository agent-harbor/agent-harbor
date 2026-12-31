// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Manager thinking-assistant REST contract for live voice calls.

use crate::workspace_files::WorkspaceFiles;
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

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ManagerVoiceDescriptorsResponse {
    pub schema_version: &'static str,
    pub transport: &'static str,
    pub resources: Vec<ManagerVoiceResourceDescriptor>,
    pub prompts: Vec<ManagerVoicePromptDescriptor>,
    pub tools: Vec<ManagerVoiceToolDescriptor>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ManagerVoiceResourceDescriptor {
    pub id: &'static str,
    pub name: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uri_template: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uri: Option<&'static str>,
    pub description: &'static str,
    pub source: &'static str,
    pub consent_required: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ManagerVoicePromptDescriptor {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub arguments: Vec<&'static str>,
    pub user_controlled: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ManagerVoiceToolDescriptor {
    pub id: &'static str,
    pub name: &'static str,
    pub method: &'static str,
    pub path: &'static str,
    pub description: &'static str,
    pub read_only: bool,
    pub mutating: bool,
    pub consent_required: bool,
    pub resource_uri_scopes: Vec<&'static str>,
}

pub async fn get_voice_descriptors() -> Json<ManagerVoiceDescriptorsResponse> {
    Json(ManagerVoiceDescriptorsResponse {
        schema_version: "manager-voice-descriptors.v1",
        transport: "rest",
        resources: vec![
            ManagerVoiceResourceDescriptor {
                id: "manager.context_snapshot",
                name: "Manager Context Snapshot",
                uri_template: Some(
                    "ah://manager/context-snapshot{?source,workspaceId,projectId,taskId,sessionId}",
                ),
                uri: None,
                description: "Policy-filtered manager context snapshot with stable resource URIs and redaction metadata.",
                source: "rest",
                consent_required: false,
            },
            ManagerVoiceResourceDescriptor {
                id: "voice.call_context",
                name: "Voice Call Context",
                uri_template: Some("ah://voice/calls/{callId}/context"),
                uri: None,
                description: "Live call lifecycle, transcript summary, backend ids, and assistant report context.",
                source: "voice-call",
                consent_required: false,
            },
            ManagerVoiceResourceDescriptor {
                id: "workspace.focus",
                name: "Workspace Focus",
                uri_template: Some("ah://workspaces/{workspaceId}"),
                uri: None,
                description: "Selected workspace and project focus metadata for manager orchestration.",
                source: "rest",
                consent_required: false,
            },
            ManagerVoiceResourceDescriptor {
                id: "project.focus",
                name: "Project Focus",
                uri_template: Some("ah://projects/{projectId}"),
                uri: None,
                description: "Selected project focus metadata for manager orchestration.",
                source: "rest",
                consent_required: false,
            },
            ManagerVoiceResourceDescriptor {
                id: "task.focus",
                name: "Task Focus",
                uri_template: Some("ah://tasks/{taskId}"),
                uri: None,
                description: "Current task, pending feedback, blockers, and recent activity references.",
                source: "rest",
                consent_required: false,
            },
            ManagerVoiceResourceDescriptor {
                id: "session.focus",
                name: "Session Focus",
                uri_template: Some("ah://sessions/{sessionId}"),
                uri: None,
                description: "Current or related session focus metadata for a task.",
                source: "rest",
                consent_required: false,
            },
            ManagerVoiceResourceDescriptor {
                id: "channel.thread_context",
                name: "Channel Thread Context",
                uri_template: Some("ah://channels/{channelType}/{channelId}/threads/{threadId}"),
                uri: None,
                description: "Communication-channel origin metadata and consent-filtered thread summary references.",
                source: "channel-adapter",
                consent_required: true,
            },
            ManagerVoiceResourceDescriptor {
                id: "surface.webui",
                name: "WebUI Surface",
                uri_template: Some("ah://webui/routes/{route}"),
                uri: None,
                description: "Current WebUI route, selection, focused artifact, and visible panel references.",
                source: "webui",
                consent_required: false,
            },
            ManagerVoiceResourceDescriptor {
                id: "surface.desktop",
                name: "Desktop Surface",
                uri_template: Some("ah://desktop/windows/{windowId}"),
                uri: None,
                description: "Active app/window metadata and user-approved screen or OCR summary references.",
                source: "desktop",
                consent_required: true,
            },
            ManagerVoiceResourceDescriptor {
                id: "task.context_files",
                name: "Task Context Files",
                uri_template: Some("ah://tasks/{taskId}/context-files/{name}"),
                uri: None,
                description: "Call-specific task context files used for bounded voice-manager context.",
                source: "context-files",
                consent_required: true,
            },
            ManagerVoiceResourceDescriptor {
                id: "task.memory_files",
                name: "Task Memory Files",
                uri_template: Some("ah://tasks/{taskId}/memory/{filename}"),
                uri: None,
                description: "Manager memory resources used for durable voice-assistant notes.",
                source: "memory",
                consent_required: true,
            },
        ],
        prompts: vec![
            ManagerVoicePromptDescriptor {
                id: "manager.voice.live_responder",
                name: "Live Manager Voice Responder",
                description: "Template for brief spoken replies, interruption handling, delegation, and consent-aware synthesis.",
                arguments: vec!["callId", "source", "locale", "contextResourceUris"],
                user_controlled: true,
            },
            ManagerVoicePromptDescriptor {
                id: "manager.thinking.objective",
                name: "Thinking Assistant Objective",
                description: "Template for bounded background assistant objectives, deadline, reporting cadence, and resource scope.",
                arguments: vec![
                    "callId",
                    "taskId",
                    "objective",
                    "deadlineMs",
                    "reportCadenceMs",
                ],
                user_controlled: true,
            },
            ManagerVoicePromptDescriptor {
                id: "manager.thinking.report",
                name: "Assistant Report",
                description: "Template for short ranked findings, blockers, next actions, and durable context updates.",
                arguments: vec![
                    "assistantId",
                    "status",
                    "summary",
                    "rankedFindings",
                    "blockers",
                    "nextActions",
                ],
                user_controlled: true,
            },
            ManagerVoicePromptDescriptor {
                id: "manager.intervention.consent_confirmation",
                name: "Intervention Consent And Confirmation",
                description: "Template for asking the user to approve or reject a proposed intervention with target, effect, and risk.",
                arguments: vec![
                    "assistantId",
                    "action",
                    "targetUri",
                    "rationale",
                    "riskLevel",
                ],
                user_controlled: true,
            },
        ],
        tools: vec![
            ManagerVoiceToolDescriptor {
                id: "manager.context_snapshot.fetch",
                name: "Fetch Manager Context Snapshot",
                method: "GET",
                path: "/api/v1/manager/context-snapshot",
                description: "Fetch policy-filtered context metadata without initializing audio, models, or task mutations.",
                read_only: true,
                mutating: false,
                consent_required: false,
                resource_uri_scopes: vec![
                    "ah://manager/context-snapshot",
                    "ah://manager/heartbeat",
                    "ah://workspaces/{workspaceId}",
                    "ah://workspaces/{workspaceId}/manager-heartbeat",
                    "ah://projects/{projectId}",
                    "ah://tasks/{taskId}",
                    "ah://sessions/{sessionId}",
                    "ah://webui/routes/{route}",
                    "ah://desktop/windows/{windowId}",
                    "ah://channels/{channelType}/{channelId}/threads/{threadId}",
                    "ah://tasks/{taskId}/context-files/{name}",
                    "ah://source-context/{key}",
                ],
            },
            ManagerVoiceToolDescriptor {
                id: "manager.thinking_assistant.spawn",
                name: "Spawn Thinking Assistant",
                method: "POST",
                path: "/api/v1/manager/thinking-assistants",
                description: "Launch a bounded background manager-thinking assistant for a live call objective.",
                read_only: false,
                mutating: true,
                consent_required: true,
                resource_uri_scopes: vec![
                    "ah://voice/calls/{callId}",
                    "ah://tasks/{taskId}",
                    "ah://tasks/{taskId}/context-files/{name}",
                    "ah://tasks/{taskId}/memory/{filename}",
                ],
            },
            ManagerVoiceToolDescriptor {
                id: "manager.thinking_assistant.report",
                name: "Post Assistant Report",
                method: "POST",
                path: "/api/v1/manager/thinking-assistants/{assistantId}/reports",
                description: "Post visible assistant findings and optional durable context or memory updates.",
                read_only: false,
                mutating: true,
                consent_required: false,
                resource_uri_scopes: vec![
                    "ah://voice/calls/{callId}",
                    "ah://manager/thinking-assistants/{assistantId}",
                    "ah://tasks/{taskId}/context-files/{name}",
                    "ah://tasks/{taskId}/memory/{filename}",
                ],
            },
            ManagerVoiceToolDescriptor {
                id: "manager.intervention.propose",
                name: "Propose Intervention",
                method: "POST",
                path: "/api/v1/manager/thinking-assistants/{assistantId}/interventions",
                description: "Record a proposed intervention or dry run so the live responder can ask for consent.",
                read_only: false,
                mutating: true,
                consent_required: false,
                resource_uri_scopes: vec![
                    "ah://manager/thinking-assistants/{assistantId}",
                    "ah://tasks/{taskId}",
                    "ah://sessions/{sessionId}",
                    "ah://tasks/{taskId}/context-files/{name}",
                ],
            },
            ManagerVoiceToolDescriptor {
                id: "manager.intervention.pause_task",
                name: "Pause Task Via Consented Intervention",
                method: "POST",
                path: "/api/v1/manager/thinking-assistants/{assistantId}/interventions",
                description: "Apply a consented pauseTask intervention to a task through the task pause lifecycle.",
                read_only: false,
                mutating: true,
                consent_required: true,
                resource_uri_scopes: vec!["ah://tasks/{taskId}"],
            },
        ],
    })
}

pub async fn spawn_thinking_assistant(
    Extension(tenant_ctx): Extension<TenantContext>,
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
        org_id: tenant_ctx.org_id().as_str().to_string(),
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
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(assistant_id): Path<String>,
) -> ServerResult<Json<ThinkingAssistantResponse>> {
    let assistant = state
        .manager_thinking_assistants
        .get_for_tenant(tenant_ctx.org_id().as_str(), &assistant_id)
        .await
        .ok_or_else(|| {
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
    let assistant = state
        .manager_thinking_assistants
        .get_for_tenant(tenant_ctx.org_id().as_str(), &assistant_id)
        .await
        .ok_or_else(|| {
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
        .append_report_for_tenant(tenant_ctx.org_id().as_str(), &assistant_id, report, now_ms)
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
    let assistant = state
        .manager_thinking_assistants
        .get_for_tenant(tenant_ctx.org_id().as_str(), &assistant_id)
        .await
        .ok_or_else(|| {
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
        .append_intervention_for_tenant(
            tenant_ctx.org_id().as_str(),
            &assistant_id,
            intervention.clone(),
            now,
        )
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
    let task = TaskStore::for_database(state.db.as_ref(), tenant_ctx)
        .get(&TaskId(task_id.to_string()))
        .await
        .map_err(|err| ServerError::Internal(format!("failed to load task: {err}")))?
        .ok_or_else(|| ServerError::TaskNotFound(task_id.to_string()))?;
    if (assistant.context_file_name.is_some() || assistant.memory_filename.is_some())
        && crate::hosted_workspace::served_by_executors(state)
    {
        // The report is appended to the task's context and memory files in
        // its workspace `.ah/`, which for a hosted task is on its executor.
        return persist_hosted_report_entry(state, tenant_ctx, assistant, request, now, &task)
            .await;
    }
    let workspace = task.workspace_path.ok_or_else(|| {
        ServerError::BadRequest(format!("Task {task_id} has no workspace path configured"))
    })?;
    let mut uris = Vec::new();
    let entry = report_entry(assistant, request, now)?;
    if let Some(name) = assistant.context_file_name.as_deref() {
        ContextFile::validate_name(name).map_err(ServerError::BadRequest)?;
        append_to_file(&workspace, format!(".ah/{name}.md"), &entry).await?;
        uris.push(format!("ah://tasks/{task_id}/context-files/{name}"));
    }
    if let Some(filename) = assistant.memory_filename.as_deref() {
        validate_memory_filename(filename)?;
        append_to_file(&workspace, format!(".ah/memory/{filename}"), &entry).await?;
        uris.push(format!("ah://tasks/{task_id}/memory/{filename}"));
    }
    Ok(uris)
}

/// [`persist_report_entry`] for a hosted task: the same appends, to the same
/// `.ah/` files, in the task's workspace on its executor.
async fn persist_hosted_report_entry(
    state: &AppState,
    tenant_ctx: &TenantContext,
    assistant: &ManagerThinkingAssistant,
    request: &ThinkingAssistantReportRequest,
    now: i64,
    task: &ah_local_db::TaskRecord,
) -> ServerResult<Vec<String>> {
    let task_id = task.id.0.as_str();
    if let Some(name) = assistant.context_file_name.as_deref() {
        ContextFile::validate_name(name).map_err(ServerError::BadRequest)?;
    }
    if let Some(filename) = assistant.memory_filename.as_deref() {
        validate_memory_filename(filename)?;
    }
    let workspace =
        crate::hosted_workspace::HostedWorkspace::for_task(state, tenant_ctx, task).await?;
    let mut uris = Vec::new();
    let entry = report_entry(assistant, request, now)?;
    let limit = ah_executor_control_proto::workspace::MAX_WORKSPACE_WRITE_BYTES;
    if let Some(name) = assistant.context_file_name.as_deref() {
        workspace
            .write(
                &format!(".ah/{name}.md"),
                entry.as_bytes(),
                true,
                None,
                limit,
            )
            .await?;
        uris.push(format!("ah://tasks/{task_id}/context-files/{name}"));
    }
    if let Some(filename) = assistant.memory_filename.as_deref() {
        workspace
            .write(
                &format!(".ah/memory/{filename}"),
                entry.as_bytes(),
                true,
                None,
                limit,
            )
            .await?;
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

/// Add `entry` to the file `relative` of the workspace on this server's disk
/// ([`WorkspaceFiles::append`]): no link leads to it.
async fn append_to_file(workspace: &str, relative: String, entry: &str) -> ServerResult<()> {
    let (workspace, entry) = (PathBuf::from(workspace), entry.to_string());
    crate::workspace_files::blocking(move || {
        WorkspaceFiles::open_or_make(&workspace)?.append(FsPath::new(&relative), entry.as_bytes())
    })
    .await
    .map_err(|err| ServerError::Internal(format!("failed to append to a report file: {err}")))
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A report goes into the workspace's own file, whatever links lie there.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_report_entry_goes_into_the_workspace() {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir().expect("folder");
        let workspace = temp.path().join("workspace");
        let name = workspace.to_str().expect("path").to_string();
        let append = |relative: &str| {
            let (name, relative) = (name.clone(), relative.to_string());
            async move { append_to_file(&name, relative, "entry\n").await }
        };
        for _ in 0..2 {
            append(".ah/memory/notes.md").await.expect("a new workspace, then a file");
        }
        let notes = workspace.join(".ah/memory/notes.md");
        assert_eq!(
            std::fs::read_to_string(&notes).expect("file"),
            "entry\nentry\n"
        );
        let outside = temp.path().join("outside.md");
        std::fs::write(&outside, "kept").expect("file");
        symlink(&outside, workspace.join(".ah/linked.md")).expect("link");
        symlink("memory/notes.md", workspace.join(".ah/inside.md")).expect("link");
        std::fs::rename(workspace.join(".ah/memory"), workspace.join(".ah/moved")).expect("move");
        symlink(temp.path(), workspace.join(".ah/memory")).expect("link");
        for relative in [
            ".ah/linked.md",
            ".ah/inside.md",
            ".ah/memory/outside.md",
            ".ah/memory/new.md",
        ] {
            assert!(append(relative).await.is_err(), "{relative}");
        }
        assert_eq!(std::fs::read_to_string(&outside).expect("file"), "kept");
        assert!(!temp.path().join("new.md").exists());
        let moved = std::fs::read_to_string(workspace.join(".ah/moved/notes.md")).expect("file");
        assert_eq!(moved, "entry\nentry\n");
    }
}
