// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Server state management

use crate::{
    agentfs_snapshots::AgentFsSnapshotManager,
    ahr_events::AhrEventWriterRegistry,
    config::ServerConfig,
    dependencies::{ConversationPdfRenderer, TaskController},
    fleet_assignment::DynamicHostRegistry,
    models::SessionStore,
    sandbox_defaults::SandboxHostCapacityProvider,
    sdk_auth::SdkTokenIssuer,
    tray_metrics::TokenRateAggregator,
};
use ah_domain_types::AgentCatalog;
use ah_local_db::Database;
use ah_rest_api_contract::{ContextFile, EditorWindowFocusEvent, EditorWindowInfo};
use ah_starting_point::StartingPointProvider;
use chrono::Utc;
use std::path::Path;
use std::sync::Arc;
use std::{collections::HashMap, time::Instant};
use tokio::sync::{Mutex, RwLock, broadcast};

/// In-memory registry of task-associated context files declared at task
/// creation time via `CreateTaskRequest.taskContextFiles`.
///
/// The daemon stores the registered list per task ID. The
/// `/api/v1/tasks/{taskId}/context-files` endpoints read from this registry
/// (merged with auto-discovered entries under `<workspace>/.ah/`).
///
/// Thread-safe; readers do not block each other.
#[derive(Default)]
pub struct TaskContextFileRegistry {
    inner: RwLock<HashMap<String, Vec<ContextFile>>>,
}

impl TaskContextFileRegistry {
    /// Construct a new empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Register the list of context files for a task. Replaces any
    /// previously registered list for the same task ID. An empty `files`
    /// vector clears the entry.
    pub async fn register(&self, task_id: &str, files: Vec<ContextFile>) {
        let mut guard = self.inner.write().await;
        if files.is_empty() {
            guard.remove(task_id);
        } else {
            guard.insert(task_id.to_string(), files);
        }
    }

    /// Fetch the registered list for a task, or `None` if no list was
    /// registered. Returns a clone so callers don't hold the lock.
    pub async fn get(&self, task_id: &str) -> Option<Vec<ContextFile>> {
        let guard = self.inner.read().await;
        guard.get(task_id).cloned()
    }

    /// Drop the registered list for a task. Returns true if an entry was
    /// removed.
    pub async fn remove(&self, task_id: &str) -> bool {
        let mut guard = self.inner.write().await;
        guard.remove(task_id).is_some()
    }
}

#[derive(Clone)]
struct RegisteredEditorWindow {
    info: EditorWindowInfo,
    focus_tx: broadcast::Sender<EditorWindowFocusEvent>,
}

/// Tenant-scoped in-memory broker for editor window focus requests.
///
/// Editor integrations register their current root path and subscribe to their
/// own window's event stream. Other windows can then request focus by ID without
/// needing direct process or OS-window access.
#[derive(Default)]
pub struct EditorWindowRegistry {
    inner: RwLock<HashMap<String, HashMap<String, RegisteredEditorWindow>>>,
}

impl EditorWindowRegistry {
    /// Construct a new empty editor window registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Register or refresh one editor window for a tenant.
    pub async fn register(
        &self,
        tenant_id: &str,
        window_id: &str,
        root_branch_path: &str,
        editor: &str,
        label: Option<String>,
    ) -> Result<EditorWindowInfo, String> {
        let window_id = window_id.trim();
        if window_id.is_empty() {
            return Err("window id cannot be empty".to_string());
        }
        let root_branch_path = root_branch_path.trim();
        if root_branch_path.is_empty() {
            return Err("rootBranchPath cannot be empty".to_string());
        }
        if !Path::new(root_branch_path).is_absolute() {
            return Err(format!(
                "rootBranchPath '{}' must be an absolute path",
                root_branch_path
            ));
        }
        let editor = editor.trim();
        if editor.is_empty() {
            return Err("editor cannot be empty".to_string());
        }

        let now = Utc::now();
        let mut guard = self.inner.write().await;
        let tenant_windows = guard.entry(tenant_id.to_string()).or_default();
        let (registered_at, focus_tx) = tenant_windows
            .get(window_id)
            .map(|existing| (existing.info.registered_at, existing.focus_tx.clone()))
            .unwrap_or_else(|| {
                let (tx, _rx) = broadcast::channel(32);
                (now, tx)
            });

        let info = EditorWindowInfo {
            id: window_id.to_string(),
            root_branch_path: root_branch_path.to_string(),
            editor: editor.to_string(),
            label,
            registered_at,
            last_seen_at: now,
        };
        tenant_windows.insert(
            window_id.to_string(),
            RegisteredEditorWindow {
                info: info.clone(),
                focus_tx,
            },
        );
        Ok(info)
    }

