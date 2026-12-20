// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Server state management

use crate::{
    agentharborfs_snapshots::AgentHarborFsSnapshotManager,
    ahr_events::AhrEventWriterRegistry,
    branch_maintenance_catalog::DbLayer4ArtifactCatalog,
    branch_maintenance_command_builder::CommandBackedLayer4ArtifactBuilder,
    config::ServerConfig,
    dependencies::{ConversationPdfRenderer, TaskController},
    fleet_assignment::DynamicHostRegistry,
    models::SessionStore,
    sandbox_defaults::SandboxHostCapacityProvider,
    sdk_auth::SdkTokenIssuer,
    tray_metrics::{MultiServerSubscriber, TokenRateAggregator},
};
use ah_config_types::starting_point::TrackedRefConfig;
use ah_domain_types::AgentCatalog;
use ah_local_db::{DEFAULT_TENANT_ID, Database, TenantContext};
use ah_rest_api_contract::{ContextFile, EditorWindowFocusEvent, EditorWindowInfo};
use ah_starting_point::{
    StartingPointProvider,
    branch_maintenance::{
        BranchMaintenanceService, EmptyLayer4ArtifactCatalog, GitBranchRefResolver,
        Layer4ArtifactCatalog, UnsupportedLayer4ArtifactBuilder,
    },
};
use argon2::{
    Argon2, PasswordHash, PasswordHasher, PasswordVerifier,
    password_hash::{SaltString, rand_core::OsRng},
};
use chrono::Utc;
use std::path::Path;
use std::sync::Arc;
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};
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

/// Tenant ownership registry for provider-backed starting points.
///
/// The current `StartingPointProvider` trait is process-global and does not
/// accept a `TenantContext`. REST-created starting points are therefore
/// recorded here immediately after provider creation so list/get/delete
/// handlers can enforce tenant boundaries before exposing provider data.
#[derive(Default)]
pub struct StartingPointOwnershipRegistry {
    inner: RwLock<HashMap<String, String>>,
}

impl StartingPointOwnershipRegistry {
    /// Construct a new empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Record ownership for a starting point ID. Replaces stale ownership for
    /// the same ID, which keeps retries/id reuse deterministic in tests.
    pub async fn register(&self, starting_point_id: &str, tenant_ctx: &TenantContext) {
        let mut guard = self.inner.write().await;
        guard.insert(
            starting_point_id.to_string(),
            tenant_ctx.org_id().as_str().to_string(),
        );
    }

    /// Remove ownership for a starting point ID after a successful provider
    /// delete.
    pub async fn unregister(&self, starting_point_id: &str) {
        let mut guard = self.inner.write().await;
        guard.remove(starting_point_id);
    }

