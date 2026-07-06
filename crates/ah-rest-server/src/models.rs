// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Data models and business logic

use crate::ahr_events::AhrEventWriterRegistry;
use crate::auto_snapshot;
use ah_core::observed_events::ObservedEventTimeline;
use ah_domain_types::{AgentSoftware, AgentSoftwareBuild, LogLevel};
use ah_local_db::{
    Database, SessionRecord, SessionStore as DbSessionStore, TaskLaunchParamsRecord,
    TaskLaunchParamsStore as DbTaskStore, TenantContext, TenantId,
};
use ah_rest_api_contract::*;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use tokio::sync::broadcast;
use tracing::{debug, warn};

/// Check if a SessionEvent is a terminal status event (completed, failed, cancelled, stopped).
/// Used to trigger AHR writer finalization so all buffered events are flushed to disk.
fn is_terminal_status_event(event: &SessionEvent) -> bool {
    if let SessionEvent::Status(ref status_event) = event {
        matches!(
            status_event.status,
            SessionStatus::Completed
                | SessionStatus::Failed
                | SessionStatus::Cancelled
                | SessionStatus::Stopped
        )
    } else {
        false
    }
}

fn write_event_to_ahr(
    writers: Option<&Arc<AhrEventWriterRegistry>>,
    session_id: &str,
    event: &SessionEvent,
    event_idx: u32,
) {
    if let Some(writers) = writers {
        if let Err(e) = writers.write_event(session_id, event, event_idx) {
            warn!(
                session_id = %session_id,
                error = %e,
                "Failed to write event to AHR"
            );
        }

        // Flush (but don't finalize) the AHR writer when session reaches a
        // terminal state. This ensures all buffered events are written to disk
        // while still allowing late events (post-completion status transitions).
        // The writer will be finalized when the server shuts down or the
        // registry is dropped.
        if is_terminal_status_event(event) {
            debug!(session_id = %session_id, "Flushing AHR writer on terminal status");
            writers.flush_session(session_id);
        }
    }
}

/// Internal session model with additional fields
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InternalSession {
    pub session: Session,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub logs: Vec<LogEntry>,
    pub events: Vec<SessionEvent>,
    /// Observed event timeline for session forking support.
    ///
    /// This timeline accumulates events captured by the ShimEventAdapter when
    /// command tracing is enabled. It records tool executions and file modifications
    /// in a format suitable for session replay and forking.
    ///
    /// The timeline is populated by the TaskExecutor when command trace events
    /// are received from the CommandTraceBridge. It will be None if command tracing
    /// is not enabled for this session.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observed_timeline: Option<ObservedEventTimeline>,
    /// Fleet assignment for this session, when the originating task was
    /// created with a fleet configuration (M28).
    ///
    /// Populated by the task handler immediately after `assign_fleet`
    /// succeeds. `None` for single-host tasks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fleet_assignment: Option<ah_rest_api_contract::FleetAssignment>,
}

fn starting_point_snapshot_reference(id: &str) -> SnapshotReference {
    SnapshotReference {
        kind: "starting-point".to_string(),
        id: id.to_string(),
        content_id: String::new(),
    }
}

fn starting_point_selection_from_snapshot(
    snapshot: &SnapshotReference,
    fallback_reason: Option<String>,
) -> Option<StartingPointSelection> {
    let selected_artifact_identity =
        (!snapshot.content_id.is_empty()).then(|| snapshot.content_id.clone());
    match snapshot.kind.as_str() {
        "starting-point-image" => Some(StartingPointSelection::image_backed(
            snapshot.id.clone(),
            snapshot.content_id.clone(),
            fallback_reason,
        )),
        "starting-point" => Some(StartingPointSelection::filesystem(
            snapshot.id.clone(),
            selected_artifact_identity,
            fallback_reason,
        )),
        _ => None,
    }
}

fn starting_point_selection_kind_from_api_kind(kind: &StartingPointSelectionKind) -> &'static str {
    match kind {
        StartingPointSelectionKind::ImageBacked => "image-backed",
        StartingPointSelectionKind::Filesystem => "filesystem",
    }
}

fn starting_point_selection_kind_from_snapshot(snapshot: &SnapshotReference) -> Option<String> {
    match snapshot.kind.as_str() {
        "starting-point-image" => Some("image-backed".to_string()),
        "starting-point" => Some("filesystem".to_string()),
        _ => None,
    }
}

fn starting_point_selection_from_persisted_parts(
    starting_point_id: Option<&str>,
    selection_kind: Option<&str>,
    selected_artifact_identity: Option<&str>,
    fallback_reason: Option<&str>,
) -> Option<StartingPointSelection> {
    let starting_point_id = starting_point_id?;
    match selection_kind {
        Some("image-backed") => {
            return Some(StartingPointSelection::image_backed(
                starting_point_id,
                selected_artifact_identity.unwrap_or_default(),
                fallback_reason.map(ToString::to_string),
            ));
        }
        Some("filesystem") => {
            return Some(StartingPointSelection::filesystem(
                starting_point_id,
                None,
                fallback_reason.map(ToString::to_string),
            ));
        }
        Some(_) => return None,
        None => {}
    }

    if let Some(identity) = selected_artifact_identity.filter(|identity| !identity.is_empty()) {
        return Some(StartingPointSelection::image_backed(
            starting_point_id,
            identity,
            fallback_reason.map(ToString::to_string),
        ));
    }
    fallback_reason.map(|reason| {
        StartingPointSelection::filesystem(starting_point_id, None, Some(reason.to_string()))
    })
}

#[derive(Debug, Default)]
struct PersistedSessionRuntimeParts {
    runtime: Option<RuntimeConfig>,
    workspace: Option<WorkspaceInfo>,
    sandbox: Option<SandboxConfig>,
    tenant_id: Option<String>,
    project_id: Option<String>,
}

fn default_runtime_config() -> RuntimeConfig {
    RuntimeConfig {
        runtime_type: RuntimeType::Local,
        devcontainer_path: None,
        resources: None,
    }
}

fn persisted_runtime_config_json(session: &Session) -> String {
    let mut value =
        serde_json::to_value(&session.runtime).unwrap_or_else(|_| serde_json::json!({}));
    if let serde_json::Value::Object(map) = &mut value {
        map.insert(
            "runtime".to_string(),
            serde_json::to_value(&session.runtime).unwrap_or(serde_json::Value::Null),
        );
        map.insert(
            "workspace".to_string(),
            serde_json::to_value(&session.workspace).unwrap_or(serde_json::Value::Null),
        );
        if let Some(sandbox) = session.sandbox.as_ref() {
            map.insert(
                "sandbox".to_string(),
                serde_json::to_value(sandbox).unwrap_or(serde_json::Value::Null),
            );
        }
        if let Some(tenant_id) = session.tenant_id.as_ref() {
            map.insert("tenant_id".to_string(), serde_json::json!(tenant_id));
        }
        if let Some(project_id) = session.project_id.as_ref() {
            map.insert("project_id".to_string(), serde_json::json!(project_id));
        }
    }
    serde_json::to_string(&value)
        .unwrap_or_else(|_| serde_json::to_string(&session.runtime).unwrap_or_else(|_| "{}".into()))
}