    /// List editor windows registered for a tenant.
    pub async fn list(&self, tenant_id: &str) -> Vec<EditorWindowInfo> {
        let guard = self.inner.read().await;
        let mut windows = guard
            .get(tenant_id)
            .map(|windows| windows.values().map(|window| window.info.clone()).collect())
            .unwrap_or_else(Vec::new);
        windows.sort_by(|left: &EditorWindowInfo, right: &EditorWindowInfo| left.id.cmp(&right.id));
        windows
    }

    /// Subscribe to focus events for one registered tenant/window pair.
    pub async fn subscribe(
        &self,
        tenant_id: &str,
        window_id: &str,
    ) -> Option<broadcast::Receiver<EditorWindowFocusEvent>> {
        let guard = self.inner.read().await;
        guard
            .get(tenant_id)
            .and_then(|windows| windows.get(window_id))
            .map(|window| window.focus_tx.subscribe())
    }

    /// Publish a focus event to one registered window.
    pub async fn request_focus(
        &self,
        tenant_id: &str,
        window_id: &str,
    ) -> Option<(EditorWindowFocusEvent, bool)> {
        let guard = self.inner.read().await;
        let window = guard.get(tenant_id).and_then(|windows| windows.get(window_id))?;
        let event = EditorWindowFocusEvent {
            type_: "editor-window-focus".to_string(),
            window_id: window.info.id.clone(),
            root_branch_path: window.info.root_branch_path.clone(),
            requested_at: Utc::now(),
        };
        let delivered = window.focus_tx.send(event.clone()).is_ok();
        Some((event, delivered))
    }
}

/// Bounded in-memory store for always-on voice streams.
#[derive(Default)]
pub struct VoiceAlwaysOnStore {
    inner: RwLock<HashMap<String, VoiceAlwaysOnSession>>,
}

impl VoiceAlwaysOnStore {
    /// Maximum number of concurrently tracked always-on voice sessions.
    pub const MAX_STREAMS: usize = 64;

    /// Create a new empty store.
    pub fn new() -> Self {
        Self::default()
    }

    /// Insert a new session. Returns an error when the bounded store is full.
    pub async fn insert(
        &self,
        options: VoiceAlwaysOnOptions,
    ) -> Result<VoiceAlwaysOnSessionSnapshot, String> {
        let mut guard = self.inner.write().await;
        if guard.len() >= Self::MAX_STREAMS {
            return Err(format!(
                "too many always-on voice streams; maximum is {}",
                Self::MAX_STREAMS
            ));
        }
        let stream_id = uuid::Uuid::new_v4().to_string();
        let session = VoiceAlwaysOnSession::new(stream_id.clone(), options);
        let snapshot = session.snapshot();
        guard.insert(stream_id, session);
        Ok(snapshot)
    }

    /// Apply a mutation to one session and return its result.
    pub async fn with_session<R>(
        &self,
        stream_id: &str,
        update: impl FnOnce(&mut VoiceAlwaysOnSession) -> R,
    ) -> Option<R> {
        let mut guard = self.inner.write().await;
        guard.get_mut(stream_id).map(update)
    }

    /// Remove and return one session.
    pub async fn remove(&self, stream_id: &str) -> Option<VoiceAlwaysOnSession> {
        let mut guard = self.inner.write().await;
        guard.remove(stream_id)
    }
}

/// Tunable VAD settings for an always-on voice stream.
#[derive(Clone, Debug)]
pub struct VoiceAlwaysOnOptions {
    pub threshold: f32,
    pub silence_ms: u32,
    pub pre_roll_ms: u32,
    pub post_roll_ms: u32,
    pub min_speech_ms: u32,
    pub max_segment_ms: u32,
}