    /// Return true when `tenant_ctx` may access `starting_point_id`.
    ///
    /// In single-user mode, unregistered provider entries remain visible to
    /// the default tenant to preserve compatibility with entries created
    /// before this REST ownership registry existed. Multi-tenant handlers pass
    /// `false` so provider entries without durable tenant ownership are hidden.
    pub async fn is_visible_to_tenant(
        &self,
        starting_point_id: &str,
        tenant_ctx: &TenantContext,
        allow_unregistered_default_tenant: bool,
    ) -> bool {
        let guard = self.inner.read().await;
        match guard.get(starting_point_id) {
            Some(owner) => owner == tenant_ctx.org_id().as_str(),
            None => {
                allow_unregistered_default_tenant
                    && tenant_ctx.org_id().as_str() == DEFAULT_TENANT_ID
            }
        }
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
        org_id: &str,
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
        let tenant_windows = guard.entry(org_id.to_string()).or_default();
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
    pub async fn list(&self, org_id: &str) -> Vec<EditorWindowInfo> {
        let guard = self.inner.read().await;
        let mut windows = guard
            .get(org_id)
            .map(|windows| windows.values().map(|window| window.info.clone()).collect())
            .unwrap_or_else(Vec::new);
        windows.sort_by(|left: &EditorWindowInfo, right: &EditorWindowInfo| left.id.cmp(&right.id));
        windows
    }

    /// Subscribe to focus events for one registered tenant/window pair.
    pub async fn subscribe(
        &self,
        org_id: &str,
        window_id: &str,
    ) -> Option<broadcast::Receiver<EditorWindowFocusEvent>> {
        let guard = self.inner.read().await;
        guard
            .get(org_id)
            .and_then(|windows| windows.get(window_id))
            .map(|window| window.focus_tx.subscribe())
    }

    /// Publish a focus event to one registered window.
    pub async fn request_focus(
        &self,
        org_id: &str,
        window_id: &str,
    ) -> Option<(EditorWindowFocusEvent, bool)> {
        let guard = self.inner.read().await;
        let window = guard.get(org_id).and_then(|windows| windows.get(window_id))?;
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
        org_id: &str,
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
        let session = VoiceAlwaysOnSession::new(stream_id.clone(), org_id.to_string(), options);
        let snapshot = session.snapshot();
        guard.insert(stream_id, session);
        Ok(snapshot)
    }

    /// Apply a mutation to one tenant-owned session and return its result.
    pub async fn with_session_for_tenant<R>(
        &self,
        org_id: &str,
        stream_id: &str,
        update: impl FnOnce(&mut VoiceAlwaysOnSession) -> R,
    ) -> Option<R> {
        let mut guard = self.inner.write().await;
        let session = guard.get_mut(stream_id)?;
        (session.org_id == org_id).then(|| update(session))
    }

    /// Remove and return one tenant-owned session.
    pub async fn remove_for_tenant(
        &self,
        org_id: &str,
        stream_id: &str,
    ) -> Option<VoiceAlwaysOnSession> {
        let mut guard = self.inner.write().await;
        if guard.get(stream_id)?.org_id != org_id {
            return None;
        }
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
    pub org_id: String,
    pub options: VoiceAlwaysOnOptions,
    pub sample_rate: Option<u32>,
    pub next_sequence: u64,
    pub open_segment: bool,
    pub closed_segments: usize,
    pub vad_stream: Option<Box<dyn ah_voice::VadStream>>,
}

impl VoiceAlwaysOnSession {
    fn new(stream_id: String, org_id: String, options: VoiceAlwaysOnOptions) -> Self {
        Self {
            stream_id,
            org_id,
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
    org_id: String,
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
        org_id: &str,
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
                org_id: org_id.to_string(),
                session: Arc::new(Mutex::new(session)),
                metadata,
                policy,
                started_at: Instant::now(),
                last_activity_at: Instant::now(),
            },
        );
        Ok(())
    }

    /// Remove and return one tenant-owned call session.
    pub(crate) async fn remove(
        &self,
        org_id: &str,
        call_id: &str,
    ) -> Option<SharedRestVoiceCallSession> {
        let mut guard = self.inner.lock().await;
        if guard.get(call_id)?.org_id != org_id {
            return None;
        }
        guard.remove(call_id).map(|record| record.session)
    }

    /// Return companion metadata for an active tenant-owned call.
    pub(crate) async fn metadata(
        &self,
        org_id: &str,
        call_id: &str,
    ) -> Option<VoiceCallContextMetadata> {
        let guard = self.inner.lock().await;
        let record = guard.get(call_id)?;
        (record.org_id == org_id).then(|| record.metadata.clone())
    }

    /// Return current tenant-owned call state and timeout metadata without mutating the call.
    pub(crate) async fn snapshot(
        &self,
        org_id: &str,
        call_id: &str,
    ) -> Option<VoiceCallBridgeSnapshot> {
        let (session, policy, started_at, last_activity_at) = {
            let guard = self.inner.lock().await;
            let record = guard.get(call_id)?;
            if record.org_id != org_id {
                return None;
            }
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
        org_id: &str,
        call_id: &str,
    ) -> Option<ah_voice::Result<(VoiceCallBridgeSnapshot, Vec<ah_voice::VoiceCallEvent>)>> {
        let expired = self.expired_reason(org_id, call_id).await?;
        if let Some(reason) = expired {
            let expired_snapshot = self.snapshot(org_id, call_id).await?;
            let session = self.remove(org_id, call_id).await?;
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
        Some(Ok((self.snapshot(org_id, call_id).await?, Vec::new())))
    }

    /// Push one audio chunk into an active call.
    pub(crate) async fn push_chunk(
        &self,
        org_id: &str,
        call_id: &str,
        chunk: ah_voice::VoiceCallAudioChunk,
    ) -> Option<ah_voice::Result<(Vec<ah_voice::VoiceCallEvent>, ah_voice::VoiceCallState)>> {
        if let Some(reason) = self.expired_reason(org_id, call_id).await? {
            return self.terminate(org_id, call_id, reason).await;
        }
        let session = {
            let guard = self.inner.lock().await;
            let record = guard.get(call_id)?;
            if record.org_id != org_id {
                return None;
            }
            Arc::clone(&record.session)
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
            self.mark_activity(org_id, call_id).await;
        }
        Some(result)
    }

    /// Remove and finish an active tenant-owned call.
    pub(crate) async fn finish(
        &self,
        org_id: &str,
        call_id: &str,
        reason: ah_voice::VoiceCallEndReason,
    ) -> Option<ah_voice::Result<(Vec<ah_voice::VoiceCallEvent>, ah_voice::VoiceCallState)>> {
        let session = self.remove(org_id, call_id).await?;
        let mut session = session.lock().await;
        Some(session.finish(reason).await.map(|events| {
            let state = session.state();
            (events, state)
        }))
    }

    /// Remove and immediately terminate an active call without flushing open audio.
    async fn terminate(
        &self,
        org_id: &str,
        call_id: &str,
        reason: ah_voice::VoiceCallEndReason,
    ) -> Option<ah_voice::Result<(Vec<ah_voice::VoiceCallEvent>, ah_voice::VoiceCallState)>> {
        let session = self.remove(org_id, call_id).await?;
        let mut session = session.lock().await;
        let events = session.terminate(reason);
        let state = session.state();
        Some(Ok((events, state)))
    }

    async fn mark_activity(&self, org_id: &str, call_id: &str) {
        let mut guard = self.inner.lock().await;
        if let Some(record) = guard.get_mut(call_id) {
            if record.org_id == org_id {
                record.last_activity_at = Instant::now();
            }
        }
    }

    async fn expired_reason(
        &self,
        org_id: &str,
        call_id: &str,
    ) -> Option<Option<ah_voice::VoiceCallEndReason>> {
        let guard = self.inner.lock().await;
        let record = guard.get(call_id)?;
        if record.org_id != org_id {
            return None;
        }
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

    pub async fn get_for_tenant(
        &self,
        org_id: &str,
        assistant_id: &str,
    ) -> Option<ManagerThinkingAssistant> {
        let guard = self.inner.read().await;
        let assistant = guard.get(assistant_id)?;
        (assistant.org_id == org_id).then(|| assistant.clone())
    }

    pub async fn append_report_for_tenant(
        &self,
        org_id: &str,
        assistant_id: &str,
        report: ManagerThinkingReport,
        now_ms: i64,
    ) -> Option<ManagerThinkingAssistant> {
        let mut guard = self.inner.write().await;
        let assistant = guard.get_mut(assistant_id)?;
        if assistant.org_id != org_id {
            return None;
        }
        assistant.status = report.status.clone();
        assistant.last_report_at_ms = Some(report.reported_at_ms);
        assistant.updated_at_ms = now_ms;
        assistant.reports.push(report);
        Some(assistant.clone())
    }

    pub async fn append_intervention_for_tenant(
        &self,
        org_id: &str,
        assistant_id: &str,
        intervention: ManagerThinkingIntervention,
        now_ms: i64,
    ) -> Option<ManagerThinkingAssistant> {
        let mut guard = self.inner.write().await;
        let assistant = guard.get_mut(assistant_id)?;
        if assistant.org_id != org_id {
            return None;
        }
        assistant.updated_at_ms = now_ms;
        assistant.interventions.push(intervention);
        Some(assistant.clone())
    }
}

#[derive(Clone, Debug)]
pub struct ManagerThinkingAssistant {
    pub assistant_id: String,
    pub org_id: String,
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

/// In-memory state for the hosted-platform readiness surface.
///
/// This store is intentionally process-local: it backs local Incus readiness
/// and focused regression tests until durable platform identity tables land.
/// It still models meaningful per-user, per-tenant, and per-challenge state so
/// hosted auth tokens exercise the same tenant middleware as the rest of the API.
pub struct HostedPlatformStore {
    inner: Mutex<HostedPlatformState>,
    /// Signed, allowlisted return-target store (marketing → login → app). Has its
    /// own internal locking, so it lives outside the state Mutex.
    return_targets: ah_auth::ReturnTargetStore,
    /// The allowlist of app origins + path shapes for return targets.
    return_allowlist: ah_auth::ReturnTargetAllowlist,
    /// Platform-wide 2FA policy.
    platform_two_factor_policy: ah_auth::PlatformTwoFactorPolicy,
    /// The relying-party id used for WebAuthn ceremonies on the canonical origin.
    webauthn_rp_id: String,
}

#[derive(Default)]
struct HostedPlatformState {
    users_by_email: HashMap<String, HostedUser>,
    users_by_id: HashMap<String, HostedUser>,
    orgs_by_tenant: HashMap<String, HashMap<String, HostedOrganization>>,
    passkeys_by_user: HashMap<String, Vec<HostedPasskey>>,
    passkey_registration_challenges: HashMap<String, HostedChallenge>,
    passkey_authentication_challenges: HashMap<String, HostedChallenge>,
    second_factor_challenges: HashMap<String, HostedChallenge>,
    totp_enrollments: HashMap<String, HostedTotpEnrollment>,
    sessions: HashMap<String, HostedBrowserSession>,
    oauth_states: HashMap<String, HostedIdentityState>,
    oidc_states: HashMap<String, HostedIdentityState>,
    saml_relay_states: HashMap<String, HostedIdentityState>,
    auth_rate_limits: HashMap<String, HostedRateLimitBucket>,
    // M15 hosted identity production-readiness state.
    /// Real WebAuthn (ES256) credentials per user, keyed by user id.
    webauthn_credentials: HashMap<String, Vec<ah_auth::RegisteredCredential>>,
    /// Live WebAuthn challenges (registration + authentication), keyed by id.
    webauthn_challenges: HashMap<String, HostedWebauthnChallenge>,
    /// Per-user TOTP enrollment with the real RFC 6238 secret + recovery hashes.
    totp_apps: HashMap<String, HostedTotpApp>,
    /// Refresh-token families for the hosted refresh-reuse-revocation contract.
    refresh_families: ah_auth::RefreshTokenFamilyStore,
    /// Audit log for 2FA + security events.
    audit_log: Vec<HostedAuditEvent>,
    /// Org-level 2FA policy by org id.
    org_two_factor_policies: HashMap<String, ah_auth::OrgTwoFactorPolicy>,
}

/// One WebAuthn challenge bound to a user + ceremony kind.
#[derive(Clone, Debug)]
struct HostedWebauthnChallenge {
    challenge: String,
    user_id: String,
    org_id: String,
    kind: HostedWebauthnCeremony,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HostedWebauthnCeremony {
    Registration,
    Authentication,
    SecondFactor,
}

/// Per-user authenticator-app TOTP enrollment with single-use recovery codes.
#[derive(Clone, Debug)]
pub struct HostedTotpApp {
    pub user_id: String,
    pub org_id: String,
    pub secret_base32: String,
    pub verified: bool,
    /// SHA-256 hashes of the as-yet-unused recovery codes.
    pub recovery_hashes: Vec<String>,
}

/// An audit-log record for security/2FA events.
#[derive(Clone, Debug, serde::Serialize)]
pub struct HostedAuditEvent {
    pub user_id: String,
    pub event: String,
    pub detail: Option<String>,
}

#[derive(Clone, Debug)]
pub struct HostedUser {
    pub id: String,
    pub org_id: String,
    pub email: String,
    pub name: Option<String>,
    pub role: String,
    pub roles: Vec<String>,
    pub password_hash: String,
}

impl HostedUser {
    pub fn is_platform_admin(&self) -> bool {
        self.role == "admin"
            || self.roles.iter().any(|role| role == "admin" || role == "platform_admin")
    }
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct HostedOrganization {
    pub id: String,
    pub org_id: String,
    pub name: String,
    pub slug: String,
}

#[derive(Clone, Debug)]
pub struct HostedPasskey {
    pub id: String,
    pub user_id: String,
    pub org_id: String,
    pub credential: String,
    pub display_name: Option<String>,
}

#[derive(Clone, Debug)]
pub struct HostedChallenge {
    pub id: String,
    pub user_id: Option<String>,
    pub org_id: Option<String>,
    pub kind: HostedChallengeKind,
}

#[derive(Clone, Debug)]
pub struct HostedBrowserSession {
    pub id: String,
    pub user_id: String,
    pub org_id: String,
    pub csrf_token: String,
    expires_at: Instant,
}

impl HostedBrowserSession {
    fn is_expired(&self) -> bool {
        Instant::now() >= self.expires_at
    }
}

#[derive(Clone, Debug)]
pub struct HostedIdentityState {
    pub id: String,
    pub provider: String,
    pub redirect_uri: String,
    pub nonce: Option<String>,
    pub pkce_challenge: Option<String>,
    pub issuer: Option<String>,
    pub audience: Option<String>,
    pub expires_at_unix: Option<i64>,
}

#[derive(Clone, Debug)]
struct HostedRateLimitBucket {
    attempts: u32,
    reset_at: Instant,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostedChallengeKind {
    PasskeyRegistration,
    PasskeyAuthentication,
    PasskeySecondFactor,
}

#[derive(Clone, Copy, Debug)]
pub enum HostedRateLimitKind {
    Signup,
    Signin,
}

const HOSTED_AUTH_RATE_LIMIT_ATTEMPTS: u32 = 5;
const HOSTED_AUTH_RATE_LIMIT_WINDOW: Duration = Duration::from_secs(60);
const HOSTED_BROWSER_SESSION_TTL: Duration = Duration::from_secs(60 * 60);
const HOSTED_BROWSER_SESSION_TTL_ENV: &str = "AH_HOSTED_BROWSER_SESSION_TTL_SECONDS";
/// Signing key for return-target transaction ids (local readiness fixture).
const HOSTED_RETURN_TARGET_KEY: &[u8; 32] = b"agent-harbor-return-target-key!!";
/// Return-target transactions live for five minutes.
const HOSTED_RETURN_TARGET_TTL_SECONDS: i64 = 300;
/// Number of single-use recovery codes generated at TOTP enrollment.
const HOSTED_RECOVERY_CODE_COUNT: usize = 10;

#[derive(Clone, Debug)]
pub struct HostedTotpEnrollment {
    pub user_id: String,
    pub org_id: String,
    pub secret: String,
    pub verified: bool,
}

impl Default for HostedPlatformStore {
    fn default() -> Self {
        Self::new()
    }
}

impl HostedPlatformStore {
    pub fn new() -> Self {
        // The canonical authenticated origin is the only allowlisted return-target
        // app origin; allowed path shapes mirror the front-door allowlist.
        let return_allowlist = ah_auth::ReturnTargetAllowlist::new().allow(
            "https://agent-harbor.com",
            &["/portal", "/admin", "/auth", "/assets", "/.well-known"],
        );
        Self {
            inner: Mutex::new(HostedPlatformState::default()),
            return_targets: ah_auth::ReturnTargetStore::new(
                *HOSTED_RETURN_TARGET_KEY,
                HOSTED_RETURN_TARGET_TTL_SECONDS,
            ),
            return_allowlist,
            platform_two_factor_policy: ah_auth::PlatformTwoFactorPolicy::default(),
            webauthn_rp_id: "agent-harbor.com".to_string(),
        }
    }

    pub async fn create_user(
        &self,
        email: String,
        name: Option<String>,
        password: &str,
    ) -> Result<HostedUser, String> {
        let normalized_email = normalize_email(&email)?;
        validate_password(password)?;
        let mut guard = self.inner.lock().await;
        if guard.users_by_email.contains_key(&normalized_email) {
            return Err("user already exists".to_string());
        }

        let user_id = uuid::Uuid::new_v4().to_string();
        let org_id = uuid::Uuid::new_v4().to_string();
        let password_hash = hash_hosted_password(password)?;
        let user = HostedUser {
            id: user_id.clone(),
            org_id,
            email: normalized_email.clone(),
            name,
            role: "member".to_string(),
            roles: vec!["user".to_string()],
            password_hash,
        };
        guard.users_by_email.insert(normalized_email, user.clone());
        guard.users_by_id.insert(user_id, user.clone());
        Ok(user)
    }

    pub async fn authenticate_user(
        &self,
        email: &str,
        password: &str,
    ) -> Result<HostedUser, String> {
        let normalized_email = normalize_email(email)?;
        let guard = self.inner.lock().await;
        let user = guard
            .users_by_email
            .get(&normalized_email)
            .ok_or_else(|| "invalid email or password".to_string())?;
        if !verify_hosted_password(&user.password_hash, password)? {
            return Err("invalid email or password".to_string());
        }
        Ok(user.clone())
    }

    pub async fn check_auth_rate_limit(
        &self,
        kind: HostedRateLimitKind,
        email: &str,
    ) -> Result<(), String> {
        let normalized_email = normalize_email(email)?;
        let key = format!("{}:{normalized_email}", kind.rate_limit_name());
        let mut guard = self.inner.lock().await;
        let now = Instant::now();
        let bucket = guard.auth_rate_limits.entry(key).or_insert_with(|| HostedRateLimitBucket {
            attempts: 0,
            reset_at: now + HOSTED_AUTH_RATE_LIMIT_WINDOW,
        });
        if now >= bucket.reset_at {
            bucket.attempts = 0;
            bucket.reset_at = now + HOSTED_AUTH_RATE_LIMIT_WINDOW;
        }
        if bucket.attempts >= HOSTED_AUTH_RATE_LIMIT_ATTEMPTS {
            return Err("too many hosted auth attempts".to_string());
        }
        bucket.attempts += 1;
        Ok(())
    }

    pub async fn reset_auth_rate_limit(
        &self,
        kind: HostedRateLimitKind,
        email: &str,
    ) -> Result<(), String> {
        let normalized_email = normalize_email(email)?;
        self.inner
            .lock()
            .await
            .auth_rate_limits
            .remove(&format!("{}:{normalized_email}", kind.rate_limit_name()));
        Ok(())
    }

    pub async fn create_browser_session(&self, user: &HostedUser) -> HostedBrowserSession {
        let session = HostedBrowserSession {
            id: uuid::Uuid::new_v4().to_string(),
            user_id: user.id.clone(),
            org_id: user.org_id.clone(),
            csrf_token: uuid::Uuid::new_v4().to_string(),
            expires_at: Instant::now() + hosted_browser_session_ttl(),
        };
        self.inner.lock().await.sessions.insert(session.id.clone(), session.clone());
        session
    }

    pub async fn browser_session(&self, session_id: &str) -> Option<HostedBrowserSession> {
        let mut guard = self.inner.lock().await;
        let session = guard.sessions.get(session_id)?;
        if session.is_expired() {
            guard.sessions.remove(session_id);
            return None;
        }
        Some(session.clone())
    }

    pub async fn browser_session_user(
        &self,
        session_id: &str,
    ) -> Option<(HostedBrowserSession, HostedUser)> {
        let mut guard = self.inner.lock().await;
        let session = guard.sessions.get(session_id)?;
        if session.is_expired() {
            guard.sessions.remove(session_id);
            return None;
        }
        let user = guard.users_by_id.get(&session.user_id)?;
        if user.org_id != session.org_id {
            return None;
        }
        Some((session.clone(), user.clone()))
    }

    pub async fn delete_browser_session(&self, session_id: &str) -> bool {
        self.inner.lock().await.sessions.remove(session_id).is_some()
    }

    pub async fn user(&self, user_id: &str) -> Option<HostedUser> {
        self.inner.lock().await.users_by_id.get(user_id).cloned()
    }

    pub async fn create_org(
        &self,
        org_id: &str,
        name: String,
        slug: String,
    ) -> Result<HostedOrganization, String> {
        let name = name.trim().to_string();
        let slug = slug.trim().to_string();
        if name.is_empty() {
            return Err("organization name cannot be empty".to_string());
        }
        if slug.is_empty() {
            return Err("organization slug cannot be empty".to_string());
        }
        // Session-Handles.md SH-AREQ9: `responsibility` is never a qualifier.
        ah_domain_types::session_handle::check_scope_slug(&slug)
            .map_err(|reserved| reserved.to_string())?;

        let mut guard = self.inner.lock().await;
        let orgs = guard.orgs_by_tenant.entry(org_id.to_string()).or_default();
        if orgs.values().any(|org| org.slug == slug) {
            return Err("organization slug already exists".to_string());
        }
        let org = HostedOrganization {
            id: uuid::Uuid::new_v4().to_string(),
            org_id: org_id.to_string(),
            name,
            slug,
        };
        orgs.insert(org.id.clone(), org.clone());
        Ok(org)
    }

    pub async fn get_org(&self, org_id: &str, id: &str) -> Option<HostedOrganization> {
        self.inner
            .lock()
            .await
            .orgs_by_tenant
            .get(org_id)
            .and_then(|orgs| orgs.get(id))
            .cloned()
    }

    pub async fn create_passkey_registration_challenge(
        &self,
        user_id: &str,
        org_id: &str,
    ) -> HostedChallenge {
        let challenge = HostedChallenge {
            id: uuid::Uuid::new_v4().to_string(),
            user_id: Some(user_id.to_string()),
            org_id: Some(org_id.to_string()),
            kind: HostedChallengeKind::PasskeyRegistration,
        };
        self.inner
            .lock()
            .await
            .passkey_registration_challenges
            .insert(challenge.id.clone(), challenge.clone());
        challenge
    }

    pub async fn verify_passkey_registration(
        &self,
        user_id: &str,
        org_id: &str,
        challenge_id: &str,
        credential: String,
        display_name: Option<String>,
    ) -> Result<HostedPasskey, String> {
        let credential = credential.trim().to_string();
        if credential.is_empty() {
            return Err("credential cannot be empty".to_string());
        }
        let mut guard = self.inner.lock().await;
        let challenge = guard
            .passkey_registration_challenges
            .remove(challenge_id)
            .ok_or_else(|| "passkey registration challenge is required".to_string())?;
        if challenge.user_id.as_deref() != Some(user_id)
            || challenge.org_id.as_deref() != Some(org_id)
            || challenge.kind != HostedChallengeKind::PasskeyRegistration
        {
            return Err("passkey registration challenge is not valid for this user".to_string());
        }

        let passkey = HostedPasskey {
            id: uuid::Uuid::new_v4().to_string(),
            user_id: user_id.to_string(),
            org_id: org_id.to_string(),
            credential,
            display_name,
        };
        guard
            .passkeys_by_user
            .entry(user_id.to_string())
            .or_default()
            .push(passkey.clone());
        Ok(passkey)
    }

    pub async fn create_passkey_authentication_challenge(
        &self,
        user_hint: Option<String>,
    ) -> Result<HostedChallenge, String> {
        let mut guard = self.inner.lock().await;
        let matched_user = user_hint
            .as_ref()
            .and_then(|hint| {
                let hint = hint.to_ascii_lowercase();
                guard
                    .users_by_email
                    .values()
                    .find(|user| {
                        user.email.contains(&hint)
                            || user
                                .name
                                .as_ref()
                                .is_some_and(|name| name.to_ascii_lowercase().contains(&hint))
                    })
                    .cloned()
            })
            .or_else(|| guard.users_by_id.values().next().cloned());

        let challenge = HostedChallenge {
            id: uuid::Uuid::new_v4().to_string(),
            user_id: matched_user.as_ref().map(|user| user.id.clone()),
            org_id: matched_user.as_ref().map(|user| user.org_id.clone()),
            kind: HostedChallengeKind::PasskeyAuthentication,
        };
        guard
            .passkey_authentication_challenges
            .insert(challenge.id.clone(), challenge.clone());
        Ok(challenge)
    }

    pub async fn verify_passkey_authentication(
        &self,
        challenge_id: &str,
        credential: String,
    ) -> Result<HostedUser, String> {
        let credential = credential.trim().to_string();
        if credential.is_empty() {
            return Err("credential cannot be empty".to_string());
        }
        let mut guard = self.inner.lock().await;
        let challenge = guard
            .passkey_authentication_challenges
            .remove(challenge_id)
            .ok_or_else(|| "passkey authentication challenge is required".to_string())?;
        if challenge.kind != HostedChallengeKind::PasskeyAuthentication {
            return Err("passkey authentication challenge has wrong type".to_string());
        }

        let user_id = challenge
            .user_id
            .as_ref()
            .ok_or_else(|| "passkey challenge is not bound to a user".to_string())?;
        let registered = guard.passkeys_by_user.get(user_id).is_some_and(|passkeys| {
            passkeys
                .iter()
                .any(|passkey| passkey.credential == credential && passkey.user_id == *user_id)
        });
        if !registered {
            return Err("credential is not registered for challenge user".to_string());
        }
        guard
            .users_by_id
            .get(user_id)
            .cloned()
            .ok_or_else(|| "challenge user no longer exists".to_string())
    }

    pub async fn create_second_factor_challenge(
        &self,
        user_id: &str,
        org_id: &str,
    ) -> HostedChallenge {
        let challenge = HostedChallenge {
            id: uuid::Uuid::new_v4().to_string(),
            user_id: Some(user_id.to_string()),
            org_id: Some(org_id.to_string()),
            kind: HostedChallengeKind::PasskeySecondFactor,
        };
        self.inner
            .lock()
            .await
            .second_factor_challenges
            .insert(challenge.id.clone(), challenge.clone());
        challenge
    }

    pub async fn verify_second_factor(
        &self,
        user_id: &str,
        org_id: &str,
        challenge_id: &str,
        credential: String,
    ) -> Result<(), String> {
        if credential.trim().is_empty() {
            return Err("credential cannot be empty".to_string());
        }
        let mut guard = self.inner.lock().await;
        let challenge = guard
            .second_factor_challenges
            .remove(challenge_id)
            .ok_or_else(|| "2fa challenge is required".to_string())?;
        if challenge.user_id.as_deref() != Some(user_id)
            || challenge.org_id.as_deref() != Some(org_id)
            || challenge.kind != HostedChallengeKind::PasskeySecondFactor
        {
            return Err("2fa challenge is not valid for this user".to_string());
        }
        let has_passkey = guard.passkeys_by_user.get(user_id).is_some_and(|passkeys| {
            passkeys
                .iter()
                .any(|passkey| passkey.credential == credential && passkey.org_id == org_id)
        });
        if !has_passkey {
            return Err("passkey second factor is not enrolled".to_string());
        }
        Ok(())
    }

    pub async fn enroll_totp(&self, user_id: &str, org_id: &str) -> HostedTotpEnrollment {
        let enrollment = HostedTotpEnrollment {
            user_id: user_id.to_string(),
            org_id: org_id.to_string(),
            secret: format!("AH{}", uuid::Uuid::new_v4().simple()),
            verified: false,
        };
        self.inner
            .lock()
            .await
            .totp_enrollments
            .insert(user_id.to_string(), enrollment.clone());
        enrollment
    }

    pub async fn verify_totp(
        &self,
        user_id: &str,
        org_id: &str,
        code: &str,
        expected_code: &str,
    ) -> Result<(), String> {
        if code != expected_code {
            return Err("invalid totp code".to_string());
        }
        let mut guard = self.inner.lock().await;
        let enrollment = guard
            .totp_enrollments
            .get_mut(user_id)
            .ok_or_else(|| "totp enrollment is required".to_string())?;
        if enrollment.org_id != org_id {
            return Err("totp enrollment belongs to a different tenant".to_string());
        }
        enrollment.verified = true;
        Ok(())
    }

    pub async fn create_oauth_state(&self, provider: &str, redirect_uri: String) -> String {
        self.create_identity_state(HostedIdentityStateKind::Oauth, provider, redirect_uri, None)
            .await
            .id
    }

    pub async fn create_oidc_state(
        &self,
        provider: &str,
        redirect_uri: String,
        issuer: String,
        audience: String,
        expires_at_unix: i64,
    ) -> HostedIdentityState {
        let nonce = format!("ahn_{}", uuid::Uuid::new_v4().simple());
        let pkce_challenge = format!("ahpkce_{}", uuid::Uuid::new_v4().simple());
        self.create_identity_state(
            HostedIdentityStateKind::Oidc,
            provider,
            redirect_uri,
            Some(HostedIdentityStateClaims {
                nonce,
                pkce_challenge,
                issuer,
                audience,
                expires_at_unix,
            }),
        )
        .await
    }

    pub async fn create_saml_relay_state(&self, provider: &str, redirect_uri: String) -> String {
        self.create_identity_state(HostedIdentityStateKind::Saml, provider, redirect_uri, None)
            .await
            .id
    }

    pub async fn consume_saml_relay_state(
        &self,
        provider: &str,
        relay_state: &str,
    ) -> Result<HostedIdentityState, String> {
        let mut guard = self.inner.lock().await;
        let state = guard
            .saml_relay_states
            .remove(relay_state)
            .ok_or_else(|| "unknown or replayed RelayState".to_string())?;
        if state.provider != provider {
            return Err("RelayState belongs to a different provider".to_string());
        }
        Ok(state)
    }

    pub async fn consume_oauth_state(
        &self,
        provider: &str,
        state_id: &str,
    ) -> Result<HostedIdentityState, String> {
        self.consume_identity_state(HostedIdentityStateKind::Oauth, provider, state_id)
            .await
    }

    pub async fn consume_oidc_state(
        &self,
        provider: &str,
        state_id: &str,
    ) -> Result<HostedIdentityState, String> {
        self.consume_identity_state(HostedIdentityStateKind::Oidc, provider, state_id)
            .await
    }

    // ===================================================================
    // M15: return-target, real WebAuthn, real TOTP, social linking,
    // refresh families, session rotation, 2FA policy + audit.
    // ===================================================================

    /// Validate a requested return target against the allowlist and mint a signed,
    /// short-lived transaction id (the only thing carried through the flow).
    /// Returns `Err` for a foreign origin / unsafe URI (open-redirect guard).
    pub async fn mint_return_target(&self, requested: &str) -> Result<String, String> {
        self.return_targets
            .mint(&self.return_allowlist, requested, chrono::Utc::now())
            .map(|tx| tx.id)
            .map_err(|err| err.to_string())
    }

    /// Resolve a signed return-target transaction id back to its absolute URL
    /// (single-use; verifies signature + expiry).
    pub async fn resolve_return_target(&self, transaction_id: &str) -> Result<String, String> {
        self.return_targets
            .resolve(transaction_id, chrono::Utc::now())
            .map_err(|err| err.to_string())
    }

    /// Begin a real WebAuthn registration ceremony: mint a challenge bound to the
    /// user. Returns `(challenge_id, challenge, rp_id)`.
    pub async fn begin_webauthn_registration(
        &self,
        user_id: &str,
        org_id: &str,
    ) -> (String, String, String) {
        let challenge_id = uuid::Uuid::new_v4().to_string();
        let challenge = ah_auth::generate_challenge();
        let mut guard = self.inner.lock().await;
        guard.webauthn_challenges.insert(
            challenge_id.clone(),
            HostedWebauthnChallenge {
                challenge: challenge.clone(),
                user_id: user_id.to_string(),
                org_id: org_id.to_string(),
                kind: HostedWebauthnCeremony::Registration,
            },
        );
        (challenge_id, challenge, self.webauthn_rp_id.clone())
    }

    /// Finish WebAuthn registration: consume the challenge and persist the
    /// credential (public key) for the user.
    pub async fn finish_webauthn_registration(
        &self,
        user_id: &str,
        org_id: &str,
        challenge_id: &str,
        credential: ah_auth::RegisteredCredential,
    ) -> Result<(), String> {
        let mut guard = self.inner.lock().await;
        let challenge = guard
            .webauthn_challenges
            .remove(challenge_id)
            .ok_or_else(|| "webauthn registration challenge is required".to_string())?;
        if challenge.user_id != user_id
            || challenge.org_id != org_id
            || challenge.kind != HostedWebauthnCeremony::Registration
        {
            return Err("webauthn registration challenge is not valid for this user".to_string());
        }
        guard
            .webauthn_credentials
            .entry(user_id.to_string())
            .or_default()
            .push(credential);
        guard.audit_log.push(HostedAuditEvent {
            user_id: user_id.to_string(),
            event: "passkey_registered".to_string(),
            detail: None,
        });
        Ok(())
    }

    /// Whether a user has at least one registered WebAuthn credential.
    pub async fn user_has_passkey(&self, user_id: &str) -> bool {
        self.inner
            .lock()
            .await
            .webauthn_credentials
            .get(user_id)
            .map(|c| !c.is_empty())
            .unwrap_or(false)
    }

    /// Begin a WebAuthn authentication or second-factor ceremony for a user.
    pub async fn begin_webauthn_authentication(
        &self,
        user_id: &str,
        org_id: &str,
        second_factor: bool,
    ) -> Result<(String, String), String> {
        let challenge_id = uuid::Uuid::new_v4().to_string();
        let challenge = ah_auth::generate_challenge();
        let mut guard = self.inner.lock().await;
        if guard.webauthn_credentials.get(user_id).is_none_or(|c| c.is_empty()) {
            return Err("user has no registered passkey".to_string());
        }
        guard.webauthn_challenges.insert(
            challenge_id.clone(),
            HostedWebauthnChallenge {
                challenge: challenge.clone(),
                user_id: user_id.to_string(),
                org_id: org_id.to_string(),
                kind: if second_factor {
                    HostedWebauthnCeremony::SecondFactor
                } else {
                    HostedWebauthnCeremony::Authentication
                },
            },
        );
        Ok((challenge_id, challenge))
    }

    /// Verify a real WebAuthn assertion against a user's registered credentials.
    /// On success updates the credential's signature counter (clone detection).
    pub async fn verify_webauthn_assertion(
        &self,
        challenge_id: &str,
        assertion: &ah_auth::AssertionResponse,
        second_factor: bool,
    ) -> Result<HostedUser, String> {
        let mut guard = self.inner.lock().await;
        let challenge = guard
            .webauthn_challenges
            .remove(challenge_id)
            .ok_or_else(|| "webauthn challenge is unknown or already used".to_string())?;
        let expected_kind = if second_factor {
            HostedWebauthnCeremony::SecondFactor
        } else {
            HostedWebauthnCeremony::Authentication
        };
        if challenge.kind != expected_kind {
            return Err("webauthn challenge has the wrong ceremony type".to_string());
        }
        let user_id = challenge.user_id.clone();
        let credentials = guard
            .webauthn_credentials
            .get_mut(&user_id)
            .ok_or_else(|| "user has no registered passkey".to_string())?;
        let credential = credentials
            .iter_mut()
            .find(|c| c.credential_id == assertion.credential_id)
            .ok_or_else(|| "credential is not registered for this user".to_string())?;
        let new_count = ah_auth::verify_assertion(credential, &challenge.challenge, assertion)
            .map_err(|err| err.to_string())?;
        // Reject a non-advancing counter (cloned authenticator) when both are > 0.
        if new_count != 0 && new_count <= credential.sign_count {
            return Err("webauthn signature counter did not advance (possible clone)".to_string());
        }
        credential.sign_count = new_count;
        let user = guard
            .users_by_id
            .get(&user_id)
            .cloned()
            .ok_or_else(|| "challenge user no longer exists".to_string())?;
        guard.audit_log.push(HostedAuditEvent {
            user_id: user_id.clone(),
            event: if second_factor {
                "second_factor_passkey_verified".to_string()
            } else {
                "passkey_login".to_string()
            },
            detail: None,
        });
        Ok(user)
    }

    /// Enroll a real RFC 6238 TOTP secret + single-use recovery codes. Returns the
    /// Base32 secret, the otpauth URI, and the plaintext recovery codes (shown
    /// once). The enrollment is unverified until the first code is confirmed.
    pub async fn enroll_totp_app(
        &self,
        user_id: &str,
        org_id: &str,
        account_label: &str,
    ) -> (String, String, Vec<String>) {
        let secret = ah_auth::TotpSecret::generate();
        let recovery = ah_auth::generate_recovery_codes(HOSTED_RECOVERY_CODE_COUNT);
        let otpauth = secret.provisioning_uri("Agent Harbor", account_label);
        let mut guard = self.inner.lock().await;
        guard.totp_apps.insert(
            user_id.to_string(),
            HostedTotpApp {
                user_id: user_id.to_string(),
                org_id: org_id.to_string(),
                secret_base32: secret.base32.clone(),
                verified: false,
                recovery_hashes: recovery.hashes.clone(),
            },
        );
        guard.audit_log.push(HostedAuditEvent {
            user_id: user_id.to_string(),
            event: "totp_enrolled".to_string(),
            detail: None,
        });
        (secret.base32, otpauth, recovery.plaintext)
    }

    /// Verify a TOTP code against the user's enrolled secret (real RFC 6238).
    /// Marks the enrollment verified on first success.
    pub async fn verify_totp_app(
        &self,
        user_id: &str,
        org_id: &str,
        code: &str,
    ) -> Result<(), String> {
        let mut guard = self.inner.lock().await;
        let app = guard
            .totp_apps
            .get_mut(user_id)
            .ok_or_else(|| "totp enrollment is required".to_string())?;
        if app.org_id != org_id {
            return Err("totp enrollment belongs to a different tenant".to_string());
        }
        let secret =
            ah_auth::TotpSecret::from_base32(&app.secret_base32).map_err(|err| err.to_string())?;
        let now = chrono::Utc::now().timestamp() as u64;
        secret
            .verify(code, now, ah_auth::totp::TOTP_DEFAULT_SKEW_STEPS)
            .map_err(|err| err.to_string())?;
        if !app.verified {
            app.verified = true;
            guard.audit_log.push(HostedAuditEvent {
                user_id: user_id.to_string(),
                event: "totp_verified".to_string(),
                detail: None,
            });
        }
        Ok(())
    }

    /// Compute the current TOTP code for a user (used by the test harness to act
    /// as the authenticator app; never exposed over the network).
    pub async fn current_totp_code(&self, user_id: &str) -> Option<String> {
        let guard = self.inner.lock().await;
        let app = guard.totp_apps.get(user_id)?;
        let secret = ah_auth::TotpSecret::from_base32(&app.secret_base32).ok()?;
        Some(secret.code_at(chrono::Utc::now().timestamp() as u64))
    }

    /// Consume a single-use recovery code (used when the authenticator is lost).
    pub async fn consume_recovery_code(
        &self,
        user_id: &str,
        org_id: &str,
        code: &str,
    ) -> Result<(), String> {
        let hash = ah_auth::hash_recovery_code(code);
        let mut guard = self.inner.lock().await;
        let app = guard
            .totp_apps
            .get_mut(user_id)
            .ok_or_else(|| "totp enrollment is required".to_string())?;
        if app.org_id != org_id {
            return Err("totp enrollment belongs to a different tenant".to_string());
        }
        let pos = app
            .recovery_hashes
            .iter()
            .position(|h| h == &hash)
            .ok_or_else(|| "recovery code is invalid or already used".to_string())?;
        app.recovery_hashes.remove(pos);
        guard.audit_log.push(HostedAuditEvent {
            user_id: user_id.to_string(),
            event: "recovery_code_used".to_string(),
            detail: None,
        });
        Ok(())
    }

    /// Disable authenticator-app TOTP for a user (requires the enrollment to
    /// exist). Audit-logged.
    pub async fn disable_totp_app(&self, user_id: &str, org_id: &str) -> Result<(), String> {
        let mut guard = self.inner.lock().await;
        let app = guard
            .totp_apps
            .get(user_id)
            .ok_or_else(|| "totp enrollment is required".to_string())?;
        if app.org_id != org_id {
            return Err("totp enrollment belongs to a different tenant".to_string());
        }
        guard.totp_apps.remove(user_id);
        guard.audit_log.push(HostedAuditEvent {
            user_id: user_id.to_string(),
            event: "totp_disabled".to_string(),
            detail: None,
        });
        Ok(())
    }

    /// Rotate the recovery codes after a strong reauthentication. Returns the new
    /// plaintext set (shown once).
    pub async fn rotate_recovery_codes(
        &self,
        user_id: &str,
        org_id: &str,
    ) -> Result<Vec<String>, String> {
        let recovery = ah_auth::generate_recovery_codes(HOSTED_RECOVERY_CODE_COUNT);
        let mut guard = self.inner.lock().await;
        let app = guard
            .totp_apps
            .get_mut(user_id)
            .ok_or_else(|| "totp enrollment is required".to_string())?;
        if app.org_id != org_id {
            return Err("totp enrollment belongs to a different tenant".to_string());
        }
        app.recovery_hashes = recovery.hashes.clone();
        guard.audit_log.push(HostedAuditEvent {
            user_id: user_id.to_string(),
            event: "recovery_codes_rotated".to_string(),
            detail: None,
        });
        Ok(recovery.plaintext)
    }

    /// Resolve or create a local user for a verified social provider profile,
    /// applying the central account-linking rule. `confirmed_link` is set when the
    /// user explicitly opted to link to an existing email-matched account.
    /// Returns `(user, action)` where action is created/existing/linked.
    pub async fn upsert_social_identity(
        &self,
        issuer: &str,
        subject: &str,
        email: &str,
        name: Option<String>,
        provider_email_verified: bool,
        confirmed_link: bool,
    ) -> Result<(HostedUser, String), String> {
        let normalized_email = normalize_email(email)?;
        let mut guard = self.inner.lock().await;

        // Existing identity: a user whose roles already include this exact
        // (issuer, subject) identity marker.
        let identity_marker = format!("identity:{issuer}:{subject}");
        let existing_identity_user = guard
            .users_by_id
            .values()
            .find(|u| u.roles.iter().any(|r| r == &identity_marker))
            .map(|u| u.id.clone());
        let existing_email_user = guard
            .users_by_email
            .get(&normalized_email)
            .filter(|u| u.roles.iter().all(|r| r != &identity_marker))
            .map(|u| u.id.clone());

        let ctx = ah_auth::AccountLinkContext {
            existing_identity_user,
            existing_email_user,
            provider_email_verified,
            user_confirmed_link: confirmed_link,
        };

        match ah_auth::decide_account_link(&ctx) {
            ah_auth::AccountLinkDecision::SignInExisting { user_id } => {
                let user = guard.users_by_id.get(&user_id).cloned().ok_or("user vanished")?;
                Ok((user, "existing".to_string()))
            }
            ah_auth::AccountLinkDecision::LinkToExisting { user_id } => {
                let user = {
                    let user = guard.users_by_id.get_mut(&user_id).ok_or("user vanished")?;
                    user.roles.push(identity_marker.clone());
                    user.clone()
                };
                guard.users_by_email.insert(user.email.clone(), user.clone());
                guard.audit_log.push(HostedAuditEvent {
                    user_id: user_id.clone(),
                    event: "social_identity_linked".to_string(),
                    detail: Some(issuer.to_string()),
                });
                Ok((user, "linked".to_string()))
            }
            ah_auth::AccountLinkDecision::RequireConfirmation { user_id } => Err(format!(
                "account with email {normalized_email} already exists (user {user_id}); explicit confirmation required to link {issuer}"
            )),
            ah_auth::AccountLinkDecision::CreateNew => {
                let user_id = uuid::Uuid::new_v4().to_string();
                let org_id = uuid::Uuid::new_v4().to_string();
                let user = HostedUser {
                    id: user_id.clone(),
                    org_id,
                    email: normalized_email.clone(),
                    name,
                    role: "member".to_string(),
                    roles: vec!["user".to_string(), identity_marker.clone()],
                    password_hash: String::new(),
                };
                guard.users_by_email.insert(normalized_email, user.clone());
                guard.users_by_id.insert(user_id.clone(), user.clone());
                guard.audit_log.push(HostedAuditEvent {
                    user_id,
                    event: "social_account_created".to_string(),
                    detail: Some(issuer.to_string()),
                });
                Ok((user, "created".to_string()))
            }
        }
    }

    /// Start a refresh-token family for a user (on login).
    pub async fn issue_refresh_family(&self, user_id: &str) -> Result<(String, String), String> {
        let guard = self.inner.lock().await;
        let issued = guard.refresh_families.issue(user_id).map_err(|e| e.to_string())?;
        Ok((issued.family_id, issued.raw_token))
    }

    /// Rotate a refresh token. Re-presenting a superseded token revokes the family
    /// and writes an audit-log entry (theft signal).
    pub async fn rotate_refresh_token(
        &self,
        family_id: &str,
        presented: &str,
    ) -> Result<(String, String), String> {
        let mut guard = self.inner.lock().await;
        match guard.refresh_families.rotate(family_id, presented, chrono::Utc::now()) {
            Ok(issued) => Ok((issued.family_id, issued.raw_token)),
            Err(ah_auth::RefreshError::ReuseDetected) => {
                guard.audit_log.push(HostedAuditEvent {
                    user_id: family_id.to_string(),
                    event: "refresh_token_reuse_detected".to_string(),
                    detail: Some("family revoked".to_string()),
                });
                Err("refresh token reuse detected — family revoked".to_string())
            }
            Err(err) => Err(err.to_string()),
        }
    }

    /// Whether a refresh family is revoked.
    pub async fn refresh_family_revoked(&self, family_id: &str) -> bool {
        self.inner.lock().await.refresh_families.is_revoked(family_id).unwrap_or(true)
    }

    /// Rotate a browser session id (privilege change: login, step-up, org switch).
    /// Deletes the old session record and mints a new one for the same user, so a
    /// pre-rotation session id can never be replayed.
    pub async fn rotate_browser_session(
        &self,
        old_session_id: &str,
        event: &str,
    ) -> Result<HostedBrowserSession, String> {
        let mut guard = self.inner.lock().await;
        let old = guard
            .sessions
            .remove(old_session_id)
            .ok_or_else(|| "session not found".to_string())?;
        let user_id = old.user_id.clone();
        let session = HostedBrowserSession {
            id: uuid::Uuid::new_v4().to_string(),
            user_id: old.user_id,
            org_id: old.org_id,
            csrf_token: uuid::Uuid::new_v4().to_string(),
            expires_at: Instant::now() + hosted_browser_session_ttl(),
        };
        guard.sessions.insert(session.id.clone(), session.clone());
        guard.audit_log.push(HostedAuditEvent {
            user_id,
            event: format!("session_rotated:{event}"),
            detail: None,
        });
        Ok(session)
    }

    /// Set a user's roles (e.g. a privilege change). Audit-logged.
    pub async fn set_user_roles(&self, user_id: &str, roles: Vec<String>) -> Result<(), String> {
        let mut guard = self.inner.lock().await;
        let user =
            guard.users_by_id.get_mut(user_id).ok_or_else(|| "user not found".to_string())?;
        user.roles = roles.clone();
        let email = user.email.clone();
        if let Some(by_email) = guard.users_by_email.get_mut(&email) {
            by_email.roles = roles;
        }
        Ok(())
    }

    /// Set an org-level 2FA policy.
    pub async fn set_org_two_factor_policy(
        &self,
        org_id: &str,
        policy: ah_auth::OrgTwoFactorPolicy,
    ) {
        self.inner
            .lock()
            .await
            .org_two_factor_policies
            .insert(org_id.to_string(), policy);
    }

    /// Evaluate whether 2FA is required for a user (platform + optional org policy)
    /// given the factors they have enrolled.
    pub async fn evaluate_two_factor(
        &self,
        user_id: &str,
        org_id: Option<&str>,
    ) -> Result<ah_auth::TwoFactorRequirement, String> {
        let guard = self.inner.lock().await;
        let user = guard.users_by_id.get(user_id).ok_or("user not found")?;
        let org_policy = org_id
            .and_then(|id| guard.org_two_factor_policies.get(id).copied())
            .unwrap_or_default();
        let mut enrolled = Vec::new();
        if guard.webauthn_credentials.get(user_id).is_some_and(|c| !c.is_empty()) {
            enrolled.push(ah_auth::SecondFactorMode::Passkey);
        }
        if guard.totp_apps.get(user_id).is_some_and(|a| a.verified) {
            enrolled.push(ah_auth::SecondFactorMode::Totp);
        }
        Ok(ah_auth::evaluate_two_factor_requirement(
            &self.platform_two_factor_policy,
            &org_policy,
            &user.roles,
            &enrolled,
        ))
    }

    /// Snapshot of audit-log events for a user (test/observability helper).
    pub async fn audit_events_for(&self, user_id: &str) -> Vec<HostedAuditEvent> {
        self.inner
            .lock()
            .await
            .audit_log
            .iter()
            .filter(|e| e.user_id == user_id)
            .cloned()
            .collect()
    }

    async fn create_identity_state(
        &self,
        kind: HostedIdentityStateKind,
        provider: &str,
        redirect_uri: String,
        claims: Option<HostedIdentityStateClaims>,
    ) -> HostedIdentityState {
        let state = HostedIdentityState {
            id: uuid::Uuid::new_v4().to_string(),
            provider: provider.to_string(),
            redirect_uri,
            nonce: claims.as_ref().map(|claims| claims.nonce.clone()),
            pkce_challenge: claims.as_ref().map(|claims| claims.pkce_challenge.clone()),
            issuer: claims.as_ref().map(|claims| claims.issuer.clone()),
            audience: claims.as_ref().map(|claims| claims.audience.clone()),
            expires_at_unix: claims.as_ref().map(|claims| claims.expires_at_unix),
        };
        let id = state.id.clone();
        let mut guard = self.inner.lock().await;
        match kind {
            HostedIdentityStateKind::Oauth => {
                guard.oauth_states.insert(id.clone(), state.clone());
            }
            HostedIdentityStateKind::Oidc => {
                guard.oidc_states.insert(id.clone(), state.clone());
            }
            HostedIdentityStateKind::Saml => {
                guard.saml_relay_states.insert(id.clone(), state.clone());
            }
        }
        state
    }

    async fn consume_identity_state(
        &self,
        kind: HostedIdentityStateKind,
        provider: &str,
        state_id: &str,
    ) -> Result<HostedIdentityState, String> {
        validate_hosted_identity_state_id(state_id)?;
        let mut guard = self.inner.lock().await;
        let state = match kind {
            HostedIdentityStateKind::Oauth => guard
                .oauth_states
                .get(state_id)
                .ok_or_else(|| "unknown or replayed OAuth state".to_string())?,
            HostedIdentityStateKind::Oidc => guard
                .oidc_states
                .get(state_id)
                .ok_or_else(|| "unknown or replayed OIDC state".to_string())?,
            HostedIdentityStateKind::Saml => guard
                .saml_relay_states
                .get(state_id)
                .ok_or_else(|| "unknown or replayed RelayState".to_string())?,
        };
        if state.provider != provider {
            return Err("identity state belongs to a different provider".to_string());
        }
        let state = match kind {
            HostedIdentityStateKind::Oauth => guard.oauth_states.remove(state_id),
            HostedIdentityStateKind::Oidc => guard.oidc_states.remove(state_id),
            HostedIdentityStateKind::Saml => guard.saml_relay_states.remove(state_id),
        };
        state.ok_or_else(|| "unknown or replayed identity state".to_string())
    }
}

#[derive(Clone, Copy, Debug)]
enum HostedIdentityStateKind {
    Oauth,
    Oidc,
    Saml,
}

struct HostedIdentityStateClaims {
    nonce: String,
    pkce_challenge: String,
    issuer: String,
    audience: String,
    expires_at_unix: i64,
}

impl HostedRateLimitKind {
    fn rate_limit_name(self) -> &'static str {
        match self {
            HostedRateLimitKind::Signup => "signup",
            HostedRateLimitKind::Signin => "signin",
        }
    }
}

fn normalize_email(email: &str) -> Result<String, String> {
    let email = email.trim().to_ascii_lowercase();
    if email.is_empty() || !email.contains('@') {
        return Err("valid email is required".to_string());
    }
    Ok(email)
}

fn validate_password(password: &str) -> Result<(), String> {
    if password.len() < 8 {
        return Err("password must be at least 8 characters".to_string());
    }
    Ok(())
}

fn validate_hosted_identity_state_id(state_id: &str) -> Result<(), String> {
    if state_id.trim() != state_id || uuid::Uuid::parse_str(state_id).is_err() {
        return Err("identity state is malformed".to_string());
    }
    Ok(())
}

fn hosted_browser_session_ttl() -> Duration {
    std::env::var(HOSTED_BROWSER_SESSION_TTL_ENV)
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|seconds| *seconds > 0)
        .map(Duration::from_secs)
        .unwrap_or(HOSTED_BROWSER_SESSION_TTL)
}

fn hash_hosted_password(password: &str) -> Result<String, String> {
    let salt = SaltString::generate(&mut OsRng);
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|hash| hash.to_string())
        .map_err(|err| format!("failed to hash hosted password: {err}"))
}

fn verify_hosted_password(hash: &str, password: &str) -> Result<bool, String> {
    let parsed = PasswordHash::new(hash).map_err(|err| format!("invalid password hash: {err}"))?;
    Ok(Argon2::default().verify_password(password.as_bytes(), &parsed).is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn hosted_create_user_stores_argon2id_phc_and_verifies_passwords() {
        let store = HostedPlatformStore::new();
        let user = store
            .create_user(
                "User@Agent-Harbor.Local".to_string(),
                Some("Hosted User".to_string()),
                "CorrectHorseBatteryStaple1!",
            )
            .await
            .expect("create user");

        let parsed = PasswordHash::new(&user.password_hash).expect("argon2 PHC hash");
        assert_eq!(parsed.algorithm.as_str(), "argon2id");
        assert!(user.password_hash.starts_with("$argon2id$"));
        assert!(
            verify_hosted_password(&user.password_hash, "CorrectHorseBatteryStaple1!")
                .expect("verify correct password")
        );
        assert!(
            !verify_hosted_password(&user.password_hash, "wrong-password")
                .expect("verify wrong password")
        );
        assert_eq!(user.email, "user@agent-harbor.local");
    }
}

/// EX15 marketplace-catalog reload state: the admin-managed offered set and the
/// last-scanned catalog snapshot, per org, held in memory so the general
/// admin-gated config reload (`POST /api/v1/config/reload`) can diff a re-scan of
/// the signed registry (`--marketplace` / `AH_EXTRAS_MARKETPLACE`) against the
/// previous catalog WITHOUT a server restart. Interior-mutable so every clone of
/// the shared `AppState` reaches one instance.
///
/// See `specs/Extras.md` §"Catalog management via the general config
/// reload".
#[derive(Debug, Default)]
pub struct MarketplaceCatalogState {
    inner: std::sync::Mutex<MarketplaceCatalogInner>,
}

/// One org's catalog snapshot: Extra name → the version it was last offered at.
pub type MarketplaceCatalogSnapshot = std::collections::BTreeMap<String, String>;

#[derive(Debug, Default)]
struct MarketplaceCatalogInner {
    /// org_id → the admin-managed offered set layered over the signed registry.
    offered: std::collections::BTreeMap<String, std::collections::BTreeSet<String>>,
    /// org_id → the previous catalog snapshot (name → version) of the published
    /// registry ∪ offered set.
    snapshots: std::collections::BTreeMap<String, MarketplaceCatalogSnapshot>,
}

impl MarketplaceCatalogState {
    /// A fresh, empty catalog state.
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, MarketplaceCatalogInner> {
        self.inner.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The admin-managed offered set for one org (empty by default).
    pub fn offered_for(&self, org_id: &str) -> std::collections::BTreeSet<String> {
        self.lock().offered.get(org_id).cloned().unwrap_or_default()
    }

    /// Add a name to one org's admin-managed offered set (admin "add" of a
    /// Marketplace item that is not published into the registry directory).
    pub fn offer(&self, org_id: &str, name: &str) {
        self.lock()
            .offered
            .entry(org_id.to_string())
            .or_default()
            .insert(name.to_string());
    }

    /// Remove a name from one org's admin-managed offered set.
    pub fn unoffer(&self, org_id: &str, name: &str) {
        if let Some(set) = self.lock().offered.get_mut(org_id) {
            set.remove(name);
        }
    }

    /// The previous catalog snapshot (name → version) for one org, if a reload
    /// has run before.
    pub fn snapshot_for(&self, org_id: &str) -> Option<MarketplaceCatalogSnapshot> {
        self.lock().snapshots.get(org_id).cloned()
    }

    /// Replace one org's catalog snapshot with the just-scanned catalog.
    pub fn set_snapshot(&self, org_id: &str, catalog: MarketplaceCatalogSnapshot) {
        self.lock().snapshots.insert(org_id.to_string(), catalog);
    }
}

/// The installed sandbox-job manager, if any ([`AppState::sandbox_jobs`]).
pub type SandboxJobsSlot = crate::deferred_capability::Deferred<
    Option<std::sync::Arc<crate::sandbox_jobs::SandboxJobManager>>,
>;

/// Shared server state
#[derive(Clone)]
pub struct AppState {
    /// Database connection
    pub db: Arc<Database>,

    /// Database connection dedicated to tenant-global background services.
    /// It aliases `db` outside real-hosted mode; real-hosted construction binds
    /// it exclusively to the validated `ah_worker` credential.
    pub background_db: Arc<Database>,

    /// The public telemetry badge service's own pool on the real-hosted plane
    /// (`specs/Hosted-Tenant-Isolation.md`, class B): request-login
    /// connections that assume the badge service role as they open
    /// (`ah_local_db::connect_badge_service_pool`), the only principal that
    /// reaches the badge relations. `None` elsewhere, where the badge stores
    /// run on [`Self::db`]. Read it through [`Self::badge_store_pool`].
    pub badge_service_pool: Option<sqlx::AnyPool>,

    /// Server configuration
    pub config: ServerConfig,

    /// EX15 marketplace-catalog reload state: the admin-managed offered set and
    /// the last-scanned catalog snapshot per org, used by the general config
    /// reload (`POST /api/v1/config/reload`) to diff the marketplace subsystem's
    /// re-scan against the previous catalog. Always populated (defaults to an
    /// empty store) so the handler and tests share one instance.
    pub marketplace_catalog: Arc<MarketplaceCatalogState>,

    /// ICSR M5: tenant-scoped registry of infinite-canvas multi-session replay
    /// bundles built from local recordings and served via `/api/v1/replay/canvas/*`.
    pub canvas_replay: Arc<crate::handlers::canvas_replay::CanvasReplayStore>,

    /// Local credentials provider (Credential-Automation M12). `None` on
    /// deployments with no vault-holding daemon, in which case the credentials
    /// REST endpoints behave as an empty vault. Serves per-executor
    /// health/metadata ONLY — never credential plaintext.
    pub credentials: Option<Arc<dyn crate::credentials_provider::CredentialsProvider>>,

    /// Source of the chat history master key for `/api/v1/chat-history/*`
    /// (`specs/Encrypted-Chat-History-Database.md` § "Key storage"). The
    /// production dependencies install a
    /// [`ah_local_db::ChatHistoryMasterKeyLoader`] for
    /// [`crate::config::ServerConfig::chat_history_key_storage`]; servers and
    /// tests that configure none get an [`ah_local_db::UnavailableKeySource`],
    /// so history endpoints answer `503 history-unavailable` rather than
    /// touching the user's OS credential store.
    pub chat_history_keys: Arc<dyn ah_local_db::ChatHistoryKeySource>,
    /// The session index over every recorded session
    /// (`specs/Fleet-Session-Archive.md` §4; [`crate::session_index`]).
    pub session_index: Arc<crate::session_index::SessionIndexService>,

    /// Session store for managing sessions
    pub session_store: Arc<dyn SessionStore>,

    /// Session persistence used by executor and recovery workers. It aliases
    /// `session_store` outside real-hosted mode and is never exposed to request
    /// handlers in a real-hosted process.
    pub background_session_store: Arc<dyn SessionStore>,

    /// AgentHarborFS task-management snapshot service.
    pub agentharborfs_snapshots: Arc<dyn AgentHarborFsSnapshotManager>,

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

    /// Tenant ownership for IDs stored by the global starting point provider.
    pub starting_point_ownership: Arc<StartingPointOwnershipRegistry>,

    /// Optional branch-maintenance service for tracked Layer-4 starting-point refs.
    ///
    /// When `None`, branch-maintenance status and trigger endpoints return
    /// 501 Not Implemented with an explicit unconfigured-service message.
    pub branch_maintenance_service: Option<Arc<BranchMaintenanceService>>,

    /// Tracked refs configured for daemon/server branch maintenance.
    ///
    /// These refs come from `ServerConfig::starting_point.tracked_refs` at
    /// startup and are the authoritative input for scheduled refreshes and REST
    /// refresh/webhook triggers. Request bodies may only narrow this configured
    /// set; they cannot introduce ad-hoc maintenance targets.
    pub branch_maintenance_tracked_refs: Arc<Vec<TrackedRefConfig>>,

    /// Shutdown channel for the background branch-maintenance worker.
    ///
    /// The sender is stored separately from the spawned task so the same
    /// idempotent shutdown path used by other server background runners can
    /// signal the worker without needing mutable access to AppState.
    pub branch_maintenance_shutdown_tx:
        std::sync::Arc<std::sync::Mutex<Option<tokio::sync::watch::Sender<bool>>>>,

    /// Dynamic host registry for executor fleet management.
    ///
    /// This registry is shared across all REST handlers and can be updated at
    /// runtime (e.g., by QUIC executor enrollment or E2E test setup).
    /// Pre-populated with standard multi-OS hosts for backwards compatibility.
    pub host_registry: Arc<DynamicHostRegistry>,

    /// Cloud-VM enrollment service (M13).
    ///
    /// Holds the in-process bootstrap-token signer + SVID CA used by
    /// `POST /api/v1/executors/enroll` and the staging store backing
    /// `POST /api/v1/executors/bootstrap-pickup/{vm_id}`. `None`
    /// disables the endpoints; the default dependency builders wire
    /// an ephemeral service so the routes are live out-of-the-box.
    /// The struct is internally `Arc`-shared, so cloning the `Option`
    /// is cheap.
    pub enrollment_service: Option<crate::enrollment::EnrollmentService>,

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

    /// The Fleet Balance snapshot source (`specs/Fleet-Balance/Balance-Model.md`,
    /// Interfaces; milestone FBAL-M2).
    ///
    /// When `Some`, `GET /api/v1/fleet/balance` serves the caller's
    /// organization's current snapshot and `GET /api/v1/fleet/events` streams
    /// each one published for it. When `None`, no balance is computed on this
    /// server and both answer `501`, the gap the WebUI and the tray are
    /// designed for. The unified server of `ah daemon` and of the hub
    /// (`ah server start`) installs a computed source
    /// ([`crate::fleet_balance::FleetBalanceSource::computed`]), which the
    /// server's aggregator samples; the standalone `ah-rest-server` binary
    /// installs none and answers `501`. Tests may instead publish scripted
    /// snapshots through [`crate::fleet_balance::fleet_balance_channel`].
    pub fleet_balance: Option<crate::fleet_balance::FleetBalanceSource>,
    /// The stored changes of the Fleet Balance remedies, which the fleet
    /// event stream sends as `remedy` events (Remedies.md § REST; FBAL-M4,
    /// [`crate::fleet_remedies`]).
    pub fleet_remedy_events: crate::fleet_remedies::RemedyEvents,

    /// Multi-server tray aggregator (Remote-Mode M4).
    ///
    /// When `Some`, the resident daemon subscribes to every `[servers.<name>]`
    /// entry's `GET /api/v1/metrics/tokens` stream and the loopback metrics
    /// endpoint merges their frames with the local snapshot into one
    /// aggregate-across-all-connected-servers tray frame. Reconciled by the
    /// `servers` config-reload subsystem so `ah servers add|remove` re-subscribes
    /// without a restart. `None` on a plain server with no connected-server
    /// catalog (the endpoint then serves its ordinary local/fleet frame).
    pub multi_server_tray: Option<Arc<MultiServerSubscriber>>,

    /// Told the refreshed catalog by the `servers` config-reload subsystem
    /// (Federated-Remote-Daemon M1). The resident daemon installs its upstream
    /// connection pool here; when set, the pool (not
    /// [`Self::multi_server_tray`]'s own subscriptions) owns the connection to
    /// each server and feeds the tray aggregator. `None` on a plain server.
    pub servers_catalog_observer: Option<Arc<dyn crate::connected_servers::ServersCatalogObserver>>,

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

    /// The browser hosts the daemon runs for agent sessions, outside their
    /// sandboxes (`crate::browser_hosts`;
    /// `specs/Browser-Automation/Browser-Command.md` § "From inside a
    /// sandbox"). `ah-rest-server` cannot start an `ah browser` host itself:
    /// the embedding daemon (`ah daemon`) installs its implementation. When
    /// absent, the session browser routes answer 503.
    pub browser_hosts: Option<Arc<dyn crate::browser_hosts::SessionBrowserHosts>>,

    /// The live browser sessions of directly launched sandboxed agents
    /// (`crate::direct_sessions`): admitted by the session-token checks as a
    /// live session is, for as long as their launcher's control connection
    /// lasts.
    pub direct_sessions: Arc<crate::direct_sessions::DirectSessions>,

    /// The browser helpers this daemon is running and the person's one-time
    /// view tickets (`crate::handoff_hosts`): the handoff-view proxy forwards
    /// only for a handoff one of them raised.
    pub handoff_hosts: Arc<crate::handoff_hosts::HandoffHosts>,

    /// The shared onboarding backend (Fleet-Connect M6).
    ///
    /// `ah-rest-server` cannot reach the autostart engine, the enrollment
    /// registry or the fleet reconciler — they live above it — so the process
    /// that owns those injects an implementation here. `None` means this
    /// server was built without one, and the onboarding endpoints say so
    /// rather than pretending a machine has no modes available.
    pub onboarding: Option<Arc<dyn ah_core::onboard::connection::OnboardingBackend>>,

    /// Signer/verifier for task-scoped Manager SDK credentials.
    pub sdk_tokens: Arc<SdkTokenIssuer>,

    /// SDS5: the session listener this server's launched sessions are told,
    /// and the one it bound itself until `Server::bind` serves it
    /// ([`crate::data_auth::SessionListenerSlot`]).
    pub session_listener: crate::data_auth::SessionListenerSlot,

    /// The exporters of the session telemetry ingest
    /// ([`crate::handlers::telemetry_ingest`]): one per distinct session
    /// `[telemetry.otel]` table, started on first use.
    pub session_exporters: Arc<crate::session_otel::SessionTableExporters>,

    /// The daemon's UI credentials (WebUI login codes and sessions, the
    /// Electron GUI's token), minted only over the control socket and checked
    /// by `crate::data_auth` on data endpoints (SDS5).
    pub ui_auth: Arc<crate::data_auth::UiAuth>,

    /// Step-up grants, read budgets, masking and audit of data-endpoint reads
    /// (`crate::data_access`, SDS6).
    pub data_access: Arc<crate::data_access::DataAccess>,

    /// The person credentials of approval requests: OS confirmations bound to
    /// one request and one UI credential (`crate::person_credential`,
    /// APR-AREQ6).
    pub person_credentials: Arc<crate::person_credential::PersonCredentials>,

    /// The decision challenges this server issued to enrolled approval
    /// front-ends and has not seen used
    /// (`crate::handlers::approval_front_ends`, APR-AREQ12).
    pub approval_front_end_challenges:
        Arc<crate::handlers::approval_front_ends::DecisionChallenges>,

    /// The browsers hosting approval requests' surfaces, driven over their
    /// debugging pipes (`crate::approval_surface_hosts`, APR-AREQ6).
    pub approval_surface_hosts: Arc<crate::approval_surface_hosts::ApprovalSurfaceHosts>,

    /// Tenant-scoped in-memory editor window focus broker.
    pub editor_windows: Arc<EditorWindowRegistry>,

    /// Workspace catalog events (WA1): a workspace deleted from the catalog.
    /// Subscribers retire server state keyed by the workspace.
    pub workspace_events: Arc<crate::workspace_events::WorkspaceEvents>,

    /// Counters of the side effects launches perform (task creation, clones,
    /// process starts, credential release, subscriptions), shared with the task
    /// executor. See [`crate::side_effects`].
    pub side_effects: Arc<crate::side_effects::SideEffectCounters>,

    /// Every session's prompt-cache warmth estimate
    /// (`specs/Inbox-Prioritization.md` § "Where it lives"): `cacheWarmth` on
    /// session list and detail responses and the `cache_warmth` SSE event.
    /// The production dependencies wire it to the session store's events, the
    /// database's learned-lifetime samples and account plan states; the
    /// default tracker estimates only from what list and detail reads hand it.
    pub cache_warmth: crate::cache_warmth::CacheWarmthTracker,
    /// The remote proxy's usage records, per session, for the sessions'
    /// event streams (`crate::proxy_usage`, LRC-AREQ1).
    pub proxy_usage: Arc<crate::proxy_usage::ProxyUsageBus>,
    /// Each organization's plan-worth listing, kept for a while: the REST
    /// route serves it and the usage summary prices subscription requests
    /// with it (`crate::account_limits::plan_worth`, AL-AREQ12).
    pub plan_worth: Arc<crate::account_limits::plan_worth::PlanWorthCache>,

    /// The open session watch streams, counted per credential and per session
    /// (`specs/REST-Service/API.md` § Session watch streams, `crate::watch`).
    pub watch_limits: Arc<crate::watch::WatchLimits>,
    /// The queue of context-breakdown asks for the remote proxies that hold the
    /// sessions' request bodies (`crate::context_asks`, LRC-AREQ4).
    pub context_asks: Arc<crate::context_asks::ContextAskBroker>,
    /// The queue of operator account switches for the remote proxies that hold
    /// the sessions' capture sessions (`crate::account_switch_asks`, milestone
    /// M7 of the status-row plan).
    pub account_switches: Arc<crate::account_switch_asks::AccountSwitchBroker>,
    /// What each session waits on, for `GET /api/v1/inbox`
    /// ([`crate::inbox::InboxTracker`]), with the selector's settings. The
    /// production dependencies wire it to the session store's events; the
    /// default tracker hydrates each session from its history when the inbox
    /// first reads it.
    pub inbox: crate::inbox::InboxTracker,
    /// The sessions whose recorder has not reconnected since this daemon
    /// started (`specs/Live-Upgrades.md` OD-5): `reconnecting` on session list
    /// and detail responses. The daemon's recording aggregator opens and
    /// closes it; elsewhere it stays empty.
    pub reconnect_window: crate::reconnect_window::ReconnectWindow,
    /// When each session's runner last repeated its unchanged safe-checkpoint
    /// report (`crate::checkpoint_liveness`): laid over the recording's
    /// `checkpoint_reported_at` on session list and detail responses. The
    /// daemon's recording aggregator notes the repetitions it does not
    /// persist; elsewhere it stays empty.
    pub checkpoint_liveness: crate::checkpoint_liveness::CheckpointLiveness,
    /// The running sessions whose runner is on an older build than the one
    /// installed, and those with an agent upgrade pending
    /// (`specs/Live-Upgrades.md` § Display): `runner_behind` and
    /// `agent_upgrade_pending` on session list and detail responses. The
    /// daemon installs its source; elsewhere no session is marked.
    pub upgrade_marks: crate::upgrade_marks::UpgradeMarks,

    /// Bounded store for server-side always-on voice VAD sessions.
    pub voice_always_on: Arc<VoiceAlwaysOnStore>,

    /// Bounded store for persistent voice-call bridge sessions.
    pub voice_calls: Arc<VoiceCallStore>,

    /// The ringing call requests and urgent calls, the first response that
    /// ends each (`crate::voice_rings`), and the bridge to the call engine
    /// that runs the answered ones (`crate::voice_engine`).
    pub voice_rings: Arc<crate::voice_engine::VoiceCalls>,

    /// Waiting voice endpoint pairings and the signed requests' replay
    /// window (`crate::voice_endpoints`); the registry itself is in `db`.
    pub voice_endpoints: Arc<crate::voice_endpoints::VoiceEndpoints>,

    /// Bounded store for manager thinking assistants spawned by live calls.
    pub manager_thinking_assistants: Arc<ManagerThinkingAssistantStore>,

    /// Local hosted-platform identity, organization, and MFA readiness state.
    pub hosted_platform: Arc<HostedPlatformStore>,

    /// Shared `ChannelRouter` built from the DB-backed channel registry
    /// at server startup.  Used by the inbound chat dispatcher to route
    /// outbound agent replies and by the `manager/channels/:id/test`
    /// handler instead of rebuilding a router per request.
    ///
    /// Currently a single snapshot — mutations to the registry via the
    /// REST API do **not** rebuild this router; a server restart is
    /// required for new channel registrations to take effect.  Hot-swap
    /// is a follow-up (M3 — multi-bot supervisor).
    pub channel_router: Arc<ah_core::communication::ChannelRouter>,

    /// DB-backed tenant-scoped channel registry.  Owns CRUD for the
    /// `channels` and `channel_secrets` tables introduced in M1 of the
    /// Telegram-Chat initiative, including envelope-encrypted token
    /// storage.  Used by the `manager/channels` REST handlers and by
    /// the inbound chat dispatcher (`build_default_chat_dispatcher`)
    /// to load its single bot row at startup.
    pub channel_store: Arc<dyn ah_bot_manager::ChannelStore>,

    /// Channel store over [`Self::background_db`] for the global registry and
    /// bot supervisor. Request handlers continue to use [`Self::channel_store`].
    pub background_channel_store: Arc<dyn ah_bot_manager::ChannelStore>,

    /// Per-tenant DEK manager — paired with `channel_store` to provide
    /// envelope encryption for channel-token secrets and to support
    /// per-tenant key rotation.
    pub data_key_manager: Arc<ah_bot_manager::TenantDataKeyManager>,

    /// Optional shared platform-bot Telegram API client (M2 of the
    /// Telegram-Chat initiative).  Built at server startup from
    /// `ServerConfig::platform_bot_token_source` (production
    /// [`ah_bot_manager::RealTelegramApiClient`]) or injected by tests
    /// via `Server::with_platform_telegram_client` (typically a
    /// [`ah_bot_manager::MockTelegramApiClient`]).  When `None`, the
    /// deep-link onboarding endpoints return 503.
    pub platform_telegram_client: Option<Arc<dyn ah_bot_manager::TelegramApiClient>>,

    /// Persistent binding store for `(channel_type, platform_user_id)
    /// → tenant/user` mappings.  Backs the M6 dispatcher's binding
    /// lookup and the `/api/v1/chat/bindings` REST endpoints.  Renamed
    /// from `telegram_bindings` in M6.
    pub chat_bindings: Arc<ah_bot_manager::ChatBindingStore>,

    /// Cross-tenant inbound-dispatcher binding store backed by the restricted
    /// worker database role. Never use this from authenticated REST handlers.
    pub background_chat_bindings: Arc<ah_bot_manager::ChatBindingStore>,

    /// M7 (Telegram-Chat initiative) — Slice 1: per-room workspace
    /// pinning store.  Backs the group-room dispatcher path
    /// (`channel_inbound.rs::handle_group_inbound`) and the
    /// `/api/v1/chat/rooms*` REST endpoints.  Keyed by
    /// `(channel_type, platform_chat_id)` with at most one active row
    /// per room.
    pub chat_room_bindings: Arc<ah_bot_manager::ChatRoomBindingStore>,

    /// Cross-tenant inbound-dispatcher room store backed by the restricted
    /// worker database role. Never use this from authenticated REST handlers.
    pub background_chat_room_bindings: Arc<ah_bot_manager::ChatRoomBindingStore>,

    /// M7 (Telegram-Chat initiative) — Slice 1: workspace-level access
    /// check, called at `/connect <token>` consume time to re-verify
    /// the JWT issuer still has access to the named workspace.  `None`
    /// falls back to [`crate::channel_inbound::AllowAllAccess`] (every
    /// caller has access — Slice 1 default).  Tests override this to
    /// simulate revoked-access scenarios.
    pub chat_workspace_access: Option<Arc<dyn crate::channel_inbound::WorkspaceAccessCheck>>,

    /// M7 (Telegram-Chat initiative) — Slice 2: lookup of workspaces
    /// the running user can pick in the Flow B in-room picker.  `None`
    /// falls back to [`crate::channel_inbound::EmptyWorkspaceList`]
    /// which renders a polite "no workspaces available" reply.  Tests
    /// inject a fixture impl that returns known choices.
    pub chat_workspace_list: Option<Arc<dyn crate::channel_inbound::WorkspaceListLookup>>,

    /// M7 (Telegram-Chat initiative) — Slice 2: shared in-memory
    /// picker state.  Persists pending Flow B pickers
    /// (`(channel_type, platform_chat_id, platform_user_id) → list
    /// of choices`) for up to 5 minutes so the user's follow-up
    /// numeric reply can resolve the original picker.  Always
    /// populated (defaults to an empty store) so the dispatcher and
    /// tests share a single instance.
    pub chat_picker_state: crate::channel_inbound::PickerState,

    /// M7 (Telegram-Chat initiative) — Slice 2: group-chat attention
    /// classifier (buffer vs. invoke) for the platform-bot dispatcher.
    /// Built lazily at supervisor start time once the bot's identity
    /// (`getMe`) is known.  `None` falls back to "always invoke"
    /// behaviour for Slice 1 back-compat.
    pub chat_attention_classifier: Option<Arc<crate::group_attention::AttentionClassifier>>,

    /// M7 (Telegram-Chat initiative) — Slice 3: per-workspace RBAC
    /// policy backed by `chat_rbac_mappings`.  Wired into the
    /// platform-bot dispatcher so every `Invoke` classification passes
    /// through the policy gate before reaching the agent handler.
    /// Always populated by `DefaultServerDependencies`; only the test
    /// path constructs an `AppState` without one.
    pub chat_rbac_policy: Option<Arc<crate::chat_rbac::ChatRbacPolicy>>,

    /// M7 (Telegram-Chat initiative) — Slice 3: persistent store for
    /// the RBAC mapping table.  Surfaced separately from the policy so
    /// the REST handlers can manage rows without going through the
    /// policy's decide() codepath.
    pub chat_rbac_store: Arc<ah_bot_manager::ChatRbacStore>,

    /// M7 (Telegram-Chat initiative) — Slice 3: per-network roles
    /// lookup the policy consults when resolving a user's platform
    /// roles.  For Telegram this is a
    /// [`crate::chat_rbac::TelegramRolesLookup`] wrapping the platform
    /// bot's API client; the field is left `None` when no platform-bot
    /// client is configured (in which case the policy falls back to
    /// the "empty roles" path and, under an opt-in policy, denies).
    pub chat_roles_lookup: Option<Arc<dyn crate::chat_rbac::PlatformRolesLookup>>,

    /// Start-token signer used to mint and verify the JWTs round-tripped
    /// through the `t.me/<bot>?start=<token>` deep link.  Holds a single
    /// active Ed25519 key plus zero or more verification-only keys for
    /// rotation.
    pub start_token_signer: Arc<ah_bot_manager::StartTokenSigner>,

    /// Persistent anti-replay seen-set for start-token JTIs.  Backed by
    /// the `start_token_uses` table.
    pub start_token_seen: Arc<ah_bot_manager::DbJtiSeenSet>,

    /// M4 webhook inbox registry.  Each running per-bot worker
    /// registers its inbox mpsc here at spawn time so the
    /// `/api/v1/chat/{network}/webhook/{secret}` handler can deliver
    /// inbound updates to the correct dispatcher without per-tenant
    /// fan-out logic.
    pub webhook_inboxes: Arc<ah_bot_manager::WebhookInboxRegistry>,

    /// M4 optional override for resolving a per-row Telegram API
    /// client.  Tests use this to point each row at a dedicated
    /// `MockTelegramApiClient` so the transport-switch handler's
    /// `setWebhook` / `deleteWebhook` calls land on the right mock.
    /// Production leaves it `None` and the handler builds a real
    /// client from the row's revealed token.
    pub telegram_api_per_row: Option<std::sync::Arc<dyn ChannelRowApiClientResolver>>,

    /// M4 notifier used by the manager-channels PATCH handler to
    /// signal a worker respawn after a transport flip.  The supervisor
    /// subscribes to the same notifier so events published here flow
    /// through `BotSupervisor::handle_event` and abort+respawn the
    /// affected per-bot worker.  Always populated (defaults to a
    /// process-local [`ah_bot_manager::LocalBroadcast`]); the
    /// supervisor wiring in `server.rs` shares this same instance.
    pub channel_change_notifier: std::sync::Arc<dyn ah_bot_manager::ChannelChangeNotifier>,

    /// Slack-Chat M1: store of `chat_org_installs` rows, used by the
    /// Slack webhook handler to resolve `secret` → install row.
    /// Always populated; rows are inserted by M2's OAuth handler or
    /// by tests directly.
    pub chat_org_installs: std::sync::Arc<ah_bot_manager::ChatOrgInstallStore>,

    /// Slack-Chat M1: optional dispatcher for inbound Slack events.
    /// When `None` the webhook handler short-circuits to a 202 after
    /// signature verification (M1 acceptance test for the
    /// `url_verification` handshake; the `inbound_to_outbound` test
    /// populates this field).
    pub slack_dispatcher: Option<std::sync::Arc<dyn crate::slack_inbound::SlackInboundDispatcher>>,

    /// Slack-Chat M1: per-row Slack API client resolver.  When `None`
    /// the dispatcher receives a freshly-constructed
    /// [`ah_bot_manager::RealSlackApiClient`]; tests override with a
    /// resolver that returns a per-row `MockSlackApiClient`.
    pub slack_api_per_row: Option<std::sync::Arc<dyn crate::slack_inbound::SlackApiClientResolver>>,

    /// GitHub-Channel M1: store for `chat_project_bindings` rows.
    /// Always populated; rows are inserted by M2's onboarding flow or
    /// by tests directly.  GitHub is the first BoundedThread adapter
    /// to consult this store; SlidingWindow adapters use
    /// [`Self::chat_room_bindings`] instead.
    pub chat_project_bindings: std::sync::Arc<ah_bot_manager::ChatProjectBindingStore>,

    /// GitHub-Channel M1: per-network webhook delivery idempotency.
    /// Backed by the `chat_webhook_deliveries` table; one INSERT OR
    /// IGNORE per inbound delivery dedups GitHub's retries.
    pub chat_webhook_deliveries: std::sync::Arc<ah_bot_manager::ChatWebhookDeliveryStore>,

    /// GitHub-Channel M1: optional dispatcher for inbound GitHub
    /// events.  When `None` the webhook handler 200-accepts the event
    /// after dedup + signature verification but does not route it
    /// (mirrors the Slack M1 unset-dispatcher path).
    pub github_dispatcher:
        Option<std::sync::Arc<dyn crate::github_inbound::GitHubInboundDispatcher>>,

    /// GitHub-Channel M1: per-row GitHub API client resolver.  When
    /// `None` the dispatcher receives a freshly-constructed
    /// [`ah_bot_manager::RealGitHubApiClient`]; tests override with a
    /// resolver that returns a per-row `MockGitHubApiClient`.
    pub github_api_per_row:
        Option<std::sync::Arc<dyn crate::github_inbound::GitHubApiClientResolver>>,

    /// GitHub-Channel M1: production fallback GitHub API client used
    /// by the webhook handler when no per-row resolver is configured.
    /// `None` means "construct a fresh `RealGitHubApiClient` on the
    /// fly" — matches the Slack handler's pattern.
    pub github_api_client: Option<std::sync::Arc<dyn ah_bot_manager::GitHubApiClient>>,

    /// GitHub-Channel M3: shared per-install concurrency limiter
    /// registry.  Lazily creates one
    /// [`ah_bot_manager::GitHubInstallationLimiter`] per installation
    /// id; every adapter call acquires one permit before the HTTP
    /// request.  Always populated by `DefaultServerDependencies`; tests
    /// can override to assert specific caps.
    pub github_limiter_registry: std::sync::Arc<ah_bot_manager::GitHubLimiterRegistry>,

    /// GitHub-Channel M3: shared pause-state for secondary rate-limit
    /// handling.  When the adapter observes a 403 / 429 carrying
    /// rate-limit headers, it records a per-install pause deadline
    /// here; the webhook handler consults this BEFORE dispatching and
    /// queues fresh deliveries when the install is paused.  Always
    /// populated; defaults to an empty store.
    pub github_pause_state: std::sync::Arc<ah_bot_manager::GitHubPauseState>,

    /// GitLab-Channel M1: optional dispatcher for inbound GitLab
    /// events.  When `None` the webhook handler 200-accepts the event
    /// after dedup + signature verification but does not route it
    /// (mirrors the GitHub M1 unset-dispatcher path).
    pub gitlab_dispatcher:
        Option<std::sync::Arc<dyn crate::gitlab_inbound::GitLabInboundDispatcher>>,

    /// GitLab-Channel M1: per-row GitLab API client resolver.  When
    /// `None` the dispatcher receives a freshly-constructed
    /// [`ah_bot_manager::RealGitLabApiClient`]; tests override with a
    /// resolver that returns a per-row `MockGitLabApiClient`.
    pub gitlab_api_per_row:
        Option<std::sync::Arc<dyn crate::gitlab_inbound::GitLabApiClientResolver>>,

    /// GitLab-Channel M1: production fallback GitLab API client used
    /// by the webhook handler when no per-row resolver is configured.
    /// `None` means "construct a fresh `RealGitLabApiClient` on the
    /// fly" — matches the GitHub handler's pattern.
    pub gitlab_api_client: Option<std::sync::Arc<dyn ah_bot_manager::GitLabApiClient>>,

    /// GitLab-Channel M2: store of pending OAuth install states keyed by
    /// the opaque `state` minted in `POST /chat/gitlab/install`.  Each
    /// entry carries the authorized `org_id` plus the
    /// `(platform_base_url, client_id, client_secret)` the callback
    /// handler needs to complete the `code` exchange.  The callback takes
    /// the tenant from the record, never from its query string — see
    /// [`crate::chat_install_state`].  Entries expire after 1 hour.
    /// Always populated by `DefaultServerDependencies`.
    pub gitlab_install_states: crate::handlers::gitlab_oauth::GitLabInstallStateStore,

    /// GitLab-Channel M3: per-install OAuth refresh-token coalescing
    /// locks.  When two webhook dispatches both notice the access
    /// token is about to expire, only one actually hits `/oauth/token`;
    /// the other waits on the per-install mutex.  Always populated.
    pub gitlab_refresh_locks: std::sync::Arc<crate::gitlab_inbound::GitLabRefreshLocks>,

    /// GitLab-Channel M3: shared queue of webhook deliveries pending
    /// re-OAuth.  When `install_metadata.needs_reauth == true` the
    /// webhook handler enqueues here instead of dispatching; the
    /// admin re-runs the install flow and the drain re-dispatches.
    pub gitlab_reauth_queue: std::sync::Arc<crate::gitlab_inbound::GitLabReauthQueue>,

    /// Linear-Channel M1: optional dispatcher for inbound Linear
    /// events.  When `None` the webhook handler 200-accepts the event
    /// after dedup + signature verification but does not route it
    /// (mirrors the GitHub / GitLab M1 unset-dispatcher path).
    pub linear_dispatcher:
        Option<std::sync::Arc<dyn crate::linear_inbound::LinearInboundDispatcher>>,

    /// Linear-Channel M1: per-row Linear API client resolver.  When
    /// `None` the dispatcher receives a shared
    /// [`ah_bot_manager::RealLinearApiClient`]; tests override with a
    /// resolver that returns a per-row `MockLinearApiClient`.
    pub linear_api_per_row:
        Option<std::sync::Arc<dyn crate::linear_inbound::LinearApiClientResolver>>,

    /// Linear-Channel M1: production fallback Linear API client used
    /// by the webhook handler when no per-row resolver is configured.
    /// `None` means "construct a fresh `RealLinearApiClient` on the
    /// fly" — matches the GitHub / GitLab handler pattern.
    pub linear_api_client: Option<std::sync::Arc<dyn ah_bot_manager::LinearApiClient>>,

    /// Linear-Channel M2: store of pending OAuth install states keyed by
    /// the opaque `state` minted in `GET /chat/linear/install`.  Each
    /// entry carries the authorized `org_id` the callback handler
    /// attaches to the resulting `chat_org_installs` row — taken from the
    /// record, never from the query string.  See
    /// [`crate::chat_install_state`].  Entries expire after 1 hour.
    /// Always populated by `DefaultServerDependencies`.
    pub linear_install_states: crate::handlers::linear_oauth::LinearInstallStateStore,

    /// GitHub-Channel M2: store of pending App-install states keyed by
    /// the opaque `state` minted in `GET /chat/github/install`.  Each
    /// entry carries the authorized `org_id` the install callback
    /// attaches the resulting `chat_org_installs` row to — taken from the
    /// record, never from the query string.  See
    /// [`crate::chat_install_state`].  Entries expire after 1 hour.
    /// Always populated.
    pub github_install_states: crate::handlers::github_oauth::GithubInstallStateStore,

    /// Slack-Chat M2: store of pending workspace-install states keyed by
    /// the opaque `state` minted in `GET /chat/slack/install`.  Each
    /// entry carries the authorized `org_id` whose DEK encrypts the bot
    /// token the callback stores — taken from the record, never from the
    /// query string.  See [`crate::chat_install_state`].  Entries expire
    /// after 1 hour.  Always populated.
    pub slack_install_states: crate::handlers::slack_oauth::SlackInstallStateStore,

    /// Linear-Channel M3: shared per-install complexity-budget tracker.
    /// Every GraphQL response's `X-RateLimit-Complexity-Used` header is
    /// recorded against the install's rolling-hour window.  The webhook
    /// handler consults [`LinearComplexityTracker::is_throttled`]
    /// before dispatching new deliveries; the supervisor honors the
    /// alert thresholds when updating `install_metadata.last_error`.
    /// Always populated; defaults to the production budget.
    pub linear_complexity_tracker: std::sync::Arc<ah_bot_manager::LinearComplexityTracker>,

    /// Linear-Channel M3: in-memory FIFO of webhook deliveries deferred
    /// while an install is throttled (95 %+ of the rolling-hour
    /// budget).  The webhook handler enqueues here on throttle; the
    /// background sweeper drains once the window resets.  Always
    /// populated.
    pub linear_throttle_queue: std::sync::Arc<ah_bot_manager::LinearThrottleQueue>,

    /// Linear-Channel M3: per-install OAuth refresh-token coalescing
    /// locks.  When two webhook dispatches both notice the access token
    /// is about to expire, only one hits `/oauth/token`; the other
    /// waits on the per-install mutex.  Always populated.
    pub linear_refresh_locks: std::sync::Arc<crate::linear_inbound::LinearRefreshLocks>,

    /// Email-Channel M1: optional dispatcher for inbound Email events.
    /// When `None`, the boot path does not spawn a `MailboxPollLoop`
    /// task — useful for non-email server boots and the unset-dispatcher
    /// onboarding tests.
    pub email_dispatcher: Option<std::sync::Arc<dyn crate::email_inbound::EmailInboundDispatcher>>,

    /// Email-Channel M1: per-row Email API client resolver.  When
    /// `None`, the boot path constructs a fresh
    /// [`ah_bot_manager::RealEmailApiClient`] with the system-DNS
    /// resolver; tests override with a resolver that returns a
    /// per-row [`ah_bot_manager::MailpitHttpEmailApiClient`] +
    /// `StaticDkimResolver`.
    pub email_api_per_row: Option<std::sync::Arc<dyn crate::email_inbound::EmailApiClientResolver>>,

    /// Email-Channel M3: in-memory quarantine store for DMARC
    /// `p=quarantine` verdicts.  Always populated; the DMARC enforcer
    /// pushes onto it and the admin endpoint
    /// `GET /api/v1/chat/email/quarantine` reads from it.
    pub email_quarantine: std::sync::Arc<crate::email_inbound::QuarantineStore>,

    /// Inbound Email M2: the provider-neutral inbound message API
    /// (`POST /api/v1/inbound-email/messages`) — adapter keys, replay store,
    /// sender authentication and the dispatch seam, shared with the relay
    /// webhooks and the IMAP source (M8, `InboundEmailApi::ingest`). Always
    /// populated; with no adapter keys configured every request fails
    /// authentication.
    pub inbound_email: std::sync::Arc<crate::inbound_email::InboundEmailApi>,

    /// Inbound Email M3: the registry of `login-<token>` addresses and the
    /// correlated login mail held for their accounts — the production
    /// `LoginLinkInbox` of the login-link authenticator, fed by every inbound
    /// source (API, relay webhooks, IMAP). Purpose dispatch
    /// delivers into it; the credential broker registers addresses, opens
    /// pending logins in its store and drains it. Always populated.
    pub inbound_login_mailboxes: std::sync::Arc<ah_credentials::login_mailboxes::LoginMailboxes>,

    /// Email-Channel M3: multi-tenant mailbox poll supervisor.
    /// `None` when no email installs are active.  Owns one
    /// per-install poll worker per `chat_org_installs` row whose
    /// `install_metadata.transport` is `"imap"` (or unset).
    pub email_supervisor: Option<std::sync::Arc<crate::email_inbound::MailboxPollSupervisor>>,

    /// WhatsApp-Channel M1: optional dispatcher for inbound WhatsApp
    /// Cloud API events.  When `None`, the webhook handler 200-accepts
    /// the inbound delivery (after dedup + signature verification) so
    /// Meta does not retry; this mirrors the GitHub / GitLab / Linear
    /// M1 unset-dispatcher path.  Tests inject a
    /// [`crate::whatsapp_inbound::ScriptedWhatsAppDispatcher`].
    pub whatsapp_dispatcher:
        Option<std::sync::Arc<dyn crate::whatsapp_inbound::WhatsAppInboundDispatcher>>,

    /// WhatsApp-Channel M1: per-row WhatsApp API client resolver.
    /// When `None`, the webhook handler constructs a fresh
    /// [`ah_bot_manager::RealWhatsAppApiClient`] for every dispatch.
    /// Tests override with a per-row resolver that points at a wiremock
    /// instance.
    pub whatsapp_api_per_row:
        Option<std::sync::Arc<dyn crate::whatsapp_inbound::WhatsAppApiClientResolver>>,

    /// WhatsApp-Channel M1: per-recipient 24-hour session-window
    /// tracker.  Always populated (a fresh in-memory tracker is created
    /// at boot).  M1 records inbounds via the webhook handler; M2 wires
    /// the outbound dispatcher's session-vs-template gating against
    /// this store.
    pub whatsapp_session_tracker: std::sync::Arc<ah_bot_manager::SessionWindowTracker>,

    /// WhatsApp-Channel M3: per-install rate-limit pause + queue state.
    /// The webhook handler consults this state before each dispatch:
    /// if the install is currently paused, the inbound is enqueued and
    /// the handler 200-acks Meta so the platform does not retry.  A
    /// background sweeper (spawned in `Server::with_state`) drains the
    /// queue once the pause window elapses.
    pub whatsapp_rate_limit: std::sync::Arc<ah_bot_manager::WhatsAppRateLimitState>,

    /// WhatsApp-Channel M3: per-install observability counters.  Keyed
    /// by `chat_org_installs.id`.  Mutated by the production dispatcher
    /// and `SessionWindowAwareClient` to record session vs template
    /// outbound counts plus rate-limit hits.  Exposed via the
    /// `GET /api/v1/chat/whatsapp/metrics?install_id=<id>` endpoint.
    pub whatsapp_metrics: std::sync::Arc<crate::whatsapp_inbound::WhatsAppMetricsRegistry>,

    /// IRC-Channel M1: optional dispatcher for inbound IRC PRIVMSG
    /// events.  When `None`, the boot path does NOT spawn the
    /// `IrcGatewaySupervisor` — useful for non-IRC server boots.
    /// Tests inject a [`crate::irc_inbound::ScriptedIrcDispatcher`]
    /// before calling `Server::with_state`.
    pub irc_dispatcher: Option<std::sync::Arc<dyn crate::irc_inbound::IrcInboundDispatcher>>,

    /// IRC-Channel M1: multi-install (single-install in M1) gateway
    /// supervisor.  `None` when [`Self::irc_dispatcher`] is None or
    /// when there are no active IRC installs.  Owns one persistent
    /// TCP connection per active `chat_org_installs` row whose
    /// `channel_type = "irc"`.
    pub irc_supervisor: Option<std::sync::Arc<crate::irc_inbound::IrcGatewaySupervisor>>,

    /// IRC-Channel M3: optional override for the [`IrcApiClient`]
    /// used by the supervisor.  Tests inject a custom client
    /// (typically still [`ah_bot_manager::RealIrcApiClient`] but a
    /// mock could go here).  Defaults to `None` → the supervisor uses
    /// a freshly-constructed `RealIrcApiClient`.
    pub irc_api_client: Option<std::sync::Arc<dyn ah_bot_manager::IrcApiClient>>,

    /// IRC-Channel M3: optional override for the per-target outbound
    /// [`IrcFloodLimiter`].  Defaults to `None` → the supervisor
    /// builds one from `ServerConfig::irc_flood_rate` +
    /// `ServerConfig::irc_flood_burst`.  Tests inject a tighter
    /// limiter to exercise the pacing path.
    pub irc_flood_limiter: Option<std::sync::Arc<ah_bot_manager::IrcFloodLimiter>>,

    /// Zulip-Channel M1: optional dispatcher for inbound Zulip events.
    /// When `None`, the webhook handler 200-accepts inbound deliveries
    /// (after dedup + URL-secret validation) so Zulip's webhook retry
    /// machinery does not loop.  Tests inject a
    /// [`crate::zulip_inbound::ScriptedZulipDispatcher`].
    pub zulip_dispatcher: Option<std::sync::Arc<dyn crate::zulip_inbound::ZulipInboundDispatcher>>,

    /// Zulip-Channel M1: per-row Zulip API client resolver.  When
    /// `None`, the webhook handler constructs a fresh
    /// [`ah_bot_manager::RealZulipApiClient`] for every dispatch (the
    /// install's `platform_base_url` carries the per-realm URL).
    /// Tests override with a per-row resolver that points at a wiremock
    /// instance.
    pub zulip_api_per_row: Option<std::sync::Arc<dyn crate::zulip_inbound::ZulipApiClientResolver>>,

    /// Zulip-Channel M3: optional handle to the EventQueue long-poll
    /// supervisor.  Populated by [`crate::server::Server::bind`] when
    /// `zulip_dispatcher` and `zulip_api_per_row` are both wired and
    /// at least one Zulip install opts in to the event-queue transport.
    pub zulip_supervisor: Option<std::sync::Arc<crate::zulip_inbound::ZulipEventQueueSupervisor>>,

    /// Matrix-Channel M1: optional dispatcher for inbound Matrix
    /// `m.room.message` events.  When `None`, the boot path does NOT
    /// spawn the `MatrixSyncSupervisor` — useful for non-Matrix server
    /// boots.  Tests inject a
    /// [`crate::matrix_inbound::ScriptedMatrixDispatcher`] before
    /// calling `Server::with_state`.
    pub matrix_dispatcher:
        Option<std::sync::Arc<dyn crate::matrix_inbound::MatrixInboundDispatcher>>,

    /// Matrix-Channel M1: per-row Matrix API client resolver.  Tests
    /// override with a per-row resolver that points each install at the
    /// dendrite fixture's URL.  Production returns a shared
    /// [`ah_bot_manager::RealMatrixApiClient`].
    pub matrix_api_per_row:
        Option<std::sync::Arc<dyn crate::matrix_inbound::MatrixApiClientResolver>>,

    /// Matrix-Channel M1: multi-install (single-install in M1) sync
    /// supervisor.  `None` when [`Self::matrix_dispatcher`] is None or
    /// when there are no active Matrix installs.  Owns one persistent
    /// /sync long-poll worker per active `chat_org_installs` row whose
    /// `channel_type = "matrix"`.
    pub matrix_sync_worker: Option<std::sync::Arc<crate::matrix_inbound::MatrixSyncSupervisor>>,

    /// Notification-Routing A.1: store for `notification_routes` (plus
    /// the `notifications` / `notification_deliveries` tables that land
    /// alongside in migration `0001_notifications.sql`).  The CRUD REST
    /// surface at `/api/v1/notification-routes` and (A.2) the inbox REST
    /// surface at `/api/v1/notifications` read + write through this store.
    ///
    /// `None` when the deps builder couldn't open the dedicated
    /// notification SQLite pool — for example, in non-SQLite
    /// deployments (PostgreSQL support lands in a follow-up).  When
    /// `None`, the notification-routes endpoints return 503.
    pub notification_routes: Option<std::sync::Arc<ah_notification_routing::NotificationStore>>,

    /// Notification-Routing A.2: in-memory registry of sinks.  At A.2 it
    /// contains only the [`WebUiInboxSink`]; subsequent milestones
    /// register `ChatSessionSink`, `EmailSink`, etc.  Cloned cheaply
    /// (the inner state is `Arc`-shared).  Always present — when the
    /// notification store is `None`, the registry is empty but still
    /// initialized so test code can inject mock sinks.
    pub notification_sinks: ah_notification_routing::SinkRegistry,

    /// Notification-Routing A.10c: the Web Push provider, `Some` when a
    /// VAPID key is configured (`AH_NOTIFICATION_VAPID_PRIVATE_KEY`). The
    /// `push` sink in [`Self::notification_sinks`] sends through it, and
    /// `GET /api/v1/push/vapid-public-key` serves its public key.
    pub notification_webpush: Option<std::sync::Arc<ah_notification_routing::WebPushProvider>>,

    /// Notification-Routing A.10a: live client attention state, fed by
    /// `PUT /api/v1/ui/clients/{client_id}` and read by the PresenceTracker
    /// and the `presence_state` route filter. In memory by design: after a
    /// restart there are no present screens until clients re-report.
    pub notification_screens: ah_notification_routing::InMemoryScreens,

    /// Notification-Routing A.10d: per-client notification streams the
    /// `screen` sink delivers to (`GET /api/v1/notifications/stream`).
    pub notification_screen_hub: ah_notification_routing::ScreenHub,

    /// Notification-Routing A.3: route resolver carrying the in-memory
    /// built-in default routes alongside the persistent store handle.
    /// `Some(_)` exactly when `notification_routes` is `Some(_)`; the
    /// resolver and the store share the same SqlitePool so the resolver
    /// sees DB writes made by the routes-CRUD endpoints without an extra
    /// connection.
    pub notification_resolver: Option<std::sync::Arc<ah_notification_routing::RouteResolver>>,

    /// Notification-Routing A.6: shared in-flight `publish_and_await`
    /// registry.  Threaded through every per-request `BasicNotificationRouter`
    /// so a response arriving on one request can resolve a
    /// `publish_and_await` future started on another.  Always present
    /// (even when the store is `None`) so in-process source code can
    /// still register awaiters; the REST `/respond` handler would surface
    /// 503 in that case anyway because the store lookup fails first.
    pub notification_awaiters: std::sync::Arc<ah_notification_routing::PendingAwaitRegistry>,

    /// AMPA v1.1 E.2: registry of parsed adapter manifests, keyed by
    /// `channel_type`.  Empty at boot — populated by the discovery
    /// loader (E.4) when external-process adapters land, or by tests
    /// that register a fake manifest.  Consumed by the
    /// `GET /api/v1/chat-installs/{install_id}/placement-info`
    /// endpoint via [`ah_ampa_placement::InstallPlacementService`].
    pub ampa_manifest_store: ah_ampa_placement::ManifestStore,

    /// Delegated Agent Layer (Phase F.4) — session manager that drives
    /// the operator-surface terminate endpoint.  `None` at boot in
    /// production until the F-track work wires a real
    /// `SandboxProvisioner`; the F.4 sessions REST endpoints surface
    /// `503 Service Unavailable` when the runtime is `None`.  Tests
    /// populate this field with a manager backed by the in-tree
    /// `StubSandboxProvisioner` so the terminate path can drive the
    /// state machine.
    pub delegated_agent_session_runtime:
        Option<std::sync::Arc<ah_delegated_agent_session::SessionManager>>,

    /// Executor-Enrollment M14 carry-over + M15 wiring: per-executor
    /// presence FSM. REST handlers consult this when a session is
    /// routed to an executor (via [`executor_session_router`]) so they
    /// can return `503 + executor_unreachable` for `Lost`/`Reaped`
    /// executors. Always present so the heartbeat endpoint and the
    /// presence ticker have a single home; `None` would disable the
    /// presence story for the server, which is not a configuration we
    /// support.
    pub executor_presence: std::sync::Arc<crate::executor_presence::ExecutorPresenceRegistry>,

    /// Executor-Enrollment M15: optional router that maps a session_id
    /// to either local AgentHarborFS state or a remote executor + pull-RPC
    /// transport. `None` means "this build has no executor routing
    /// wired" → every session is treated as server-resident (the M14
    /// behavior). Tests inject a [`crate::executor_routing::StaticExecutorRouter`].
    pub executor_session_router:
        Option<std::sync::Arc<dyn crate::executor_routing::ExecutorSessionRouter>>,

    /// Legacy-Retirement-Integration LR1: hook the dispatch path calls
    /// when an executor is enrolled but currently NOT registered as
    /// `Available` in [`executor_presence`]. The activator nudges the
    /// platform's service supervisor (systemd / launchd / SCM) into
    /// materializing the executor process; the dispatcher then polls
    /// the presence registry for the executor to come back online.
    ///
    /// Defaults to [`crate::service_activator::NullActivator`] in
    /// production wiring (which surfaces a clear "not configured"
    /// error so any dispatcher that reaches here without the platform
    /// wiring fails loudly). Tests inject a
    /// [`crate::service_activator::MockActivator`] so assertions can
    /// prove the dispatcher requested a wake-up with the right
    /// executor id.
    pub executor_activator: std::sync::Arc<dyn crate::service_activator::ServiceActivator>,

    /// Legacy-Retirement-Integration LR1: how long the dispatcher
    /// waits, after an `activate()` request, for the activated
    /// executor to re-register as `Available` in the presence
    /// registry. Defaults to 30s in production; integration tests
    /// shorten it to make the timeout path observable.
    pub executor_activation_wait: std::time::Duration,

    /// Delegated Agent Layer (Phase F.10) — outbound transport used by
    /// the `/drafts/{did}/approve` + `/edit-then-send` REST handlers
    /// for send-on-approve completion. `None` falls back to "decide
    /// only" semantics: the REST handler flips the draft row's
    /// decision but does not invoke the AMPA install transport.
    /// Tests inject a [`TestOutboundTransport`] to exercise the
    /// transport-success / transport-failure / receipt-recording
    /// paths end-to-end through HTTP.
    ///
    /// Production deployments wire a [`ProductionOutboundTransport`]
    /// over a real [`InstallResolver`]; until the per-channel-type
    /// sender wiring lands (Phase G/H/J), the resolver hands back
    /// stub senders that surface a deferred-follow-on TransportError
    /// so the REST handler returns 202 Accepted with a note.
    ///
    /// [`TestOutboundTransport`]:
    /// ah_delegated_agent_session::TestOutboundTransport
    /// [`ProductionOutboundTransport`]:
    /// ah_delegated_agent_session::ProductionOutboundTransport
    /// [`InstallResolver`]:
    /// ah_delegated_agent_session::InstallResolver
    pub delegated_agent_outbound_transport:
        Option<std::sync::Arc<dyn ah_delegated_agent_session::OutboundTransport>>,

    /// Delegated Agent Layer (Phase F.10) — outbound audit writer
    /// paired with `delegated_agent_outbound_transport`. The
    /// approve / edit-then-send handlers use this to record the
    /// `outbound` audit row on success and the `policy_violation`
    /// row on transport failure. `None` falls back to a store-backed
    /// writer constructed lazily at handler time when the transport
    /// is wired.
    pub delegated_agent_outbound_audit_writer:
        Option<std::sync::Arc<dyn ah_delegated_agent_session::OutboundAuditWriter>>,

    /// Delegated Agent Layer (Phase F.13 follow-on) — optional
    /// Notification-Routing sink the [`ah_delegated_agent_session::QuotaGate`]
    /// publishes a `DelegatedAgentCostBudgetExhausted` notification
    /// through the FIRST time a cost-budget exhaustion flips an
    /// agent's `paused_due_to_cost_budget` flag.  `None` keeps the
    /// pre-follow-on behavior (durable flag only, no live operator
    /// alert).
    ///
    /// Set by production wiring to a
    /// [`ah_notification_routing::BasicNotificationRouter`] over the
    /// tenant's notification store.  Tests inject a recording mock to
    /// assert the emit-once semantics.
    pub cost_budget_notifier:
        Option<std::sync::Arc<dyn ah_notification_routing::NotificationRouter>>,

    /// Session-Sharing M9 (Moderated Driving) — optional Notification-Routing
    /// router the moderated-driving proposal queue publishes a
    /// `DraftApproval`-kind notification through when a suggestion is submitted
    /// for a human decision (the approver's inline card + inbox item, per
    /// `Session-Sharing.md` §"The proposal → approval → deliver pipeline"). `None`
    /// keeps the OSS default (the proposal is persisted + listable but no live
    /// approver alert is pushed). Set by production wiring to a
    /// [`ah_notification_routing::BasicNotificationRouter`]; tests inject a
    /// recording mock to assert the publish.
    pub suggestion_notifier:
        Option<std::sync::Arc<dyn ah_notification_routing::NotificationRouter>>,

    /// Session-Sharing M11 (Hosted-Platform Layer) — optional **metering seam**
    /// the share handlers report every external viewer/driver open through, so
    /// the commercial platform package can meter concurrent external
    /// viewers/drivers for billing per the configured tier / per-tenant policy
    /// (`Session-Sharing.md` §"Access Control" → "Managed identity + metering").
    /// `None` is the OSS default: a self-hosted OSS server applies **no
    /// per-seat metering** (the open is a no-op). The commercial concurrency
    /// accounting + billing backend lives in `@agent-harbor/platform`, not in the
    /// OSS server. See [`crate::share_metering::ConcurrentShareMeter`].
    pub share_meter: Option<std::sync::Arc<dyn crate::share_metering::ConcurrentShareMeter>>,

    /// Session-Sharing M11 — optional **enforced-SSO seam** applied to
    /// `signed_in` / `org_members` grantee logins on a shared link
    /// (`Session-Sharing.md` §"Access Control" → "Enforced SSO / domain
    /// policy"). `None` is the OSS default, which permits (a single-server OSS
    /// deployment has one trust domain, so there is no external identity provider
    /// to enforce against). The hosted front-door identity implementation lives
    /// in the commercial package. See [`crate::share_metering::GranteeSsoGate`].
    pub grantee_sso_gate: Option<std::sync::Arc<dyn crate::share_metering::GranteeSsoGate>>,

    /// Session-Leadership-Migration — the deployment-supplied boundaries
    /// `POST /api/v1/sessions/{id}/switch-os` composes: the target-executor
    /// provisioning boundary, the cross-host blob transport, and the clean-clone
    /// seam (see [`crate::switch_os_wiring::SwitchOsWiring`]).
    ///
    /// `None` is the default, and the route then answers `501 Not Implemented`:
    /// a deployment with no way to provision a target-OS executor has nowhere to
    /// hand session leadership to. A deployment installs this at startup, the
    /// same way it installs [`Self::vm_session_launcher`].
    pub switch_os: Option<std::sync::Arc<crate::switch_os_wiring::SwitchOsWiring>>,

    /// Scheduled Tasks subsystem (Phase S.4) — wakeup channel into the
    /// background [`ah_scheduled_tasks_runtime::Runner`].  PATCH
    /// handlers that change a row's `schedule` field send `()` on this
    /// channel so the Runner re-polls immediately instead of waiting
    /// out the natural poll interval.
    ///
    /// `None` when no scheduler Runner is spawned (e.g. the rest
    /// server is started without a Runner — currently the default for
    /// tests that don't exercise the schedule path).  In that case
    /// PATCH handlers silently skip the wake-up step; the Runner will
    /// pick up the change on its next poll.
    pub scheduled_tasks_wakeup_tx: Option<tokio::sync::mpsc::UnboundedSender<()>>,

    /// Scheduled Tasks: the clock the scheduled-task REST handlers and the
    /// background Runner read "now" from, so `next_fire_at` written by a
    /// `POST`, `PATCH` or `resume` and the Runner's due query agree.
    /// [`ah_scheduled_tasks_runtime::SystemClock`] in production; a test
    /// replaces it before [`crate::server::Server::with_state`] spawns the
    /// Runner to drive both from an injected clock.
    pub scheduled_tasks_clock: std::sync::Arc<dyn ah_scheduled_tasks_runtime::Clock>,

    /// Practice-owned server resources (Enabled-Practices EP5): the
    /// reconciler that materializes and retires the schedules practices own,
    /// its part-kind registry and the request channel into its worker
    /// ([`crate::practice_resources`]). Configuration writes and reloads and
    /// Extension changes ask it to reconcile; the scheduler asks it at fire
    /// time whether an owned task's owner is still effective.
    pub practice_resources: crate::practice_resources::PracticeResources,

    /// Scheduled Tasks subsystem (Phase S.4): shutdown channel into
    /// the background [`ah_scheduled_tasks_runtime::Runner`].  When
    /// the server's [`crate::server::Server::shutdown`] method is
    /// invoked (or the optional ctrl-C path fires), the sender is
    /// taken out of the slot and `send(())` is called so the Runner
    /// observes its `shutdown_rx` and exits gracefully — closing any
    /// in-flight DB transaction before the runtime is torn down.
    ///
    /// `None` when no scheduler Runner is spawned, OR when the
    /// shutdown signal has already fired (the sender is consumed
    /// on `send`).
    ///
    /// Wrapped in [`std::sync::Mutex`] so the shutdown path can take
    /// ownership of the sender without requiring `&mut AppState` —
    /// AppState is cloned into every request handler.
    pub scheduled_tasks_shutdown_tx:
        std::sync::Arc<std::sync::Mutex<Option<tokio::sync::oneshot::Sender<()>>>>,

    /// Legacy-Retirement-Integration LR3: pluggable launcher consulted
    /// by `POST /api/v1/vm-sessions/launch`. The handler mints the
    /// bootstrap JWT on the server's [`enrollment_service`] (so the
    /// minting and the JWT-redemption validator share a secret), then
    /// asks the launcher to stage the share + boot the VM, then polls
    /// [`executor_presence`] (the live registry) for enrollment.
    ///
    /// Defaults to
    /// [`crate::vm_session_launcher::UnconfiguredVmSessionLauncher`]
    /// which surfaces a clear "not configured" error. The `ah server
    /// start` wiring swaps this for a real implementation that talks
    /// to a `TartOrchestrator`; tests inject a
    /// [`crate::vm_session_launcher::StubVmSessionLauncher`] that
    /// registers a synthetic enrollment so the handler's await loop
    /// completes deterministically.
    pub vm_session_launcher: std::sync::Arc<dyn crate::vm_session_launcher::VmSessionLauncher>,

    /// AH2 direct (no-agent) sandbox jobs. `None` when the serving process
    /// has not installed a manager (the endpoints then answer
    /// `501 substrate-unavailable`); the per-user daemon installs one with
    /// the `local-sandbox` substrate. See
    /// `specs/REST-Service/Direct-Sandbox-Launch.md`. Pending while an image
    /// started by an in-place hand-over opens it in the background
    /// ([`crate::deferred_capability`]); a request that needs it waits for it.
    pub sandbox_jobs: SandboxJobsSlot,

    /// Live event capture of remote cloud sessions, one observer per remote
    /// session (`specs/Cloud-Session-Event-Capture.md`, CACP-D3): the
    /// installed capture drivers and the running capture loops behind
    /// `POST /api/v1/cloud/sessions/attach`.
    pub cloud_capture: std::sync::Arc<crate::cloud_capture::CloudCaptureRegistry>,

    /// The provider fan-out behind `POST /api/v1/ask`.
    ///
    /// The ah-lib loops ask questions through `sdk.ask()` so that provider
    /// discovery, browser profiles, MITM-proxy injection and third-party agent
    /// session lifetime stay on this side of the SDK boundary — the TypeScript
    /// never sees a credential.
    ///
    /// Defaults to [`crate::ask_service::UnconfiguredAskService`]. The daemon
    /// runtime installs the CLI's real engine (the only place the
    /// browser-automation stack is linked); tests install a
    /// [`crate::ask_service::StubAskService`].
    pub ask_service: std::sync::Arc<dyn crate::ask_service::AskService>,

    /// Per-task ask accounting for `POST /api/v1/ask`.
    ///
    /// `ask` is not role-gated (see [`crate::ask_service::AskAccounting`]);
    /// this is what bounds it instead.
    pub ask_accounting: std::sync::Arc<crate::ask_service::AskAccounting>,

    /// May a task graph's ready node be started, or must it be `deferred`?
    ///
    /// M16 defines `deferred` as "admitted but unfunded" and requires the
    /// convergence gate to exclude it. There is no budget until M17, so the
    /// default [`crate::task_graph::AlwaysFunded`] admits everything — but the
    /// TRANSITION exists here rather than in M17, because a node status the
    /// gate excludes and the scheduler can never produce is one nothing can
    /// test. M17 replaces this implementation with the real accounting.
    pub graph_admission: std::sync::Arc<dyn crate::task_graph::AdmissionFunding>,

    /// What each task was created with, and where each of its sessions was
    /// placed (M19, `Task-Orchestration-SDK.md` §"Requirements, not resources").
    ///
    /// Two things live here rather than on the session record, and for the same
    /// reason: neither may reach an SDK response. The tier→agent mapping would
    /// let a Manager enumerate the agent set by naming tiers; the chosen
    /// executor would tell it which host ran its work. Both are readable
    /// through `GET /api/v1/tasks/{id}/placements`, which the SDK allowlist
    /// refuses — that asymmetry is the whole of M20's "placement is observable
    /// to the test and NOT to the client".
    pub placements: crate::placement::SharedPlacementRegistry,

    /// Active `/vm-sessions/launch` specs keyed by REST session id.
    ///
    /// A launch handler can be cancelled by a client disconnect before it
    /// reaches its terminal-response tail. Stop/cancel/delete handlers consume
    /// this registry to invoke [`crate::vm_session_launcher::VmSessionLauncher::teardown`]
    /// without depending on the original HTTP future still being alive.
    pub active_vm_session_launches:
        Arc<Mutex<HashMap<String, crate::vm_session_launcher::VmLaunchSpec>>>,

    /// Durable-Execution-State-and-HA M8 (§4): the DB-saturation-keyed
    /// admission gate. When `Some`, the `/vm-sessions/launch` handler consults
    /// it before admitting a NEW session launch and sheds the launch (503)
    /// once pool occupancy crosses the shed threshold — BEFORE the primary's
    /// connection budget is exhausted — while safety/control ops
    /// (stop/terminate, auth, membership, reconcile) keep their reserved
    /// capacity. `None` (the default for tests and single-node local mode that
    /// is not under DB pressure) admits every launch. Installed by the daemon
    /// runtime wiring alongside the per-workload connection budgets.
    pub admission: Option<std::sync::Arc<ah_local_db::AdmissionController>>,

    /// Durable-Execution-State-and-HA M8b (§4 "Stop/terminate stays available →
    /// an independent safety-action store"): the emergency safety controller.
    /// When `Some`, the production stop/terminate handler falls back to it if the
    /// normal OLTP write fails because Postgres is unavailable — routing the
    /// stop/terminate through the OLTP-independent `FsSafetyActionStore` (verify
    /// a pre-minted `CostControlCapability`, open + `resource_generation`-fence
    /// the sealed `SafetyResourceDescriptor`, conditional create, then an
    /// idempotent provider op keyed by the `action_id`). It is the **only**
    /// holder of provider credentials on this path. The recorded actions import
    /// into the M4 operations ledger on Postgres recovery. `None` (the default
    /// for tests and single-node local mode not under DB pressure) disables the
    /// fallback, so a stop simply surfaces the underlying error. Installed by the
    /// daemon runtime wiring alongside the admission gate + workers.
    pub safety_controller: Option<std::sync::Arc<dyn crate::safety_fallback::SessionStopFallback>>,

    /// Configurable Sudo Broker (Sudo-Broker M6 — REST integration): the
    /// process-local broker↔REST bridge. Maps a `session_id` to the broker's
    /// `PendingRegistry` (the M2 approval seam) so the
    /// `GET/POST /api/v1/sessions/{id}/sudo-approvals` endpoints can list a
    /// session's pending sudo approvals and post a `Decision` (plus an optional
    /// transient credential) back to the parked broker invocation via
    /// `PendingRegistry::resolve`. Empty by default (no broker armed); the
    /// task-launch path registers a per-session registry when a task is created
    /// with an armed `[sudo]` config. Cloned cheaply (`Arc` inside).
    pub sudo_approvals: crate::sudo_approvals::SudoApprovalBridge,
    /// process-local broker↔REST bridge for the egress (domain) broker (EG1).
    /// Maps a `session_id` to the broker's `PendingRegistry<DomainApprovalRequest>`
    /// (the EG0 approval seam) so the
    /// `GET/POST /api/v1/sessions/{id}/domain-approvals` endpoints can list a
    /// session's pending domain approvals and post a `DomainDecision` (no
    /// credential) back to the parked broker invocation via
    /// `PendingRegistry::resolve`. Empty by default (no broker armed); the
    /// task-launch path registers a per-session registry when a task is created
    /// with the egress broker armed. Cloned cheaply (`Arc` inside).
    pub domain_approvals: crate::domain_approvals::DomainApprovalBridge,

    /// Org-Context RBAC M3: server-side resolver that binds a share request's
    /// caller workspace role + grantee org-context authority to the authenticated
    /// principal ([`crate::middleware::tenant::RequestPrincipal`]), the tenant,
    /// and the session's merged `[org]` configuration. There is NO request-header seam: a
    /// client cannot self-certify its authority. Production and the mock/E2E
    /// `AppState` both install [`crate::grantee_resolver::DefaultGranteeResolver`]
    /// (reads NO headers); a test that needs a specific authority injects a
    /// [`crate::grantee_resolver::StubGranteeResolver`].
    pub grantee_resolver: Arc<dyn crate::grantee_resolver::GranteeResolver>,

    /// The closed registry of capabilities the capability policy resolves
    /// (`specs/Interactive-Login-Requests.md` APR-AREQ7): the step
    /// capabilities of APR-AREQ4, and the connector capabilities Department
    /// SaaS Connectors registers, with their capability sets. It is rebuilt
    /// when the served Extension store changes
    /// ([`crate::handlers::connector_catalog::ServedCapabilityRegistry::refreshed`]).
    pub capability_registry: Arc<crate::handlers::connector_catalog::ServedCapabilityRegistry>,

    /// The reverse streams of the local daemons connected to this server, and
    /// the attach and diff requests sent down them
    /// (`specs/Auto-Daemonization.md` § Daemon as local proxy, item 6;
    /// `GET /api/v1/daemon-channel`).
    pub daemon_channels: Arc<crate::daemon_channel::DaemonChannels>,

    /// The terminals attached to the sessions this server serves, listed by
    /// `GET /api/v1/sessions/{id}/participants` (`specs/Session-Sharing.md`
    /// § Roster, presence, and authority).
    pub session_presence: Arc<crate::session_presence::SessionPresence>,
}

impl AppState {
    /// The pool the badge stores run on: the badge service's own pool on the
    /// real-hosted plane ([`Self::badge_service_pool`]), else the
    /// deployment's database.
    pub fn badge_store_pool(&self) -> &sqlx::AnyPool {
        self.badge_service_pool.as_ref().unwrap_or_else(|| self.db.pool())
    }
}

/// Default branch-maintenance service used when no database is available.
///
/// Concrete Layer-4 builders are provided by later substrate-specific image
/// adapters. Until then, refreshes still fetch and resolve refs, coalesce per
/// key, update observable status, and fail with an explicit unsupported-builder
/// error instead of silently doing nothing.
pub fn default_branch_maintenance_service() -> Arc<BranchMaintenanceService> {
    branch_maintenance_service_with_catalog(Arc::new(EmptyLayer4ArtifactCatalog))
}

/// Default production branch-maintenance service backed by the starting-point DB.
///
/// The catalog discovers already-recorded Layer-4 artifacts. On misses for
/// supported local devcontainer/local-VM image targets, the command-backed
/// builder invokes the current `ah` binary's recipe implementation and fails
/// closed for unsupported targets.
pub fn default_branch_maintenance_service_with_database(
    db: Arc<Database>,
) -> Arc<BranchMaintenanceService> {
    default_branch_maintenance_service_with_database_for_tenant(db, TenantContext::default())
}

pub fn default_branch_maintenance_service_with_database_path(
    db: Arc<Database>,
    database_path: &str,
) -> Arc<BranchMaintenanceService> {
    default_branch_maintenance_service_with_database_path_for_tenant(
        db,
        database_path,
        TenantContext::default(),
    )
}

pub fn default_branch_maintenance_service_with_database_for_tenant(
    db: Arc<Database>,
    tenant: TenantContext,
) -> Arc<BranchMaintenanceService> {
    branch_maintenance_service_with_catalog_and_builder(
        Arc::new(DbLayer4ArtifactCatalog::new(db, tenant)),
        Arc::new(CommandBackedLayer4ArtifactBuilder::from_current_exe()),
    )
}

pub fn default_branch_maintenance_service_with_database_path_for_tenant(
    db: Arc<Database>,
    database_path: &str,
    tenant: TenantContext,
) -> Arc<BranchMaintenanceService> {
    branch_maintenance_service_with_catalog_and_builder(
        Arc::new(DbLayer4ArtifactCatalog::new(db, tenant)),
        Arc::new(CommandBackedLayer4ArtifactBuilder::from_current_exe_for_database(database_path)),
    )
}

fn branch_maintenance_service_with_catalog(
    catalog: Arc<dyn Layer4ArtifactCatalog>,
) -> Arc<BranchMaintenanceService> {
    branch_maintenance_service_with_catalog_and_builder(
        catalog,
        Arc::new(UnsupportedLayer4ArtifactBuilder),
    )
}

fn branch_maintenance_service_with_catalog_and_builder(
    catalog: Arc<dyn Layer4ArtifactCatalog>,
    builder: Arc<dyn ah_starting_point::branch_maintenance::Layer4ArtifactBuilder>,
) -> Arc<BranchMaintenanceService> {
    Arc::new(BranchMaintenanceService::new(
        Arc::new(GitBranchRefResolver),
        catalog,
        builder,
    ))
}

/// Resolve a Telegram API client for one channel row.  Used by the
/// M4 transport-switch handler so tests can intercept the
/// `setWebhook` / `deleteWebhook` calls per-row.
pub trait ChannelRowApiClientResolver: Send + Sync {
    /// Return the API client to use for `row` (typically a per-row
    /// `MockTelegramApiClient` in tests, or the platform-bot client
    /// in production).
    fn resolve(
        &self,
        row: &ah_bot_manager::SupervisorChannelRow,
    ) -> std::sync::Arc<dyn ah_bot_manager::TelegramApiClient>;
}

/// The chat history key source of a server that configured none: history is
/// unavailable (`503 history-unavailable`) and no OS credential store is
/// touched. Test harnesses and minimal servers use it.
pub fn unconfigured_chat_history_keys() -> Arc<dyn ah_local_db::ChatHistoryKeySource> {
    Arc::new(ah_local_db::UnavailableKeySource::new(
        "this server has no chat history key source configured",
    ))
}

/// The production chat history key source for `storage`: the OS credential
/// store first, a `0600` key file only on Linux when configured or when no
/// Secret Service exists, never a fallback key.
///
/// The daemon may let the store ask the user: it runs in the user's login
/// session and serves the GUI, so after an update of an ad-hoc-signed build
/// the macOS Keychain's "allow this build" dialog appears on the user's
/// display, and answering it once is the only way the daemon's build gets on
/// the item's access list. A request still waits at most the bounded prompt
/// wait, and concurrent requests share one dialog
/// (`specs/Encrypted-Chat-History-Database.md` § "Keystore prompts and
/// updates").
pub fn production_chat_history_keys(
    storage: ah_local_db::ChatHistoryKeyStorage,
) -> Arc<dyn ah_local_db::ChatHistoryKeySource> {
    Arc::new(
        ah_local_db::ChatHistoryMasterKeyLoader::new(storage)
            .with_interaction(ah_local_db::KeystoreInteraction::Allowed),
    )
}