fn parse_persisted_runtime_config(raw: Option<&str>) -> PersistedSessionRuntimeParts {
    let Some(raw) = raw else {
        return PersistedSessionRuntimeParts::default();
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(raw) else {
        return PersistedSessionRuntimeParts::default();
    };

    let runtime = value
        .get("runtime")
        .and_then(|runtime| serde_json::from_value::<RuntimeConfig>(runtime.clone()).ok())
        .or_else(|| serde_json::from_value::<RuntimeConfig>(value.clone()).ok());
    let workspace = value
        .get("workspace")
        .and_then(|workspace| serde_json::from_value::<WorkspaceInfo>(workspace.clone()).ok());
    let sandbox = value
        .get("sandbox")
        .and_then(|sandbox| serde_json::from_value::<SandboxConfig>(sandbox.clone()).ok());
    let tenant_id = value
        .get("tenant_id")
        .or_else(|| value.get("tenantId"))
        .and_then(|v| v.as_str())
        .map(ToString::to_string);
    let project_id = value
        .get("project_id")
        .or_else(|| value.get("projectId"))
        .and_then(|v| v.as_str())
        .map(ToString::to_string);

    PersistedSessionRuntimeParts {
        runtime,
        workspace,
        sandbox,
        tenant_id,
        project_id,
    }
}

fn parse_task_labels(raw: Option<&str>) -> HashMap<String, String> {
    let Some(raw) = raw else {
        return HashMap::new();
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return HashMap::new();
    }

    serde_json::from_str::<HashMap<String, String>>(trimmed).unwrap_or_else(|_| {
        let mut labels = HashMap::new();
        labels.insert("task".to_string(), raw.to_string());
        labels
    })
}

/// Session store interface
#[async_trait::async_trait]
pub trait SessionStore: Send + Sync {
    async fn create_session(&self, request: &CreateTaskRequest) -> anyhow::Result<Vec<String>>;
    async fn get_session(&self, session_id: &str) -> anyhow::Result<Option<InternalSession>>;
    async fn get_session_for_tenant(
        &self,
        session_id: &str,
        tenant_id: &str,
        allow_unscoped: bool,
    ) -> anyhow::Result<Option<InternalSession>> {
        Ok(self
            .get_session(session_id)
            .await?
            .filter(|session| session_matches_tenant(&session.session, tenant_id, allow_unscoped)))
    }
    async fn update_session(
        &self,
        session_id: &str,
        session: &InternalSession,
    ) -> anyhow::Result<()>;
    async fn insert_session(
        &self,
        session: InternalSession,
        task_id: Option<String>,
        launch_params: Option<TaskLaunchParamsRecord>,
    ) -> anyhow::Result<()> {
        let _ = (task_id, launch_params);
        self.update_session(&session.session.id, &session).await
    }
    /// Register a session that was already persisted by the HTTP handler.
    ///
    /// Some test stores are not backed by the SQL database but still provide
    /// live event broadcasters for SSE. This hook lets the REST create-session
    /// path seed those stores without asking database-backed stores to rewrite
    /// rows that have already been inserted under the request tenant context.
    async fn cache_persisted_session(
        &self,
        _session: InternalSession,
        _task_id: Option<String>,
    ) -> anyhow::Result<()> {
        Ok(())
    }
    /// Associate an already-created session with its task.
    ///
    /// Stores backed directly by the database already persist this relationship
    /// when the REST task handler inserts `SessionRecord`s. In-memory stores
    /// that keep their own indexes can override this to make task-scoped
    /// session listing match the database-backed behavior.
    async fn associate_session_with_task(
        &self,
        _session_id: &str,
        _task_id: &str,
    ) -> anyhow::Result<()> {
        Ok(())
    }
    async fn delete_session(&self, session_id: &str) -> anyhow::Result<()>;
    async fn list_sessions(&self, filters: &FilterQuery) -> anyhow::Result<Vec<Session>>;
    async fn list_sessions_for_tenant(
        &self,
        filters: &FilterQuery,
        tenant_id: &str,
        allow_unscoped: bool,
    ) -> anyhow::Result<Vec<Session>> {
        let mut filters = filters.clone();
        filters.tenant_id = None;
        let mut sessions = self.list_sessions(&filters).await?;
        sessions.retain(|session| session_matches_tenant(session, tenant_id, allow_unscoped));
        Ok(sessions)
    }
    async fn add_session_event(&self, session_id: &str, event: SessionEvent) -> anyhow::Result<()>;
    async fn add_session_log(&self, session_id: &str, log: LogEntry) -> anyhow::Result<()>;
    async fn get_session_logs(
        &self,
        session_id: &str,
        query: &LogQuery,
    ) -> anyhow::Result<Vec<LogEntry>>;
    async fn get_session_events(&self, session_id: &str) -> anyhow::Result<Vec<SessionEvent>>;

    /// Publish an already-persisted event to live subscribers without storing
    /// it again. Recording append uses this for remote executor uploads: the
    /// durable source is the uploaded AHR frame, while SSE/WebUI subscribers
    /// still need the decoded event immediately.
    async fn publish_session_event(
        &self,
        _session_id: &str,
        _event: SessionEvent,
    ) -> anyhow::Result<()> {
        Ok(())
    }

    /// Optional subscription for live session events (used by mock implementations).
    async fn subscribe_session_events(
        &self,
        _session_id: &str,
    ) -> Option<broadcast::Receiver<SessionEvent>> {
        None
    }

    /// Get the observed event timeline for a session (for session forking support).
    ///
    /// Returns the ObservedEventTimeline if command tracing is enabled and events
    /// have been recorded, otherwise returns None.
    async fn get_observed_timeline(
        &self,
        session_id: &str,
    ) -> anyhow::Result<Option<ObservedEventTimeline>> {
        // Default implementation returns None - stores that support timeline
        // tracking should override this
        let _ = session_id;
        Ok(None)
    }

    /// Update the observed event timeline for a session.
    ///
    /// Replaces the current timeline with the provided one. This is called by
    /// the TaskExecutor when processing events through the ShimEventAdapter.
    async fn set_observed_timeline(
        &self,
        session_id: &str,
        timeline: ObservedEventTimeline,
    ) -> anyhow::Result<()> {
        // Default implementation does nothing - stores that support timeline
        // tracking should override this
        let _ = (session_id, timeline);
        Ok(())
    }

    /// Register a parent-child session relationship.
    /// When the child session emits events, they will be automatically
    /// wrapped in SubAgent events and broadcast to the parent session.
    async fn register_parent_session(
        &self,
        child_session_id: &str,
        parent_session_id: &str,
    ) -> anyhow::Result<()> {
        let _ = (child_session_id, parent_session_id);
        Ok(())
    }
}

pub(crate) fn session_matches_tenant(
    session: &Session,
    tenant_id: &str,
    allow_unscoped: bool,
) -> bool {
    match session.tenant_id.as_deref() {
        Some(session_tenant_id)
            if allow_unscoped && is_legacy_unscoped_session_tenant(session_tenant_id) =>
        {
            true
        }
        Some(session_tenant_id) => session_tenant_id == tenant_id,
        None => allow_unscoped,
    }
}

fn is_legacy_unscoped_session_tenant(tenant_id: &str) -> bool {
    tenant_id == "default" || TenantId::new(tenant_id).is_err()
}

fn session_record_matches_status_filter(record: &SessionRecord, filters: &FilterQuery) -> bool {
    filters
        .status
        .as_ref()
        .is_none_or(|status_filter| record.status.eq_ignore_ascii_case(status_filter.as_str()))
}

/// In-memory session store implementation (for development/testing)
pub struct InMemorySessionStore {
    sessions: tokio::sync::RwLock<HashMap<String, InternalSession>>,
    broadcasters: tokio::sync::RwLock<HashMap<String, broadcast::Sender<SessionEvent>>>,
    /// Maps child_session_id -> parent_session_ids for event fan-out.
    parent_registry: tokio::sync::RwLock<HashMap<String, BTreeSet<String>>>,
    /// Optional AHR event writer for persisting events to AHR files.
    ahr_event_writers: Option<Arc<AhrEventWriterRegistry>>,
}

impl InMemorySessionStore {
    pub fn new() -> Self {
        Self {
            sessions: tokio::sync::RwLock::new(HashMap::new()),
            broadcasters: tokio::sync::RwLock::new(HashMap::new()),
            parent_registry: tokio::sync::RwLock::new(HashMap::new()),
            ahr_event_writers: None,
        }
    }

    /// Create a new in-memory session store with AHR event recording.
    pub fn with_ahr_writers(ahr_event_writers: Arc<AhrEventWriterRegistry>) -> Self {
        Self {
            sessions: tokio::sync::RwLock::new(HashMap::new()),
            broadcasters: tokio::sync::RwLock::new(HashMap::new()),
            parent_registry: tokio::sync::RwLock::new(HashMap::new()),
            ahr_event_writers: Some(ahr_event_writers),
        }
    }
}

impl Default for InMemorySessionStore {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait::async_trait]
impl SessionStore for InMemorySessionStore {
    async fn create_session(&self, request: &CreateTaskRequest) -> anyhow::Result<Vec<String>> {
        let mut session_ids = Vec::new();
        let now = Utc::now();
        let now_ms = now.timestamp_millis() as u64;

        for agent_config in &request.agents {
            // Create multiple sessions based on agent count
            for instance in 0..agent_config.count {
                let session_id = if request.agents.len() == 1 && agent_config.count == 1 {
                    // Single agent, single instance - use simple UUID
                    uuid::Uuid::new_v4().to_string()
                } else if agent_config.count == 1 {
                    // Single instance per agent - include agent index
                    let agent_index =
                        request.agents.iter().position(|a| a == agent_config).unwrap();
                    format!("{}-{}", uuid::Uuid::new_v4(), agent_index)
                } else {
                    // Multiple instances - include agent index and instance index
                    let agent_index =
                        request.agents.iter().position(|a| a == agent_config).unwrap();
                    format!("{}-{}-{}", uuid::Uuid::new_v4(), agent_index, instance)
                };

                let base_snapshot =
                    request.from_snapshot.as_deref().map(starting_point_snapshot_reference);
                let starting_point_selection = base_snapshot
                    .as_ref()
                    .and_then(|snapshot| starting_point_selection_from_snapshot(snapshot, None));
                let session = Session {
                    id: session_id.clone(),
                    tenant_id: request.tenant_id.clone(),
                    project_id: request.project_id.clone(),
                    task: TaskInfo {
                        prompt: request.prompt.clone(),
                        attachments: HashMap::new(),
                        labels: request.labels.clone(),
                    },
                    agent: agent_config.clone(),
                    runtime: request.runtime.clone(),
                    workspace: WorkspaceInfo {
                        // Use working_copy_mode from request, default to "isolated" if not specified
                        snapshot_provider: request
                            .working_copy_mode
                            .clone()
                            .unwrap_or_else(|| "isolated".to_string()),
                        mount_path: request
                            .workspace_path
                            .clone()
                            .unwrap_or_else(|| "/tmp/workspace".to_string()),
                        host: None,
                        devcontainer_details: None,
                    },
                    vcs: VcsInfo {
                        repo_url: request.repo.url.as_ref().map(|u| u.to_string()),
                        branch: request.repo.branch.clone(),
                        commit: request.repo.commit.clone(),
                    },
                    sandbox: request.sandbox.clone(),
                    llm_provider: request.llm_provider.clone(),
                    status: SessionStatus::Queued,
                    started_at: None,
                    ended_at: None,
                    parent_session_ids: request.parent_session_id.iter().cloned().collect(),
                    continues_from: None,
                    forked_from: None,
                    agentfs_branch_id: None,
                    base_snapshot,
                    starting_point_selection,
                    starting_point_fallback_reason: None,
                    head_snapshot: None,
                    links: SessionLinks {
                        self_link: format!("/api/v1/sessions/{}", session_id),
                        events: format!("/api/v1/sessions/{}/events", session_id),
                        logs: format!("/api/v1/sessions/{}/logs", session_id),
                    },
                };

                let status_event = SessionEvent::status(SessionStatus::Queued, now_ms);
                let internal_session = InternalSession {
                    session,
                    created_at: now,
                    updated_at: now,
                    logs: vec![],
                    events: vec![status_event.clone()],
                    observed_timeline: None, // Timeline is populated when command tracing is enabled
                    fleet_assignment: None,
                };

                let mut sessions = self.sessions.write().await;
                sessions.insert(session_id.clone(), internal_session);
                drop(sessions);

                let (tx, _) = broadcast::channel(128);
                tx.send(SessionEvent::status(SessionStatus::Queued, now_ms)).ok();
                self.broadcasters.write().await.insert(session_id.clone(), tx);
                write_event_to_ahr(
                    self.ahr_event_writers.as_ref(),
                    &session_id,
                    &status_event,
                    0,
                );

                session_ids.push(session_id.clone());
            }
        }

        Ok(session_ids)
    }

    async fn insert_session(
        &self,
        session: InternalSession,
        _task_id: Option<String>,
        _launch_params: Option<TaskLaunchParamsRecord>,
    ) -> anyhow::Result<()> {
        let session_id = session.session.id.clone();
        let mut sessions = self.sessions.write().await;
        sessions.insert(session_id.clone(), session.clone());
        drop(sessions);

        let (tx, _) = broadcast::channel(128);
        for (idx, event) in session.events.iter().enumerate() {
            let _ = tx.send(event.clone());
            write_event_to_ahr(
                self.ahr_event_writers.as_ref(),
                &session_id,
                event,
                idx as u32,
            );
        }
        self.broadcasters.write().await.insert(session_id, tx);
        Ok(())
    }

    async fn cache_persisted_session(
        &self,
        session: InternalSession,
        task_id: Option<String>,
    ) -> anyhow::Result<()> {
        self.insert_session(session, task_id, None).await
    }

    async fn get_session(&self, session_id: &str) -> anyhow::Result<Option<InternalSession>> {
        let sessions = self.sessions.read().await;
        Ok(sessions.get(session_id).cloned())
    }

    async fn update_session(
        &self,
        session_id: &str,
        session: &InternalSession,
    ) -> anyhow::Result<()> {
        let mut sessions = self.sessions.write().await;
        let previous = sessions.get(session_id).map(|existing| existing.session.status.clone());
        sessions.insert(session_id.to_string(), session.clone());
        drop(sessions);

        if let Some(prev_status) = previous {
            if prev_status != session.session.status {
                self.push_event(
                    session_id,
                    SessionEvent::status(
                        session.session.status.clone(),
                        Utc::now().timestamp_millis() as u64,
                    ),
                )
                .await?;
            }
        }
        Ok(())
    }

    async fn delete_session(&self, session_id: &str) -> anyhow::Result<()> {
        {
            let mut sessions = self.sessions.write().await;
            sessions.remove(session_id);
        }
        self.broadcasters.write().await.remove(session_id);
        self.parent_registry.write().await.retain(|child_id, parent_ids| {
            parent_ids.remove(session_id);
            child_id != session_id && !parent_ids.is_empty()
        });
        Ok(())
    }

    async fn list_sessions(&self, filters: &FilterQuery) -> anyhow::Result<Vec<Session>> {
        let sessions = self.sessions.read().await;

        let mut filtered: Vec<Session> = sessions
            .values()
            .filter(|session| {
                if let Some(status_filter) = &filters.status {
                    if &session.session.status.to_string().to_lowercase() != status_filter {
                        return false;
                    }
                }
                if let Some(project_id) = &filters.project_id {
                    if session.session.project_id.as_ref() != Some(project_id) {
                        return false;
                    }
                }
                if let Some(tenant_id) = &filters.tenant_id {
                    if session.session.tenant_id.as_ref() != Some(tenant_id) {
                        return false;
                    }
                }
                true
            })
            .map(|s| s.session.clone())
            .collect();

        // Sort by creation time (newest first)
        filtered.sort_by(|a, b| b.id.cmp(&a.id));

        Ok(filtered)
    }

    async fn add_session_event(&self, session_id: &str, event: SessionEvent) -> anyhow::Result<()> {
        self.push_event(session_id, event.clone()).await?;

        if auto_snapshot::should_snapshot(&event) {
            if let Some(session) = self.get_session(session_id).await? {
                match auto_snapshot::create_snapshot(&session.session, &event).await {
                    Ok(Some(diff_event)) => self.push_event(session_id, diff_event).await?,
                    Ok(None) => {}
                    Err(err) => {
                        warn!(error = %err, "auto snapshot creation failed");
                    }
                }
            }
        }

        Ok(())
    }

    async fn add_session_log(&self, _session_id: &str, log: LogEntry) -> anyhow::Result<()> {
        let mut sessions = self.sessions.write().await;
        let timestamp = log.ts.timestamp_millis() as u64;
        let level = map_log_level(log.level.clone());
        let message = log.message.clone();
        if let Some(session) = sessions.get_mut(_session_id) {
            session.logs.push(log.clone());
            session.updated_at = Utc::now();
        }
        drop(sessions);
        self.push_event(
            _session_id,
            SessionEvent::log(level, message, None, timestamp),
        )
        .await
    }

    async fn get_session_logs(
        &self,
        session_id: &str,
        _query: &LogQuery,
    ) -> anyhow::Result<Vec<LogEntry>> {
        let sessions = self.sessions.read().await;
        if let Some(session) = sessions.get(session_id) {
            Ok(session.logs.clone())
        } else {
            Ok(vec![])
        }
    }

    async fn get_session_events(&self, session_id: &str) -> anyhow::Result<Vec<SessionEvent>> {
        let sessions = self.sessions.read().await;
        if let Some(session) = sessions.get(session_id) {
            Ok(session.events.clone())
        } else {
            Ok(vec![])
        }
    }

    async fn publish_session_event(
        &self,
        session_id: &str,
        event: SessionEvent,
    ) -> anyhow::Result<()> {
        let (event_kind, tool_id) = classify_event_for_timing(&event);
        if let Some(tx) = self.broadcasters.read().await.get(session_id).cloned() {
            tracing::debug!(
                target: "ah_timing",
                stage = "rest_recording_broadcast",
                session_id = %session_id,
                event_kind = event_kind,
                tool_execution_id = tool_id.as_deref().unwrap_or(""),
                "REST session_store: broadcasting uploaded recording event"
            );
            let _ = tx.send(event.clone());
        }

        if !matches!(event, SessionEvent::SubAgent(_)) {
            let parent_ids = self.parent_registry.read().await.get(session_id).cloned();
            if let Some(parent_ids) = parent_ids {
                for parent_id in parent_ids {
                    let wrapped = SessionEvent::sub_agent(
                        session_id.to_string(),
                        parent_id.clone(),
                        serde_json::to_string(&event).unwrap_or_default(),
                        event.timestamp(),
                    );
                    let mut sessions = self.sessions.write().await;
                    let mut parent_event_idx = None;
                    if let Some(parent) = sessions.get_mut(&parent_id) {
                        parent_event_idx = Some(parent.events.len() as u32);
                        parent.events.push(wrapped.clone());
                        parent.updated_at = Utc::now();
                    }
                    drop(sessions);
                    if let Some(idx) = parent_event_idx {
                        write_event_to_ahr(
                            self.ahr_event_writers.as_ref(),
                            &parent_id,
                            &wrapped,
                            idx,
                        );
                    }
                    if let Some(tx) = self.broadcasters.read().await.get(&parent_id).cloned() {
                        let _ = tx.send(wrapped);
                    }
                }
            }
        }

        Ok(())
    }

    async fn subscribe_session_events(
        &self,
        session_id: &str,
    ) -> Option<broadcast::Receiver<SessionEvent>> {
        self.broadcasters.read().await.get(session_id).map(|tx| tx.subscribe())
    }

    async fn get_observed_timeline(
        &self,
        session_id: &str,
    ) -> anyhow::Result<Option<ObservedEventTimeline>> {
        let sessions = self.sessions.read().await;
        if let Some(session) = sessions.get(session_id) {
            Ok(session.observed_timeline.clone())
        } else {
            Ok(None)
        }
    }

    async fn set_observed_timeline(
        &self,
        session_id: &str,
        timeline: ObservedEventTimeline,
    ) -> anyhow::Result<()> {
        let mut sessions = self.sessions.write().await;
        if let Some(session) = sessions.get_mut(session_id) {
            session.observed_timeline = Some(timeline);
            session.updated_at = Utc::now();
        }
        Ok(())
    }

    async fn register_parent_session(
        &self,
        child_session_id: &str,
        parent_session_id: &str,
    ) -> anyhow::Result<()> {
        self.parent_registry
            .write()
            .await
            .entry(child_session_id.to_string())
            .or_default()
            .insert(parent_session_id.to_string());
        Ok(())
    }
}

impl InMemorySessionStore {
    async fn push_event(&self, session_id: &str, event: SessionEvent) -> anyhow::Result<()> {
        let (event_kind, tool_id) = classify_event_for_timing(&event);
        tracing::debug!(
            target: "ah_timing",
            stage = "rest_push",
            session_id = %session_id,
            event_kind = event_kind,
            tool_execution_id = tool_id.as_deref().unwrap_or(""),
            "REST session_store: push_event entered"
        );

        // Store event in child session
        let mut sessions = self.sessions.write().await;
        let event_idx = if let Some(session) = sessions.get_mut(session_id) {
            let idx = session.events.len() as u32;
            session.events.push(event.clone());
            session.updated_at = Utc::now();
            idx
        } else {
            0
        };
        drop(sessions);

        write_event_to_ahr(
            self.ahr_event_writers.as_ref(),
            session_id,
            &event,
            event_idx,
        );

        // Broadcast to child session subscribers
        if let Some(tx) = self.broadcasters.try_read().ok().and_then(|m| m.get(session_id).cloned())
        {
            tracing::debug!(
                target: "ah_timing",
                stage = "rest_broadcast",
                session_id = %session_id,
                event_kind = event_kind,
                tool_execution_id = tool_id.as_deref().unwrap_or(""),
                "REST session_store: broadcasting event to SSE subscribers"
            );
            let _ = tx.send(event.clone());
        }

        // Fan-out to parent session (if registered)
        // Don't fan out SubAgent events to avoid infinite recursion
        if !matches!(event, SessionEvent::SubAgent(_)) {
            let parent_ids = self.parent_registry.read().await.get(session_id).cloned();
            if let Some(parent_ids) = parent_ids {
                for parent_id in parent_ids {
                    let wrapped = SessionEvent::sub_agent(
                        session_id.to_string(),
                        parent_id.clone(),
                        serde_json::to_string(&event).unwrap_or_default(),
                        event.timestamp(),
                    );
                    // Store in parent's event list
                    let mut sessions = self.sessions.write().await;
                    let mut parent_event_idx = None;
                    if let Some(parent) = sessions.get_mut(&parent_id) {
                        parent_event_idx = Some(parent.events.len() as u32);
                        parent.events.push(wrapped.clone());
                        parent.updated_at = Utc::now();
                    }
                    drop(sessions);
                    if let Some(idx) = parent_event_idx {
                        write_event_to_ahr(
                            self.ahr_event_writers.as_ref(),
                            &parent_id,
                            &wrapped,
                            idx,
                        );
                    }
                    // Broadcast to parent's subscribers
                    if let Some(tx) =
                        self.broadcasters.try_read().ok().and_then(|m| m.get(&parent_id).cloned())
                    {
                        let _ = tx.send(wrapped);
                    }
                }
            }
        }

        Ok(())
    }
}

/// Classify a `SessionEvent` for the `ah_timing` instrumentation. Mirrors
/// `classify_session_event_for_timing` in `ah-tui/src/acp_client.rs`. We
/// keep them in lock-step so the cross-layer analyzer can pair events by
/// `(session_id, event_kind, tool_execution_id?)`.
fn classify_event_for_timing(event: &SessionEvent) -> (&'static str, Option<String>) {
    match event {
        SessionEvent::Status(_) => ("status", None),
        SessionEvent::ToolUse(tu) => (
            "tool_use",
            Some(String::from_utf8_lossy(&tu.tool_execution_id).to_string()),
        ),
        SessionEvent::ToolResult(tr) => (
            "tool_result",
            Some(String::from_utf8_lossy(&tr.tool_execution_id).to_string()),
        ),
        SessionEvent::FileRead(_) => ("file_read", None),
        SessionEvent::FileEdit(_) => ("file_edit", None),
        SessionEvent::Thought(_) => ("thought", None),
        SessionEvent::Log(_) => ("log", None),
        SessionEvent::UserInput(_) => ("user_input", None),
        _ => ("other", None),
    }
}

fn map_log_level(level: LogLevel) -> SessionLogLevel {
    match level {
        LogLevel::Debug => SessionLogLevel::Debug,
        LogLevel::Info => SessionLogLevel::Info,
        LogLevel::Warn => SessionLogLevel::Warn,
        LogLevel::Error => SessionLogLevel::Error,
        LogLevel::Trace => SessionLogLevel::Debug,
    }
}

/// Database-backed session store implementation
pub struct DatabaseSessionStore {
    db: Arc<Database>,
    events: tokio::sync::RwLock<HashMap<String, Vec<SessionEvent>>>,
    broadcasters: tokio::sync::RwLock<HashMap<String, broadcast::Sender<SessionEvent>>>,
    /// In-memory storage for observed event timelines (for session forking support).
    ///
    /// Note: Currently stored in-memory; future iterations may persist to database.
    observed_timelines: tokio::sync::RwLock<HashMap<String, ObservedEventTimeline>>,
    /// In-memory cache for sessions to preserve fields not stored in DB (e.g., working_copy_mode).
    ///
    /// The database schema doesn't store all Session fields (like working_copy_mode/snapshot_provider).
    /// This cache preserves the original values from session creation so that get_session returns
    /// the correct configuration rather than hardcoded defaults.
    sessions: tokio::sync::RwLock<HashMap<String, InternalSession>>,
    /// Maps child_session_id -> parent_session_ids for event fan-out.
    parent_registry: tokio::sync::RwLock<HashMap<String, BTreeSet<String>>>,
    /// Optional AHR event writer for persisting events to AHR files.
    ahr_event_writers: Option<Arc<AhrEventWriterRegistry>>,
}

impl DatabaseSessionStore {
    pub fn new(db: Arc<Database>) -> Self {
        Self {
            db,
            events: tokio::sync::RwLock::new(HashMap::new()),
            broadcasters: tokio::sync::RwLock::new(HashMap::new()),
            observed_timelines: tokio::sync::RwLock::new(HashMap::new()),
            sessions: tokio::sync::RwLock::new(HashMap::new()),
            parent_registry: tokio::sync::RwLock::new(HashMap::new()),
            ahr_event_writers: None,
        }
    }

    /// Create a new database session store with AHR event recording.
    pub fn with_ahr_writers(
        db: Arc<Database>,
        ahr_event_writers: Arc<AhrEventWriterRegistry>,
    ) -> Self {
        Self {
            db,
            events: tokio::sync::RwLock::new(HashMap::new()),
            broadcasters: tokio::sync::RwLock::new(HashMap::new()),
            observed_timelines: tokio::sync::RwLock::new(HashMap::new()),
            sessions: tokio::sync::RwLock::new(HashMap::new()),
            parent_registry: tokio::sync::RwLock::new(HashMap::new()),
            ahr_event_writers: Some(ahr_event_writers),
        }
    }

    /// Convert API contract SessionStatus to database string
    fn session_status_to_string(status: SessionStatus) -> String {
        match status {
            SessionStatus::Queued => "queued".to_string(),
            SessionStatus::Provisioning => "provisioning".to_string(),
            SessionStatus::Running => "running".to_string(),
            SessionStatus::Pausing => "pausing".to_string(),
            SessionStatus::Paused => "paused".to_string(),
            SessionStatus::Resuming => "resuming".to_string(),
            SessionStatus::Stopping => "stopping".to_string(),
            SessionStatus::Stopped => "stopped".to_string(),
            SessionStatus::Completed => "completed".to_string(),
            SessionStatus::Failed => "failed".to_string(),
            SessionStatus::Cancelled => "cancelled".to_string(),
        }
    }

    /// Convert database string to API contract SessionStatus
    fn string_to_session_status(s: &str) -> SessionStatus {
        match s {
            "queued" => SessionStatus::Queued,
            "provisioning" => SessionStatus::Provisioning,
            "running" => SessionStatus::Running,
            "pausing" => SessionStatus::Pausing,
            "paused" => SessionStatus::Paused,
            "resuming" => SessionStatus::Resuming,
            "stopping" => SessionStatus::Stopping,
            "stopped" => SessionStatus::Stopped,
            "completed" => SessionStatus::Completed,
            "failed" => SessionStatus::Failed,
            "cancelled" => SessionStatus::Cancelled,
            _ => SessionStatus::Queued, // Default fallback
        }
    }

    /// Convert InternalSession to SessionRecord for database storage
    fn internal_session_to_record(session: &InternalSession) -> SessionRecord {
        let starting_point_selection = session.session.starting_point_selection.as_ref();
        let base_snapshot = session.session.base_snapshot.as_ref();
        let base_snapshot_id = base_snapshot.map(|snapshot| snapshot.id.clone()).or_else(|| {
            starting_point_selection.map(|selection| selection.starting_point_id.clone())
        });
        let starting_point_selection_kind =
            base_snapshot.and_then(starting_point_selection_kind_from_snapshot).or_else(|| {
                starting_point_selection.map(|selection| {
                    starting_point_selection_kind_from_api_kind(&selection.kind).to_string()
                })
            });
        let starting_point_artifact_identity = base_snapshot
            .filter(|snapshot| snapshot.kind == "starting-point-image")
            .map(|snapshot| snapshot.content_id.clone())
            .filter(|content_id| !content_id.is_empty())
            .or_else(|| {
                starting_point_selection.and_then(|selection| {
                    (selection.kind == StartingPointSelectionKind::ImageBacked)
                        .then(|| selection.selected_artifact_identity.clone())
                        .flatten()
                })
            });
        let starting_point_fallback_reason =
            session.session.starting_point_fallback_reason.clone().or_else(|| {
                starting_point_selection.and_then(|selection| selection.fallback_reason.clone())
            });

        SessionRecord {
            id: session.session.id.clone(),
            task_id: None,                              // TODO: Link to parent task
            repo_id: None,                              // TODO: Implement repo lookup
            workspace_id: None,                         // TODO: Implement workspace lookup
            agent_id: None,                             // TODO: Implement agent lookup
            runtime_id: None,                           // TODO: Implement runtime lookup
            multiplexer_kind: Some("tmux".to_string()), // Default multiplexer
            mux_session: None,
            mux_window: None,
            pane_left: None,
            pane_right: None,
            pid_agent: None, // Will be set when process starts
            status: Self::session_status_to_string(session.session.status.clone()),
            log_path: None,       // Will be set when recording starts
            workspace_path: None, // Will be set when workspace is provisioned
            started_at: session.session.started_at.unwrap_or_else(Utc::now).to_rfc3339(),
            ended_at: session.session.ended_at.map(|dt| dt.to_rfc3339()),
            agent_config: Some(
                serde_json::to_string(&session.session.agent).unwrap_or("{}".to_string()),
            ),
            runtime_config: Some(persisted_runtime_config_json(&session.session)),
            parent_session_ids: Some(
                serde_json::to_string(&session.session.parent_session_ids)
                    .unwrap_or_else(|_| "[]".to_string()),
            ),
            continues_from: session.session.continues_from.clone(),
            forked_from_session_id: session
                .session
                .forked_from
                .as_ref()
                .map(|fork| fork.parent_session_id.clone()),
            forked_from_moment_id: session
                .session
                .forked_from
                .as_ref()
                .and_then(|fork| fork.moment_id.clone()),
            forked_from_snapshot_id: session
                .session
                .forked_from
                .as_ref()
                .map(|fork| fork.snapshot.id.clone()),
            agentfs_branch_id: session.session.agentfs_branch_id.clone(),
            base_snapshot_id,
            head_snapshot_id: session
                .session
                .head_snapshot
                .as_ref()
                .map(|snapshot| snapshot.id.clone()),
            starting_point_selection_kind,
            starting_point_artifact_identity,
            starting_point_fallback_reason,
        }
    }

    /// Convert SessionRecord to InternalSession
    fn record_to_internal_session(
        record: SessionRecord,
        task: Option<TaskLaunchParamsRecord>,
    ) -> InternalSession {
        let task_info = if let Some(ref task_record) = task {
            TaskInfo {
                prompt: task_record.prompt.clone(),
                attachments: HashMap::new(), // TODO: Implement attachments
                labels: parse_task_labels(task_record.labels.as_deref()),
            }
        } else {
            TaskInfo {
                prompt: "Unknown task".to_string(),
                attachments: HashMap::new(),
                labels: HashMap::new(),
            }
        };

        let persisted = parse_persisted_runtime_config(record.runtime_config.as_deref());
        let runtime = persisted.runtime.clone().unwrap_or_else(default_runtime_config);
        let workspace = persisted.workspace.clone().unwrap_or_else(|| WorkspaceInfo {
            snapshot_provider: "in_place".to_string(),
            mount_path: record.workspace_path.clone().unwrap_or("/tmp/workspace".to_string()),
            host: None,
            devcontainer_details: None,
        });

        let session_id = record.id.clone();
        let parent_session_ids = record
            .parent_session_ids
            .as_deref()
            .and_then(|value| serde_json::from_str::<Vec<String>>(value).ok())
            .unwrap_or_default();
        let fork_snapshot =
            record.forked_from_snapshot_id.as_ref().map(|snapshot_id| SnapshotReference {
                kind: "snapshot".to_string(),
                id: snapshot_id.clone(),
                content_id: String::new(),
            });
        let forked_from = match (record.forked_from_session_id.clone(), fork_snapshot.clone()) {
            (Some(parent_session_id), Some(snapshot)) => Some(SessionForkPoint {
                parent_session_id,
                moment_id: record.forked_from_moment_id.clone(),
                snapshot,
                branch_id: record.agentfs_branch_id.clone(),
            }),
            _ => None,
        };
        let starting_point_selection = starting_point_selection_from_persisted_parts(
            record.base_snapshot_id.as_deref(),
            record.starting_point_selection_kind.as_deref(),
            record.starting_point_artifact_identity.as_deref(),
            record.starting_point_fallback_reason.as_deref(),
        );
        let is_filesystem_starting_point = matches!(
            starting_point_selection.as_ref().map(|selection| &selection.kind),
            Some(StartingPointSelectionKind::Filesystem)
        );
        let is_image_backed_starting_point = matches!(
            starting_point_selection.as_ref().map(|selection| &selection.kind),
            Some(StartingPointSelectionKind::ImageBacked)
        );
        let base_snapshot = record.base_snapshot_id.as_ref().map(|snapshot_id| {
            if is_image_backed_starting_point {
                SnapshotReference {
                    kind: "starting-point-image".to_string(),
                    id: snapshot_id.clone(),
                    content_id: record.starting_point_artifact_identity.clone().unwrap_or_default(),
                }
            } else if is_filesystem_starting_point {
                SnapshotReference {
                    kind: "starting-point".to_string(),
                    id: snapshot_id.clone(),
                    content_id: String::new(),
                }
            } else {
                SnapshotReference {
                    kind: "snapshot".to_string(),
                    id: snapshot_id.clone(),
                    content_id: String::new(),
                }
            }
        });
        let head_snapshot = record.head_snapshot_id.as_ref().map(|snapshot_id| SnapshotReference {
            kind: "snapshot".to_string(),
            id: snapshot_id.clone(),
            content_id: String::new(),
        });
        InternalSession {
            session: Session {
                id: record.id,
                tenant_id: persisted.tenant_id,
                project_id: persisted.project_id,
                task: task_info,
                agent: record
                    .agent_config
                    .as_ref()
                    .and_then(|config| serde_json::from_str(config).ok())
                    .unwrap_or_else(|| ah_domain_types::AgentChoice {
                        agent: AgentSoftwareBuild {
                            software: AgentSoftware::Claude,
                            version: "latest".to_string(),
                        },
                        model: "sonnet".to_string(),
                        count: 1,
                        settings: HashMap::new(),
                        display_name: None,
                        acp_stdio_launch_command: None,
                    }),
                runtime,
                workspace,
                vcs: task
                    .as_ref()
                    .map(|task_record| VcsInfo {
                        repo_url: task_record.repo_url.clone(),
                        branch: task_record.branch.clone(),
                        commit: task_record.commit.clone(),
                    })
                    .unwrap_or_else(|| VcsInfo {
                        repo_url: None,
                        branch: None,
                        commit: None,
                    }),
                sandbox: persisted.sandbox,
                // TODO: Persist and retrieve llm_provider from database
                llm_provider: None,
                status: Self::string_to_session_status(&record.status),
                started_at: Some(
                    DateTime::parse_from_rfc3339(&record.started_at)
                        .unwrap_or_else(|_| Utc::now().into())
                        .into(),
                ),
                ended_at: record.ended_at.map(|s| {
                    DateTime::parse_from_rfc3339(&s).unwrap_or_else(|_| Utc::now().into()).into()
                }),
                parent_session_ids,
                continues_from: record.continues_from,
                forked_from,
                agentfs_branch_id: record.agentfs_branch_id,
                base_snapshot,
                starting_point_selection,
                starting_point_fallback_reason: record.starting_point_fallback_reason,
                head_snapshot,
                links: SessionLinks {
                    self_link: format!("/api/v1/sessions/{}", session_id),
                    events: format!("/api/v1/sessions/{}/events", session_id),
                    logs: format!("/api/v1/sessions/{}/logs", session_id),
                },
            },
            created_at: Utc::now(), // TODO: Track creation time
            updated_at: Utc::now(),
            logs: vec![],            // TODO: Implement log storage
            events: vec![],          // TODO: Implement event storage
            observed_timeline: None, // Timeline is populated when command tracing is enabled
            fleet_assignment: None,  // Populated by task handler when fleet config is provided
        }
    }

    fn tenant_context(tenant_id: &str) -> anyhow::Result<TenantContext> {
        let tenant_id =
            TenantId::new(tenant_id).map_err(|err| anyhow::anyhow!("invalid tenant id: {err}"))?;
        Ok(TenantContext::new(tenant_id))
    }

    async fn tenant_context_for_session_record(
        &self,
        session_id: &str,
        session: Option<&InternalSession>,
    ) -> anyhow::Result<TenantContext> {
        if let Some(tenant_id) = session.and_then(|session| session.session.tenant_id.as_deref()) {
            return Self::tenant_context(tenant_id);
        }

        let tenant_id = DbSessionStore::tenant_id_for_session(self.db.pool(), session_id).await?;

        match tenant_id {
            Some(tenant_id) => Self::tenant_context(&tenant_id),
            None => Ok(TenantContext::default()),
        }
    }

    async fn push_event(&self, session_id: &str, event: SessionEvent) -> anyhow::Result<()> {
        let (event_kind, tool_id) = classify_event_for_timing(&event);
        tracing::debug!(
            target: "ah_timing",
            stage = "rest_push",
            session_id = %session_id,
            event_kind = event_kind,
            tool_execution_id = tool_id.as_deref().unwrap_or(""),
            "REST DatabaseSessionStore: push_event entered"
        );
        tracing::debug!(
            session_id = %session_id,
            event = ?event,
            "DatabaseSessionStore: storing and broadcasting event"
        );

        let event_idx;
        {
            let mut events = self.events.write().await;
            let entry = events.entry(session_id.to_string()).or_default();
            event_idx = entry.len() as u32;
            entry.push(event.clone());
        }

        write_event_to_ahr(
            self.ahr_event_writers.as_ref(),
            session_id,
            &event,
            event_idx,
        );

        if let Some(sender) = self.broadcasters.read().await.get(session_id) {
            let receiver_count = sender.receiver_count();
            tracing::debug!(
                session_id = %session_id,
                receiver_count = receiver_count,
                "DatabaseSessionStore: broadcasting to receivers"
            );
            tracing::debug!(
                target: "ah_timing",
                stage = "rest_broadcast",
                session_id = %session_id,
                event_kind = event_kind,
                tool_execution_id = tool_id.as_deref().unwrap_or(""),
                "REST DatabaseSessionStore: broadcasting event to SSE subscribers"
            );
            let _ = sender.send(event.clone());
        } else {
            tracing::warn!(
                session_id = %session_id,
                "DatabaseSessionStore: no broadcaster found for session"
            );
        }

        // Fan-out to parent session (if registered). SubAgent events are not
        // fanned out again to avoid recursive wrapping.
        if !matches!(event, SessionEvent::SubAgent(_)) {
            let parent_ids = self.parent_registry.read().await.get(session_id).cloned();
            if let Some(parent_ids) = parent_ids {
                for parent_id in parent_ids {
                    let wrapped = SessionEvent::sub_agent(
                        session_id.to_string(),
                        parent_id.clone(),
                        serde_json::to_string(&event).unwrap_or_default(),
                        event.timestamp(),
                    );

                    let parent_event_idx;
                    {
                        let mut events = self.events.write().await;
                        let entry = events.entry(parent_id.clone()).or_default();
                        parent_event_idx = entry.len() as u32;
                        entry.push(wrapped.clone());
                    }

                    write_event_to_ahr(
                        self.ahr_event_writers.as_ref(),
                        &parent_id,
                        &wrapped,
                        parent_event_idx,
                    );

                    if let Some(sender) = self.broadcasters.read().await.get(&parent_id) {
                        let _ = sender.send(wrapped);
                    }
                }
            }
        }

        Ok(())
    }
}

#[async_trait::async_trait]
impl SessionStore for DatabaseSessionStore {
    async fn create_session(&self, request: &CreateTaskRequest) -> anyhow::Result<Vec<String>> {
        let mut session_ids = Vec::new();

        for agent_config in &request.agents {
            for instance in 0..agent_config.count {
                let session_id = if request.agents.len() == 1 && agent_config.count == 1 {
                    uuid::Uuid::new_v4().to_string()
                } else if agent_config.count == 1 {
                    let agent_index =
                        request.agents.iter().position(|a| a == agent_config).unwrap();
                    format!("{}-{}", uuid::Uuid::new_v4(), agent_index)
                } else {
                    let agent_index =
                        request.agents.iter().position(|a| a == agent_config).unwrap();
                    format!("{}-{}-{}", uuid::Uuid::new_v4(), agent_index, instance)
                };

                // IMPORTANT: Cache the session FIRST before DB insert.
                // This prevents a race condition where the executor's poll loop detects
                // the DB record (status=queued) before the cache is populated. If that
                // happens, get_session falls back to the DB which hardcodes snapshot_provider
                // as "git" instead of preserving the requested working_copy_mode.
                let now = Utc::now();
                let now_ms = now.timestamp_millis() as u64;
                let status_event = SessionEvent::status(SessionStatus::Queued, now_ms);
                let base_snapshot =
                    request.from_snapshot.as_deref().map(starting_point_snapshot_reference);
                let starting_point_selection = base_snapshot
                    .as_ref()
                    .and_then(|snapshot| starting_point_selection_from_snapshot(snapshot, None));
                let internal_session = InternalSession {
                    session: Session {
                        id: session_id.clone(),
                        tenant_id: request.tenant_id.clone(),
                        project_id: request.project_id.clone(),
                        task: TaskInfo {
                            prompt: request.prompt.clone(),
                            attachments: HashMap::new(),
                            labels: request.labels.clone(),
                        },
                        agent: agent_config.clone(),
                        runtime: request.runtime.clone(),
                        workspace: WorkspaceInfo {
                            // Use working_copy_mode from request, default to "isolated" if not specified
                            snapshot_provider: request
                                .working_copy_mode
                                .clone()
                                .unwrap_or_else(|| "isolated".to_string()),
                            mount_path: request
                                .workspace_path
                                .clone()
                                .unwrap_or_else(|| "/tmp/workspace".to_string()),
                            host: None,
                            devcontainer_details: None,
                        },
                        vcs: VcsInfo {
                            repo_url: request.repo.url.as_ref().map(|u| u.to_string()),
                            branch: request.repo.branch.clone(),
                            commit: request.repo.commit.clone(),
                        },
                        sandbox: request.sandbox.clone(),
                        llm_provider: request.llm_provider.clone(),
                        status: SessionStatus::Queued,
                        started_at: None,
                        ended_at: None,
                        parent_session_ids: request.parent_session_id.iter().cloned().collect(),
                        continues_from: None,
                        forked_from: None,
                        agentfs_branch_id: None,
                        base_snapshot,
                        starting_point_selection,
                        starting_point_fallback_reason: None,
                        head_snapshot: None,
                        links: SessionLinks {
                            self_link: format!("/api/v1/sessions/{}", session_id),
                            events: format!("/api/v1/sessions/{}/events", session_id),
                            logs: format!("/api/v1/sessions/{}/logs", session_id),
                        },
                    },
                    created_at: now,
                    updated_at: now,
                    logs: vec![],
                    events: vec![status_event.clone()],
                    observed_timeline: None,
                    fleet_assignment: None,
                };
                tracing::debug!(
                    session_id = %session_id,
                    snapshot_provider = %internal_session.session.workspace.snapshot_provider,
                    "create_session: caching session with snapshot_provider"
                );
                let runtime_config_json = persisted_runtime_config_json(&internal_session.session);
                self.sessions.write().await.insert(session_id.clone(), internal_session);

                // Seed per-session event history and broadcaster (in-memory)
                let (tx, _) = broadcast::channel(128);
                {
                    let mut events = self.events.write().await;
                    events.insert(session_id.clone(), vec![status_event.clone()]);
                }
                self.broadcasters.write().await.insert(session_id.clone(), tx);
                write_event_to_ahr(
                    self.ahr_event_writers.as_ref(),
                    &session_id,
                    &status_event,
                    0,
                );
                if let Some(sender) = self.broadcasters.read().await.get(&session_id) {
                    let _ = sender.send(status_event);
                }

                {
                    // DB writes scoped to avoid holding the connection across awaits
                    let tenant = ah_local_db::TenantContext::default();
                    let session_store = DbSessionStore::new(self.db.pool(), &tenant);
                    let task_store = DbTaskStore::new(self.db.pool(), &tenant);

                    let session_record = SessionRecord {
                        id: session_id.clone(),
                        task_id: None, // TODO: Link to parent task
                        repo_id: None,
                        workspace_id: None,
                        agent_id: None,
                        runtime_id: None,
                        multiplexer_kind: Some("tmux".to_string()),
                        mux_session: None,
                        mux_window: None,
                        pane_left: None,
                        pane_right: None,
                        pid_agent: None,
                        status: "queued".to_string(),
                        log_path: None,
                        workspace_path: None,
                        started_at: Utc::now().to_rfc3339(),
                        ended_at: None,
                        agent_config: Some(
                            serde_json::to_string(agent_config).unwrap_or("{}".to_string()),
                        ),
                        runtime_config: Some(runtime_config_json),
                        parent_session_ids: Some(
                            serde_json::to_string(
                                &request.parent_session_id.iter().cloned().collect::<Vec<_>>(),
                            )
                            .unwrap_or_else(|_| "[]".to_string()),
                        ),
                        continues_from: None,
                        forked_from_session_id: request.parent_session_id.clone(),
                        forked_from_moment_id: None,
                        forked_from_snapshot_id: None,
                        agentfs_branch_id: None,
                        base_snapshot_id: request.from_snapshot.clone(),
                        head_snapshot_id: None,
                        starting_point_selection_kind: request
                            .from_snapshot
                            .as_ref()
                            .map(|_| "filesystem".to_string()),
                        starting_point_artifact_identity: None,
                        starting_point_fallback_reason: None,
                    };
                    session_store.insert(&session_record).await?;

                    let task_launch_params = TaskLaunchParamsRecord {
                        id: 0, // Will be set by database
                        session_id: session_id.clone(),
                        prompt: request.prompt.clone(),
                        repo_url: request.repo.url.as_ref().map(|u| u.to_string()),
                        branch: request.repo.branch.clone(),
                        commit: request.repo.commit.clone(),
                        delivery: None, // TODO: Map delivery config
                        instances: None,
                        labels: if request.labels.is_empty() {
                            None
                        } else {
                            Some(
                                serde_json::to_string(&request.labels)
                                    .unwrap_or("default".to_string()),
                            )
                        },
                        browser_automation: 1, // Default enabled
                        browser_profile: None,
                        chatgpt_username: None,
                        codex_workspace: None,
                    };
                    task_store.insert(&task_launch_params).await?;
                }

                session_ids.push(session_id.clone());
            }
        }

        Ok(session_ids)
    }

    async fn insert_session(
        &self,
        session: InternalSession,
        task_id: Option<String>,
        launch_params: Option<TaskLaunchParamsRecord>,
    ) -> anyhow::Result<()> {
        let session_id = session.session.id.clone();
        self.sessions.write().await.insert(session_id.clone(), session.clone());

        let (tx, _) = broadcast::channel(128);
        for (idx, event) in session.events.iter().enumerate() {
            let _ = tx.send(event.clone());
            write_event_to_ahr(
                self.ahr_event_writers.as_ref(),
                &session_id,
                event,
                idx as u32,
            );
        }
        self.broadcasters.write().await.insert(session_id.clone(), tx);
        self.events.write().await.insert(session_id.clone(), session.events.clone());

        let tenant = ah_local_db::TenantContext::default();
        let session_store = DbSessionStore::new(self.db.pool(), &tenant);
        let task_store = DbTaskStore::new(self.db.pool(), &tenant);
        let mut record = Self::internal_session_to_record(&session);
        record.task_id = task_id;
        record.workspace_path = Some(session.session.workspace.mount_path.clone());
        session_store.insert(&record).await?;

        if let Some(mut launch_params) = launch_params {
            launch_params.session_id = session_id;
            task_store.insert(&launch_params).await?;
        }

        Ok(())
    }

    async fn cache_persisted_session(
        &self,
        session: InternalSession,
        _task_id: Option<String>,
    ) -> anyhow::Result<()> {
        let session_id = session.session.id.clone();
        self.sessions.write().await.insert(session_id.clone(), session.clone());

        let (tx, _) = broadcast::channel(128);
        for (idx, event) in session.events.iter().enumerate() {
            let _ = tx.send(event.clone());
            write_event_to_ahr(
                self.ahr_event_writers.as_ref(),
                &session_id,
                event,
                idx as u32,
            );
        }
        self.broadcasters.write().await.insert(session_id.clone(), tx);
        self.events.write().await.insert(session_id, session.events.clone());
        Ok(())
    }

    async fn get_session(&self, session_id: &str) -> anyhow::Result<Option<InternalSession>> {
        // Check in-memory cache first - this preserves fields not stored in DB
        // (e.g., working_copy_mode which becomes snapshot_provider).
        let cache = self.sessions.read().await;
        let cache_keys: Vec<_> = cache.keys().collect();
        tracing::debug!(
            session_id = %session_id,
            cache_size = cache.len(),
            cache_keys = ?cache_keys,
            "get_session: checking cache"
        );

        if let Some(cached_session) = cache.get(session_id) {
            let snapshot_provider = &cached_session.session.workspace.snapshot_provider;
            tracing::debug!(
                session_id = %session_id,
                snapshot_provider = %snapshot_provider,
                "get_session: CACHE HIT"
            );
            return Ok(Some(cached_session.clone()));
        }
        drop(cache);

        tracing::debug!(
            session_id = %session_id,
            "get_session: CACHE MISS - falling back to DB"
        );

        // Fall back to database for sessions created before this server instance
        let tenant = ah_local_db::TenantContext::default();
        let session_store = DbSessionStore::new(self.db.pool(), &tenant);
        let tenant = ah_local_db::TenantContext::default();
        let task_store = DbTaskStore::new(self.db.pool(), &tenant);

        if let Some(session_record) = session_store.get(session_id).await? {
            let task_record = task_store.get_by_session(session_id).await?;
            let internal_session = Self::record_to_internal_session(session_record, task_record);
            let snapshot_provider = &internal_session.session.workspace.snapshot_provider;
            tracing::debug!(
                session_id = %session_id,
                snapshot_provider = %snapshot_provider,
                "get_session: loaded from DB with snapshot_provider"
            );
            Ok(Some(internal_session))
        } else {
            Ok(None)
        }
    }

    async fn get_session_for_tenant(
        &self,
        session_id: &str,
        tenant_id: &str,
        allow_unscoped: bool,
    ) -> anyhow::Result<Option<InternalSession>> {
        let cache = self.sessions.read().await;
        if let Some(cached_session) = cache.get(session_id) {
            if session_matches_tenant(&cached_session.session, tenant_id, allow_unscoped) {
                return Ok(Some(cached_session.clone()));
            }
        }
        drop(cache);

        let tenant = Self::tenant_context(tenant_id)?;
        let session_store = DbSessionStore::new(self.db.pool(), &tenant);
        let task_store = DbTaskStore::new(self.db.pool(), &tenant);
        let Some(session_record) = session_store.get(session_id).await? else {
            return Ok(None);
        };
        let task_record = task_store.get_by_session(session_id).await?;
        let mut internal_session = Self::record_to_internal_session(session_record, task_record);
        internal_session.session.tenant_id = Some(tenant_id.to_string());
        Ok(Some(internal_session))
    }

    async fn update_session(
        &self,
        session_id: &str,
        session: &InternalSession,
    ) -> anyhow::Result<()> {
        let tenant = self.tenant_context_for_session_record(session_id, Some(session)).await?;

        // Update the in-memory cache
        let previous_status = {
            let mut sessions = self.sessions.write().await;
            let previous = sessions.get(session_id).map(|existing| existing.session.status.clone());
            sessions.insert(session_id.to_string(), session.clone());
            previous
        };

        let record = Self::internal_session_to_record(session);
        {
            let session_store = DbSessionStore::new(self.db.pool(), &tenant);
            let mut record = record;
            if let Some(existing) = session_store.get(session_id).await? {
                record.task_id = existing.task_id;
                record.repo_id = existing.repo_id;
                record.workspace_id = existing.workspace_id;
                record.agent_id = existing.agent_id;
                record.runtime_id = existing.runtime_id;
                record.multiplexer_kind = existing.multiplexer_kind;
                record.mux_session = existing.mux_session;
                record.mux_window = existing.mux_window;
                record.pane_left = existing.pane_left;
                record.pane_right = existing.pane_right;
                record.pid_agent = existing.pid_agent;
                record.log_path = existing.log_path;
                record.workspace_path = existing.workspace_path;
                if record.parent_session_ids.as_deref() == Some("[]") {
                    record.parent_session_ids = existing.parent_session_ids;
                }
                if record.continues_from.is_none() {
                    record.continues_from = existing.continues_from;
                }
                if record.forked_from_session_id.is_none() {
                    record.forked_from_session_id = existing.forked_from_session_id;
                }
                if record.forked_from_moment_id.is_none() {
                    record.forked_from_moment_id = existing.forked_from_moment_id;
                }
                if record.forked_from_snapshot_id.is_none() {
                    record.forked_from_snapshot_id = existing.forked_from_snapshot_id;
                }
                if record.agentfs_branch_id.is_none() {
                    record.agentfs_branch_id = existing.agentfs_branch_id;
                }
                if record.base_snapshot_id.is_none() {
                    record.base_snapshot_id = existing.base_snapshot_id;
                }
                if record.head_snapshot_id.is_none() {
                    record.head_snapshot_id = existing.head_snapshot_id;
                }
                if record.starting_point_artifact_identity.is_none() {
                    record.starting_point_artifact_identity =
                        existing.starting_point_artifact_identity;
                }
                if record.starting_point_fallback_reason.is_none() {
                    record.starting_point_fallback_reason = existing.starting_point_fallback_reason;
                }
            }
            session_store.update(&record).await?;
        }

        // If status changed, emit event
        if previous_status
            .as_ref()
            .is_some_and(|previous| previous != &session.session.status)
        {
            let evt = SessionEvent::status(
                session.session.status.clone(),
                Utc::now().timestamp_millis() as u64,
            );
            self.push_event(session_id, evt).await?;
        }

        Ok(())
    }

    async fn delete_session(&self, session_id: &str) -> anyhow::Result<()> {
        let removed_session = self.sessions.write().await.remove(session_id);
        self.broadcasters.write().await.remove(session_id);
        self.events.write().await.remove(session_id);
        self.observed_timelines.write().await.remove(session_id);
        self.parent_registry.write().await.retain(|child_id, parent_ids| {
            parent_ids.remove(session_id);
            child_id != session_id && !parent_ids.is_empty()
        });

        let tenant = self
            .tenant_context_for_session_record(session_id, removed_session.as_ref())
            .await?;
        let session_store = DbSessionStore::new(self.db.pool(), &tenant);
        session_store.delete(session_id).await?;
        Ok(())
    }

    async fn list_sessions(&self, filters: &FilterQuery) -> anyhow::Result<Vec<Session>> {
        // IMPORTANT: Check in-memory cache first to avoid race condition with create_session().
        //
        // Race condition: create_session() caches the session BEFORE inserting to DB.
        // If the executor's poll loop calls list_sessions() between these two operations,
        // reading only from DB would miss newly created sessions that are already in cache.
        //
        // Solution: Merge sessions from both cache and DB, preferring cache for sessions
        // that exist in both (since cache has the most up-to-date data).
        let cache = self.sessions.read().await;

        // When filtering by task_id, first get the set of session IDs belonging to
        // that task from the DB, then restrict both cache and DB lookups to that set.
        let task_session_ids: Option<std::collections::HashSet<String>> = if let Some(ref task_id) =
            filters.task_id
        {
            let tenant = ah_local_db::TenantContext::default();
            let session_store = DbSessionStore::new(self.db.pool(), &tenant);
            let records = session_store.list_by_task(&ah_local_db::TaskId(task_id.clone())).await?;
            Some(records.into_iter().map(|r| r.id).collect())
        } else {
            None
        };

        let mut sessions_map: std::collections::HashMap<String, Session> =
            std::collections::HashMap::new();

        // Add all cached sessions first (they have the most current data)
        for (id, internal) in cache.iter() {
            if let Some(ref allowed) = task_session_ids {
                if !allowed.contains(id) {
                    continue;
                }
            }
            sessions_map.insert(id.clone(), internal.session.clone());
        }

        // Only fall back to DB for sessions not in cache
        let tenant = ah_local_db::TenantContext::default();
        let session_store = DbSessionStore::new(self.db.pool(), &tenant);
        let task_store = DbTaskStore::new(self.db.pool(), &tenant);

        let session_records = if let Some(ref task_id) = filters.task_id {
            session_store.list_by_task(&ah_local_db::TaskId(task_id.clone())).await?
        } else if let Some(ref status) = filters.status {
            session_store.list_by_status(&status.to_lowercase()).await?
        } else {
            session_store.list().await?
        };

        let missing_records = session_records
            .into_iter()
            .filter(|record| {
                !sessions_map.contains_key(&record.id)
                    && session_record_matches_status_filter(record, filters)
            })
            .collect::<Vec<_>>();
        let missing_session_ids =
            missing_records.iter().map(|record| record.id.clone()).collect::<Vec<_>>();
        let task_records = task_store.list_by_sessions(&missing_session_ids).await?;

        for record in missing_records {
            let task_record = task_records.get(&record.id).cloned();
            let internal_session = Self::record_to_internal_session(record, task_record);
            sessions_map.insert(
                internal_session.session.id.clone(),
                internal_session.session,
            );
        }

        let mut sessions: Vec<Session> = sessions_map.into_values().collect();

        // Apply filters (simplified implementation)
        if let Some(status_filter) = &filters.status {
            sessions.retain(|s| s.status.to_string().to_lowercase() == *status_filter);
        }

        Ok(sessions)
    }

    async fn list_sessions_for_tenant(
        &self,
        filters: &FilterQuery,
        tenant_id: &str,
        allow_unscoped: bool,
    ) -> anyhow::Result<Vec<Session>> {
        let tenant = Self::tenant_context(tenant_id)?;
        let session_store = DbSessionStore::new(self.db.pool(), &tenant);
        let task_store = DbTaskStore::new(self.db.pool(), &tenant);

        let task_session_ids: Option<std::collections::HashSet<String>> = if let Some(ref task_id) =
            filters.task_id
        {
            let records = session_store.list_by_task(&ah_local_db::TaskId(task_id.clone())).await?;
            Some(records.into_iter().map(|record| record.id).collect())
        } else {
            None
        };

        let cache = self.sessions.read().await;
        let mut sessions_map: std::collections::HashMap<String, Session> =
            std::collections::HashMap::new();
        for (id, internal) in cache.iter() {
            if let Some(ref allowed) = task_session_ids {
                if !allowed.contains(id) {
                    continue;
                }
            }
            if session_matches_tenant(&internal.session, tenant_id, allow_unscoped) {
                sessions_map.insert(id.clone(), internal.session.clone());
            }
        }
        drop(cache);

        let session_records = if let Some(ref task_id) = filters.task_id {
            session_store.list_by_task(&ah_local_db::TaskId(task_id.clone())).await?
        } else if let Some(ref status) = filters.status {
            session_store.list_by_status(&status.to_lowercase()).await?
        } else {
            session_store.list().await?
        };

        let missing_records = session_records
            .into_iter()
            .filter(|record| {
                !sessions_map.contains_key(&record.id)
                    && session_record_matches_status_filter(record, filters)
            })
            .collect::<Vec<_>>();
        let missing_session_ids =
            missing_records.iter().map(|record| record.id.clone()).collect::<Vec<_>>();
        let task_records = task_store.list_by_sessions(&missing_session_ids).await?;

        for record in missing_records {
            let task_record = task_records.get(&record.id).cloned();
            let mut internal_session = Self::record_to_internal_session(record, task_record);
            internal_session.session.tenant_id = Some(tenant_id.to_string());
            sessions_map.insert(
                internal_session.session.id.clone(),
                internal_session.session,
            );
        }

        let mut sessions: Vec<Session> = sessions_map.into_values().collect();
        if let Some(status_filter) = &filters.status {
            sessions.retain(|session| session.status.to_string().to_lowercase() == *status_filter);
        }
        if let Some(project_id) = &filters.project_id {
            sessions.retain(|session| session.project_id.as_ref() == Some(project_id));
        }
        Ok(sessions)
    }

    async fn add_session_event(&self, session_id: &str, event: SessionEvent) -> anyhow::Result<()> {
        self.push_event(session_id, event.clone()).await?;

        // Spawn auto_snapshot in the background so it doesn't block the socket handler
        // from reading more events. This is critical because snapshot creation can be slow
        // and would otherwise cause events to be dropped when the task completes before
        // all events are processed.
        //
        // Note: We currently don't propagate the diff_event from background snapshots since
        // that would require cloning RwLock fields which isn't possible. The snapshot is
        // still created for recovery purposes, but diff events won't be broadcasted in real-time.
        // TODO: Refactor to use Arc<RwLock<...>> for fields to enable broadcasting diff events.
        if auto_snapshot::should_snapshot(&event) {
            let session_id = session_id.to_string();
            let event_clone = event.clone();
            if let Some(session) = self.get_session(&session_id).await? {
                tokio::spawn(async move {
                    match auto_snapshot::create_snapshot(&session.session, &event_clone).await {
                        Ok(_diff_event) => {
                            // Snapshot created successfully. diff_event is not broadcasted
                            // because we can't access the session store from the background task.
                        }
                        Err(err) => {
                            warn!(error = %err, "auto snapshot creation failed");
                        }
                    }
                });
            }
        }

        Ok(())
    }

    async fn add_session_log(&self, _session_id: &str, _log: LogEntry) -> anyhow::Result<()> {
        // TODO: Implement log storage in database
        Ok(())
    }

    async fn get_session_logs(
        &self,
        _session_id: &str,
        _query: &LogQuery,
    ) -> anyhow::Result<Vec<LogEntry>> {
        // TODO: Implement log retrieval from database
        Ok(vec![])
    }

    async fn get_session_events(&self, _session_id: &str) -> anyhow::Result<Vec<SessionEvent>> {
        let events = self.events.read().await;
        Ok(events.get(_session_id).cloned().unwrap_or_default())
    }

    async fn publish_session_event(
        &self,
        session_id: &str,
        event: SessionEvent,
    ) -> anyhow::Result<()> {
        let (event_kind, tool_id) = classify_event_for_timing(&event);
        if let Some(sender) = self.broadcasters.read().await.get(session_id) {
            tracing::debug!(
                target: "ah_timing",
                stage = "rest_recording_broadcast",
                session_id = %session_id,
                event_kind = event_kind,
                tool_execution_id = tool_id.as_deref().unwrap_or(""),
                "REST DatabaseSessionStore: broadcasting uploaded recording event"
            );
            let _ = sender.send(event.clone());
        }

        if !matches!(event, SessionEvent::SubAgent(_)) {
            let parent_ids = self.parent_registry.read().await.get(session_id).cloned();
            if let Some(parent_ids) = parent_ids {
                for parent_id in parent_ids {
                    let wrapped = SessionEvent::sub_agent(
                        session_id.to_string(),
                        parent_id.clone(),
                        serde_json::to_string(&event).unwrap_or_default(),
                        event.timestamp(),
                    );
                    let parent_event_idx;
                    {
                        let mut events = self.events.write().await;
                        let entry = events.entry(parent_id.clone()).or_default();
                        parent_event_idx = entry.len() as u32;
                        entry.push(wrapped.clone());
                    }
                    write_event_to_ahr(
                        self.ahr_event_writers.as_ref(),
                        &parent_id,
                        &wrapped,
                        parent_event_idx,
                    );
                    if let Some(sender) = self.broadcasters.read().await.get(&parent_id) {
                        let _ = sender.send(wrapped);
                    }
                }
            }
        }

        Ok(())
    }

    async fn subscribe_session_events(
        &self,
        session_id: &str,
    ) -> Option<broadcast::Receiver<SessionEvent>> {
        self.broadcasters.read().await.get(session_id).map(|tx| tx.subscribe())
    }

    async fn get_observed_timeline(
        &self,
        session_id: &str,
    ) -> anyhow::Result<Option<ObservedEventTimeline>> {
        let timelines = self.observed_timelines.read().await;
        Ok(timelines.get(session_id).cloned())
    }

    async fn set_observed_timeline(
        &self,
        session_id: &str,
        timeline: ObservedEventTimeline,
    ) -> anyhow::Result<()> {
        let mut timelines = self.observed_timelines.write().await;
        timelines.insert(session_id.to_string(), timeline);
        Ok(())
    }

    async fn register_parent_session(
        &self,
        child_session_id: &str,
        parent_session_id: &str,
    ) -> anyhow::Result<()> {
        self.parent_registry
            .write()
            .await
            .entry(child_session_id.to_string())
            .or_default()
            .insert(parent_session_id.to_string());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_core::EventStoragePolicy;
    use ah_local_db::Database;
    use std::{
        fs::{File, metadata},
        io::Write,
        path::{Path, PathBuf},
    };

    struct TestLog {
        path: PathBuf,
        file: File,
    }

    impl TestLog {
        fn new(name: &str) -> anyhow::Result<Self> {
            let path = std::env::temp_dir().join(format!(
                "ah-rest-models-{name}-{}.log",
                uuid::Uuid::new_v4()
            ));
            let file = File::create(&path)?;
            Ok(Self { path, file })
        }

        fn record(&mut self, message: impl AsRef<str>) -> anyhow::Result<()> {
            writeln!(self.file, "{}", message.as_ref())?;
            Ok(())
        }
    }

    impl Drop for TestLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                let bytes = metadata(&self.path).map(|meta| meta.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr(),
                    "test log available at {} ({} bytes)",
                    self.path.display(),
                    bytes
                );
            }
        }
    }

    fn test_request(parent_session_id: Option<String>) -> CreateTaskRequest {
        CreateTaskRequest {
            tenant_id: None,
            project_id: None,
            prompt: "verify event persistence".into(),
            repo: RepoConfig {
                mode: RepoMode::None,
                url: None,
                branch: None,
                commit: None,
            },
            runtime: RuntimeConfig {
                runtime_type: RuntimeType::Local,
                devcontainer_path: None,
                resources: None,
            },
            workspace: None,
            workspace_path: None,
            working_copy_mode: None,
            sandbox: None,
            secret_shielding: None,
            sudo: None,
            agents: vec![AgentChoice {
                agent: AgentSoftwareBuild {
                    software: AgentSoftware::Claude,
                    version: "latest".into(),
                },
                model: "sonnet".into(),
                count: 1,
                settings: HashMap::new(),
                display_name: None,
                acp_stdio_launch_command: None,
            }],
            llm_provider: None,
            statistics: None,
            delivery: None,
            output: OutputConfig::default(),
            task_executor: None,
            manager: None,
            labels: HashMap::new(),
            webhooks: vec![],
            fleet: None,
            from_snapshot: None,
            context_files: None,
            task_context_files: None,
            with_desktop: None,
            allow_desktop_sharing: false,
            parent_session_id,
        }
    }

    async fn recording_store(recordings_dir: &Path) -> anyhow::Result<DatabaseSessionStore> {
        let db = Arc::new(Database::open_in_memory().await?);
        let writers = Arc::new(AhrEventWriterRegistry::new(
            recordings_dir.to_path_buf(),
            EventStoragePolicy::AhrOnly,
        ));
        Ok(DatabaseSessionStore::with_ahr_writers(db, writers))
    }

    fn statuses(events: &[SessionEvent]) -> Vec<SessionStatus> {
        events
            .iter()
            .filter_map(|event| match event {
                SessionEvent::Status(status) => Some(status.status.clone()),
                _ => None,
            })
            .collect()
    }

    #[tokio::test]
    async fn database_store_preserves_from_snapshot_as_starting_point_base() -> anyhow::Result<()> {
        let db = Arc::new(Database::open_in_memory().await?);
        let store = DatabaseSessionStore::new(Arc::clone(&db));
        let mut request = test_request(None);
        request.from_snapshot = Some("clean".to_string());

        let session_id = store.create_session(&request).await?.pop().expect("session id");
        let cached = store.get_session(&session_id).await?.expect("cached session");
        let base = cached
            .session
            .base_snapshot
            .as_ref()
            .expect("fromSnapshot should be retained on the session");

        assert_eq!(base.kind, "starting-point");
        assert_eq!(base.id, "clean");

        let tenant = TenantContext::default();
        let db_store = DbSessionStore::new(db.pool(), &tenant);
        let record = db_store.get(&session_id).await?.expect("session record");
        assert_eq!(record.base_snapshot_id.as_deref(), Some("clean"));

        Ok(())
    }

    #[tokio::test]
    async fn database_store_round_trips_filesystem_starting_point_selection_after_cold_reload()
    -> anyhow::Result<()> {
        let mut log = TestLog::new("filesystem-starting-point-selection-cold-reload")?;
        let db = Arc::new(Database::open_in_memory().await?);
        let store = DatabaseSessionStore::new(Arc::clone(&db));
        let mut request = test_request(None);
        request.from_snapshot = Some("clean".to_string());

        let session_id = store.create_session(&request).await?.pop().expect("session id");
        log.record(format!(
            "created filesystem starting-point session {session_id}"
        ))?;

        let tenant = TenantContext::default();
        let db_store = DbSessionStore::new(db.pool(), &tenant);
        let record = db_store.get(&session_id).await?.expect("session record");
        assert_eq!(record.base_snapshot_id.as_deref(), Some("clean"));
        assert_eq!(
            record.starting_point_selection_kind.as_deref(),
            Some("filesystem"),
            "filesystem starting-point selection kind must be durable without artifact/fallback fields"
        );
        assert!(
            record.starting_point_artifact_identity.is_none(),
            "filesystem starting points should not invent image artifact metadata"
        );
        assert!(
            record.starting_point_fallback_reason.is_none(),
            "clean filesystem starts should not require a fallback reason to be identifiable"
        );

        let cold_store = DatabaseSessionStore::new(Arc::clone(&db));
        let restored = cold_store.get_session(&session_id).await?.expect("restored session");
        let base = restored
            .session
            .base_snapshot
            .as_ref()
            .expect("cold reload should preserve baseSnapshot");
        assert_eq!(base.kind, "starting-point");
        assert_eq!(base.id, "clean");
        assert_eq!(base.content_id, "");

        let selection = restored
            .session
            .starting_point_selection
            .as_ref()
            .expect("cold reload should preserve startingPointSelection");
        assert_eq!(selection.kind, StartingPointSelectionKind::Filesystem);
        assert_eq!(selection.starting_point_id, "clean");
        assert!(selection.selected_artifact_identity.is_none());
        assert!(selection.fallback_reason.is_none());

        let json = serde_json::to_value(&restored.session)?;
        assert_eq!(
            json.pointer("/baseSnapshot/kind").and_then(|value| value.as_str()),
            Some("starting-point"),
            "legacy baseSnapshot.kind should continue to identify filesystem starting points"
        );
        assert_eq!(
            json.pointer("/startingPointSelection/kind").and_then(|value| value.as_str()),
            Some("filesystem"),
            "REST Session JSON must expose first-class filesystem selection metadata"
        );
        assert!(
            json.pointer("/startingPointSelection/selectedArtifactIdentity").is_none(),
            "filesystem selections without artifacts should omit selectedArtifactIdentity"
        );
        assert!(
            json.pointer("/startingPointSelection/fallbackReason").is_none(),
            "clean filesystem selections should not require fallbackReason"
        );
        assert!(
            json.get("startingPointFallbackReason").is_none(),
            "legacy fallback field should remain absent when no fallback occurred"
        );

        Ok(())
    }

    #[tokio::test]
    async fn database_store_persists_starting_point_fallback_reason_to_rest_session()
    -> anyhow::Result<()> {
        let mut log = TestLog::new("starting-point-fallback-reason-rest-session")?;
        let db = Arc::new(Database::open_in_memory().await?);
        let store = DatabaseSessionStore::new(Arc::clone(&db));
        let reason = "no matching image-backed clean starting point artifact found; using filesystem snapshot selector";
        let mut request = test_request(None);
        request.from_snapshot = Some("clean".to_string());

        let session_id = store.create_session(&request).await?.pop().expect("session id");
        let mut cached = store.get_session(&session_id).await?.expect("cached session");
        cached.session.starting_point_fallback_reason = Some(reason.to_string());
        store.update_session(&session_id, &cached).await?;
        log.record(format!("persisted fallback reason for {session_id}"))?;

        let tenant = TenantContext::default();
        let db_store = DbSessionStore::new(db.pool(), &tenant);
        let record = db_store.get(&session_id).await?.expect("session record");
        assert_eq!(
            record.starting_point_selection_kind.as_deref(),
            Some("filesystem")
        );
        assert_eq!(
            record.starting_point_fallback_reason.as_deref(),
            Some(reason)
        );

        let cold_store = DatabaseSessionStore::new(Arc::clone(&db));
        let restored = cold_store.get_session(&session_id).await?.expect("restored session");
        assert_eq!(
            restored.session.starting_point_fallback_reason.as_deref(),
            Some(reason)
        );

        let json = serde_json::to_value(&restored.session)?;
        assert_eq!(
            json.get("startingPointFallbackReason").and_then(|value| value.as_str()),
            Some(reason),
            "REST Session JSON must expose the first-class fallback reason field"
        );
        assert_eq!(
            json.pointer("/startingPointSelection/kind").and_then(|value| value.as_str()),
            Some("filesystem"),
            "fallback-only persisted starting-point metadata should restore filesystem selection"
        );
        assert_eq!(
            json.pointer("/startingPointSelection/fallbackReason")
                .and_then(|value| value.as_str()),
            Some(reason),
            "REST Session JSON must expose fallback reason inside startingPointSelection"
        );

        Ok(())
    }

    #[tokio::test]
    async fn database_store_round_trips_starting_point_selection_to_rest_session_after_cold_reload()
    -> anyhow::Result<()> {
        let mut log = TestLog::new("starting-point-selection-rest-session-cold-reload")?;
        let db = Arc::new(Database::open_in_memory().await?);
        let store = DatabaseSessionStore::new(Arc::clone(&db));
        let starting_point_id = "sp-m64-image-selected";
        let selected_artifact_identity = "sp-artifact-sha256-m64-selected";
        let fallback_reason =
            "selected image artifact came from fallback clean starting-point resolution";

        let session_id =
            store.create_session(&test_request(None)).await?.pop().expect("session id");
        let mut cached = store.get_session(&session_id).await?.expect("cached session");
        cached.session.base_snapshot = Some(SnapshotReference {
            kind: "starting-point-image".to_string(),
            id: starting_point_id.to_string(),
            content_id: selected_artifact_identity.to_string(),
        });
        cached.session.starting_point_fallback_reason = Some(fallback_reason.to_string());
        store.update_session(&session_id, &cached).await?;
        log.record(format!(
            "persisted image-backed starting-point selection for {session_id}"
        ))?;

        let tenant = TenantContext::default();
        let db_store = DbSessionStore::new(db.pool(), &tenant);
        let record = db_store.get(&session_id).await?.expect("session record");
        assert_eq!(record.base_snapshot_id.as_deref(), Some(starting_point_id));
        assert_eq!(
            record.starting_point_selection_kind.as_deref(),
            Some("image-backed")
        );
        assert_eq!(
            record.starting_point_artifact_identity.as_deref(),
            Some(selected_artifact_identity)
        );
        assert_eq!(
            record.starting_point_fallback_reason.as_deref(),
            Some(fallback_reason)
        );

        let cold_store = DatabaseSessionStore::new(Arc::clone(&db));
        let restored = cold_store.get_session(&session_id).await?.expect("restored session");
        let selection = restored
            .session
            .starting_point_selection
            .as_ref()
            .expect("cold reload should restore starting-point selection metadata");
        assert_eq!(selection.kind, StartingPointSelectionKind::ImageBacked);
        assert_eq!(selection.starting_point_id, starting_point_id);
        assert_eq!(
            selection.selected_artifact_identity.as_deref(),
            Some(selected_artifact_identity)
        );
        assert_eq!(selection.fallback_reason.as_deref(), Some(fallback_reason));

        let json = serde_json::to_value(&restored.session)?;
        assert_eq!(
            json.pointer("/baseSnapshot/contentId").and_then(|value| value.as_str()),
            Some(selected_artifact_identity),
            "legacy baseSnapshot.contentId should remain backward compatible"
        );
        assert_eq!(
            json.get("startingPointFallbackReason").and_then(|value| value.as_str()),
            Some(fallback_reason),
            "legacy startingPointFallbackReason should remain backward compatible"
        );
        assert_eq!(
            json.pointer("/startingPointSelection/kind").and_then(|value| value.as_str()),
            Some("image-backed")
        );
        assert_eq!(
            json.pointer("/startingPointSelection/startingPointId")
                .and_then(|value| value.as_str()),
            Some(starting_point_id)
        );
        assert_eq!(
            json.pointer("/startingPointSelection/selectedArtifactIdentity")
                .and_then(|value| value.as_str()),
            Some(selected_artifact_identity)
        );
        assert_eq!(
            json.pointer("/startingPointSelection/fallbackReason")
                .and_then(|value| value.as_str()),
            Some(fallback_reason)
        );

        Ok(())
    }

    #[test]
    fn task_session_info_serializes_starting_point_selection_metadata() -> anyhow::Result<()> {
        let mut log = TestLog::new("task-session-info-starting-point-selection")?;
        let starting_point_id = "sp-m64-task-session";
        let selected_artifact_identity = "sp-artifact-sha256-task-session";
        let fallback_reason = "task session list preserved starting-point fallback metadata";
        let info = TaskSessionInfo {
            id: "session-with-starting-point-selection".to_string(),
            task_id: Some("task-with-starting-point-selection".to_string()),
            agent: Some("codex".to_string()),
            role: Some("implementation".to_string()),
            iteration: Some(1),
            status: "running".to_string(),
            started_at: "2026-07-04T09:00:00Z".to_string(),
            ended_at: None,
            parent_session_ids: Vec::new(),
            continues_from: None,
            forked_from: None,
            agentfs_branch_id: None,
            base_snapshot: Some(SnapshotReference {
                kind: "starting-point-image".to_string(),
                id: starting_point_id.to_string(),
                content_id: selected_artifact_identity.to_string(),
            }),
            starting_point_selection: Some(StartingPointSelection::image_backed(
                starting_point_id,
                selected_artifact_identity,
                Some(fallback_reason.to_string()),
            )),
            starting_point_fallback_reason: Some(fallback_reason.to_string()),
            head_snapshot: None,
            prompt: Some("verify task session selection metadata".to_string()),
            labels: HashMap::new(),
        };
        log.record("serialized TaskSessionInfo with startingPointSelection")?;

        let json = serde_json::to_value(&info)?;
        assert_eq!(
            json.pointer("/startingPointSelection/kind").and_then(|value| value.as_str()),
            Some("image-backed")
        );
        assert_eq!(
            json.pointer("/startingPointSelection/startingPointId")
                .and_then(|value| value.as_str()),
            Some(starting_point_id)
        );
        assert_eq!(
            json.pointer("/startingPointSelection/selectedArtifactIdentity")
                .and_then(|value| value.as_str()),
            Some(selected_artifact_identity)
        );
        assert_eq!(
            json.pointer("/startingPointSelection/fallbackReason")
                .and_then(|value| value.as_str()),
            Some(fallback_reason)
        );

        Ok(())
    }

    #[tokio::test]
    async fn database_store_db_fallback_preserves_vm_workspace_metadata() -> anyhow::Result<()> {
        let db = Arc::new(Database::open_in_memory().await?);
        let store = DatabaseSessionStore::new(Arc::clone(&db));
        let now = Utc::now();
        let session_id = "vm-session-devcontainer-db-fallback";
        let prompt = "validate devcontainer monitoring metadata";
        let image = "ah-linux-nixos-24.11-agent-harbor:startingpoint-test";
        let owner_url = "http://127.0.0.1:3001";
        let mut labels = HashMap::new();
        labels.insert("ah.owner_rest_base_url".to_string(), owner_url.to_string());
        labels.insert("review.focus".to_string(), "devcontainer".to_string());

        let internal = InternalSession {
            session: Session {
                id: session_id.to_string(),
                tenant_id: Some("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa".to_string()),
                project_id: Some("project-devcontainer".to_string()),
                task: TaskInfo {
                    prompt: prompt.to_string(),
                    attachments: HashMap::new(),
                    labels: labels.clone(),
                },
                agent: AgentChoice {
                    agent: AgentSoftwareBuild {
                        software: AgentSoftware::Claude,
                        version: "latest".to_string(),
                    },
                    model: "default".to_string(),
                    count: 1,
                    settings: HashMap::new(),
                    display_name: None,
                    acp_stdio_launch_command: None,
                },
                runtime: RuntimeConfig {
                    runtime_type: RuntimeType::Devcontainer,
                    devcontainer_path: Some(image.to_string()),
                    resources: None,
                },
                workspace: WorkspaceInfo {
                    snapshot_provider: "devcontainer".to_string(),
                    mount_path: "/home/agent/agent-harbor".to_string(),
                    host: Some(image.to_string()),
                    devcontainer_details: None,
                },
                vcs: VcsInfo {
                    repo_url: None,
                    branch: None,
                    commit: None,
                },
                sandbox: None,
                llm_provider: None,
                status: SessionStatus::Running,
                started_at: Some(now),
                ended_at: None,
                parent_session_ids: Vec::new(),
                continues_from: None,
                forked_from: None,
                agentfs_branch_id: None,
                base_snapshot: None,
                starting_point_selection: None,
                starting_point_fallback_reason: None,
                head_snapshot: None,
                links: SessionLinks {
                    self_link: format!("/api/v1/sessions/{session_id}"),
                    events: format!("/api/v1/sessions/{session_id}/events"),
                    logs: format!("/api/v1/sessions/{session_id}/logs"),
                },
            },
            created_at: now,
            updated_at: now,
            logs: Vec::new(),
            events: Vec::new(),
            observed_timeline: None,
            fleet_assignment: None,
        };
        let launch_params = TaskLaunchParamsRecord {
            id: 0,
            session_id: session_id.to_string(),
            prompt: prompt.to_string(),
            repo_url: None,
            branch: None,
            commit: None,
            delivery: None,
            instances: None,
            labels: Some(serde_json::to_string(&labels)?),
            browser_automation: 1,
            browser_profile: None,
            chatgpt_username: None,
            codex_workspace: None,
        };

        store.insert_session(internal, None, Some(launch_params)).await?;

        let fresh_store = DatabaseSessionStore::new(Arc::clone(&db));
        let loaded = fresh_store
            .get_session(session_id)
            .await?
            .expect("session should load from DB fallback");

        assert_eq!(loaded.session.task.prompt, prompt);
        assert_eq!(
            loaded.session.tenant_id.as_deref(),
            Some("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa")
        );
        assert_eq!(
            loaded.session.project_id.as_deref(),
            Some("project-devcontainer")
        );
        assert_eq!(
            loaded.session.runtime.runtime_type,
            RuntimeType::Devcontainer
        );
        assert_eq!(
            loaded.session.runtime.devcontainer_path.as_deref(),
            Some(image)
        );
        assert_eq!(loaded.session.workspace.snapshot_provider, "devcontainer");
        assert_eq!(
            loaded.session.workspace.mount_path,
            "/home/agent/agent-harbor"
        );
        assert_eq!(loaded.session.workspace.host.as_deref(), Some(image));
        assert_eq!(
            loaded.session.task.labels.get("ah.owner_rest_base_url").map(String::as_str),
            Some(owner_url)
        );
        assert_eq!(
            loaded.session.task.labels.get("review.focus").map(String::as_str),
            Some("devcontainer")
        );

        Ok(())
    }

    #[tokio::test]
    async fn database_store_list_sessions_for_tenant_filters_status_from_persisted_rows()
    -> anyhow::Result<()> {
        let mut log = TestLog::new("list-sessions-for-tenant-status-filter")?;
        let db = Arc::new(Database::open_in_memory().await?);
        let store = DatabaseSessionStore::new(Arc::clone(&db));

        let mut running_request = test_request(None);
        running_request.prompt = "running session prompt".to_string();
        let running_id =
            store.create_session(&running_request).await?.pop().expect("running session id");
        let mut running =
            store.get_session(&running_id).await?.expect("running session should be cached");
        running.session.status = SessionStatus::Running;
        store.update_session(&running_id, &running).await?;
        log.record(format!("created running session {running_id}"))?;

        let mut stopped_request = test_request(None);
        stopped_request.prompt = "stopped session prompt".to_string();
        let stopped_id =
            store.create_session(&stopped_request).await?.pop().expect("stopped session id");
        let mut stopped =
            store.get_session(&stopped_id).await?.expect("stopped session should be cached");
        stopped.session.status = SessionStatus::Stopped;
        store.update_session(&stopped_id, &stopped).await?;
        log.record(format!("marked session {stopped_id} stopped"))?;

        let fresh_store = DatabaseSessionStore::new(Arc::clone(&db));
        let filters = FilterQuery {
            status: Some("running".to_string()),
            ..FilterQuery::default()
        };
        let tenant = TenantContext::default();
        let sessions = fresh_store
            .list_sessions_for_tenant(&filters, tenant.tenant_id().as_str(), false)
            .await?;

        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].id, running_id);
        assert_eq!(sessions[0].task.prompt, "running session prompt");
        assert_eq!(sessions[0].status, SessionStatus::Running);
        assert_ne!(sessions[0].id, stopped_id);

        Ok(())
    }

    #[tokio::test]
    async fn database_store_persists_initial_and_updated_status_events_to_ahr() -> anyhow::Result<()>
    {
        let tmp = tempfile::tempdir()?;
        let store = recording_store(tmp.path()).await?;
        let session_id =
            store.create_session(&test_request(None)).await?.pop().expect("session id");

        let events_path = crate::ahr_events::events_ahr_path(tmp.path(), &session_id);
        let events = crate::ahr_events::reconstruct_session_events(&events_path)?;
        assert_eq!(statuses(&events), vec![SessionStatus::Queued]);

        let mut session = store.get_session(&session_id).await?.expect("cached session");
        session.session.status = SessionStatus::Running;
        store.update_session(&session_id, &session).await?;

        let mut session = store.get_session(&session_id).await?.expect("cached session");
        session.session.status = SessionStatus::Completed;
        store.update_session(&session_id, &session).await?;

        let events = crate::ahr_events::reconstruct_session_events(&events_path)?;
        assert_eq!(
            statuses(&events),
            vec![
                SessionStatus::Queued,
                SessionStatus::Running,
                SessionStatus::Completed
            ]
        );

        Ok(())
    }

    #[tokio::test]
    async fn database_store_delete_session_removes_cached_tenant_session() -> anyhow::Result<()> {
        let mut log = TestLog::new("delete-session-removes-cached-tenant-session")?;
        let db = Arc::new(Database::open_in_memory().await?);
        let store = DatabaseSessionStore::new(Arc::clone(&db));
        let tenant_id = "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa";

        let mut request = test_request(None);
        request.tenant_id = Some(tenant_id.to_string());
        let session_id = store.create_session(&request).await?.pop().expect("session id");
        log.record(format!("created tenant session {session_id}"))?;

        let cached = store.get_session(&session_id).await?.expect("session should be cached");
        assert_eq!(cached.session.tenant_id.as_deref(), Some(tenant_id));

        let tenant_ctx = TenantContext::new(TenantId::new(tenant_id)?);
        let db_session_store = DbSessionStore::new(db.pool(), &tenant_ctx);
        let mut record = DatabaseSessionStore::internal_session_to_record(&cached);
        record.workspace_path = Some(cached.session.workspace.mount_path.clone());
        db_session_store.insert(&record).await?;
        assert!(
            store.get_session_for_tenant(&session_id, tenant_id, false).await?.is_some(),
            "tenant should be able to read the session before deletion"
        );

        store.delete_session(&session_id).await?;

        assert!(
            store.get_session_for_tenant(&session_id, tenant_id, false).await?.is_none(),
            "deleted tenant session must not remain reachable from the in-memory cache"
        );
        assert!(
            db_session_store.get(&session_id).await?.is_none(),
            "deleted tenant session must not remain in tenant-scoped DB rows"
        );

        Ok(())
    }

    #[tokio::test]
    async fn database_store_persists_parent_fanout_events_to_ahr() -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        let store = recording_store(tmp.path()).await?;
        let parent_id = store
            .create_session(&test_request(None))
            .await?
            .pop()
            .expect("parent session id");
        let child_id = store
            .create_session(&test_request(Some(parent_id.clone())))
            .await?
            .pop()
            .expect("child session id");
        store.register_parent_session(&child_id, &parent_id).await?;

        store
            .add_session_event(
                &child_id,
                SessionEvent::log(SessionLogLevel::Info, "child log event".into(), None, 42),
            )
            .await?;

        let child_events = crate::ahr_events::reconstruct_session_events(
            &crate::ahr_events::events_ahr_path(tmp.path(), &child_id),
        )?;
        assert!(
            child_events.iter().any(|event| matches!(event, SessionEvent::Log(_))),
            "child AHR should contain the original log event: {child_events:?}"
        );

        let parent_events = crate::ahr_events::reconstruct_session_events(
            &crate::ahr_events::events_ahr_path(tmp.path(), &parent_id),
        )?;
        assert!(
            parent_events.iter().any(|event| matches!(event, SessionEvent::SubAgent(_))),
            "parent AHR should contain the fanned-out SubAgent event: {parent_events:?}"
        );

        Ok(())
    }

    #[tokio::test]
    async fn database_store_persists_published_parent_fanout_events_to_history_and_ahr()
    -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        let store = recording_store(tmp.path()).await?;
        let parent_id = store
            .create_session(&test_request(None))
            .await?
            .pop()
            .expect("parent session id");
        let child_id = store
            .create_session(&test_request(Some(parent_id.clone())))
            .await?
            .pop()
            .expect("child session id");
        store.register_parent_session(&child_id, &parent_id).await?;

        store
            .publish_session_event(
                &child_id,
                SessionEvent::log(
                    SessionLogLevel::Info,
                    "published child recording event".into(),
                    None,
                    43,
                ),
            )
            .await?;

        let parent_history = store.get_session_events(&parent_id).await?;
        assert!(
            parent_history.iter().any(|event| matches!(
                event,
                SessionEvent::SubAgent(sub_agent)
                    if sub_agent.sub_agent_id == child_id.as_bytes()
                        && sub_agent.parent_session_id == parent_id.as_bytes()
            )),
            "published child events must be durable in parent history: {parent_history:?}"
        );

        let parent_events = crate::ahr_events::reconstruct_session_events(
            &crate::ahr_events::events_ahr_path(tmp.path(), &parent_id),
        )?;
        assert!(
            parent_events.iter().any(|event| matches!(event, SessionEvent::SubAgent(_))),
            "published child events must be durable in parent AHR: {parent_events:?}"
        );

        Ok(())
    }

    #[tokio::test]
    async fn database_store_delete_preserves_remaining_parent_fanout() -> anyhow::Result<()> {
        let mut log = TestLog::new("delete-preserves-remaining-parent-fanout")?;
        let tmp = tempfile::tempdir()?;
        let store = recording_store(tmp.path()).await?;
        let deleted_parent_id = store
            .create_session(&test_request(None))
            .await?
            .pop()
            .expect("deleted parent id");
        let retained_parent_id = store
            .create_session(&test_request(None))
            .await?
            .pop()
            .expect("retained parent id");
        let child_id = store.create_session(&test_request(None)).await?.pop().expect("child id");
        store.register_parent_session(&child_id, &deleted_parent_id).await?;
        store.register_parent_session(&child_id, &retained_parent_id).await?;
        log.record(format!(
            "child={child_id} deleted_parent={deleted_parent_id} retained_parent={retained_parent_id}"
        ))?;

        store.delete_session(&deleted_parent_id).await?;

        store
            .add_session_event(
                &child_id,
                SessionEvent::log(
                    SessionLogLevel::Info,
                    "child log after deleting one parent".into(),
                    None,
                    84,
                ),
            )
            .await?;

        let retained_parent_events = store.get_session_events(&retained_parent_id).await?;
        assert!(
            retained_parent_events.iter().any(|event| matches!(
                event,
                SessionEvent::SubAgent(sub_agent)
                    if sub_agent.sub_agent_id == child_id.as_bytes()
                        && sub_agent.parent_session_id == retained_parent_id.as_bytes()
            )),
            "deleting one parent must not remove fan-out to remaining parents: {retained_parent_events:?}"
        );

        Ok(())
    }
}