impl Default for VoiceAlwaysOnOptions {
    fn default() -> Self {
        Self {
            threshold: 0.02,
            silence_ms: 250,
            pre_roll_ms: 0,
            post_roll_ms: 0,
            min_speech_ms: 0,
            max_segment_ms: 60_000,
        }
    }
}

/// Mutable per-stream VAD state.
pub struct VoiceAlwaysOnSession {
    pub stream_id: String,
    pub options: VoiceAlwaysOnOptions,
    pub sample_rate: Option<u32>,
    pub next_sequence: u64,
    pub open_segment: bool,
    pub closed_segments: usize,
    pub vad_stream: Option<Box<dyn ah_voice::VadStream>>,
}

impl VoiceAlwaysOnSession {
    fn new(stream_id: String, options: VoiceAlwaysOnOptions) -> Self {
        Self {
            stream_id,
            options,
            sample_rate: None,
            next_sequence: 0,
            open_segment: false,
            closed_segments: 0,
            vad_stream: None,
        }
    }

    pub fn snapshot(&self) -> VoiceAlwaysOnSessionSnapshot {
        VoiceAlwaysOnSessionSnapshot {
            stream_id: self.stream_id.clone(),
            threshold: self.options.threshold,
            silence_ms: self.options.silence_ms,
            next_sequence: self.next_sequence,
            sample_rate: self.sample_rate,
            in_voice: self.open_segment,
            closed_segments: self.closed_segments,
        }
    }
}

/// Serializable snapshot shape used by handlers without exposing locks.
#[derive(Clone, Debug)]
pub struct VoiceAlwaysOnSessionSnapshot {
    pub stream_id: String,
    pub threshold: f32,
    pub silence_ms: u32,
    pub next_sequence: u64,
    pub sample_rate: Option<u32>,
    pub in_voice: bool,
    pub closed_segments: usize,
}

pub(crate) type RestVoiceCallSession =
    ah_voice::VoiceCallSession<Box<dyn ah_voice::VoiceCallResponder>>;
type SharedRestVoiceCallSession = Arc<Mutex<RestVoiceCallSession>>;

/// Companion metadata captured when a persistent voice call starts.
#[derive(Clone, Debug)]
pub struct VoiceCallContextMetadata {
    pub prompt_context: ah_voice::LiveManagerVoicePromptContext,
}

/// Bounded lifetime policy for an active persistent voice call.
#[derive(Clone, Copy, Debug)]
pub struct VoiceCallTimeoutPolicy {
    pub idle_timeout_ms: u64,
    pub max_duration_ms: u64,
}

/// Serializable call state plus REST bridge timeout metadata.
#[derive(Clone, Debug)]
pub struct VoiceCallBridgeSnapshot {
    pub state: ah_voice::VoiceCallState,
    pub idle_timeout_ms: u64,
    pub max_duration_ms: u64,
    pub idle_elapsed_ms: u64,
    pub duration_elapsed_ms: u64,
}

#[derive(Clone)]
struct VoiceCallRecord {
    session: SharedRestVoiceCallSession,
    metadata: VoiceCallContextMetadata,
    policy: VoiceCallTimeoutPolicy,
    started_at: Instant,
    last_activity_at: Instant,
}

/// Bounded in-memory store for persistent voice-call bridge sessions.
#[derive(Default)]
pub struct VoiceCallStore {
    inner: Mutex<HashMap<String, VoiceCallRecord>>,
}

impl VoiceCallStore {
    /// Maximum number of concurrently tracked voice-call bridge sessions.
    pub const MAX_CALLS: usize = 32;

    /// Create a new empty store.
    pub fn new() -> Self {
        Self::default()
    }

    /// Insert a new call session. Returns an error when the bounded store is full.
    pub(crate) async fn insert(
        &self,
        call_id: String,
        session: RestVoiceCallSession,
        metadata: VoiceCallContextMetadata,
        policy: VoiceCallTimeoutPolicy,
    ) -> Result<(), String> {
        let mut guard = self.inner.lock().await;
        if guard.len() >= Self::MAX_CALLS {
            return Err(format!(
                "too many voice call sessions; maximum is {}",
                Self::MAX_CALLS
            ));
        }
        guard.insert(
            call_id,
            VoiceCallRecord {
                session: Arc::new(Mutex::new(session)),
                metadata,
                policy,
                started_at: Instant::now(),
                last_activity_at: Instant::now(),
            },
        );
        Ok(())
    }

    /// Remove and return one call session.
    pub(crate) async fn remove(&self, call_id: &str) -> Option<SharedRestVoiceCallSession> {
        let mut guard = self.inner.lock().await;
        guard.remove(call_id).map(|record| record.session)
    }

    /// Return companion metadata for an active call.
    pub(crate) async fn metadata(&self, call_id: &str) -> Option<VoiceCallContextMetadata> {
        let guard = self.inner.lock().await;
        guard.get(call_id).map(|record| record.metadata.clone())
    }

    /// Return current call state and timeout metadata without mutating the call.
    pub(crate) async fn snapshot(&self, call_id: &str) -> Option<VoiceCallBridgeSnapshot> {
        let (session, policy, started_at, last_activity_at) = {
            let guard = self.inner.lock().await;
            let record = guard.get(call_id)?;
            (
                Arc::clone(&record.session),
                record.policy,
                record.started_at,
                record.last_activity_at,
            )
        };
        let session = session.lock().await;
        Some(VoiceCallBridgeSnapshot {
            state: session.state(),
            idle_timeout_ms: policy.idle_timeout_ms,
            max_duration_ms: policy.max_duration_ms,
            idle_elapsed_ms: millis_since(last_activity_at),
            duration_elapsed_ms: millis_since(started_at),
        })
    }

    /// Return active state or close/remove the call if a lifetime policy fired.
    pub(crate) async fn reconnect(
        &self,
        call_id: &str,
    ) -> Option<ah_voice::Result<(VoiceCallBridgeSnapshot, Vec<ah_voice::VoiceCallEvent>)>> {
        let expired = self.expired_reason(call_id).await?;
        if let Some(reason) = expired {
            let expired_snapshot = self.snapshot(call_id).await?;
            let session = self.remove(call_id).await?;
            let mut session = session.lock().await;
            let events = session.terminate(reason);
            let snapshot = VoiceCallBridgeSnapshot {
                state: session.state(),
                idle_timeout_ms: expired_snapshot.idle_timeout_ms,
                max_duration_ms: expired_snapshot.max_duration_ms,
                idle_elapsed_ms: expired_snapshot.idle_elapsed_ms,
                duration_elapsed_ms: expired_snapshot.duration_elapsed_ms,
            };
            return Some(Ok((snapshot, events)));
        }
        Some(Ok((self.snapshot(call_id).await?, Vec::new())))
    }

    /// Push one audio chunk into an active call.
    pub(crate) async fn push_chunk(
        &self,
        call_id: &str,
        chunk: ah_voice::VoiceCallAudioChunk,
    ) -> Option<ah_voice::Result<(Vec<ah_voice::VoiceCallEvent>, ah_voice::VoiceCallState)>> {
        if let Some(reason) = self.expired_reason(call_id).await? {
            return self.terminate(call_id, reason).await;
        }
        let session = {
            let guard = self.inner.lock().await;
            guard.get(call_id).map(|record| Arc::clone(&record.session))?
        };
        let mut session = session.lock().await;
        let result = async {
            let events = session.push_chunk(chunk).await?;
            let state = session.state();
            Ok((events, state))
        }
        .await;
        drop(session);
        if result.as_ref().map(|(_, state)| !state.closed).unwrap_or(false) {
            self.mark_activity(call_id).await;
        }
        Some(result)
    }

    /// Remove and finish an active call.
    pub(crate) async fn finish(
        &self,
        call_id: &str,
        reason: ah_voice::VoiceCallEndReason,
    ) -> Option<ah_voice::Result<(Vec<ah_voice::VoiceCallEvent>, ah_voice::VoiceCallState)>> {
        let session = self.remove(call_id).await?;
        let mut session = session.lock().await;
        Some(session.finish(reason).await.map(|events| {
            let state = session.state();
            (events, state)
        }))
    }

    /// Remove and immediately terminate an active call without flushing open audio.
    async fn terminate(
        &self,
        call_id: &str,
        reason: ah_voice::VoiceCallEndReason,
    ) -> Option<ah_voice::Result<(Vec<ah_voice::VoiceCallEvent>, ah_voice::VoiceCallState)>> {
        let session = self.remove(call_id).await?;
        let mut session = session.lock().await;
        let events = session.terminate(reason);
        let state = session.state();
        Some(Ok((events, state)))
    }

    async fn mark_activity(&self, call_id: &str) {
        let mut guard = self.inner.lock().await;
        if let Some(record) = guard.get_mut(call_id) {
            record.last_activity_at = Instant::now();
        }
    }

    async fn expired_reason(&self, call_id: &str) -> Option<Option<ah_voice::VoiceCallEndReason>> {
        let guard = self.inner.lock().await;
        let record = guard.get(call_id)?;
        let duration_ms = millis_since(record.started_at);
        if duration_ms >= record.policy.max_duration_ms {
            return Some(Some(ah_voice::VoiceCallEndReason::MaxDuration));
        }
        let idle_ms = millis_since(record.last_activity_at);
        if idle_ms >= record.policy.idle_timeout_ms {
            return Some(Some(ah_voice::VoiceCallEndReason::IdleTimeout));
        }
        Some(None)
    }
}

fn millis_since(instant: Instant) -> u64 {
    Instant::now()
        .saturating_duration_since(instant)
        .as_millis()
        .min(u128::from(u64::MAX)) as u64
}

/// Bounded in-memory store for manager thinking assistants launched from live calls.
#[derive(Default)]
pub struct ManagerThinkingAssistantStore {
    inner: RwLock<HashMap<String, ManagerThinkingAssistant>>,
}

impl ManagerThinkingAssistantStore {
    /// Maximum number of assistants retained in memory at once.
    pub const MAX_ASSISTANTS: usize = 128;

    pub fn new() -> Self {
        Self::default()
    }

    pub async fn insert(
        &self,
        mut assistant: ManagerThinkingAssistant,
    ) -> Result<ManagerThinkingAssistant, String> {
        let mut guard = self.inner.write().await;
        if guard.len() >= Self::MAX_ASSISTANTS {
            return Err(format!(
                "too many manager thinking assistants; maximum is {}",
                Self::MAX_ASSISTANTS
            ));
        }
        assistant.updated_at_ms = assistant.created_at_ms;
        guard.insert(assistant.assistant_id.clone(), assistant.clone());
        Ok(assistant)
    }

    pub async fn get(&self, assistant_id: &str) -> Option<ManagerThinkingAssistant> {
        let guard = self.inner.read().await;
        guard.get(assistant_id).cloned()
    }

    pub async fn append_report(
        &self,
        assistant_id: &str,
        report: ManagerThinkingReport,
        now_ms: i64,
    ) -> Option<ManagerThinkingAssistant> {
        let mut guard = self.inner.write().await;
        let assistant = guard.get_mut(assistant_id)?;
        assistant.status = report.status.clone();
        assistant.last_report_at_ms = Some(report.reported_at_ms);
        assistant.updated_at_ms = now_ms;
        assistant.reports.push(report);
        Some(assistant.clone())
    }

    pub async fn append_intervention(
        &self,
        assistant_id: &str,
        intervention: ManagerThinkingIntervention,
        now_ms: i64,
    ) -> Option<ManagerThinkingAssistant> {
        let mut guard = self.inner.write().await;
        let assistant = guard.get_mut(assistant_id)?;
        assistant.updated_at_ms = now_ms;
        assistant.interventions.push(intervention);
        Some(assistant.clone())
    }
}

#[derive(Clone, Debug)]
pub struct ManagerThinkingAssistant {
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
    pub reports: Vec<ManagerThinkingReport>,
    pub interventions: Vec<ManagerThinkingIntervention>,
}

#[derive(Clone, Debug)]
pub struct ManagerThinkingReport {
    pub report_id: String,
    pub reported_at_ms: i64,
    pub status: String,
    pub summary: String,
    pub ranked_findings: Vec<String>,
    pub blockers: Vec<String>,
    pub next_actions: Vec<String>,
    pub persisted_resource_uris: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct ManagerThinkingIntervention {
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

/// Shared server state
#[derive(Clone)]
pub struct AppState {
    /// Database connection
    pub db: Arc<Database>,

    /// Server configuration
    pub config: ServerConfig,

    /// Session store for managing sessions
    pub session_store: Arc<dyn SessionStore>,

    /// AgentFS task-management snapshot service.
    pub agentfs_snapshots: Arc<dyn AgentFsSnapshotManager>,

    /// Optional task controller for lifecycle operations
    pub task_controller: Option<Arc<dyn TaskController>>,

    /// Catalog of available agents/models (used for ACP model discovery)
    pub agent_catalog: Arc<AgentCatalog>,

    /// Mock control state for E2E testing (optional)
    pub mock_control_state: Option<crate::mock_control::MockControlState>,

    /// Starting point provider for workspace snapshot management.
    ///
    /// Provides CRUD operations for session starting points (clean-clone,
    /// clean-build, dirty snapshots). Exposed via the `/api/v1/starting-points`
    /// REST endpoints.
    ///
    /// When `None`, the starting-points endpoints return 501 Not Implemented.
    pub starting_point_provider: Option<Arc<dyn StartingPointProvider>>,

    /// Dynamic host registry for executor fleet management.
    ///
    /// This registry is shared across all REST handlers and can be updated at
    /// runtime (e.g., by QUIC executor enrollment or E2E test setup).
    /// Pre-populated with standard multi-OS hosts for backwards compatibility.
    pub host_registry: Arc<DynamicHostRegistry>,

    /// Provider for executor-host capacity used by sandbox default resolution.
    ///
    /// Production uses the local system provider. Tests can inject fixed
    /// capacities to prove sandbox memory policy is resolved lazily.
    pub sandbox_host_capacity: Arc<dyn SandboxHostCapacityProvider>,

    /// The port this REST server is listening on, for passing to the loop driver.
    ///
    /// Set after binding so that the `AgentHarborExecutor` can tell the loop
    /// driver where to connect back to the REST API.
    pub server_port: Option<u16>,

    /// AHR event writer registry for persisting session events to AHR files.
    ///
    /// When `Some`, session events are written to per-session `events.ahr` files
    /// according to the configured `EventStoragePolicy`. When `None`, AHR event
    /// writing is disabled (e.g., no recordings_dir configured).
    pub ahr_event_writers: Option<Arc<AhrEventWriterRegistry>>,

    /// Tray-icon token-rate aggregator (M8).
    ///
    /// When `Some`, the `GET /api/v1/metrics/tokens` SSE endpoint emits
    /// `TrayActivity` snapshots driven by this aggregator. When `None`,
    /// the endpoint returns 503; the daemon constructs and shares the
    /// aggregator with its recording aggregator.
    pub tray_metrics: Option<Arc<TokenRateAggregator>>,

    /// In-memory registry of task-associated context files declared at
    /// task creation time. Populated by `POST /api/v1/tasks` whenever
    /// the request body includes `taskContextFiles`, and read by the
    /// `GET/PUT/POST /api/v1/tasks/{taskId}/context-files[/{name}[/append]]`
    /// endpoints.
    pub task_context_files: Arc<TaskContextFileRegistry>,

    /// Optional renderer for raw PDF conversation exports.
    ///
    /// When absent, `format=pdf` returns 501 and platform capabilities report
    /// `pdfExport: false`.
    pub pdf_renderer: Option<Arc<dyn ConversationPdfRenderer>>,

    /// Signer/verifier for task-scoped Manager SDK credentials.
    pub sdk_tokens: Arc<SdkTokenIssuer>,

    /// Tenant-scoped in-memory editor window focus broker.
    pub editor_windows: Arc<EditorWindowRegistry>,

    /// Bounded store for server-side always-on voice VAD sessions.
    pub voice_always_on: Arc<VoiceAlwaysOnStore>,

    /// Bounded store for persistent voice-call bridge sessions.
    pub voice_calls: Arc<VoiceCallStore>,

    /// Bounded store for manager thinking assistants spawned by live calls.
    pub manager_thinking_assistants: Arc<ManagerThinkingAssistantStore>,
}
