// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Data models and business logic

use crate::ahr_events::AhrEventWriterRegistry;
use crate::auto_snapshot;
use ah_core::{EventStoragePolicy, observed_events::ObservedEventTimeline};
use ah_domain_types::{AgentSoftware, AgentSoftwareBuild, LogLevel};
use ah_local_db::{
    Database, RecordingsIndexStore, SessionDeliveryStore as DbSessionDeliveryStore,
    SessionEventStore, SessionListFilter, SessionRecord, SessionStore as DbSessionStore,
    TaskLaunchParamsRecord, TaskLaunchParamsStore as DbTaskStore, TenantContext, TenantId,
};
use ah_rest_api_contract::*;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use tokio::sync::broadcast;
use tracing::{debug, warn};

/// The status a recorder's or launch's terminal `status` is written as on a
/// session that reads `current`: an `interrupted` that reaches a session in
/// `stopping` (an operator's stop in progress, written before the daemon
/// signals the session's launch) is `stopped`, because the recorder or launch
/// reads the stop's `SIGTERM` as a lost execution
/// (`specs/Session-Activity-States.md` § How an execution ends, decision 1).
/// Every other status is written as it is. The durable store decides the
/// same in its write (`ah_local_db::SessionStore::publish_terminal_status_returning`).
pub(crate) fn recorder_terminal_status_over(
    current: &SessionStatus,
    status: SessionStatus,
) -> SessionStatus {
    match (current, status) {
        (SessionStatus::Stopping, SessionStatus::Interrupted) => SessionStatus::Stopped,
        (_, status) => status,
    }
}

/// Check if a SessionEvent is a terminal status event (completed, failed, cancelled, stopped).
/// Used to close the session's AHR writer without sealing the recording.
fn is_terminal_status_event(event: &SessionEvent) -> bool {
    if let SessionEvent::Status(ref status_event) = event {
        status_event.status.is_terminal()
    } else {
        false
    }
}

/// [`write_event_to_ahr`] on the blocking pool, for the async store paths: a
/// write takes the session's events lock, which can wait for another holder,
/// and can reopen the session's writer, which reads its whole recording
/// (Auto-Daemonization.md § "Event writer lifetime"); on an async worker
/// either stops every request that worker would serve. A sub-agent's upload
/// projects each of its events into its parent's recording this way.
async fn write_event_to_ahr_off_worker(
    writers: Option<&Arc<AhrEventWriterRegistry>>,
    session_id: &str,
    event: &SessionEvent,
    event_idx: u32,
) -> bool {
    let Some(writers) = writers.cloned() else {
        return write_event_to_ahr(None, session_id, event, event_idx);
    };
    let (session_id, event) = (session_id.to_string(), event.clone());
    match tokio::task::spawn_blocking(move || {
        write_event_to_ahr(Some(&writers), &session_id, &event, event_idx)
    })
    .await
    {
        Ok(written) => written,
        Err(error) => {
            warn!(error = %error, "writing an event to AHR did not finish");
            false
        }
    }
}

fn write_event_to_ahr(
    writers: Option<&Arc<AhrEventWriterRegistry>>,
    session_id: &str,
    event: &SessionEvent,
    event_idx: u32,
) -> bool {
    if let Some(writers) = writers {
        if let Err(e) = writers.write_event(session_id, event, event_idx) {
            warn!(
                session_id = %session_id,
                error = %e,
                "Failed to write event to AHR"
            );
            return false;
        }

        // Close the session's AHR writer when it reaches a terminal state, so
        // a long-running server holds no descriptor per finished session
        // (Auto-Daemonization.md § "Event writer lifetime"). Closing flushes
        // every buffered event and seals nothing: a late event (a
        // post-completion status transition) reopens the file in append mode.
        if is_terminal_status_event(event) {
            debug!(session_id = %session_id, "Closing AHR writer on terminal status");
            writers.finalize_session(session_id);
        }

        return true;
    }

    false
}

fn durable_session_event_kind(event: &SessionEvent) -> anyhow::Result<(String, String)> {
    // One canonical durable form, shared with `ah-local-db`'s own appends
    // (crash-restore account switches) and its account-lineage replay through
    // `DURABLE_ACCOUNT_EVENT_CODEC`.
    Ok(ah_rest_api_contract::durable_session_event(event)?)
}

/// Derive a bounded identity for one parent projection of a finalized child
/// delivery. Components are length-prefixed before hashing so unusual but
/// valid session/operation identifiers cannot alias through separators.
fn parent_delivery_projection_id(
    operation_id: &str,
    child_session_id: &str,
    parent_session_id: &str,
) -> String {
    let mut digest = Sha256::new();
    for component in [operation_id, child_session_id, parent_session_id] {
        digest.update(component.len().to_be_bytes());
        digest.update(component.as_bytes());
    }
    format!("session-delivery-parent-{:x}", digest.finalize())
}

fn merge_durable_session_events_with_cache(
    durable_events: Vec<SessionEvent>,
    cached_events: Vec<SessionEvent>,
) -> Vec<SessionEvent> {
    if durable_events.is_empty() {
        return cached_events;
    }
    if cached_events.is_empty() {
        return durable_events;
    }

    let durable_latest_timestamp =
        durable_events.iter().map(SessionEvent::timestamp).max().unwrap_or(0);
    let mut durable_status_counts = session_status_counts(&durable_events);
    let mut durable_event_counts = session_event_counts(&durable_events);
    let mut merged = durable_events;

    for event in cached_events {
        if let SessionEvent::Status(status) = &event {
            if consume_session_status_count(&mut durable_status_counts, &status.status) {
                continue;
            }
            if status.timestamp <= durable_latest_timestamp {
                continue;
            }
        }

        if let Some(key) = session_event_key(&event) {
            if let Some(count) = durable_event_counts.get_mut(&key) {
                if *count > 0 {
                    *count -= 1;
                    if *count == 0 {
                        durable_event_counts.remove(&key);
                    }
                    continue;
                }
            }
        }

        merged.push(event);
    }

    merged
}

fn refresh_projected_session_events(
    projected: &mut HashMap<String, Vec<SessionEvent>>,
    cache: &mut HashMap<String, Vec<SessionEvent>>,
) {
    for (session_id, events) in projected {
        // A read never adds a session to the cache (HF-mem): only the entry
        // of a session that is appending (or was created here) is refreshed.
        // With no entry there is nothing to merge either, so the projection
        // is the durable history as read.
        let Some(current) = cache.get_mut(session_id) else {
            continue;
        };
        // An append may publish to the cache after the projection's cache
        // snapshot but before this refresh acquires the write guard. Merge the
        // current value again so refreshing from durable history never erases
        // that concurrently published event.
        let refreshed = merge_durable_session_events_with_cache(events.clone(), current.clone());
        if !refreshed.is_empty() {
            *current = refreshed.clone();
        }
        *events = refreshed;
    }
}

/// How a session's topic is numbered (HHP-M4): by its uploading daemon for a
/// direct session, by the store otherwise. A direct session is the one kind
/// whose row withholds fields: only a direct registration's runtime config
/// sets `withheld` (`handlers::direct_sessions::runtime_config`).
pub(crate) fn topic_numbering(session: &Session) -> crate::active_session::Numbering {
    if session.withheld.is_empty() {
        crate::active_session::Numbering::Store
    } else {
        crate::active_session::Numbering::Producer
    }
}

/// The key under which a stored payload of the hub's own event on a
/// producer-numbered session keeps the producer sequence number it follows,
/// the `p` of its `p.k` id (HHP-M4). `SessionEvent` decoding ignores it.
pub(crate) const STREAM_ANCHOR_KEY: &str = "stream_anchor";

/// `payload` (a stored event's JSON object) with its stream anchor added.
pub(crate) fn with_stream_anchor(payload: String, anchor: u64) -> String {
    match payload.strip_prefix('{') {
        Some(rest) if rest.trim_start().starts_with('}') => {
            format!("{{\"{STREAM_ANCHOR_KEY}\":{anchor}}}")
        }
        Some(rest) => format!("{{\"{STREAM_ANCHOR_KEY}\":{anchor},{rest}"),
        None => payload,
    }
}

/// The stream anchor a stored payload keeps, if any (read by the history
/// reader of a producer-numbered session, `handlers::topic_event_stream`).
pub(crate) fn stream_anchor_of(payload: &str) -> Option<u64> {
    serde_json::from_str::<serde_json::Value>(payload)
        .ok()?
        .get(STREAM_ANCHOR_KEY)?
        .as_u64()
}

/// The JSON length of `event`, the size it is accounted for in a topic's
/// ring when no stored size is at hand.
fn encoded_len(event: &SessionEvent) -> usize {
    serde_json::to_vec(event).map(|bytes| bytes.len()).unwrap_or(0)
}

fn session_status_counts(events: &[SessionEvent]) -> Vec<(SessionStatus, usize)> {
    let mut counts = Vec::new();
    for event in events {
        let SessionEvent::Status(status) = event else {
            continue;
        };
        if let Some((_, count)) =
            counts.iter_mut().find(|(candidate, _)| candidate == &status.status)
        {
            *count += 1;
        } else {
            counts.push((status.status.clone(), 1));
        }
    }
    counts
}

fn consume_session_status_count(
    counts: &mut Vec<(SessionStatus, usize)>,
    status: &SessionStatus,
) -> bool {
    let Some((_, count)) = counts.iter_mut().find(|(candidate, _)| candidate == status) else {
        return false;
    };
    *count -= 1;
    if *count == 0 {
        counts.retain(|(_, count)| *count > 0);
    }
    true
}

fn session_event_counts(events: &[SessionEvent]) -> HashMap<String, usize> {
    let mut counts = HashMap::new();
    for event in events {
        if let Some(key) = session_event_key(event) {
            *counts.entry(key).or_insert(0) += 1;
        }
    }
    counts
}

fn session_event_key(event: &SessionEvent) -> Option<String> {
    serde_json::to_string(event).ok()
}

/// Internal session model with additional fields
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InternalSession {
    pub session: Session,
    /// Direct REST session output. None retains legacy/task single-turn launch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<OutputConfig>,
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
    /// The task's Extensions request (`CreateTaskRequest::extras`), stored with
    /// the session so that every launch of it delivers the same Extensions: the
    /// first launch, a relaunch after the session was parked (a rate-limit wait
    /// tears the agent down), and a relaunch after the server restarted. `None`
    /// when the task named no Extension. Not part of the public `Session`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extensions_request: Option<StoredExtensionsRequest>,
    /// The task's Manager settings (`CreateTaskRequest::manager`: its
    /// `--auto-answer` set and `--auto-answer-timing`), stored with the session
    /// so the evaluation scheduler applies the item's boundary and timing mode
    /// to every waiting item of it, after a restart too
    /// (`specs/Manager-Agent.md` § The evaluation scheduler). `None` when the
    /// task named none, and for a direct session, which no Manager settings
    /// reach. Not part of the public `Session`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manager_request: Option<ah_rest_api_contract::ManagerRequest>,
    /// What completes the session (`CreateTaskRequest::completion_criteria`,
    /// `specs/Task-Completion-Criteria.md` TCC-AREQ1): stored with the session
    /// so every turn, every relaunch and a restarted server evaluate the same
    /// criteria. `None` when the creator declared none. Not part of the public
    /// `Session`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completion_criteria: Option<ah_rest_api_contract::CompletionCriteria>,
    /// The cleanup handle of the workspace the executor provisioned for the
    /// session, while the session holds one ([`ProvisionedWorkspaceCleanup`]).
    /// Recorded together with the workspace's mount path before the agent
    /// starts, moved with a hand-over to a continuation, and cleared once the
    /// workspace is released, so a stop or cancel after a server restart still
    /// releases it. Not part of the public `Session`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provisioned_workspace_cleanup: Option<ProvisionedWorkspaceCleanup>,
    /// Whether this server created the session itself, from a request (a
    /// task, a session, a branch or sub-session it launches through its
    /// executor), rather than recording one a launcher started and
    /// registered. Only such a session takes the server's automatic
    /// per-event snapshots, and only when its workspace record says
    /// `continuousSnapshots: on`; every launch that records its own
    /// workspace takes its continuous snapshots through its own agent's hook
    /// (`specs/FS-Snapshots/FS-Snapshots-Overview.md` § "Continuous snapshots
    /// are opt-in"; [`crate::auto_snapshot::session_snapshot_provider`]).
    ///
    /// A fact about the session, not about its workspace record: the agent
    /// the executor launches rewrites `workspace` when it records its own,
    /// and this stays. Persisted in the session's runtime configuration
    /// under [`PERSISTED_CREATED_FROM_REQUEST_KEY`]; a row without it (one a
    /// launcher registered, or one written before the key existed) reads as
    /// not created from a request. Not part of the public `Session`.
    #[serde(default)]
    pub created_from_request: bool,
}

impl InternalSession {
    /// Who created the session, as the server's automatic per-event
    /// snapshots ask it ([`Self::created_from_request`]).
    #[must_use]
    pub fn creator(&self) -> crate::auto_snapshot::SessionCreator {
        crate::auto_snapshot::SessionCreator::of(self.created_from_request)
    }
}

/// The cleanup handle of a workspace the executor provisioned for a session
/// (the `ah branch create --json` output), kept on the session record until a
/// stop or cancel releases the workspace with `ah agent workspace cleanup`
/// (`specs/REST-Service/API.md`, "Stop / Cancel"). It is the record, not the
/// memory of the executor that provisioned the workspace, that lets the
/// executor of a later server process release it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProvisionedWorkspaceCleanup {
    /// Where the workspace is (`--exec-path`).
    pub exec_path: std::path::PathBuf,
    /// The provider's idempotent teardown handle (`--cleanup-token`).
    pub cleanup_token: String,
    /// The snapshot provider that made the workspace.
    pub provider: String,
    /// Cache root used by providers whose cleanup token resolves paths
    /// relative to process configuration (`AH_CACHE_HOME` for the cleanup).
    /// AntiGravity needs this to retain the visible worktree root selected
    /// during provisioning.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_cache_home: Option<std::path::PathBuf>,
}

/// A session's stored Extensions request ([`InternalSession::extensions_request`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum StoredExtensionsRequest {
    /// The request as the task sent it.
    Request {
        /// The request.
        request: ah_rest_api_contract::ExtensionsRequest,
    },
    /// A request was stored but cannot be read back. A launch of the session
    /// is refused with this reason rather than run without the Extensions the
    /// task asked for.
    Unreadable {
        /// Why it could not be read.
        error: String,
    },
}

impl StoredExtensionsRequest {
    /// What a task's `extras` stores: nothing for an absent or empty request.
    pub fn from_task_request(
        extras: Option<&ah_rest_api_contract::ExtensionsRequest>,
    ) -> Option<Self> {
        extras
            .filter(|request| **request != ah_rest_api_contract::ExtensionsRequest::default())
            .map(|request| Self::Request {
                request: request.clone(),
            })
    }

    /// The request a session's row holds in its `runtime_config`. A
    /// configuration that can't be read may have held one.
    pub(crate) fn of_runtime_config(runtime_config: Option<&str>) -> Option<Self> {
        match serde_json::from_str::<serde_json::Value>(runtime_config?) {
            Ok(config) => persisted_extensions_request(config.get("extensions_request")),
            Err(error) => Some(Self::Unreadable {
                error: format!("the session's runtime configuration cannot be read: {error}"),
            }),
        }
    }
}

impl InternalSession {
    pub fn non_interactive(&self) -> bool {
        self.output.is_none_or(|output| output.non_interactive)
    }

    /// Creation timestamp of the wrapped contract session.
    ///
    /// `created_at`/`updated_at` used to be duplicated on `InternalSession`
    /// alongside the contract [`Session`]; they now live solely on the contract
    /// type (which serialises them as `createdAt`/`updatedAt` per
    /// `specs/REST-Service/API.md`) so the wire value and the value the
    /// server sorts/ages by can never drift apart.
    pub fn created_at(&self) -> DateTime<Utc> {
        self.session.created_at
    }

    /// Timestamp of the last mutation applied to this session.
    pub fn updated_at(&self) -> DateTime<Utc> {
        self.session.updated_at
    }

    /// Mark the session as mutated right now.
    pub fn touch(&mut self) {
        self.session.updated_at = Utc::now();
    }

    /// Mark the session as mutated at an explicit instant.
    pub fn touch_at(&mut self, at: DateTime<Utc>) {
        self.session.updated_at = at;
    }

    /// Advance `updated_at` only if `at` is newer than the current value.
    pub fn touch_at_least(&mut self, at: DateTime<Utc>) {
        if at > self.session.updated_at {
            self.session.updated_at = at;
        }
    }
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

fn retain_persisted_starting_point_build(
    canonical: Option<StartingPointSelection>,
    persisted: Option<StartingPointSelection>,
) -> Option<StartingPointSelection> {
    let mut canonical = canonical?;
    if let Some(persisted) = persisted {
        if canonical.kind == persisted.kind
            && canonical.starting_point_id == persisted.starting_point_id
            && canonical.selected_artifact_identity == persisted.selected_artifact_identity
            && canonical.fallback_reason == persisted.fallback_reason
        {
            canonical.build = persisted.build;
        }
    }
    Some(canonical)
}

#[derive(Debug, Default)]
struct PersistedSessionRuntimeParts {
    output: Option<OutputConfig>,
    runtime: Option<RuntimeConfig>,
    workspace: Option<WorkspaceInfo>,
    sandbox: Option<SandboxConfig>,
    org_id: Option<String>,
    project_id: Option<String>,
    starting_point_selection: Option<StartingPointSelection>,
    /// The task's tool allow-list ([`Session::allowed_tools`]).
    allowed_tools: Option<Vec<String>>,
    /// The task's Extensions request ([`InternalSession::extensions_request`]).
    extensions_request: Option<StoredExtensionsRequest>,
    /// The task's Manager settings ([`InternalSession::manager_request`]).
    manager_request: Option<ah_rest_api_contract::ManagerRequest>,
    /// The session's completion criteria
    /// ([`InternalSession::completion_criteria`]).
    completion_criteria: Option<ah_rest_api_contract::CompletionCriteria>,
    /// The provisioned workspace's cleanup handle
    /// ([`InternalSession::provisioned_workspace_cleanup`]).
    provisioned_workspace_cleanup: Option<ProvisionedWorkspaceCleanup>,
    /// The task's LLM provider as stored ([`persisted_llm_provider`]).
    llm_provider: Option<LlmProviderConfig>,
    /// The launch's `--description` ([`Session::description`]).
    description: Option<String>,
    /// The fields the session's machine withholds ([`Session::withheld`]).
    withheld: Vec<String>,
    /// The upgrade marks the session's own daemon reported, for a session
    /// another machine registered ([`PERSISTED_REPORTED_UPGRADE_KEY`]).
    reported_runner_behind: bool,
    reported_agent_upgrade_pending: bool,
    /// Whether the server created the session from a request
    /// ([`InternalSession::created_from_request`]).
    created_from_request: bool,
}

/// The key the persisted record marks a session this server created from a
/// request under ([`InternalSession::created_from_request`]): `true`, or
/// absent. Read leniently: anything but `true` reads as not created from a
/// request, which takes no automatic per-event snapshots.
pub const PERSISTED_CREATED_FROM_REQUEST_KEY: &str = "created_from_request";

/// The key the persisted record stores a session's `--description` under
/// ([`Session::description`]): written by the launcher that registers the
/// session's row, and by a server for a session another machine registered.
pub(crate) const PERSISTED_DESCRIPTION_KEY: &str = "description";

/// The key the persisted record lists the fields a session's machine withholds
/// under ([`Session::withheld`]).
pub(crate) const PERSISTED_WITHHELD_KEY: &str = "withheld";

/// The key the persisted record keeps the upgrade marks under that the daemon
/// of a session another machine registered reported with it
/// (`runner_behind`, `agent_upgrade_pending`): the server shows them rather
/// than judging them, since it sees neither that machine's installed version
/// nor its runners. Absent when neither is set.
// specs/Live-Upgrades.md § Display; specs/REST-Service/API.md
// `PUT /api/v1/sessions/{id}/direct`.
pub(crate) const PERSISTED_REPORTED_UPGRADE_KEY: &str = "reported_upgrade";

/// The stored form of the reported upgrade marks, `None` when neither is set.
pub(crate) fn reported_upgrade_marks_json(
    runner_behind: bool,
    agent_upgrade_pending: bool,
) -> Option<serde_json::Value> {
    (runner_behind || agent_upgrade_pending).then(|| {
        serde_json::json!({
            "runner_behind": runner_behind,
            "agent_upgrade_pending": agent_upgrade_pending,
        })
    })
}

/// The key the persisted record stores a session's LLM provider under.
const PERSISTED_LLM_PROVIDER_KEY: &str = "llm_provider_endpoint";

/// The key the persisted record stores the provisioned workspace's cleanup
/// handle under ([`InternalSession::provisioned_workspace_cleanup`]).
const PERSISTED_WORKSPACE_CLEANUP_KEY: &str = "provisioned_workspace_cleanup";

/// The key the persisted record stores the session's Manager settings under
/// ([`InternalSession::manager_request`]): a task's, a `POST /api/v1/sessions`
/// session's, and a direct launch's, which the CLI writes on the row it
/// registers (`specs/Manager-Agent.md` FM-AREQ8).
pub const PERSISTED_MANAGER_REQUEST_KEY: &str = "manager_request";

/// The key the persisted record stores the session's completion criteria
/// under ([`InternalSession::completion_criteria`],
/// `specs/Task-Completion-Criteria.md` TCC-AREQ1).
pub const PERSISTED_COMPLETION_CRITERIA_KEY: &str = "completion_criteria";

/// A session's LLM provider as the persisted record stores it: its endpoint,
/// API style, model and placeholder marker, never a configured credential.
/// A placeholder key (server-made, no secret) is kept so the provider reads
/// back whole; a configured key is not written, so a provider read back after
/// a server restart carries an empty `api_key`, which no request can hold
/// (`LlmProviderConfig::api_key` is validated non-empty) and which a relaunch
/// refuses with that reason instead of starting the agent without the
/// credential its task named.
fn persisted_llm_provider_json(provider: &LlmProviderConfig) -> serde_json::Value {
    serde_json::json!({
        "apiStyle": provider.api_style,
        "baseUrl": provider.base_url.as_str(),
        "model": provider.model,
        "apiKeyIsPlaceholder": provider.api_key_is_placeholder,
        "placeholderApiKey": provider.api_key_is_placeholder.then(|| provider.api_key.clone()),
    })
}

/// Read [`persisted_llm_provider_json`] back. A value that does not read is no
/// provider: the relaunch then has none, as before the endpoint was stored.
fn persisted_llm_provider(raw: Option<&serde_json::Value>) -> Option<LlmProviderConfig> {
    let value = raw?;
    let base_url = url::Url::parse(value.get("baseUrl")?.as_str()?).ok()?;
    let api_style = serde_json::from_value(value.get("apiStyle")?.clone()).ok()?;
    let placeholder = value.get("apiKeyIsPlaceholder")?.as_bool()?;
    let api_key = if placeholder {
        value.get("placeholderApiKey")?.as_str()?.to_string()
    } else {
        String::new()
    };
    Some(LlmProviderConfig {
        api_style,
        base_url,
        api_key,
        api_key_is_placeholder: placeholder,
        model: value.get("model").and_then(|m| m.as_str()).map(str::to_string),
    })
}

/// Whether a session's LLM provider lost its configured credential: read back
/// from the persisted record after a server restart ([`persisted_llm_provider`]).
pub fn llm_provider_credential_not_retained(provider: &LlmProviderConfig) -> bool {
    !provider.api_key_is_placeholder && provider.api_key.is_empty()
}

fn default_runtime_config() -> RuntimeConfig {
    RuntimeConfig {
        runtime_type: RuntimeType::Local,
        devcontainer_path: None,
        resources: None,
    }
}

fn persisted_runtime_config_json(internal: &InternalSession) -> String {
    let session = &internal.session;
    let mut value =
        serde_json::to_value(&session.runtime).unwrap_or_else(|_| serde_json::json!({}));
    if let serde_json::Value::Object(map) = &mut value {
        if let Some(output) = internal.output {
            map.insert(
                "output".to_string(),
                serde_json::to_value(output).expect("typed output"),
            );
        }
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
        if let Some(org_id) = session.org_id.as_ref() {
            map.insert("org_id".to_string(), serde_json::json!(org_id));
        }
        if let Some(project_id) = session.project_id.as_ref() {
            map.insert("project_id".to_string(), serde_json::json!(project_id));
        }
        if let Some(selection) = session.starting_point_selection.as_ref() {
            map.insert(
                "starting_point_selection".to_string(),
                serde_json::to_value(selection).unwrap_or(serde_json::Value::Null),
            );
        }
        if let Some(allowed_tools) = session.allowed_tools.as_ref() {
            map.insert(
                "allowed_tools".to_string(),
                serde_json::json!(allowed_tools),
            );
        }
        if let Some(provider) = session.llm_provider.as_ref() {
            map.insert(
                PERSISTED_LLM_PROVIDER_KEY.to_string(),
                persisted_llm_provider_json(provider),
            );
        }
        // The request itself, not the wrapper: what was stored is what a later
        // read checks. An unreadable one is kept as it was read (its raw value is
        // not known here), so it stays unreadable rather than becoming "none".
        if let Some(description) = session.description.as_deref() {
            map.insert(
                PERSISTED_DESCRIPTION_KEY.to_string(),
                serde_json::json!(description),
            );
        }
        if !session.withheld.is_empty() {
            map.insert(
                PERSISTED_WITHHELD_KEY.to_string(),
                serde_json::json!(session.withheld),
            );
            // Only such a session's marks are stored: every other session's
            // are judged on each read by its own daemon.
            if let Some(marks) = reported_upgrade_marks_json(
                session.activity.runner_behind,
                session.activity.agent_upgrade_pending,
            ) {
                map.insert(PERSISTED_REPORTED_UPGRADE_KEY.to_string(), marks);
            }
        }
        match internal.extensions_request.as_ref() {
            Some(StoredExtensionsRequest::Request { request }) => {
                map.insert(
                    "extensions_request".to_string(),
                    serde_json::to_value(request).unwrap_or(serde_json::Value::Null),
                );
            }
            Some(StoredExtensionsRequest::Unreadable { error }) => {
                map.insert(
                    "extensions_request".to_string(),
                    serde_json::json!({ "unreadable": error }),
                );
            }
            None => {}
        }
        if let Some(manager) = internal.manager_request.as_ref() {
            map.insert(
                PERSISTED_MANAGER_REQUEST_KEY.to_string(),
                serde_json::to_value(manager).unwrap_or(serde_json::Value::Null),
            );
        }
        if let Some(criteria) = internal.completion_criteria.as_ref() {
            map.insert(
                PERSISTED_COMPLETION_CRITERIA_KEY.to_string(),
                serde_json::to_value(criteria).unwrap_or(serde_json::Value::Null),
            );
        }
        if let Some(cleanup) = internal.provisioned_workspace_cleanup.as_ref() {
            map.insert(
                PERSISTED_WORKSPACE_CLEANUP_KEY.to_string(),
                serde_json::to_value(cleanup).unwrap_or(serde_json::Value::Null),
            );
        }
        if internal.created_from_request {
            map.insert(
                PERSISTED_CREATED_FROM_REQUEST_KEY.to_string(),
                serde_json::Value::Bool(true),
            );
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
    let org_id = value
        .get("org_id")
        .or_else(|| value.get("tenantId"))
        .and_then(|v| v.as_str())
        .map(ToString::to_string);
    let project_id = value
        .get("project_id")
        .or_else(|| value.get("projectId"))
        .and_then(|v| v.as_str())
        .map(ToString::to_string);
    let starting_point_selection = value.get("starting_point_selection").and_then(|selection| {
        serde_json::from_value::<StartingPointSelection>(selection.clone()).ok()
    });

    let output = value
        .get("output")
        .and_then(|output| serde_json::from_value::<OutputConfig>(output.clone()).ok());
    let allowed_tools = persisted_allowed_tools(value.get("allowed_tools"));
    let extensions_request = persisted_extensions_request(value.get("extensions_request"));
    // Settings that do not read back are logged and read as none, which the
    // evaluation scheduler takes as no consent: the session gets no automated
    // Manager action, not even `continue` (B34).
    let manager_request = value
        .get(PERSISTED_MANAGER_REQUEST_KEY)
        .filter(|manager| !manager.is_null())
        .and_then(|manager| {
            serde_json::from_value::<ah_rest_api_contract::ManagerRequest>(manager.clone())
                .map_err(|error| {
                    tracing::warn!(%error, "stored Manager settings do not read back; ignored");
                })
                .ok()
        });
    // Criteria that do not read back (a record written by a newer server) are
    // logged and read as none: the session then settles as SS-15 settles a
    // session without criteria, which never publishes `completed` for a
    // supervised one.
    let completion_criteria = value
        .get(PERSISTED_COMPLETION_CRITERIA_KEY)
        .filter(|criteria| !criteria.is_null())
        .and_then(|criteria| {
            serde_json::from_value::<ah_rest_api_contract::CompletionCriteria>(criteria.clone())
                .map_err(|error| {
                    tracing::warn!(%error, "stored completion criteria do not read back; ignored");
                })
                .ok()
        });
    // A handle that does not read back is logged, not dropped silently: the
    // workspace it names stays held until an operator removes it.
    let provisioned_workspace_cleanup = value
        .get(PERSISTED_WORKSPACE_CLEANUP_KEY)
        .filter(|cleanup| !cleanup.is_null())
        .and_then(|cleanup| {
            serde_json::from_value::<ProvisionedWorkspaceCleanup>(cleanup.clone())
                .map_err(|error| {
                    tracing::warn!(
                        %error,
                        "a session record's provisioned workspace cleanup handle cannot be read"
                    );
                })
                .ok()
        });
    let llm_provider = persisted_llm_provider(value.get(PERSISTED_LLM_PROVIDER_KEY));
    let description = value
        .get(PERSISTED_DESCRIPTION_KEY)
        .and_then(serde_json::Value::as_str)
        .and_then(|text| ah_rest_api_contract::normalize_session_description(text).ok());
    let withheld = value
        .get(PERSISTED_WITHHELD_KEY)
        .and_then(serde_json::Value::as_array)
        .map(|fields| {
            fields
                .iter()
                .filter_map(serde_json::Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let reported = value.get(PERSISTED_REPORTED_UPGRADE_KEY);
    let reported_mark = |name: &str| {
        reported
            .and_then(|marks| marks.get(name))
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false)
    };
    PersistedSessionRuntimeParts {
        output,
        runtime,
        workspace,
        sandbox,
        org_id,
        project_id,
        starting_point_selection,
        allowed_tools,
        extensions_request,
        manager_request,
        completion_criteria,
        provisioned_workspace_cleanup,
        llm_provider,
        description,
        reported_runner_behind: reported_mark("runner_behind"),
        reported_agent_upgrade_pending: reported_mark("agent_upgrade_pending"),
        withheld,
        created_from_request: value
            .get(PERSISTED_CREATED_FROM_REQUEST_KEY)
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false),
    }
}

/// Read a persisted Extensions request back, failing CLOSED like
/// [`persisted_allowed_tools`]: absent is no request, and a present value that
/// is not an `ExtensionsRequest` is [`StoredExtensionsRequest::Unreadable`], which
/// refuses the session's launch, never "no Extensions".
fn persisted_extensions_request(
    raw: Option<&serde_json::Value>,
) -> Option<StoredExtensionsRequest> {
    let value = match raw {
        None | Some(serde_json::Value::Null) => return None,
        Some(value) => value,
    };
    if let Some(error) = value.get("unreadable").and_then(|e| e.as_str()) {
        return Some(StoredExtensionsRequest::Unreadable {
            error: error.to_string(),
        });
    }
    // `ExtensionsRequest` admits unknown fields and defaults every one, so an
    // object of the wrong shape would read as the empty request: require an
    // object whose keys are the request's own.
    let known = value.as_object().is_some_and(|object| {
        object.keys().all(|key| matches!(key.as_str(), "with" | "without" | "roles"))
    });
    match serde_json::from_value::<ah_rest_api_contract::ExtensionsRequest>(value.clone()) {
        Ok(request) if known => Some(StoredExtensionsRequest::Request { request }),
        Ok(_) => Some(StoredExtensionsRequest::Unreadable {
            error: "the stored Extensions request has fields an Extensions request does not"
                .to_string(),
        }),
        Err(error) => Some(StoredExtensionsRequest::Unreadable {
            error: format!("the stored Extensions request cannot be read: {error}"),
        }),
    }
}

/// Read a persisted tool allow-list back, failing CLOSED.
///
/// The other persisted parts fall back to a default when they cannot be read,
/// which for them only loses detail. An allow-list that could not be read
/// must not fall back to "none set", because that relaunches the agent with
/// every tool of its CLI. A present but unreadable value (not an array of
/// strings) is therefore read as the empty list: the agent may use no tool.
fn persisted_allowed_tools(raw: Option<&serde_json::Value>) -> Option<Vec<String>> {
    match raw {
        None | Some(serde_json::Value::Null) => None,
        Some(value) => Some(
            serde_json::from_value::<Vec<String>>(value.clone()).unwrap_or_else(|error| {
                tracing::warn!(
                    component = "ah-rest-server",
                    operation = "persisted_allowed_tools",
                    %error,
                    "the persisted tool allow-list cannot be read; the session gets no tools"
                );
                Vec::new()
            }),
        ),
    }
}

pub(crate) fn parse_task_labels(raw: Option<&str>) -> HashMap<String, String> {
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

fn session_role_from_labels(labels: &HashMap<String, String>) -> Option<String> {
    labels
        .get("sdk.role")
        .or_else(|| labels.get("role"))
        .map(|role| role.trim())
        .filter(|role| !role.is_empty())
        .map(ToOwned::to_owned)
}

/// Session store interface
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub(crate) enum PersistedAgentConfigState {
    Valid,
    Missing,
    LegacyTaskLaunch,
    Invalid,
}

impl PersistedAgentConfigState {
    pub(crate) fn from_raw(agent_config: Option<&str>) -> Self {
        match agent_config {
            None => Self::Missing,
            Some(config) if serde_json::from_str::<AgentChoice>(config).is_ok() => Self::Valid,
            Some(config) if is_legacy_task_launch_agent_config(config) => Self::LegacyTaskLaunch,
            Some(_) => Self::Invalid,
        }
    }

    pub(crate) fn report_if_invalid(self, session_id: &str) {
        if self == Self::Invalid {
            tracing::warn!(
                session_id,
                "persisted agent configuration is malformed; retaining conservative persisted projection"
            );
        }
    }
}

/// Recognize the exact object emitted by the historical `ah task` launcher.
///
/// Those releases stored task-launch options in `agent_config` instead of the
/// selected agent. The match is deliberately narrow: unknown keys, malformed
/// label tuples, and unsupported delivery values remain corruption and cannot
/// authorize recorder metadata to replace persisted identity.
fn is_legacy_task_launch_agent_config(config: &str) -> bool {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct LegacyTaskLaunchConfig {
        delivery: String,
        #[serde(rename = "notifications")]
        _notifications: bool,
        fleet: serde_json::Value,
        #[serde(rename = "labels")]
        _labels: Vec<(String, String)>,
    }

    let Ok(LegacyTaskLaunchConfig {
        delivery,
        _notifications: _,
        fleet,
        _labels: _,
    }) = serde_json::from_str(config)
    else {
        return false;
    };

    matches!(delivery.as_str(), "branch" | "patch" | "pr") && (fleet.is_null() || fleet.is_string())
}

#[derive(Debug, Clone)]
pub struct SessionListSnapshot {
    /// Newest-first candidate prefix. The handler may merge legacy recordings
    /// before applying the final HTTP page window.
    pub sessions: Vec<Session>,
    /// Count of all store-backed sessions matching the requested filters.
    pub total: usize,
    /// Agent-config provenance captured in the same database read as each
    /// persisted session. An absent entry identifies a cache-only session or a
    /// store that supplies fully authoritative `Session` values directly.
    pub(crate) persisted_agent_config_states: HashMap<String, PersistedAgentConfigState>,
}

/// The number of sessions a store-backed list counts: the store's count of
/// matching rows (`page_total`), less the rows of its page (`page_record_ids`)
/// that the in-memory filters dropped, plus the sessions listed that are not
/// rows of the page (the create-race cache's entries).
///
/// Both corrections are taken from the page and the listed sessions
/// themselves. The count used to add every listed session that was cached and
/// absent from an *earlier, separate* existence read: a session whose row was
/// committed between that read and the page's (a create racing the list, or
/// `ah task create` writing the row while the daemon lists) was then counted
/// twice, once as a row and once as a cache entry, so the count exceeded the
/// sessions collected and the handler's page window ran past them (issue
/// `2026-11-21-a-test-daemons-database-reads-fail-with-sqlite-short-read-and-its-session-list-can-panic`,
/// "range end index 2 out of range for slice of length 1").
fn session_prefix_total<'a>(
    page_total: usize,
    page_record_ids: &HashSet<String>,
    listed_ids: impl Iterator<Item = &'a str>,
) -> usize {
    let mut listed_rows = 0usize;
    let mut listed_cache_only = 0usize;
    for id in listed_ids {
        if page_record_ids.contains(id) {
            listed_rows += 1;
        } else {
            listed_cache_only += 1;
        }
    }
    let dropped_rows = page_record_ids.len().saturating_sub(listed_rows);
    page_total.saturating_sub(dropped_rows).saturating_add(listed_cache_only)
}

/// The priority a session created from `request` starts at
/// (`specs/Inbox-Prioritization.md`, Session Priority → Lifecycle).
///
/// The request's own level wins. Without one, a session started by another
/// session (`parentSessionId`) inherits its parent's level at creation; any
/// other session starts at `normal`. The CLI applies `[inbox]
/// default-priority` before it sends the request, so the configured default is
/// already in `request.priority` when one is set.
///
/// A parent that cannot be found is not an error here: the request's other
/// uses of `parentSessionId` decide that, and a session must not fail to start
/// over its sort order. A store that cannot be read is an error.
pub(crate) async fn creation_priority<S: SessionStore + ?Sized>(
    store: &S,
    request: &CreateTaskRequest,
) -> anyhow::Result<ah_domain_types::SessionPriority> {
    if let Some(priority) = request.priority {
        return Ok(priority);
    }
    Ok(
        creation_parent(store, request.parent_session_id.as_deref(), "priority")
            .await?
            .map(|parent| parent.session.priority)
            .unwrap_or_default(),
    )
}

/// The front-end a session created from `request` records as its origin
/// (`specs/Session-Lifecycle.md` § Every Session on the Lifecycle Feed,
/// FES-AREQ10).
///
/// The request's own value wins: each client names itself (`cli`, `webui`,
/// `tui`, `manager`, ...). Without one, a session started by another session
/// (`parentSessionId`) records its parent's origin, as it inherits its
/// priority ([`creation_priority`]); any other reads `unknown`, never a
/// guess.
pub(crate) async fn creation_origin_front_end<S: SessionStore + ?Sized>(
    store: &S,
    request: &CreateTaskRequest,
) -> anyhow::Result<ah_domain_types::OriginFrontEnd> {
    origin_front_end_of(
        store,
        request.origin_front_end.as_ref(),
        request.parent_session_id.as_deref(),
    )
    .await
}

/// [`creation_origin_front_end`] for any creation request: `requested`, the
/// value the request names, else the origin of the session `parent_id`
/// names, else `unknown`.
pub(crate) async fn origin_front_end_of<S: SessionStore + ?Sized>(
    store: &S,
    requested: Option<&ah_domain_types::OriginFrontEnd>,
    parent_id: Option<&str>,
) -> anyhow::Result<ah_domain_types::OriginFrontEnd> {
    if let Some(origin) = requested {
        return Ok(origin.clone());
    }
    Ok(creation_parent(store, parent_id, "origin front-end")
        .await?
        .map(|parent| parent.session.origin_front_end)
        .unwrap_or_default())
}

/// The parent session a creation request names (`parentSessionId`), for what
/// a child inherits at creation (`what`, for the log). A parent that cannot be found
/// is not an error here: the request's other uses of `parentSessionId`
/// decide that, and a session must not fail to start over what it inherits.
/// A store that cannot be read is an error.
async fn creation_parent<S: SessionStore + ?Sized>(
    store: &S,
    parent_id: Option<&str>,
    what: &str,
) -> anyhow::Result<Option<InternalSession>> {
    let Some(parent_id) = parent_id else {
        return Ok(None);
    };
    let parent = store.get_session(parent_id).await.map_err(|error| {
        anyhow::anyhow!("failed to read parent session {parent_id} for its {what}: {error:#}")
    })?;
    if parent.is_none() {
        warn!(
            parent_session_id = %parent_id,
            "parent session not found while resolving a child's {what}; using the default"
        );
    }
    Ok(parent)
}

/// The keyset cursor of a list request, already validated by the handler
/// (`crate::session_list_cursor::requested`).
fn list_cursor(
    filters: &FilterQuery,
) -> anyhow::Result<Option<crate::session_list_cursor::Cursor>> {
    filters
        .after
        .as_deref()
        .map(crate::session_list_cursor::Cursor::decode)
        .transpose()
        .map_err(|error| anyhow::anyhow!("{error}"))
}

pub(crate) fn sort_sessions_newest_first(sessions: &mut [Session]) {
    sessions.sort_by(|left, right| {
        right.started_at.cmp(&left.started_at).then_with(|| right.id.cmp(&left.id))
    });
}

/// The agent choice a `sessions.agent_config` column holds: its JSON, or,
/// when the row has none or one this build cannot read, the default Claude
/// choice every reader of a persisted session falls back to.
pub(crate) fn agent_choice_from_config(config: Option<&str>) -> ah_domain_types::AgentChoice {
    config.and_then(|config| serde_json::from_str(config).ok()).unwrap_or_else(|| {
        ah_domain_types::AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".to_string(),
            },
            model: ah_domain_types::model_defaults::provider_model("claude"),
            count: 1,
            settings: HashMap::new(),
            display_name: None,
            acp_stdio_launch_command: None,
            tier: None,
        }
    })
}

/// What a session store holds in memory for one session id, without a
/// database read ([`SessionStore::cached_session_facts`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CachedSessionFacts {
    /// The store holds the session in memory (a session can be held before
    /// its row is written).
    pub held: bool,
    /// The store holds events of the id in memory.
    pub has_events: bool,
}

#[async_trait::async_trait]
pub trait SessionStore: Send + Sync + ah_local_db::session_git_state::Store {
    /// What the store holds in memory for `session_id`, read without touching
    /// the database, so a first lookup that found no row can tell "no session
    /// anywhere" from "one this store holds before its row" without another
    /// read (M2f: a refused event stream costs one pooled connection).
    /// `None` (the default): the store cannot tell, and the caller asks
    /// [`Self::session_team_scope_for_tenant`] as before.
    async fn cached_session_facts(&self, _session_id: &str) -> Option<CachedSessionFacts> {
        None
    }

    /// Bind the repository state fetcher's finalization nudge
    /// (`specs/Repository-State-Fetcher.md` § "Nudges"): from now on a
    /// session's end on this store nudges the remotes of its repositories.
    /// Answers whether this store took the binding; a store that records no
    /// session end on this machine takes none.
    fn bind_repository_nudge(
        &self,
        _nudge: Arc<dyn crate::repository_fetcher::SessionRepositoryNudge>,
    ) -> bool {
        false
    }

    /// The bound finalization nudge ([`Self::bind_repository_nudge`]).
    fn repository_nudge(
        &self,
    ) -> Option<Arc<dyn crate::repository_fetcher::SessionRepositoryNudge>> {
        None
    }

    /// Direct pool for explicitly broad local/background-worker code and test
    /// fault injection. Hosted request stores return `None` so callers cannot
    /// accidentally bypass signed tenant transactions.
    fn session_delivery_pool(&self) -> Option<sqlx::AnyPool> {
        None
    }

    /// Build a journal store for one already-authorized organization. Hosted
    /// request stores establish signed transaction-local PostgreSQL context;
    /// local and explicit worker stores use their directly authorized pool.
    fn session_delivery_store(&self, _org_id: &str) -> Option<DbSessionDeliveryStore<'_>> {
        None
    }

    /// Build the explicit cross-organization worker journal store used by
    /// startup/periodic projection recovery and launcher registration drains.
    /// Request-facing stores must not expose this capability.
    fn session_delivery_worker_store(&self) -> Option<DbSessionDeliveryStore<'_>> {
        None
    }

    /// Agent Notification Channel M7, class 3: publish the pointer event a
    /// **finalized** delivery addressed to an agent amounts to — an answered
    /// feedback request (`feedback.responded`) or a Manager Agent correction
    /// (`manager.corrected`) — into the recipient session's notification
    /// queue. See [`crate::inbound_messages`].
    ///
    /// Called once per projection of a delivered operation, so it must be,
    /// and is, idempotent. Best-effort: the delivery already happened and a
    /// failed pointer must not undo or fail it. The default publishes nothing,
    /// for stores with no notification queue.
    async fn publish_delivered_inbound_message(
        &self,
        _operation: &ah_local_db::SessionDeliveryOperation,
    ) {
    }

    /// Whether `session_id` has an active notification channel
    /// (`specs/Agent-Notification-Channel.md` ANC-AREQ7,
    /// `ah_notification_routing::session_has_active_channel`): a message
    /// for it from another agent or Agent Harbor is then delivered on the
    /// channel instead of typed. The default has no channel, for stores with
    /// no notification queue; a store that cannot read its queue answers
    /// `false` too, so the fallback still delivers.
    async fn session_has_active_channel(&self, _org_id: &str, _session_id: &str) -> bool {
        false
    }

    /// Whether the `session.messaged` pointer a channel delivery published
    /// reached the agent (a reader that writes into it passed it). `None`
    /// when this store has no queue or no such pointer.
    async fn session_message_reached_agent(
        &self,
        _operation: &ah_local_db::SessionDeliveryOperation,
    ) -> Option<bool> {
        None
    }

    /// Tell the subscribers of [`Self::subscribe_prompt_status_changes`] that
    /// a delivered message got further into its agent. The default tells
    /// nobody.
    fn notify_prompt_status(&self, _change: PromptStatusChange) {}

    /// The prompt status changes of this server's deliveries as they happen:
    /// how a session's origin learns that a prompt a hub relayed to it was
    /// delivered or processed after it answered (`specs/REST-Service/API.md`
    /// § Send Prompt to Existing Session, "A direct session"). `None` for a
    /// store with no deliveries.
    fn subscribe_prompt_status_changes(
        &self,
    ) -> Option<tokio::sync::broadcast::Receiver<PromptStatusChange>> {
        None
    }

    async fn create_session(&self, request: &CreateTaskRequest) -> anyhow::Result<Vec<String>>;
    /// Create sessions with an authoritative owning-team sub-scope.
    ///
    /// The default keeps non-database/test stores source-compatible. The
    /// database store overrides this entrypoint so the scope is recorded before
    /// the session becomes visible in its create-race cache and stamped on the
    /// first durable row.
    async fn create_session_for_team(
        &self,
        request: &CreateTaskRequest,
        team: Option<&ah_local_db::TeamId>,
    ) -> anyhow::Result<Vec<String>> {
        let _ = team;
        self.create_session(request).await
    }
    /// Create the sessions of task `task_id` (whose row exists), bound to it
    /// from the moment they are runnable: the task is in each session's first
    /// durable row and in the store's task binding before the session becomes
    /// visible to the executor.
    ///
    /// Binding afterwards (`associate_session_with_task`) left a window in
    /// which the executor could claim the queued session, find no task and so
    /// no execution contract, and launch it without the grant re-check and
    /// without the workspace its contract pins (`TaskExecutor`'s
    /// `task_launch_context`; `specs/Workspace-Repositories.md` § "Server-side
    /// preparation under the admitted contract"). The database store
    /// overrides this; the default, for in-memory test stores whose sessions
    /// the executor does not claim from a durable queue, associates each
    /// session after creating it.
    async fn create_task_sessions(
        &self,
        request: &CreateTaskRequest,
        team: Option<&ah_local_db::TeamId>,
        task_id: &str,
    ) -> anyhow::Result<Vec<String>> {
        let session_ids = self.create_session_for_team(request, team).await?;
        for session_id in &session_ids {
            self.associate_session_with_task(session_id, task_id).await?;
        }
        Ok(session_ids)
    }
    async fn get_session(&self, session_id: &str) -> anyhow::Result<Option<InternalSession>>;
    async fn get_session_for_tenant(
        &self,
        session_id: &str,
        org_id: &str,
        allow_unscoped: bool,
    ) -> anyhow::Result<Option<InternalSession>> {
        Ok(self
            .get_session(session_id)
            .await?
            .filter(|session| session_matches_tenant(&session.session, org_id, allow_unscoped)))
    }
    /// The recorder has already persisted its event. Publish only lifecycle
    /// fields, conditionally, without synthesizing a second event.
    async fn publish_recorder_terminal_status(
        &self,
        session_id: &str,
        status: SessionStatus,
    ) -> anyhow::Result<()>;
    async fn update_session(
        &self,
        session_id: &str,
        session: &InternalSession,
    ) -> anyhow::Result<()>;
    /// Move `session_id` to `to` only if its status is one of `from`, and
    /// append the status event when it moved. Returns whether this call moved
    /// it.
    ///
    /// The status transitions that must not lose a race use it: the budget
    /// pause (`crate::budget_pause`) and the approval that resumes it
    /// (`crate::budget_approval`). A read-modify-write through
    /// [`Self::update_session`] would write back a status another writer
    /// changed in between (a stop, a terminal status, a second approver).
    /// The database store decides it in one conditional `UPDATE`; this
    /// default, for stores with no concurrent writers (tests, mocks), reads
    /// and writes the session.
    async fn transition_session_status(
        &self,
        session_id: &str,
        from: &[SessionStatus],
        to: SessionStatus,
    ) -> anyhow::Result<bool> {
        let Some(mut session) = self.get_session(session_id).await? else {
            return Ok(false);
        };
        if !from.contains(&session.session.status) {
            return Ok(false);
        }
        session.session.status = to.clone();
        self.update_session(session_id, &session).await?;
        self.add_session_event(
            session_id,
            SessionEvent::status(to, Utc::now().timestamp_millis() as u64),
        )
        .await?;
        Ok(true)
    }
    /// Change a session's user-set priority (`specs/Inbox-Prioritization.md`)
    /// and return the level it had, or `None` when the store holds no record of
    /// the session that could carry a level.
    ///
    /// Records no event: the caller decides whether the change is worth a
    /// `priority_changed` timeline entry (it is not when the level is
    /// unchanged). Stores whose full-row writes could race a concurrent
    /// lifecycle update override this with a write of the priority alone; the
    /// default suits stores whose `update_session` replaces the whole session.
    async fn set_session_priority(
        &self,
        session_id: &str,
        priority: ah_domain_types::SessionPriority,
    ) -> anyhow::Result<Option<ah_domain_types::SessionPriority>> {
        let Some(mut session) = self.get_session(session_id).await? else {
            return Ok(None);
        };
        let previous = session.session.priority;
        session.session.priority = priority;
        session.touch();
        self.update_session(session_id, &session).await?;
        Ok(Some(previous))
    }
    async fn insert_session(
        &self,
        session: InternalSession,
        task_id: Option<String>,
        launch_params: Option<TaskLaunchParamsRecord>,
    ) -> anyhow::Result<()> {
        let _ = (task_id, launch_params);
        self.update_session(&session.session.id, &session).await
    }
    /// Persist and cache a session under its authoritative team scope.
    async fn insert_session_for_team(
        &self,
        session: InternalSession,
        task_id: Option<String>,
        launch_params: Option<TaskLaunchParamsRecord>,
        team: Option<&ah_local_db::TeamId>,
    ) -> anyhow::Result<()> {
        let _ = team;
        self.insert_session(session, task_id, launch_params).await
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
    /// Cache a handler-persisted session under its authoritative team scope.
    ///
    /// Database-backed implementations must publish the scope atomically before
    /// publishing the cache row. This preserves cache-before-database creation
    /// without temporarily broadening a team-owned resource to the whole org.
    async fn cache_persisted_session_for_team(
        &self,
        session: InternalSession,
        task_id: Option<String>,
        team: Option<&ah_local_db::TeamId>,
    ) -> anyhow::Result<()> {
        let _ = team;
        self.cache_persisted_session(session, task_id).await
    }
    /// Cache a handler-persisted session that a hosted executor, not this
    /// server, will run.
    ///
    /// A hosted BYO session is created `queued`, and stays `queued` until its
    /// background dispatch marks it `running`. The co-resident local executor
    /// claims `queued` sessions, so a database-backed store must record the
    /// remote placement before the session becomes visible to that executor:
    /// otherwise a poll landing in that window launches the session on the
    /// server itself. Stores with no co-resident local executor cache it like
    /// any other persisted session.
    async fn cache_remotely_placed_session_for_team(
        &self,
        session: InternalSession,
        task_id: Option<String>,
        team: Option<&ah_local_db::TeamId>,
    ) -> anyhow::Result<()> {
        self.cache_persisted_session_for_team(session, task_id, team).await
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
    /// Whether this server deleted `session_id` and keeps a durable record
    /// of it (`session_deletions`, a single-user server only): leftover
    /// material of the session (events, a snapshot record, a re-registration)
    /// never brings it back. `false` for a store that keeps no such record.
    fn recorded_deleted(&self, _session_id: &str) -> bool {
        false
    }

    /// The configured LLM credential kept at rest for `session_id`
    /// ([`crate::session_credentials`]): `Ok(None)` when this store keeps
    /// none; an error (whose message holds no secret) when it keeps them but
    /// cannot give this one.
    async fn session_llm_credential(
        &self,
        _session_id: &str,
    ) -> Result<Option<zeroize::Zeroizing<String>>, String> {
        Ok(None)
    }

    /// The `vault://` reference to the one-off LLM credential this store
    /// holds for `session_id` ([`crate::session_credentials::session_credential_reference`]),
    /// which a supervised launch's capsule records in the value's place
    /// (Agent Session Supervision §3.1 rule 3); `None` when it holds none, so
    /// no capsule names an entry that does not exist.
    async fn session_llm_credential_reference(&self, _session_id: &str) -> Option<String> {
        None
    }

    /// Refuse a task creation whose one-off LLM credential this store would
    /// have to hold and cannot, because the vault is locked (Agent Session
    /// Supervision §3.1 rule 3). Task creation asks before it writes the task
    /// row, so a refused creation leaves nothing
    /// ([`crate::session_credentials::check_one_off_key_can_be_held`]). The
    /// default, for stores that hold no credential, never refuses.
    ///
    /// # Errors
    ///
    /// [`crate::session_credentials::VaultLocked`].
    async fn check_one_off_key_can_be_held(
        &self,
        _request: &CreateTaskRequest,
    ) -> Result<(), crate::session_credentials::VaultLocked> {
        Ok(())
    }

    /// `session_id`'s obligation was just committed terminal (SS-2): forget
    /// the one-off LLM credential this store holds for it (§3.1 rule 3,
    /// "Deletion"). Called where the daemon commits it (the executor's
    /// completion gate). The default, for stores that hold none, does
    /// nothing.
    async fn forget_session_llm_credential(&self, _session_id: &str) {}
    async fn list_sessions(&self, filters: &FilterQuery) -> anyhow::Result<Vec<Session>>;
    async fn list_sessions_for_tenant(
        &self,
        filters: &FilterQuery,
        org_id: &str,
        allow_unscoped: bool,
    ) -> anyhow::Result<Vec<Session>> {
        let mut filters = filters.clone();
        filters.org_id = None;
        let mut sessions = self.list_sessions(&filters).await?;
        sessions.retain(|session| session_matches_tenant(session, org_id, allow_unscoped));
        Ok(sessions)
    }

    /// List sessions for an org, optionally narrowed to an active team.
    ///
    /// Org-Team OT4: when `team` is `Some`, DB-backed implementations narrow to
    /// the team's rows plus org-level (`team_id IS NULL`) rows visible to org
    /// operators. `team = None` is the org-level view (today's behavior). This
    /// is the seam the team-scoped dashboard (`list_sessions` handler) fetches
    /// through. The default impl ignores `team` and delegates to
    /// `list_sessions_for_tenant`, so any impl with custom org-scope logic (e.g.
    /// the mock control store) keeps that logic for the org-level view; only the
    /// DB-backed store overrides this to apply the real `team_id` sub-scope.
    async fn list_sessions_for_team(
        &self,
        filters: &FilterQuery,
        org_id: &str,
        team: Option<&str>,
        allow_unscoped: bool,
    ) -> anyhow::Result<Vec<Session>> {
        let _ = team;
        self.list_sessions_for_tenant(filters, org_id, allow_unscoped).await
    }

    /// The sessions of `session_ids` that [`Self::list_sessions_for_team`]
    /// lists under the same scope and `filters`, in no particular order: for
    /// a reader that already knows which sessions it wants (the inbox's
    /// waiting sessions, read from their persisted wait state), so it does
    /// not read the whole listing.
    ///
    /// The default filters the whole listing; the database-backed store reads
    /// only the named rows.
    async fn sessions_by_ids_for_team(
        &self,
        session_ids: &[String],
        filters: &FilterQuery,
        org_id: &str,
        team: Option<&str>,
        allow_unscoped: bool,
    ) -> anyhow::Result<Vec<Session>> {
        let wanted = session_ids.iter().map(String::as_str).collect::<HashSet<_>>();
        let mut sessions =
            self.list_sessions_for_team(filters, org_id, team, allow_unscoped).await?;
        sessions.retain(|session| wanted.contains(session.id.as_str()));
        Ok(sessions)
    }

    /// The event stream that advances this store's sessions' persisted wait
    /// state ([`crate::wait_state`]): `None` for a store that keeps none (the
    /// in-memory test stores, a multi-tenant server), and then the server
    /// reads each session's wait the way it did before the rows existed.
    fn wait_state_stream(&self) -> Option<crate::wait_state::Stream> {
        None
    }

    /// Return a newest-first prefix and full count for the REST list endpoint.
    ///
    /// Non-database stores retain their existing full-list behavior. The
    /// database implementation overrides this to push filtering and the
    /// persisted prefix into SQL.
    async fn list_session_prefix_for_team(
        &self,
        filters: &FilterQuery,
        org_id: &str,
        team: Option<&str>,
        allow_unscoped: bool,
        prefix_limit: Option<usize>,
    ) -> anyhow::Result<SessionListSnapshot> {
        let mut sessions =
            self.list_sessions_for_team(filters, org_id, team, allow_unscoped).await?;
        sort_sessions_newest_first(&mut sessions);
        let total = sessions.len();
        if let Some(cursor) = list_cursor(filters)? {
            sessions.retain(|session| cursor.precedes(session));
        }
        if let Some(prefix_limit) = prefix_limit {
            sessions.truncate(prefix_limit);
        }
        Ok(SessionListSnapshot {
            sessions,
            total,
            persisted_agent_config_states: HashMap::new(),
        })
    }
    /// Identify candidate session IDs already represented by the store.
    ///
    /// This default is intended for in-memory and test stores. Persistent
    /// stores should override it with a batched existence query.
    async fn existing_session_ids_for_team(
        &self,
        session_ids: &[String],
        org_id: &str,
        team: Option<&str>,
        allow_unscoped: bool,
    ) -> anyhow::Result<HashSet<String>> {
        if session_ids.is_empty() {
            return Ok(HashSet::new());
        }
        let candidates = session_ids.iter().map(String::as_str).collect::<HashSet<_>>();
        let sessions = self
            .list_sessions_for_team(&FilterQuery::default(), org_id, team, allow_unscoped)
            .await?;
        Ok(sessions
            .into_iter()
            .filter_map(|session| candidates.contains(session.id.as_str()).then_some(session.id))
            .collect())
    }
    /// Return task-bound session IDs for several tasks in the current scope.
    ///
    /// This validates loop-state-only references without trusting workspace
    /// metadata as an ownership authority. Persistent stores override this to
    /// batch the cache-before-database side index; the compatibility default is
    /// intended for in-memory stores.
    async fn session_ids_by_task_for_team(
        &self,
        task_ids: &[String],
        org_id: &str,
        team: Option<&str>,
        allow_unscoped: bool,
    ) -> anyhow::Result<HashMap<String, HashSet<String>>> {
        let mut session_ids_by_task = HashMap::with_capacity(task_ids.len());
        for task_id in task_ids {
            let sessions = self
                .list_sessions_for_team(
                    &FilterQuery {
                        task_id: Some(task_id.clone()),
                        ..FilterQuery::default()
                    },
                    org_id,
                    team,
                    allow_unscoped,
                )
                .await?;
            session_ids_by_task.insert(
                task_id.clone(),
                sessions.into_iter().map(|session| session.id).collect(),
            );
        }
        Ok(session_ids_by_task)
    }
    /// Resolve a session's owning-team scope inside `org_id`.
    ///
    /// `None` means no session is present in that organization. `Some(None)` is
    /// an explicitly org-level session (`sessions.team_id IS NULL`), while
    /// `Some(Some(team))` is team-owned. This distinction is security-critical:
    /// a missing cache-before-DB row must never be mistaken for org-level.
    async fn session_team_scope_for_tenant(
        &self,
        session_id: &str,
        org_id: &str,
        allow_unscoped: bool,
    ) -> anyhow::Result<Option<Option<String>>> {
        Ok(self
            .get_session_for_tenant(session_id, org_id, allow_unscoped)
            .await?
            .map(|_| None))
    }
    /// Of `session_ids`, for which a read of the database's `sessions` table
    /// found no row in organization `org_id`, those this store still holds
    /// there ([`Self::session_team_scope_for_tenant`] is `Some`): a session it
    /// keeps only in memory. A batched lookup that read the table once
    /// (`handlers::sessions::session_launchers_in_org`) asks this about the
    /// ids it did not find, so a store that answers from memory adds no query.
    ///
    /// The default asks [`Self::session_team_scope_for_tenant`] of each id, which
    /// is right for every store and costs whatever that costs.
    async fn unpersisted_sessions_for_tenant(
        &self,
        session_ids: &[&str],
        org_id: &str,
        allow_unscoped: bool,
    ) -> anyhow::Result<HashSet<String>> {
        let mut held = HashSet::new();
        for session_id in session_ids {
            if self
                .session_team_scope_for_tenant(session_id, org_id, allow_unscoped)
                .await?
                .is_some()
            {
                held.insert((*session_id).to_string());
            }
        }
        Ok(held)
    }
    async fn add_session_event(&self, session_id: &str, event: SessionEvent) -> anyhow::Result<()>;
    async fn add_session_log(&self, session_id: &str, log: LogEntry) -> anyhow::Result<()>;
    async fn get_session_logs(
        &self,
        session_id: &str,
        query: &LogQuery,
    ) -> anyhow::Result<Vec<LogEntry>>;
    async fn get_session_events(&self, session_id: &str) -> anyhow::Result<Vec<SessionEvent>>;
    /// The session's store-numbered events with `after < seq <= through`
    /// (no upper bound when `through` is `None`), each with its `seq`, in
    /// order, the first `limit` of them (all for `None`): a page of the gap a
    /// store-numbered topic's catch-up reads when its ring does not cover a
    /// follower's cursor (HHP-M6). A store that [`Self::pages_store_events`]
    /// reads only the page; this default reads the whole history and numbers
    /// it by position, which is the store's seq for the stores that use it.
    async fn get_session_events_between(
        &self,
        session_id: &str,
        after: i64,
        through: Option<i64>,
        limit: Option<usize>,
    ) -> anyhow::Result<Vec<(i64, SessionEvent)>> {
        let events = self.get_session_events(session_id).await?;
        Ok((1_i64..)
            .zip(events)
            .filter(|(seq, _)| *seq > after && through.is_none_or(|through| *seq <= through))
            .take(limit.unwrap_or(usize::MAX))
            .collect())
    }

    /// Whether [`Self::get_session_events_between`] reads a page alone (the
    /// store keeps every event's payload under its seq), so a catch-up may
    /// page a gap from it instead of reading the whole history (HHP-M6).
    /// `false` (the default): it reads the whole history.
    fn pages_store_events(&self) -> bool {
        false
    }
    /// Load histories for a projection page through one high-fan-in call.
    /// Persistent stores override this to batch durable reads; in-memory test
    /// stores retain exact behavior through the default implementation.
    async fn get_session_events_batch(
        &self,
        session_ids: &[String],
    ) -> anyhow::Result<HashMap<String, Vec<SessionEvent>>> {
        let mut events = HashMap::with_capacity(session_ids.len());
        for session_id in session_ids {
            events.insert(
                session_id.clone(),
                self.get_session_events(session_id).await?,
            );
        }
        Ok(events)
    }

    /// The stored request events of every session of `session_id`'s badge
    /// owner (`specs/Public-Telemetry-Badges.md` §2, "Who the user is"),
    /// this one included, by session id: what a session's finalization folds
    /// into the owner's still-open requests to check them for merges in its
    /// checkout (§1 item 5, "Merges observed in Git"). Empty for a session
    /// that belongs to no badge.
    ///
    /// Each session's list holds at least its request events, in order
    /// (`ah_local_db::BADGE_REQUEST_EVENT_KINDS`); it may hold other events
    /// too, which the fold ignores. The default knows no owner and returns
    /// this session's own events alone; the database store reads the
    /// owner's sessions' request events, never the rest of their logs.
    async fn badge_owner_request_events(
        &self,
        session_id: &str,
    ) -> anyhow::Result<Vec<(String, Vec<SessionEvent>)>> {
        Ok(vec![(
            session_id.to_string(),
            self.get_session_events(session_id).await?,
        )])
    }

    /// The stored request events of every session of `owner`
    /// (`specs/Public-Telemetry-Badges.md` §2, "Who the user is"), by
    /// session id: what the periodic merge detector folds into the owner's
    /// still-open requests (§1 item 5, "Periodic detection";
    /// [`crate::badge_periodic_merge`]), as a session's finalization folds
    /// them ([`Self::badge_owner_request_events`]). The default knows no
    /// owner's sessions and returns none; the database store reads the
    /// request events alone, never the rest of the sessions' logs.
    async fn badge_request_events_of_owner(
        &self,
        _owner: &crate::telemetry_badges::BadgeOwner,
    ) -> anyhow::Result<Vec<(String, Vec<SessionEvent>)>> {
        Ok(Vec::new())
    }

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

    /// The topic a follower of `session_id` reads (HHP-M4), entered if the
    /// session has none yet, with its numbering fixed as the publish path
    /// fixes it. `None` for a store that keeps no topics, or a session it does
    /// not hold.
    async fn follower_topic(
        &self,
        session_id: &str,
    ) -> Option<Arc<crate::active_session::ActiveSession>> {
        self.active_sessions()?.get(session_id)
    }

    /// [`SessionStore::publish_session_event`] for an uploaded event its
    /// producer numbered: `seq` is the uploaded record's `event_idx` (the
    /// daemon recorder's 1-based, gapless `SessionEventSeq`, equal to the
    /// frame sequence). A store that keeps per-session topics publishes the
    /// event to the session's producer-numbered topic at `seq` (HHP-M4); the
    /// default ignores `seq`.
    async fn publish_session_event_at(
        &self,
        session_id: &str,
        seq: u64,
        event: SessionEvent,
    ) -> anyhow::Result<()> {
        let _ = seq;
        self.publish_session_event(session_id, event).await
    }

    /// Project an event that was already committed to `session_events` by a
    /// durable delivery finalization. Database stores must update live caches,
    /// AHR mirrors, and subscribers without inserting the SQL row a second time.
    async fn project_persisted_delivery_event(
        &self,
        session_id: &str,
        _org_id: &str,
        _sequence: i64,
        _operation_id: &str,
        _operation_event_index: usize,
        event: SessionEvent,
    ) -> anyhow::Result<()> {
        self.publish_session_event(session_id, event).await
    }

    /// Release process-local target checkpoints after the durable operation
    /// checkpoint commits. The complete operation is serialized while this
    /// runs, so a stale concurrent replay cannot recreate a cleared target.
    async fn clear_persisted_delivery_publications(&self, _operation_id: &str) {}

    /// Tell `observer` of every event this store publishes from now on,
    /// after storing it. Returns whether the store supports observers; the
    /// default (a store that keeps no live event path of its own) does not.
    fn add_event_observer(&self, _observer: Arc<dyn SessionEventObserver>) -> bool {
        false
    }

    /// The journal of this store's session lifecycle changes
    /// (Federated-Remote-Daemon M2), the source of
    /// `GET /api/v1/session-lifecycle/events`. `None` (the default): the store
    /// records none, and the endpoint answers 501.
    fn session_lifecycle(&self) -> Option<crate::session_lifecycle::SessionLifecycleJournal> {
        None
    }

    /// The in-memory topics of this store's active sessions
    /// ([`crate::active_session`], HHP-M4). `None` (the default): the store
    /// keeps none.
    fn active_sessions(&self) -> Option<Arc<crate::active_session::ActiveSessions>> {
        None
    }

    /// Stored rows for the roster of active sessions ([`crate::roster`],
    /// HHP-M3), in the single-user server's organization: the rows of
    /// `session_ids` (those that exist), or with `None` every row whose
    /// status is active (the roster's startup seed, read through the
    /// `(org_id, status)` index). The default: none (a store without a
    /// roster).
    async fn roster_rows(
        &self,
        _session_ids: Option<&[String]>,
    ) -> anyhow::Result<Vec<crate::roster::RosterRowRecord>> {
        Ok(Vec::new())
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
    org_id: &str,
    allow_unscoped: bool,
) -> bool {
    org_matches_tenant(session.org_id.as_deref(), org_id, allow_unscoped)
}

/// [`session_matches_tenant`] for a session whose organization is
/// `session_org_id` (a lifecycle record carries only that).
pub(crate) fn org_matches_tenant(
    session_org_id: Option<&str>,
    org_id: &str,
    allow_unscoped: bool,
) -> bool {
    match session_org_id {
        Some(session_tenant_id)
            if allow_unscoped && is_legacy_unscoped_session_tenant(session_tenant_id) =>
        {
            true
        }
        Some(session_tenant_id) => session_tenant_id == org_id,
        None => allow_unscoped,
    }
}

fn is_legacy_unscoped_session_tenant(org_id: &str) -> bool {
    org_id == "default" || TenantId::new(org_id).is_err()
}

/// Something told of every event a session store has stored and is
/// publishing to its live subscribers: the cache-warmth tracker
/// ([`crate::cache_warmth::CacheWarmthTracker`]) recomputes its estimate from
/// them. Called on the publishing task, after the event is durable; it must
/// not block (hand the work to a task of its own).
pub trait SessionEventObserver: Send + Sync {
    fn observe(&self, session_id: &str, event: &SessionEvent);
}

/// The observers of one store; clones share the list, so a store built for
/// another database principal over the same runtime state notifies them too.
#[derive(Clone, Default)]
pub struct SessionEventObservers(Arc<std::sync::RwLock<Vec<Arc<dyn SessionEventObserver>>>>);

/// A delivery operation's message got further into its agent
/// ([`SessionStore::notify_prompt_status`]): it was delivered, or processed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptStatusChange {
    pub org_id: String,
    pub session_id: String,
    pub operation_id: String,
    pub prompt_status: ah_local_db::PromptStatus,
}

/// How many prompt status changes a slow subscriber may fall behind by before
/// it skips some ([`SessionStore::subscribe_prompt_status_changes`]).
const PROMPT_STATUS_CHANGES_KEPT: usize = 1024;

impl SessionEventObservers {
    /// Tell `observer` of every later event.
    pub fn add(&self, observer: Arc<dyn SessionEventObserver>) {
        self.0.write().unwrap_or_else(|poison| poison.into_inner()).push(observer);
    }

    /// Tell every observer of `event`.
    pub fn notify(&self, session_id: &str, event: &SessionEvent) {
        // Clone the list out of the lock so an observer cannot deadlock a
        // concurrent `add`.
        let observers = self.0.read().unwrap_or_else(|poison| poison.into_inner()).clone();
        for observer in observers {
            observer.observe(session_id, event);
        }
    }
}

impl std::fmt::Debug for SessionEventObservers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let count = self.0.read().map(|list| list.len()).unwrap_or_default();
        f.debug_struct("SessionEventObservers").field("count", &count).finish()
    }
}

/// In-memory session store implementation (for development/testing)
pub struct InMemorySessionStore {
    inspection: ah_local_db::session_git_state::MemoryStore,
    sessions: tokio::sync::RwLock<HashMap<String, InternalSession>>,
    broadcasters: tokio::sync::RwLock<HashMap<String, broadcast::Sender<SessionEvent>>>,
    /// Maps child_session_id -> parent_session_ids for event fan-out.
    parent_registry: tokio::sync::RwLock<HashMap<String, BTreeSet<String>>>,
    /// Optional AHR event writer for persisting events to AHR files.
    ahr_event_writers: Option<Arc<AhrEventWriterRegistry>>,
    /// Told of every published event ([`SessionStore::add_event_observer`]).
    event_observers: SessionEventObservers,
    /// Federated-Remote-Daemon M2: every lifecycle change this store makes,
    /// for `GET /api/v1/session-lifecycle/events` ([`SessionStore::session_lifecycle`]).
    lifecycle: crate::session_lifecycle::SessionLifecycleJournal,
}

impl InMemorySessionStore {
    pub fn new() -> Self {
        Self {
            inspection: Default::default(),
            sessions: tokio::sync::RwLock::new(HashMap::new()),
            broadcasters: tokio::sync::RwLock::new(HashMap::new()),
            parent_registry: tokio::sync::RwLock::new(HashMap::new()),
            ahr_event_writers: None,
            event_observers: SessionEventObservers::default(),
            lifecycle: Default::default(),
        }
    }

    /// Create a new in-memory session store with AHR event recording.
    pub fn with_ahr_writers(ahr_event_writers: Arc<AhrEventWriterRegistry>) -> Self {
        Self {
            inspection: Default::default(),
            sessions: tokio::sync::RwLock::new(HashMap::new()),
            broadcasters: tokio::sync::RwLock::new(HashMap::new()),
            parent_registry: tokio::sync::RwLock::new(HashMap::new()),
            ahr_event_writers: Some(ahr_event_writers),
            event_observers: SessionEventObservers::default(),
            lifecycle: Default::default(),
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
    fn add_event_observer(&self, observer: Arc<dyn SessionEventObserver>) -> bool {
        self.event_observers.add(observer);
        true
    }

    fn session_lifecycle(&self) -> Option<crate::session_lifecycle::SessionLifecycleJournal> {
        Some(self.lifecycle.clone())
    }

    async fn create_session(&self, request: &CreateTaskRequest) -> anyhow::Result<Vec<String>> {
        crate::sub_session_workspace::refuse_server_owned_launch_labels(&request.labels)
            .map_err(anyhow::Error::msg)?;
        let mut session_ids = Vec::new();
        let now = Utc::now();
        let now_ms = now.timestamp_millis() as u64;
        let priority = creation_priority(self, request).await?;
        let origin_front_end = creation_origin_front_end(self, request).await?;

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
                    cost: None,
                    id: session_id.clone(),
                    org_id: request.org_id.clone(),
                    project_id: request.project_id.clone(),
                    task: TaskInfo {
                        prompt: request.prompt.clone(),
                        attachments: HashMap::new(),
                        labels: request.labels.clone(),
                    },
                    agent: agent_config.clone(),
                    runtime: request.runtime.clone(),
                    workspace: WorkspaceInfo {
                        branch_id: None,
                        // The request's opt-in to continuous snapshots: it names a provider
                        // (`specs/FS-Snapshots/FS-Snapshots-Overview.md` § "Continuous snapshots
                        // are opt-in").
                        continuous_snapshots: Some(
                            crate::auto_snapshot::requested_continuous_snapshots(
                                request.working_copy_mode.as_deref().unwrap_or("isolated"),
                            ),
                        ),
                        transport: None,
                        // Use working_copy_mode from request, default to "isolated" if not specified
                        snapshot_provider: request
                            .working_copy_mode
                            .clone()
                            .unwrap_or_else(|| "isolated".to_string()),
                        snapshot_preference: request
                            .workspace
                            .as_ref()
                            .map(|workspace| workspace.snapshot_preference.clone())
                            .unwrap_or_default(),
                        mount_path: request
                            .workspace_path
                            .clone()
                            .unwrap_or_else(|| "/tmp/workspace".to_string()),
                        host: None,
                        devcontainer_details: None,

                        bound_clone: None,
                    },
                    vcs: VcsInfo {
                        repo_url: request
                            .repo
                            .url
                            .as_ref()
                            .and_then(|url| redact_remote_url(url.as_str())),
                        branch: request.repo.branch.clone(),
                        commit: request.repo.commit.clone(),
                    },
                    sandbox: request.sandbox.clone(),
                    llm_provider: request.llm_provider.clone(),
                    status: SessionStatus::Queued,
                    created_at: now,
                    updated_at: now,
                    started_at: None,
                    ended_at: None,
                    parent_session_ids: request.parent_session_id.iter().cloned().collect(),
                    continues_from: None,
                    forked_from: None,
                    agentharborfs_branch_id: None,
                    base_snapshot,
                    starting_point_selection,
                    starting_point_fallback_reason: None,
                    head_snapshot: None,
                    activity: Default::default(),
                    description: None,
                    handle: None,
                    withheld: Vec::new(),
                    manager: None,
                    links: SessionLinks {
                        self_link: format!("/api/v1/sessions/{}", session_id),
                        events: format!("/api/v1/sessions/{}/events", session_id),
                        logs: format!("/api/v1/sessions/{}/logs", session_id),
                    },
                    priority,
                    origin_front_end: origin_front_end.clone(),
                    allowed_tools: request.allowed_tools.clone(),
                };

                let status_event = SessionEvent::status(SessionStatus::Queued, now_ms);
                let internal_session = InternalSession {
                    created_from_request: true,
                    extensions_request: crate::models::StoredExtensionsRequest::from_task_request(
                        request.extensions.as_ref(),
                    ),
                    manager_request: request.manager.clone(),
                    completion_criteria: request.completion_criteria.clone(),
                    provisioned_workspace_cleanup: None,
                    session,
                    logs: vec![],
                    events: vec![status_event.clone()],
                    observed_timeline: None, // Timeline is populated when command tracing is enabled
                    output: None,
                    fleet_assignment: None,
                };

                let mut sessions = self.sessions.write().await;
                sessions.insert(session_id.clone(), internal_session.clone());
                drop(sessions);
                // The in-memory store has no teams: every session is org-level.
                self.lifecycle.session_created(&internal_session.session, Some(None));

                let (tx, _) = broadcast::channel(128);
                tx.send(SessionEvent::status(SessionStatus::Queued, now_ms)).ok();
                self.broadcasters.write().await.insert(session_id.clone(), tx);
                write_event_to_ahr_off_worker(
                    self.ahr_event_writers.as_ref(),
                    &session_id,
                    &status_event,
                    0,
                )
                .await;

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
        self.lifecycle.session_created(&session.session, Some(None));

        let (tx, _) = broadcast::channel(128);
        for (idx, event) in session.events.iter().enumerate() {
            let _ = tx.send(event.clone());
            write_event_to_ahr_off_worker(
                self.ahr_event_writers.as_ref(),
                &session_id,
                event,
                idx as u32,
            )
            .await;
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

    async fn publish_recorder_terminal_status(
        &self,
        session_id: &str,
        status: SessionStatus,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(
            status.is_terminal(),
            "recorder publication requires terminal status"
        );
        let snapshot = self
            .get_session(session_id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("unknown session {session_id}"))?;
        if !snapshot.session.status.is_terminal() {
            let mut terminal = snapshot.session;
            terminal.status = status.clone();
            crate::session_git::record_session(self, &terminal).await;
        }
        let mut sessions = self.sessions.write().await;
        let session = sessions
            .get_mut(session_id)
            .ok_or_else(|| anyhow::anyhow!("unknown session {session_id}"))?;
        if !session.session.status.is_terminal() {
            let previous = session.session.status.clone();
            session.session.status = recorder_terminal_status_over(&previous, status);
            session.session.ended_at = Some(Utc::now());
            session.touch();
            self.lifecycle.session_updated(&session.session, Some(&previous), Some(None));
        }
        Ok(())
    }

    /// [`SessionStore::transition_session_status`] decided under the
    /// sessions lock, so no other writer of this store interleaves.
    async fn transition_session_status(
        &self,
        session_id: &str,
        from: &[SessionStatus],
        to: SessionStatus,
    ) -> anyhow::Result<bool> {
        let moved = {
            let mut sessions = self.sessions.write().await;
            match sessions.get_mut(session_id) {
                Some(session) if from.contains(&session.session.status) => {
                    let previous = session.session.status.clone();
                    session.session.status = to.clone();
                    session.touch();
                    Some((session.session.clone(), previous))
                }
                _ => None,
            }
        };
        let Some((session, previous)) = moved else {
            return Ok(false);
        };
        self.lifecycle.session_updated(&session, Some(&previous), Some(None));
        self.push_event(
            session_id,
            SessionEvent::status(to, Utc::now().timestamp_millis() as u64),
        )
        .await?;
        Ok(true)
    }

    async fn update_session(
        &self,
        session_id: &str,
        session: &InternalSession,
    ) -> anyhow::Result<()> {
        // Every persisted write is a mutation, so stamp `updated_at` here: this
        // is the single choke point that all status transitions, workspace
        // metadata edits and executor progress updates funnel through.
        let mut stamped = session.clone();
        stamped.touch();
        let session = &stamped;
        let mut sessions = self.sessions.write().await;
        let previous = sessions.get(session_id).map(|existing| existing.session.status.clone());
        sessions.insert(session_id.to_string(), session.clone());
        drop(sessions);
        self.lifecycle.session_updated(&session.session, previous.as_ref(), Some(None));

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
        let removed = self.sessions.write().await.remove(session_id);
        self.lifecycle.session_removed(
            session_id,
            removed.as_ref().map(|removed| &removed.session),
            None,
            Some(None),
        );
        self.inspection.remove(session_id).await?;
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
                    if !ah_rest_api_contract::session_status_filter_matches(
                        status_filter,
                        &session.session.status,
                    ) {
                        return false;
                    }
                }
                if let Some(project_id) = &filters.project_id {
                    if session.session.project_id.as_ref() != Some(project_id) {
                        return false;
                    }
                }
                if let Some(org_id) = &filters.org_id {
                    if session.session.org_id.as_ref() != Some(org_id) {
                        return false;
                    }
                }
                if let Some(agent) = &filters.agent {
                    if !session.session.agent.agent.software.to_string().eq_ignore_ascii_case(agent)
                    {
                        return false;
                    }
                }
                crate::session_list_filters::passes_identity_filters(&session.session, filters)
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
                match auto_snapshot::create_snapshot(&session.session, session.creator(), &event)
                    .await
                {
                    Ok(Some(diff_event)) => self.push_event(session_id, diff_event).await?,
                    Ok(None) => {}
                    Err(err) => {
                        // `%err` on an `anyhow::Error` prints only the outermost context, which
                        // for this path is the bare string "snapshot_now_with_options" — the
                        // actual reason the provider refused is dropped. `{:#}` keeps the whole
                        // cause chain so a failing snapshot is diagnosable from the log alone.
                        warn!(error = format!("{err:#}"), "auto snapshot creation failed");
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
            session.touch();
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
        self.event_observers.notify(session_id, &event);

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
                        parent.touch();
                    }
                    drop(sessions);
                    if let Some(idx) = parent_event_idx {
                        write_event_to_ahr_off_worker(
                            self.ahr_event_writers.as_ref(),
                            &parent_id,
                            &wrapped,
                            idx,
                        )
                        .await;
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
            session.touch();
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
            session.touch();
            idx
        } else {
            0
        };
        drop(sessions);

        write_event_to_ahr_off_worker(
            self.ahr_event_writers.as_ref(),
            session_id,
            &event,
            event_idx,
        )
        .await;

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
        self.event_observers.notify(session_id, &event);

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
                        parent.touch();
                    }
                    drop(sessions);
                    if let Some(idx) = parent_event_idx {
                        write_event_to_ahr_off_worker(
                            self.ahr_event_writers.as_ref(),
                            &parent_id,
                            &wrapped,
                            idx,
                        )
                        .await;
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

/// How many ended sessions [`SessionCache`] keeps (Hub Hot-Path Performance
/// L4). Every session that has not ended stays; past this many ended ones,
/// the one updated longest ago is dropped when another is inserted. The
/// cache then holds at most the sessions that have not ended plus this many,
/// whatever the history: before, every session created or listed since the
/// hub started stayed, with its events and logs.
pub(crate) const ENDED_SESSIONS_CACHED: usize = 256;

/// The database store's cache of sessions: the fields the `sessions` row does
/// not hold (the workspace's snapshot provider and mount path, the task's
/// output and logs), and the sessions created but not yet written (the
/// create race). Bounded by [`ENDED_SESSIONS_CACHED`].
///
/// A session dropped from it has ended and its row is written, so it is read
/// from the row, as every session is after a hub restart. Reads borrow the
/// map; inserting is the only way it grows.
#[derive(Default)]
pub(crate) struct SessionCache {
    map: HashMap<String, InternalSession>,
}

impl std::ops::Deref for SessionCache {
    type Target = HashMap<String, InternalSession>;

    fn deref(&self) -> &Self::Target {
        &self.map
    }
}

impl SessionCache {
    pub(crate) fn insert(
        &mut self,
        session_id: String,
        session: InternalSession,
    ) -> Option<InternalSession> {
        let previous = self.map.insert(session_id, session);
        self.drop_ended_beyond_bound();
        previous
    }

    /// The entry of `session_id`, to change in place. A status set through
    /// it to an ended one counts toward the bound from the next insert.
    pub(crate) fn get_mut(&mut self, session_id: &str) -> Option<&mut InternalSession> {
        self.map.get_mut(session_id)
    }

    pub(crate) fn remove(&mut self, session_id: &str) -> Option<InternalSession> {
        self.map.remove(session_id)
    }

    /// Drop the ended sessions updated longest ago, past
    /// [`ENDED_SESSIONS_CACHED`]. One pass over the cache, which this keeps
    /// at the sessions that have not ended plus the bound.
    fn drop_ended_beyond_bound(&mut self) {
        let ended = self.map.values().filter(|cached| cached.session.status.is_terminal()).count();
        if ended <= ENDED_SESSIONS_CACHED {
            return;
        }
        let mut by_age = self
            .map
            .iter()
            .filter(|(_, cached)| cached.session.status.is_terminal())
            .map(|(session_id, cached)| (cached.session.updated_at, session_id.clone()))
            .collect::<Vec<_>>();
        by_age.sort_unstable();
        for (_, session_id) in by_age.into_iter().take(ended - ENDED_SESSIONS_CACHED) {
            self.map.remove(&session_id);
        }
    }

    /// Copies of the cached entries of `session_ids`, and of no other.
    pub(crate) fn copies_of<'a>(
        &self,
        session_ids: impl IntoIterator<Item = &'a str>,
    ) -> HashMap<String, InternalSession> {
        session_ids
            .into_iter()
            .filter_map(|session_id| {
                self.map.get(session_id).map(|cached| (session_id.to_string(), cached.clone()))
            })
            .collect()
    }
}

/// Database-backed session store implementation
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SessionDatabaseAccess {
    Request,
    BackgroundWorker,
}

type DeliveryProjectionKey = (String, usize, String);
type DeliveryProjectionLatch = Arc<tokio::sync::OnceCell<()>>;
type DeliveryProjectionRegistry =
    tokio::sync::Mutex<HashMap<DeliveryProjectionKey, DeliveryProjectionLatch>>;

/// Whether `event` is a terminal status the session's history (`events`, in
/// store order) already ends its status events with: a session's transition
/// into a final status is written once, however many of its status writers
/// (a REST update, the status its recorder publishes, the teardown that
/// writes its row) report it (issue
/// `2026-11-29-a-failed-session-writes-its-terminal-status-event-three-times-so-its-history-grows-after-it-reads-failed`).
/// A status between them (a resume after a stop) makes a later terminal
/// status a new transition, written again.
pub(crate) fn repeats_the_terminal_status(
    events: Option<&Vec<SessionEvent>>,
    event: &SessionEvent,
) -> bool {
    let SessionEvent::Status(status) = event else {
        return false;
    };
    if !status.status.is_terminal() {
        return false;
    }
    events
        .and_then(|events| {
            events.iter().rev().find_map(|earlier| match earlier {
                SessionEvent::Status(earlier) => Some(&earlier.status),
                _ => None,
            })
        })
        .is_some_and(|last| last == &status.status)
}

pub struct DatabaseSessionStore {
    db: Arc<Database>,
    /// Where a session's LLM credential is kept at rest
    /// ([`crate::session_credentials`]); `None` keeps none, and a relaunch
    /// after a restart that needs one is refused.
    session_credentials: Option<crate::session_credentials::SharedSessionCredentials>,
    database_access: SessionDatabaseAccess,
    events: Arc<tokio::sync::RwLock<HashMap<String, Vec<SessionEvent>>>>,
    /// Serializes the complete append path for each session.
    ///
    /// Event producers include the executor, native-session watchers, and
    /// parent-session fan-out. Reserving an in-memory index separately from the
    /// durable SQLite sequence lets those producers reorder and repeatedly race
    /// the `(session_id, seq)` uniqueness constraint. Keeping cache, durable log,
    /// AHR, and broadcast writes under the same per-session lock gives every
    /// representation one authoritative order without blocking unrelated
    /// sessions.
    event_append_locks: Arc<tokio::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>>,
    /// Process-local publication checkpoint for SQL-finalized delivery events.
    /// Cache refresh can load later events before their individual projection
    /// call, so cache membership alone cannot prove an event was broadcast.
    /// Each cell also makes concurrent recovery callers wait for the active
    /// publisher instead of treating its in-progress reservation as success.
    delivery_projection_publications: Arc<DeliveryProjectionRegistry>,
    broadcasters: Arc<tokio::sync::RwLock<HashMap<String, broadcast::Sender<SessionEvent>>>>,
    /// The in-memory topics of the active sessions (Hub Hot-Path Performance,
    /// HHP-M4), shared with the background store, as the broadcasters are.
    active_sessions: Arc<crate::active_session::ActiveSessions>,
    /// In-memory storage for observed event timelines (for session forking support).
    ///
    /// Note: Currently stored in-memory; future iterations may persist to database.
    observed_timelines: Arc<tokio::sync::RwLock<HashMap<String, ObservedEventTimeline>>>,
    /// In-memory cache for sessions to preserve fields not stored in DB (e.g., working_copy_mode).
    ///
    /// The database schema doesn't store all Session fields (like working_copy_mode/snapshot_provider).
    /// This cache preserves the original values from session creation so that get_session returns
    /// the correct configuration rather than hardcoded defaults.
    sessions: Arc<tokio::sync::RwLock<SessionCache>>,
    /// Sessions [`SessionStore::delete_session`] removed in this process.
    ///
    /// The executor keeps writing lifecycle updates for a session after the
    /// REST layer has deleted it (a cancellation's own status transitions, the
    /// reaper recording how the agent exited), each from a copy it read before
    /// the delete. Without this, `update_session` put that copy back into
    /// [`Self::sessions`], and the deleted session was served again from the
    /// cache — typically as `completed`, which is how a pruned speculative
    /// branch read after it had been cancelled. Updated only while holding the
    /// [`Self::sessions`] write lock, so a delete and a late update cannot
    /// interleave. Cleared when a session with the same id is inserted again.
    deleted_sessions: Arc<tokio::sync::RwLock<HashSet<String>>>,
    /// The sessions this server deleted and recorded durably
    /// (`session_deletions`): loaded when a single-user server starts and
    /// grown by each deletion, so a deleted session stays deleted across
    /// restarts (no late event is stored for it, and no lookup finds it by
    /// leftover material). `None` on a server that keeps no such record (a
    /// multi-tenant one: no hosted login holds authority on the table).
    recorded_deletions: Option<Arc<std::sync::RwLock<HashSet<String>>>>,
    /// Task identity retained before the corresponding SQL row becomes visible.
    ///
    /// `insert_session` deliberately populates the live cache first. Keeping
    /// this small side index lets task-filtered monitoring preserve that
    /// create-race guarantee without adding task identity to the public
    /// `Session` contract.
    session_task_ids: Arc<tokio::sync::RwLock<HashMap<String, String>>>,
    /// Authoritative owning-team metadata for every cache-published session.
    ///
    /// The outer map distinguishes a cache entry whose ownership was explicitly
    /// recorded from a legacy/unknown entry. The value is nullable because
    /// `None` is the intentional org-level scope. This side index closes the
    /// window before `sessions.team_id` is durable without suppressing the
    /// documented cache-only visibility guarantee.
    session_team_ids: Arc<tokio::sync::RwLock<HashMap<String, Option<String>>>>,
    /// Sessions this process placed on a hosted executor.
    ///
    /// Published before the session's cache row, so the co-resident local
    /// executor can never observe such a session without also seeing that it
    /// is not its to run (see [`Self::is_placed_on_hosted_executor`]). The
    /// durable `hosted_executor_assignments` row covers the same sessions
    /// once it is written, and after a restart.
    remotely_placed_session_ids: Arc<tokio::sync::RwLock<HashSet<String>>>,
    /// Maps child_session_id -> parent_session_ids for event fan-out.
    parent_registry: Arc<tokio::sync::RwLock<HashMap<String, BTreeSet<String>>>>,
    /// Optional AHR event writer for persisting events to AHR files.
    ahr_event_writers: Option<Arc<AhrEventWriterRegistry>>,
    /// Controls whether the REST store mirrors session events into SQLite.
    event_storage_policy: EventStoragePolicy,
    /// Whether this store records a session's Git inspection by running Git
    /// in the session's workspace on THIS server ([`crate::session_git`]).
    /// False in a hosted deployment, where a session's workspace is a
    /// tenant-chosen path on its organization's executor and the server never
    /// reads or writes it ([`Self::with_server_workspace_inspection`]).
    server_workspace_inspection: bool,
    /// Advances each session's persisted wait state (`session_wait_state`,
    /// [`crate::wait_state`]) inside the transaction of every session event
    /// this store appends, and is the switch for the store's other
    /// wait-state writes (creation, status changes, deletion, AHR-only
    /// events). `None` keeps no rows: a multi-tenant server
    /// ([`Self::with_wait_state`]).
    wait_state_hook: Option<ah_local_db::SharedSessionEventHook>,
    /// The deployment's mode, which decides whose badge a session of a task
    /// without a recorded creator is
    /// ([`crate::telemetry_badges::BadgeOwner::for_principal`]); read when a
    /// session's finalization looks up its owner's open requests
    /// ([`SessionStore::badge_owner_request_events`],
    /// [`Self::with_badge_deployment_mode`]). Single-user by default, the
    /// configuration's default.
    badge_deployment_mode: crate::DeploymentMode,
    /// The hub replica recorded as the owner of every session this store
    /// inserts ([`Self::with_owner_node`]); `None` on a single-node server.
    owner_node: Option<String>,
    /// The repository state fetcher's finalization nudge, bound when the
    /// fetcher starts ([`SessionStore::bind_repository_nudge`]): a session's
    /// end nudges its repositories' remotes. Shared by this store's clones.
    repository_nudge: crate::repository_fetcher::SessionNudgeSlot,
    /// The agent notification channel's class-3 publisher, over the queue the
    /// recipient's `ah agent notifications` reads, when this server has one
    /// ([`Self::with_inbound_message_publisher`]). `None` disables the pointer
    /// events a finalized delivery would publish; nothing else changes.
    inbound_messages: Option<ah_notification_routing::AgentSessionProgress>,
    /// Told of every published event ([`SessionStore::add_event_observer`]);
    /// shared with the stores built over the same runtime state.
    event_observers: SessionEventObservers,
    /// [`SessionStore::notify_prompt_status`]'s subscribers; shared with the
    /// stores built over the same runtime state, as the observers are.
    prompt_status_changes: tokio::sync::broadcast::Sender<PromptStatusChange>,
    /// Federated-Remote-Daemon M2: every lifecycle change this store makes,
    /// for `GET /api/v1/session-lifecycle/events` ([`SessionStore::session_lifecycle`]).
    lifecycle: crate::session_lifecycle::SessionLifecycleJournal,
    /// The account handoff this process last wrote into each session's
    /// recording ([`Self::record_account_handoff`]), so an unchanged handoff
    /// is not written again. Shared with the stores built over the same
    /// runtime state; an entry goes when its session ends.
    account_handoffs: ah_rest_api_contract::AccountHandoffWrites,
    /// Test-support seam into the session insert (see [`SessionInsertProbe`]).
    #[cfg(feature = "test-support")]
    insert_probe: Option<Arc<dyn SessionInsertProbe>>,
}

/// Test-support seam into the window between writing a session's row and
/// writing its launch parameters.
///
/// A `queued` session is runnable by every executor polling the shared
/// database, and its launch parameters carry the labels that decide HOW it
/// runs (an operation's execution session runs its pinned program, never an
/// agent). Both are written in one transaction, so no other replica can see
/// the row without them; the probe is awaited between the two writes, inside
/// that transaction, so a test can look from another replica at exactly that
/// moment instead of hoping a sleep lands there.
///
/// Only code can install it ([`DatabaseSessionStore::with_insert_probe`]): no
/// configuration file or request reaches it, so although the `test-support`
/// feature is on by default it is `None` in every server that is not such a
/// test.
#[cfg(feature = "test-support")]
#[async_trait::async_trait]
pub trait SessionInsertProbe: Send + Sync + std::fmt::Debug {
    /// `session_id`'s row is written (uncommitted); its launch parameters are
    /// not. An error fails the insert here, as a failed commit would: the
    /// transaction is rolled back and the insert returns the error.
    async fn row_written(&self, session_id: &str) -> anyhow::Result<()>;
}

/// The cache entries an insert of one session published before its row
/// committed, taken back out unless the insert reports them committed.
///
/// The session store publishes a new session to its caches FIRST (see
/// `list_sessions`: the executor's poll reads the cache in that window). An
/// insert that then fails must not leave the session there: it would still be
/// served by id and listed as `queued`, over whatever its caller rolled back
/// (a branch's workspace copy and AgentHarborFS branch record).
///
/// [`Self::forget`] removes the entries; [`Self::committed`] keeps them. An
/// insert future dropped before either (its request was cancelled) may have
/// been dropped inside its commit, which can still land: a spawned task (`Drop`
/// cannot await) removes the entries only when the row is not in the database,
/// and does not mark the session deleted, so a commit that lands after the
/// check leaves an ordinary session the executor's updates re-cache.
struct UncommittedSessionCache {
    session_id: String,
    /// Where the row would be, for the dropped-insert check; `None` when the
    /// insert cannot name its tenant (it then fails before writing a row).
    rows: Option<DbSessionStore>,
    sessions: Arc<tokio::sync::RwLock<SessionCache>>,
    deleted_sessions: Arc<tokio::sync::RwLock<HashSet<String>>>,
    session_task_ids: Arc<tokio::sync::RwLock<HashMap<String, String>>>,
    session_team_ids: Arc<tokio::sync::RwLock<HashMap<String, Option<String>>>>,
    broadcasters: Arc<tokio::sync::RwLock<HashMap<String, broadcast::Sender<SessionEvent>>>>,
    active_sessions: Arc<crate::active_session::ActiveSessions>,
    events: Arc<tokio::sync::RwLock<HashMap<String, Vec<SessionEvent>>>>,
    /// The pool of the session's persisted wait-state row, when the store
    /// keeps one: the row is created before the insert commits, so a failed
    /// insert removes it (review of milestone M16, finding 8).
    wait_state_pool: Option<sqlx::AnyPool>,
    /// The vault that holds the session's one-off LLM credential, sealed
    /// before this insert began ([`DatabaseSessionStore::seal_session_credential`]):
    /// the entry goes with a row that never commits, so no key outlives a
    /// session that never existed (Agent Session Supervision §3.1 rule 3).
    held_credential: Option<crate::session_credentials::SharedSessionCredentials>,
    armed: bool,
}

/// The one-off credentials a task creation sealed ahead for sessions it has
/// not created yet (`DatabaseSessionStore::create_sessions_bound` seals every
/// session's before it creates any). A session's entry is handed over to its
/// insert's [`UncommittedSessionCache`] once that exists, which then removes
/// it if the session never commits. The entries still pending when the
/// creation ends early (an error, or a dropped future) belong to sessions
/// that will never exist, and are removed: awaited by [`Self::forget_now`],
/// otherwise when the guard drops, in a blocking task. A removal that fails
/// is logged without the secret; the start-up sweep removes the entry of a
/// session that does not exist.
#[derive(Default)]
struct SealedAhead {
    credentials: Option<crate::session_credentials::SharedSessionCredentials>,
    pending: Vec<String>,
}

impl SealedAhead {
    /// `session_id`'s entry was sealed in `credentials`.
    fn sealed(
        &mut self,
        credentials: &crate::session_credentials::SharedSessionCredentials,
        session_id: &str,
    ) {
        self.credentials.get_or_insert_with(|| Arc::clone(credentials));
        self.pending.push(session_id.to_string());
    }

    /// `session_id`'s insert now owns its entry.
    fn handed_over(&mut self, session_id: &str) {
        self.pending.retain(|pending| pending != session_id);
    }

    /// Remove every pending entry, and wait for it.
    async fn forget_now(&mut self) {
        let Some(forget) = self.take_removal() else {
            return;
        };
        if let Err(error) = tokio::task::spawn_blocking(forget).await {
            warn!(%error, "removing the LLM credentials of sessions that were not created failed");
        }
    }

    /// The removal of the pending entries, leaving none pending.
    fn take_removal(&mut self) -> Option<impl FnOnce() + Send + 'static> {
        let credentials = self.credentials.clone()?;
        if self.pending.is_empty() {
            return None;
        }
        let pending = std::mem::take(&mut self.pending);
        Some(move || {
            for session_id in &pending {
                crate::session_credentials::forget_logged(credentials.as_ref(), session_id);
            }
        })
    }
}

impl Drop for SealedAhead {
    fn drop(&mut self) {
        let Some(forget) = self.take_removal() else {
            return;
        };
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) => {
                drop(runtime.spawn_blocking(forget));
            }
            Err(_) => forget(),
        }
    }
}

/// The session supervision ledger of a store's database, read for a held
/// one-off credential's deletion ([`crate::session_credentials::ObligationLedger`]).
struct DatabaseObligationLedger {
    db: Arc<Database>,
}

#[async_trait::async_trait]
impl crate::session_credentials::ObligationLedger for DatabaseObligationLedger {
    async fn standing(
        &self,
        session_id: &str,
    ) -> Result<crate::session_credentials::ObligationStanding, String> {
        // The obligation is in the session's organization; a session whose
        // row is gone is looked up in the default one, where it then has no
        // row either.
        let org_id = DbSessionStore::tenant_id_for_session(self.db.pool(), session_id)
            .await
            .map_err(|error| format!("the session's organization could not be read: {error}"))?;
        let tenant = DatabaseSessionStore::tenant_context_for_optional_tenant_id(org_id.as_deref())
            .map_err(|error| format!("{error:#}"))?;
        let obligation = ah_local_db::SessionObligationStore::for_database(&self.db, &tenant)
            .get(session_id)
            .await
            .map_err(|error| format!("the session's obligation could not be read: {error}"))?;
        Ok(crate::session_credentials::ObligationStanding::of(
            obligation.as_ref(),
        ))
    }
}

impl UncommittedSessionCache {
    fn new(store: &DatabaseSessionStore, session_id: &str, org_id: Option<&str>) -> Self {
        let rows = DatabaseSessionStore::tenant_context_for_optional_tenant_id(org_id)
            .ok()
            .map(|tenant| store.db_session_store(&tenant));
        Self {
            session_id: session_id.to_string(),
            rows,
            sessions: Arc::clone(&store.sessions),
            deleted_sessions: Arc::clone(&store.deleted_sessions),
            session_task_ids: Arc::clone(&store.session_task_ids),
            session_team_ids: Arc::clone(&store.session_team_ids),
            wait_state_pool: store.wait_state_hook.as_ref().map(|_| store.db.pool().clone()),
            broadcasters: Arc::clone(&store.broadcasters),
            active_sessions: Arc::clone(&store.active_sessions),
            events: Arc::clone(&store.events),
            held_credential: None,
            armed: true,
        }
    }

    /// The insert's session has a credential sealed in `credentials`.
    fn holding_credential(
        mut self,
        credentials: Option<crate::session_credentials::SharedSessionCredentials>,
    ) -> Self {
        self.held_credential = credentials;
        self
    }

    /// The row committed: the cache entries are the session's own.
    fn committed(mut self) {
        self.armed = false;
    }

    /// The insert failed: remove what it published.
    async fn forget(mut self) {
        self.armed = false;
        self.remove(true).await;
        self.forget_wait_state().await;
        self.forget_credential().await;
    }

    /// Remove the credential sealed for the session before its row was
    /// written: the session does not exist. A failure is logged without the
    /// secret; the start-up sweep removes the entry of a session that is
    /// gone ([`DatabaseSessionStore::sweep_session_credentials`]).
    async fn forget_credential(&self) {
        let Some(credentials) = self.held_credential.clone() else {
            return;
        };
        let session_id = self.session_id.clone();
        let removed = tokio::task::spawn_blocking(move || credentials.remove(&session_id)).await;
        match removed {
            Ok(Ok(_)) => {}
            Ok(Err(reason)) => warn!(
                session_id = %self.session_id,
                %reason,
                "the LLM credential of a session whose insert failed could not be removed"
            ),
            Err(error) => warn!(
                session_id = %self.session_id,
                %error,
                "removing the LLM credential of a session whose insert failed failed"
            ),
        }
    }

    /// Remove the wait-state row the insert created before its row
    /// committed: the session does not exist.
    async fn forget_wait_state(&self) {
        if let Some(pool) = &self.wait_state_pool {
            if let Err(error) = crate::wait_state::delete(pool, &self.session_id).await {
                warn!(
                    session_id = %self.session_id,
                    "removing the wait-state row of a session whose insert failed: {error:#}"
                );
            }
        }
    }

    /// Remove the entries; `mark_deleted` only when the row is known never to
    /// commit (the insert returned its error).
    async fn remove(&self, mark_deleted: bool) {
        let id = self.session_id.as_str();
        {
            // As `delete_session` does: under the sessions lock, and marked
            // deleted, so a late update from a copy the executor took in the
            // window (it may have started the queued session) cannot put the
            // session back.
            let mut sessions = self.sessions.write().await;
            if mark_deleted {
                self.deleted_sessions.write().await.insert(id.to_string());
            }
            sessions.remove(id);
        }
        self.session_task_ids.write().await.remove(id);
        self.session_team_ids.write().await.remove(id);
        self.broadcasters.write().await.remove(id);
        self.active_sessions.remove(id);
        self.events.write().await.remove(id);
    }
}

impl Drop for UncommittedSessionCache {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let pending = Self {
            session_id: std::mem::take(&mut self.session_id),
            rows: self.rows.take(),
            sessions: Arc::clone(&self.sessions),
            deleted_sessions: Arc::clone(&self.deleted_sessions),
            session_task_ids: Arc::clone(&self.session_task_ids),
            session_team_ids: Arc::clone(&self.session_team_ids),
            broadcasters: Arc::clone(&self.broadcasters),
            active_sessions: Arc::clone(&self.active_sessions),
            events: Arc::clone(&self.events),
            wait_state_pool: self.wait_state_pool.take(),
            held_credential: self.held_credential.take(),
            armed: false,
        };
        runtime.spawn(async move {
            let committed = match pending.rows.as_ref() {
                Some(rows) => rows.get(&pending.session_id).await.map(|row| row.is_some()),
                None => Ok(false),
            };
            match committed {
                Ok(false) => {
                    pending.remove(false).await;
                    pending.forget_wait_state().await;
                    pending.forget_credential().await;
                }
                Ok(true) => {}
                Err(error) => warn!(
                    session_id = %pending.session_id,
                    error = %error,
                    "a cancelled session insert could not tell whether its row committed; \
                     its cache entries are kept"
                ),
            }
        });
    }
}

impl DatabaseSessionStore {
    /// The owning-team scope this process recorded for `session_id`, for a
    /// lifecycle record (`None` when it recorded none: the feed then asks the
    /// store when a team-scoped caller needs it).
    async fn lifecycle_team_scope(&self, session_id: &str) -> crate::session_lifecycle::TeamScope {
        self.session_team_ids.read().await.get(session_id).cloned()
    }

    /// The fallible half of [`SessionStore::insert_session_for_team`], after
    /// the caches are published: the session's events and its row (with its
    /// launch parameters, in one transaction). Returns as soon as the row
    /// commits.
    async fn persist_inserted_session(
        &self,
        session: &InternalSession,
        session_id: &str,
        record: &SessionRecord,
        launch_params: Option<TaskLaunchParamsRecord>,
        team: Option<&ah_local_db::TeamId>,
    ) -> anyhow::Result<()> {
        let session_id = session_id.to_string();

        // Its empty, complete wait-state row before its first event, so the
        // events below advance it and the session never needs the backfill
        // (review finding M5 of milestone M16).
        self.wait_state_session_created(
            &session.session,
            team.map(|team| team.as_str().to_string()),
        )
        .await;
        let (tx, _) = broadcast::channel(128);
        for (idx, event) in session.events.iter().enumerate() {
            let _ = tx.send(event.clone());
            self.persist_event_to_sqlite(&session_id, event).await?;
            self.write_event_to_ahr_and_index(&session_id, event, idx as u32).await;
        }
        self.broadcasters.write().await.insert(session_id.clone(), tx);
        self.events.write().await.insert(session_id.clone(), session.events.clone());
        self.publish_initial_events_to_topic(&session_id, &session.events).await;

        let tenant =
            Self::tenant_context_for_optional_tenant_id(session.session.org_id.as_deref())?;
        let session_store = self.db_session_store(&tenant).with_team(team.cloned());
        // The row and its launch parameters commit TOGETHER. A `queued` row is
        // runnable by every executor polling the shared database, and the
        // labels that decide how it runs live in the launch parameters:
        // committed separately, an executor on another replica listed the
        // session in between as an unlabelled "Unknown task" and launched an
        // operation's execution session as an agent.
        match launch_params {
            Some(mut launch_params) => {
                launch_params.session_id = session_id.clone();
                let pending = session_store.insert_pending(record).await?;
                #[cfg(feature = "test-support")]
                if let Some(probe) = self.insert_probe.as_ref() {
                    probe.row_written(&session_id).await?;
                }
                pending.commit_with_launch_params(&launch_params).await?;
            }
            None => session_store.insert(record).await?,
        }
        // Nothing is awaited between the commit and the caller's
        // `UncommittedSessionCache::committed`, so a cancelled insert never
        // takes a committed session back out of the cache.
        Ok(())
    }

    /// Install a [`SessionInsertProbe`] (tests of the insert window only).
    #[cfg(feature = "test-support")]
    #[doc(hidden)]
    pub fn with_insert_probe(mut self, probe: Arc<dyn SessionInsertProbe>) -> Self {
        self.insert_probe = Some(probe);
        self
    }

    /// The task `session_id` was created under, as the live cache records it.
    ///
    /// `insert_session_for_team` publishes the cache — this binding first — and
    /// only then writes the durable row, and the executor claims queued
    /// sessions from that cache (`list_sessions` merges it in for exactly this
    /// create window). So a session can be started while its row does not
    /// exist yet, and a reader that asks only the database for its task sees
    /// none. This binding is the authority until the row is visible.
    pub(crate) async fn cached_task_binding(&self, session_id: &str) -> Option<String> {
        self.session_task_ids.read().await.get(session_id).cloned()
    }

    /// Construct the local/self-hosted store.
    ///
    /// This preserves the historical ID-driven behavior needed by the
    /// co-resident executor and by single-user deployments. Hosted request
    /// state must use [`Self::new_request`] instead.
    pub fn new(db: Arc<Database>) -> Self {
        Self::new_with_access(db, SessionDatabaseAccess::BackgroundWorker)
    }

    /// Construct the hosted request-side store. ID-only operations that would
    /// have to discover an org before establishing signed transaction context
    /// fail closed on this variant.
    pub fn new_request(db: Arc<Database>) -> Self {
        Self::new_with_access(db, SessionDatabaseAccess::Request)
    }

    fn new_with_access(db: Arc<Database>, database_access: SessionDatabaseAccess) -> Self {
        let store = Self {
            db,
            database_access,
            events: crate::session_event_cache::new_cache(),
            event_append_locks: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
            delivery_projection_publications: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
            event_observers: SessionEventObservers::default(),
            prompt_status_changes: tokio::sync::broadcast::channel(PROMPT_STATUS_CHANGES_KEPT).0,
            lifecycle: Default::default(),
            broadcasters: Arc::new(tokio::sync::RwLock::new(HashMap::new())),
            active_sessions: Arc::new(crate::active_session::ActiveSessions::default()),
            observed_timelines: Arc::new(tokio::sync::RwLock::new(HashMap::new())),
            sessions: Arc::new(tokio::sync::RwLock::new(SessionCache::default())),
            deleted_sessions: Arc::new(tokio::sync::RwLock::new(HashSet::new())),
            recorded_deletions: None,
            session_task_ids: Arc::new(tokio::sync::RwLock::new(HashMap::new())),
            session_team_ids: Arc::new(tokio::sync::RwLock::new(HashMap::new())),
            remotely_placed_session_ids: Arc::new(tokio::sync::RwLock::new(HashSet::new())),
            parent_registry: Arc::new(tokio::sync::RwLock::new(HashMap::new())),
            ahr_event_writers: None,
            event_storage_policy: EventStoragePolicy::default(),
            server_workspace_inspection: true,
            wait_state_hook: Some(crate::wait_state::WaitStateHook::shared()),
            badge_deployment_mode: crate::DeploymentMode::default(),
            owner_node: None,
            repository_nudge: Default::default(),
            inbound_messages: None,
            session_credentials: None,
            account_handoffs: ah_rest_api_contract::AccountHandoffWrites::default(),
            #[cfg(feature = "test-support")]
            insert_probe: None,
        };
        // The roster of active sessions (HHP-M3) hears every write the
        // journal is told of.
        store.lifecycle.feed_roster(Arc::clone(&store.active_sessions));
        store
    }

    /// Construct the explicitly broad background-worker variant. This is never
    /// installed as the request-facing AppState session store in hosted mode.
    pub fn new_background(db: Arc<Database>) -> Self {
        Self::new(db)
    }

    /// Create a local/self-hosted database session store with AHR recording.
    pub fn with_ahr_writers(
        db: Arc<Database>,
        ahr_event_writers: Arc<AhrEventWriterRegistry>,
    ) -> Self {
        Self::with_ahr_writers_and_access(
            db,
            ahr_event_writers,
            SessionDatabaseAccess::BackgroundWorker,
        )
    }

    /// Create a hosted request-side database session store with AHR recording.
    pub fn with_ahr_writers_request(
        db: Arc<Database>,
        ahr_event_writers: Arc<AhrEventWriterRegistry>,
    ) -> Self {
        Self::with_ahr_writers_and_access(db, ahr_event_writers, SessionDatabaseAccess::Request)
    }

    fn with_ahr_writers_and_access(
        db: Arc<Database>,
        ahr_event_writers: Arc<AhrEventWriterRegistry>,
        database_access: SessionDatabaseAccess,
    ) -> Self {
        let event_storage_policy = ahr_event_writers.policy();
        let store = Self {
            db,
            database_access,
            events: crate::session_event_cache::new_cache(),
            event_append_locks: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
            delivery_projection_publications: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
            event_observers: SessionEventObservers::default(),
            prompt_status_changes: tokio::sync::broadcast::channel(PROMPT_STATUS_CHANGES_KEPT).0,
            lifecycle: Default::default(),
            broadcasters: Arc::new(tokio::sync::RwLock::new(HashMap::new())),
            active_sessions: Arc::new(crate::active_session::ActiveSessions::default()),
            observed_timelines: Arc::new(tokio::sync::RwLock::new(HashMap::new())),
            sessions: Arc::new(tokio::sync::RwLock::new(SessionCache::default())),
            deleted_sessions: Arc::new(tokio::sync::RwLock::new(HashSet::new())),
            recorded_deletions: None,
            session_task_ids: Arc::new(tokio::sync::RwLock::new(HashMap::new())),
            session_team_ids: Arc::new(tokio::sync::RwLock::new(HashMap::new())),
            remotely_placed_session_ids: Arc::new(tokio::sync::RwLock::new(HashSet::new())),
            parent_registry: Arc::new(tokio::sync::RwLock::new(HashMap::new())),
            ahr_event_writers: Some(ahr_event_writers),
            event_storage_policy,
            server_workspace_inspection: true,
            wait_state_hook: Some(crate::wait_state::WaitStateHook::shared()),
            badge_deployment_mode: crate::DeploymentMode::default(),
            owner_node: None,
            repository_nudge: Default::default(),
            inbound_messages: None,
            session_credentials: None,
            account_handoffs: ah_rest_api_contract::AccountHandoffWrites::default(),
            #[cfg(feature = "test-support")]
            insert_probe: None,
        };
        // The roster of active sessions (HHP-M3) hears every write the
        // journal is told of.
        store.lifecycle.feed_roster(Arc::clone(&store.active_sessions));
        store
    }

    /// Build a store for another database principal while retaining the same
    /// process-local session runtime.
    ///
    /// Hosted serving and worker connections intentionally use different
    /// PostgreSQL credentials. Their caches, append locks, parent fan-out, and
    /// live event broadcasters must still be shared because they describe one
    /// server process. Keeping only the database handle separate prevents a
    /// worker event from disappearing between the executor and an SSE client.
    pub fn with_shared_runtime_state_background(&self, db: Arc<Database>) -> Self {
        Self {
            db,
            database_access: SessionDatabaseAccess::BackgroundWorker,
            events: Arc::clone(&self.events),
            event_append_locks: Arc::clone(&self.event_append_locks),
            delivery_projection_publications: Arc::clone(&self.delivery_projection_publications),
            event_observers: self.event_observers.clone(),
            prompt_status_changes: self.prompt_status_changes.clone(),
            lifecycle: self.lifecycle.clone(),
            broadcasters: Arc::clone(&self.broadcasters),
            active_sessions: Arc::clone(&self.active_sessions),
            observed_timelines: Arc::clone(&self.observed_timelines),
            sessions: Arc::clone(&self.sessions),
            deleted_sessions: Arc::clone(&self.deleted_sessions),
            recorded_deletions: self.recorded_deletions.clone(),
            session_task_ids: Arc::clone(&self.session_task_ids),
            session_team_ids: Arc::clone(&self.session_team_ids),
            remotely_placed_session_ids: Arc::clone(&self.remotely_placed_session_ids),
            parent_registry: Arc::clone(&self.parent_registry),
            ahr_event_writers: self.ahr_event_writers.clone(),
            event_storage_policy: self.event_storage_policy,
            server_workspace_inspection: self.server_workspace_inspection,
            wait_state_hook: self.wait_state_hook.clone(),
            badge_deployment_mode: self.badge_deployment_mode,
            owner_node: self.owner_node.clone(),
            repository_nudge: self.repository_nudge.clone(),
            inbound_messages: self.inbound_messages.clone(),
            session_credentials: self.session_credentials.clone(),
            account_handoffs: self.account_handoffs.clone(),
            #[cfg(feature = "test-support")]
            insert_probe: self.insert_probe.clone(),
        }
    }

    /// Allow (`true`) or forbid this store to inspect a session's workspace on
    /// this server ([`crate::session_git::record_session`]). A hosted
    /// deployment builds its stores with
    /// [`crate::hosted_placement::local_execution_allowed`], so it never runs
    /// Git (or writes refs) at a tenant-chosen path on the server.
    /// Keep each session's configured LLM credential in `credentials` for the
    /// session's lifetime ([`crate::session_credentials`]).
    ///
    /// It goes when the session's obligation becomes terminal or the session
    /// is removed (Agent Session Supervision §3.1 rule 3, "Deletion"), as
    /// [`crate::session_credentials::credential_has_ended`] decides. Statuses
    /// and removals are seen at one choke point: the session lifecycle
    /// journal ([`crate::session_lifecycle::SessionLifecycleJournal::observe`]),
    /// which records every status this store writes, by any of its paths (a
    /// full update, a recorder's terminal publication, a refresh from the
    /// durable row, a deletion), and whose observer reads the session's
    /// obligation from this store's database before it forgets a `Failed` or
    /// `Cancelled` session's credential
    /// ([`crate::session_credentials::forget_on_lifecycle_event`]). A terminal
    /// commit is reported by its committer
    /// ([`SessionStore::forget_session_llm_credential`]).
    pub fn with_session_credentials(
        mut self,
        credentials: Option<crate::session_credentials::SharedSessionCredentials>,
    ) -> Self {
        if let Some(credentials) = credentials.clone() {
            let ledger: crate::session_credentials::SharedObligationLedger =
                Arc::new(DatabaseObligationLedger {
                    db: Arc::clone(&self.db),
                });
            self.lifecycle.observe(std::sync::Arc::new(move |event| {
                crate::session_credentials::forget_on_lifecycle_event(
                    &credentials,
                    Some(&ledger),
                    event,
                );
            }));
        }
        self.session_credentials = credentials;
        self
    }

    /// Forget the kept credential of every session this store no longer
    /// needs it for: one that is gone, or whose obligation and status say it
    /// has ended ([`crate::session_credentials::credential_has_ended`]); the
    /// entry of a session whose obligation is open is kept whatever its
    /// status, and so is one whose obligation cannot be read. Run when the
    /// server starts, for what ended while it was down or was written by
    /// another process. Returns how many were removed.
    pub async fn sweep_session_credentials(&self) -> usize {
        let Some(credentials) = self.session_credentials.clone() else {
            return 0;
        };
        let ledger = DatabaseObligationLedger {
            db: Arc::clone(&self.db),
        };
        let held = {
            let credentials = credentials.clone();
            match tokio::task::spawn_blocking(move || credentials.held_sessions()).await {
                Ok(Ok(held)) => held,
                Ok(Err(reason)) => {
                    warn!(%reason, "could not list the vault's session credentials");
                    return 0;
                }
                Err(error) => {
                    warn!(%error, "listing the vault's session credentials failed");
                    return 0;
                }
            }
        };
        let mut removed = 0;
        for session_id in held {
            use crate::session_credentials::ObligationLedger as _;
            let ended = match self.get_session(&session_id).await {
                Ok(None) => true,
                Ok(Some(session)) => match ledger.standing(&session_id).await {
                    Ok(standing) => crate::session_credentials::credential_has_ended(
                        &session.session.status,
                        standing,
                    ),
                    Err(reason) => {
                        warn!(session_id = %session_id, %reason, "could not read a session's obligation to sweep its credential");
                        false
                    }
                },
                Err(error) => {
                    warn!(session_id = %session_id, %error, "could not read a session to sweep its credential");
                    false
                }
            };
            if ended && matches!(credentials.remove(&session_id), Ok(true)) {
                removed += 1;
            }
        }
        removed
    }

    /// Seal `request`'s one-off LLM credential (`llmProvider.apiKey`) in the
    /// vault as `session_id`'s entry, before anything of the session exists
    /// (Agent Session Supervision §3.1 rule 3). `Ok(Some(credentials))` when
    /// it was sealed there: the caller removes the entry if the session never
    /// commits ([`UncommittedSessionCache::holding_credential`]); `Ok(None)`
    /// when nothing was sealed and the session may still be created.
    ///
    /// - A vault that exists and does not unlock refuses the creation with
    ///   [`crate::session_credentials::VaultLocked`], whose message asks the
    ///   owner to unlock it: rule 3 refuses a launch with a one-off key
    ///   "before anything starts, when the vault is locked". Task creation
    ///   checks the vault before it writes the task row
    ///   ([`SessionStore::check_one_off_key_can_be_held`]); this refusal is
    ///   the one for a vault that locked after that check.
    /// - No vault on this device, or a vault that unlocked and could not
    ///   write the entry, is logged without the secret and the session is
    ///   created without retention (the key is in its in-memory record; a
    ///   relaunch after a restart is refused, and a supervised launch's
    ///   capsule records no reference). For no vault that is what the
    ///   operator decided on 2026-12-10 ("No vault"), less the warning in the
    ///   task-creation response, whose shape is pending review and which is
    ///   not built yet. A failed write of an unlocked vault is not covered by
    ///   rule 3 and is treated the same.
    ///
    /// A future dropped while the seal runs leaves the entry of a session that
    /// never existed; the start-up sweep removes it.
    async fn seal_session_credential(
        &self,
        session_id: &str,
        request: &CreateTaskRequest,
    ) -> anyhow::Result<Option<crate::session_credentials::SharedSessionCredentials>> {
        use crate::session_credentials::StoreFailure;
        let (Some(credentials), Some(key)) = (
            self.session_credentials.clone(),
            crate::session_credentials::one_off_key(request),
        ) else {
            return Ok(None);
        };
        let secret = zeroize::Zeroizing::new(key.to_string());
        let id = session_id.to_string();
        let sealing = credentials.clone();
        let kept = tokio::task::spawn_blocking(move || sealing.store(&id, secret.as_str())).await;
        match kept {
            Ok(Ok(())) => Ok(Some(credentials)),
            // Typed, so task creation answers it as the refusal it is
            // (`423 Locked` over REST) after the vault locked between its
            // own check and this seal.
            Ok(Err(StoreFailure::Locked(reason))) => Err(anyhow::Error::new(
                crate::session_credentials::VaultLocked { reason },
            )),
            Ok(Err(failure @ (StoreFailure::NoVault(_) | StoreFailure::Failed(_)))) => {
                warn!(
                    session_id = %session_id,
                    reason = %failure,
                    "the session's LLM credential is not kept; a relaunch after a server restart \
                     will be refused"
                );
                Ok(None)
            }
            Err(error) => {
                warn!(session_id = %session_id, %error, "keeping the session's LLM credential failed");
                Ok(None)
            }
        }
    }

    pub fn with_server_workspace_inspection(mut self, allowed: bool) -> Self {
        self.server_workspace_inspection = allowed;
        self
    }

    /// Re-project `session_id`'s wait-state row for `status`, which the
    /// store just wrote without an event that carries it (a stop, a cancel, a
    /// re-registration). A failure is logged: the session's row is then
    /// stale until its next event or the backfill.
    async fn wait_state_status_changed(&self, session_id: &str, status: SessionStatus) {
        if self.wait_state_hook.is_none() {
            return;
        }
        if let Err(error) =
            crate::wait_state::set_status_now(self.db.pool(), session_id, status).await
        {
            warn!(session_id = %session_id, "re-projecting the wait state failed: {error:#}");
        }
    }

    /// Give a session this store just created its empty, complete wait-state
    /// row ([`crate::wait_state::create_live`]). A failure is logged: the
    /// session's first relevant event then starts a `partial` row the
    /// backfill rebuilds.
    async fn wait_state_session_created(&self, session: &Session, team: Option<String>) {
        if self.wait_state_hook.is_none() {
            return;
        }
        if let Err(error) = crate::wait_state::create_live(
            self.db.pool(),
            &session.id,
            session.org_id.clone(),
            team,
            Some(session.status.clone()),
        )
        .await
        {
            warn!(session_id = %session.id, "creating the wait-state row failed: {error:#}");
        }
    }

    /// The hook that advances the wait-state row inside the transaction of
    /// each `session_events` append, when SQL is the session's one ordered
    /// event stream: on a server that keeps rows and writes no `events.ahr`.
    ///
    /// A store with an AHR registry mirrors every event it appends, and every
    /// delivery, into the session's `events.ahr`, which also holds what only
    /// the recording has (the daemon's local recorder, uploaded frames). There
    /// the recording-summary maintainer advances the row from that one file,
    /// in its order ([`crate::recording_summaries`]), and the hook stays off:
    /// applying the SQL copy too would apply each event twice, on two streams
    /// whose order differs (review finding H1 of milestone M16).
    fn sql_wait_state_hook(&self) -> Option<ah_local_db::SharedSessionEventHook> {
        let mirrored = self
            .ahr_event_writers
            .as_ref()
            .is_some_and(|writers| writers.policy().writes_to_ahr());
        self.wait_state_hook.clone().filter(|_| !mirrored)
    }

    /// The hook of the delivery journal's appends. Where the row is advanced
    /// in SQL ([`Self::sql_wait_state_hook`]), the same hook. Where it is
    /// advanced from the recording, the journal commits a delivery in SQL
    /// before it projects it into the recording, possibly much later, so
    /// the recording's order is not the session's: the hook marks the row
    /// `partial` in the delivery's transaction, and the backfill rebuilds it
    /// from the merged history (review of milestone M16, finding 1).
    fn delivery_wait_state_hook(&self) -> Option<ah_local_db::SharedSessionEventHook> {
        self.wait_state_hook.as_ref()?;
        self.sql_wait_state_hook()
            .or_else(|| Some(crate::wait_state::UntrustedStreamHook::shared()))
    }

    /// Keep a durable record of deleted sessions (`session_deletions`),
    /// starting from `recorded` (what the table holds,
    /// [`ah_local_db::recorded_session_deletions`]): a single-user server
    /// only, as for the wait state ([`Self::with_wait_state`]). The record
    /// is never pruned: about 100 bytes a deletion, read whole at start.
    pub fn with_recorded_deletions(mut self, recorded: HashSet<String>) -> Self {
        self.recorded_deletions = Some(Arc::new(std::sync::RwLock::new(recorded)));
        self
    }

    /// Whether this server deleted `session_id` and recorded it durably.
    pub fn recorded_deleted(&self, session_id: &str) -> bool {
        self.recorded_deletions.as_ref().is_some_and(|recorded| {
            recorded
                .read()
                .unwrap_or_else(|poison| poison.into_inner())
                .contains(session_id)
        })
    }

    /// Whether this store keeps each session's persisted wait state
    /// (`session_wait_state`, [`crate::wait_state`]). On by default; a
    /// multi-tenant server turns it off until the table's hosted grants are
    /// designed (`UNSERVED_TENANT_TABLES` in `ah-migrate`): its request and
    /// background logins hold no authority on the table, and the row is
    /// written in the transaction of every event append.
    pub fn with_wait_state(mut self, enabled: bool) -> Self {
        self.wait_state_hook = enabled.then(crate::wait_state::WaitStateHook::shared);
        self
    }

    /// Set the deployment mode that decides whose badge a session of a task
    /// without a recorded creator is (see the field).
    pub fn with_badge_deployment_mode(mut self, mode: crate::DeploymentMode) -> Self {
        self.badge_deployment_mode = mode;
        self
    }

    /// Record `owner_node` as the owning hub replica of every session this
    /// store inserts (FHA-M8 G1; `ah_local_db::SessionStore::with_owner_node`).
    pub fn with_owner_node(mut self, owner_node: Option<String>) -> Self {
        self.owner_node = owner_node;
        self
    }

    /// Make this replica the owner of `session_id`, whoever owned it before
    /// (FHA-M8 G1; `ah_local_db::SessionOwnerStore::take_on`): the replica
    /// that relaunches a session runs it. Nothing on a single node.
    pub async fn take_ownership(&self, session_id: &str) -> anyhow::Result<()> {
        let Some(owner_node) = self.owner_node.as_deref() else {
            return Ok(());
        };
        let mut conn = self.db.pool().acquire().await?;
        ah_local_db::SessionOwnerStore::take_on(conn.as_mut(), session_id, owner_node).await?;
        Ok(())
    }

    /// Publish the agent notification channel's class-3 pointer events
    /// (`feedback.responded`, `manager.corrected`) through `publisher` when a
    /// delivery addressed to an agent is finalized
    /// ([`SessionStore::publish_delivered_inbound_message`]).
    ///
    /// The publisher's queue must live in the database the recipients'
    /// `ah agent notifications` reads — the server's own — which is what
    /// `ah_notification_routing::inbound_message_publisher` over the server's
    /// notification store gives.
    pub fn with_inbound_message_publisher(
        mut self,
        publisher: ah_notification_routing::AgentSessionProgress,
    ) -> Self {
        self.inbound_messages = Some(publisher);
        self
    }

    /// The answered feedback request's task, read through this store's
    /// tenant-scoped access to `org_id`. `None` when the request is gone or
    /// the organization id is not one.
    async fn feedback_task_id(&self, org_id: &str, feedback_id: i64) -> Option<String> {
        let tenant = TenantContext::new(ah_local_db::TenantId::new(org_id).ok()?);
        let id = ah_local_db::FeedbackRequestId(feedback_id);
        let record = match self.database_access {
            SessionDatabaseAccess::Request => {
                ah_local_db::FeedbackRequestStore::for_database(&self.db, &tenant).get(id).await
            }
            SessionDatabaseAccess::BackgroundWorker => {
                ah_local_db::FeedbackRequestStore::new(self.db.pool(), &tenant).get(id).await
            }
        };
        match record {
            Ok(record) => record.map(|record| record.task_id),
            Err(error) => {
                tracing::warn!(
                    component = "ah-rest-server",
                    operation = "inbound_messages",
                    feedback_id,
                    "could not read the answered feedback request: {error}"
                );
                None
            }
        }
    }

    /// Record `session`'s Git inspection, unless this store may not inspect a
    /// workspace on this server.
    async fn record_session_git(&self, session: &ah_rest_api_contract::Session) {
        if self.server_workspace_inspection {
            crate::session_git::record_session(self, session).await;
        }
    }

    fn db_session_store(&self, tenant: &TenantContext) -> DbSessionStore {
        match self.database_access {
            SessionDatabaseAccess::Request => DbSessionStore::for_database(&self.db, tenant),
            SessionDatabaseAccess::BackgroundWorker => DbSessionStore::new(self.db.pool(), tenant),
        }
        .with_owner_node(self.owner_node.clone())
    }

    fn db_task_store<'a>(&'a self, tenant: &'a TenantContext) -> DbTaskStore<'a> {
        match self.database_access {
            SessionDatabaseAccess::Request => DbTaskStore::for_database(&self.db, tenant),
            SessionDatabaseAccess::BackgroundWorker => DbTaskStore::new(self.db.pool(), tenant),
        }
    }

    /// Convert API contract SessionStatus to database string
    pub(crate) fn session_status_to_string(status: SessionStatus) -> String {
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
            SessionStatus::Finished => "finished".to_string(),
            SessionStatus::Reclaimed => "reclaimed".to_string(),
            SessionStatus::Interrupted => "interrupted".to_string(),
            SessionStatus::PausedByBudget => "paused_by_budget".to_string(),
        }
    }

    /// Convert database string to API contract SessionStatus
    ///
    /// ## Why the fallback is `Running` and not `Queued`
    ///
    /// This used to end `_ => SessionStatus::Queued, // Default fallback`, and
    /// that was the worst silent failure in the status taxonomy: a row this
    /// binary did not recognize was projected over REST as **queued**, so a
    /// session that had reached a terminal state re-entered the active set and
    /// every terminal check agreed it was still to come. Nothing warned.
    ///
    /// An unknown status is now `Running`, which is the same fail-safe
    /// direction `ah-notification-routing`'s `lifecycle_of_status` takes
    /// (unknown ⇒ `Live`): a reader that keeps watching a session that has
    /// ended is merely patient, while a reader told a live session is queued
    /// acts on a lifecycle that is not happening. The parsing itself is the
    /// contract's, so the recognized set cannot drift from the enum.
    pub(crate) fn string_to_session_status(s: &str) -> SessionStatus {
        SessionStatus::from_wire_str(s).unwrap_or_else(|| {
            tracing::warn!(
                component = "ah-rest-server",
                operation = "string_to_session_status",
                status = s,
                "unrecognized sessions.status; projecting it as running rather \
                 than guessing a lifecycle position"
            );
            SessionStatus::Running
        })
    }

    /// The durable row [`SessionStore::insert_session_for_team`] writes for a
    /// cached session: its derived record, bound to `task_id`, with the
    /// session's workspace mount as its workspace path. A hosted placement
    /// writes the same row in its own transaction
    /// ([`crate::hosted_placement::place_session`]).
    pub(crate) fn record_for_insert(
        session: &InternalSession,
        task_id: Option<String>,
    ) -> anyhow::Result<SessionRecord> {
        let mut record = Self::internal_session_to_record(session)?;
        record.task_id = task_id;
        record.workspace_path = Some(session.session.workspace.mount_path.clone());
        Ok(record)
    }

    /// Convert InternalSession to SessionRecord for database storage
    fn internal_session_to_record(session: &InternalSession) -> anyhow::Result<SessionRecord> {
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

        Ok(SessionRecord {
            id: session.session.id.clone(),
            task_id: None, // TODO: Link to parent task
            role: session_role_from_labels(&session.session.task.labels),
            project_id: session.session.project_id.clone(),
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
            agent_config: Some(serde_json::to_string(&session.session.agent)?),
            runtime_config: Some(persisted_runtime_config_json(session)),
            // Encoded by the SHARED helper, so a session the REST server
            // persists and a session `ah review`'s registrar writes carry the
            // same shape in the one ledger that serves `ah session`.
            parent_session_ids: ah_local_db::SpawnParentage::from_ids(
                &session.session.parent_session_ids,
            )
            .encode(),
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
            agentharborfs_branch_id: session.session.agentharborfs_branch_id.clone(),
            base_snapshot_id,
            head_snapshot_id: session
                .session
                .head_snapshot
                .as_ref()
                .map(|snapshot| snapshot.id.clone()),
            starting_point_selection_kind,
            starting_point_artifact_identity,
            starting_point_fallback_reason,
            associated_account: None,
            associated_provider: None,
            account_lineage: Vec::new(),
            effective_allowed_providers: None,
            effective_allowed_accounts: None,
            history_exposed_repositories: Vec::new(),
            priority: session.session.priority,
            origin_front_end: session.session.origin_front_end.clone(),
            workspace_facts: None,
            governing_data_sources: Vec::new(),
        })
    }

    /// Convert SessionRecord to InternalSession
    ///
    /// A row with no task falls back to placeholders (`Unknown task`, an
    /// `in_place` workspace at `/tmp/workspace`) that other code recognises
    /// as "not known yet" — except for the fields the row says the session's
    /// machine withholds ([`Session::withheld`]: a session another machine
    /// registered), which read back empty: a placeholder there would be
    /// presented as the session's own.
    pub(crate) fn record_to_internal_session(
        record: SessionRecord,
        task: Option<TaskLaunchParamsRecord>,
    ) -> InternalSession {
        let persisted = parse_persisted_runtime_config(record.runtime_config.as_deref());
        let withholds = |field: &str| persisted.withheld.iter().any(|withheld| withheld == field);
        let task_info = if let Some(ref task_record) = task {
            TaskInfo {
                prompt: task_record.prompt.clone(),
                attachments: HashMap::new(), // TODO: Implement attachments
                labels: parse_task_labels(task_record.labels.as_deref()),
            }
        } else {
            TaskInfo {
                prompt: if withholds(ah_rest_api_contract::SESSION_WITHHELD_PROMPT) {
                    String::new()
                } else {
                    "Unknown task".to_string()
                },
                attachments: HashMap::new(),
                labels: HashMap::new(),
            }
        };

        let runtime = persisted.runtime.clone().unwrap_or_else(default_runtime_config);
        // An auto/isolated launch records its resolved provider and bound clone
        // at prep time (`RunSessions::record_workspace`), so an isolated run
        // carries a persisted `workspace` here and is no longer flattened to the
        // `in_place` default — the defect in
        // `issues/2026-11-01-ah-session-show-labels-an-isolated-mount-over-clone-as-provider-in-place.org`.
        // A session that recorded no provider at all still defaults to
        // `in_place`; reclassifying that default as `unrecorded` is deferred (it
        // needs every in-place-resolving server path to record `in_place`
        // explicitly, or the common explicit-in-place run would read as
        // `unrecorded`).
        let workspace = persisted.workspace.clone().unwrap_or_else(|| WorkspaceInfo {
            branch_id: None,
            continuous_snapshots: None,
            transport: None,
            snapshot_provider: "in_place".to_string(),
            snapshot_preference: Vec::new(),
            mount_path: record.workspace_path.clone().unwrap_or("/tmp/workspace".to_string()),
            host: None,
            devcontainer_details: None,

            bound_clone: None,
        });

        let session_id = record.id.clone();
        // `sessions` rows persist `started_at`/`ended_at` but no dedicated
        // creation/mutation columns, so rehydrated sessions anchor `createdAt`
        // to the persisted start and `updatedAt` to the persisted end (falling
        // back to the start while the session is still open).
        let started_at: DateTime<Utc> = DateTime::parse_from_rfc3339(&record.started_at)
            .map(|ts| ts.with_timezone(&Utc))
            .unwrap_or_else(|_| Utc::now());
        let ended_at: Option<DateTime<Utc>> = record.ended_at.as_deref().map(|value| {
            DateTime::parse_from_rfc3339(value)
                .map(|ts| ts.with_timezone(&Utc))
                .unwrap_or_else(|_| Utc::now())
        });
        // The same type that encoded it, so a column this server cannot read
        // back is one it could not have written.
        let parent_session_ids =
            ah_local_db::SpawnParentage::decode(record.parent_session_ids.as_deref())
                .ids()
                .to_vec();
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
                branch_id: record.agentharborfs_branch_id.clone(),
            }),
            _ => None,
        };
        let starting_point_selection = retain_persisted_starting_point_build(
            starting_point_selection_from_persisted_parts(
                record.base_snapshot_id.as_deref(),
                record.starting_point_selection_kind.as_deref(),
                record.starting_point_artifact_identity.as_deref(),
                record.starting_point_fallback_reason.as_deref(),
            ),
            persisted.starting_point_selection,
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
            created_from_request: persisted.created_from_request,
            session: Session {
                cost: None,
                id: record.id,
                org_id: persisted.org_id,
                project_id: record.project_id.clone().or(persisted.project_id),
                task: task_info,
                agent: agent_choice_from_config(record.agent_config.as_deref()),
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
                // The endpoint only, never a configured credential
                // (`persisted_llm_provider_json`).
                llm_provider: persisted.llm_provider,
                status: Self::string_to_session_status(&record.status),
                created_at: started_at,
                updated_at: ended_at.unwrap_or(started_at),
                started_at: Some(started_at),
                ended_at,
                parent_session_ids,
                continues_from: record.continues_from,
                forked_from,
                agentharborfs_branch_id: record.agentharborfs_branch_id,
                base_snapshot,
                starting_point_selection,
                starting_point_fallback_reason: record.starting_point_fallback_reason,
                head_snapshot,
                // Judged on each read (`UpgradeMarks::attach`), except the
                // marks another machine's daemon reported for its session.
                activity: ah_rest_api_contract::types::SessionActivity {
                    runner_behind: persisted.reported_runner_behind,
                    agent_upgrade_pending: persisted.reported_agent_upgrade_pending,
                    ..Default::default()
                },
                description: persisted.description.clone(),
                handle: None,
                withheld: persisted.withheld.clone(),
                manager: None,
                links: SessionLinks {
                    self_link: format!("/api/v1/sessions/{}", session_id),
                    events: format!("/api/v1/sessions/{}/events", session_id),
                    logs: format!("/api/v1/sessions/{}/logs", session_id),
                },
                priority: record.priority,
                origin_front_end: record.origin_front_end.clone(),
                allowed_tools: persisted.allowed_tools.clone(),
            },
            logs: vec![],            // TODO: Implement log storage
            events: vec![],          // TODO: Implement event storage
            observed_timeline: None, // Timeline is populated when command tracing is enabled
            output: persisted.output,
            fleet_assignment: None, // Populated by task handler when fleet config is provided
            extensions_request: persisted.extensions_request,
            manager_request: persisted.manager_request,
            completion_criteria: persisted.completion_criteria,
            provisioned_workspace_cleanup: persisted.provisioned_workspace_cleanup,
        }
    }

    fn merge_cached_session_with_persisted(
        mut cached: InternalSession,
        persisted: InternalSession,
    ) -> InternalSession {
        cached.output = persisted.output;
        // A fact of the session the row keeps: a session the cache built
        // from a request already says so.
        cached.created_from_request |= persisted.created_from_request;
        cached.session.status = persisted.session.status;
        cached.session.started_at = persisted.session.started_at.or(cached.session.started_at);
        cached.session.ended_at = persisted.session.ended_at;

        if persisted.session.org_id.is_some() {
            cached.session.org_id = persisted.session.org_id;
        }
        if persisted.session.project_id.is_some() {
            cached.session.project_id = persisted.session.project_id;
        }
        if !persisted.session.parent_session_ids.is_empty() {
            cached.session.parent_session_ids = persisted.session.parent_session_ids;
        }
        if persisted.session.continues_from.is_some() {
            cached.session.continues_from = persisted.session.continues_from;
        }
        if persisted.session.forked_from.is_some() {
            cached.session.forked_from = persisted.session.forked_from;
        }
        if persisted.session.agentharborfs_branch_id.is_some() {
            cached.session.agentharborfs_branch_id = persisted.session.agentharborfs_branch_id;
        }
        if persisted.session.base_snapshot.is_some() {
            cached.session.base_snapshot = persisted.session.base_snapshot;
        }
        if persisted.session.head_snapshot.is_some() {
            cached.session.head_snapshot = persisted.session.head_snapshot;
        }
        // The column is never NULL, so the durable row always knows the
        // priority, and it is the one place a change is written
        // (`set_session_priority`).
        cached.session.priority = persisted.session.priority;
        // Written to the row by whoever registered the session (the launcher,
        // or another machine's daemon re-registering it), never through the
        // cache: the row's copy is the current one.
        if persisted.session.description.is_some() {
            cached.session.description = persisted.session.description;
        }
        // The Manager's consent is written to the row by whoever registered
        // the session (a direct launch, or its daemon re-registering it with
        // this server), so the row's copy is the one the evaluation scheduler
        // enforces (`specs/Manager-Agent.md` FM-AREQ8).
        if persisted.manager_request.is_some() {
            cached.manager_request = persisted.manager_request;
        }
        if persisted.completion_criteria.is_some() {
            cached.completion_criteria = persisted.completion_criteria;
        }
        // The handle is the store's (its own table), never the cache's.
        if persisted.session.handle.is_some() {
            cached.session.handle = persisted.session.handle;
        }
        if !persisted.session.withheld.is_empty() {
            cached.session.withheld = persisted.session.withheld;
            cached.session.workspace.host = persisted.session.workspace.host;
            // Reported with each registration, so the row's are current,
            // cleared ones included.
            cached.session.activity.runner_behind = persisted.session.activity.runner_behind;
            cached.session.activity.agent_upgrade_pending =
                persisted.session.activity.agent_upgrade_pending;
        }
        cached
    }

    async fn load_persisted_session_from_db(
        &self,
        session_id: &str,
        tenant: &TenantContext,
    ) -> anyhow::Result<Option<InternalSession>> {
        let session_store = self.db_session_store(tenant);
        let Some(record) = session_store.get(session_id).await? else {
            return Ok(None);
        };
        let task_store = self.db_task_store(tenant);
        let task_record = task_store.get_by_session(session_id).await?;
        let mut internal = Self::record_to_internal_session(record, task_record);
        // The handle lives in its own table (Session-Handles.md SH-AREQ6).
        internal.session.handle =
            crate::session_handles::handle_views(&self.db, tenant, &[session_id])
                .await?
                .remove(session_id);
        Ok(Some(internal))
    }

    async fn refresh_cached_session_from_db(
        &self,
        session_id: &str,
        cached_session: InternalSession,
        tenant: &TenantContext,
    ) -> anyhow::Result<InternalSession> {
        let persisted_session = if let Some(persisted) =
            self.load_persisted_session_from_db(session_id, tenant).await?
        {
            persisted
        } else {
            let owner_tenant = self
                .tenant_context_for_session_record(session_id, Some(&cached_session))
                .await?;
            if owner_tenant.org_id() == tenant.org_id() {
                return Ok(cached_session);
            }
            let Some(persisted) =
                self.load_persisted_session_from_db(session_id, &owner_tenant).await?
            else {
                return Ok(cached_session);
            };
            persisted
        };
        // Merge over the entry the cache holds NOW, not over `cached_session`:
        // that copy was read before the database load above, and an
        // `update_session` that landed meanwhile (an executor recording the
        // workspace mount path, say) must not be undone by writing the older
        // copy back. The cache-only fields (the workspace among them) would be
        // lost for good, since the durable row does not carry them. Readers
        // that refresh concurrently with writers are routine: the cache-warmth
        // tracker reads each session on its first live event.
        let mut sessions = self.sessions.write().await;
        let current = sessions.get(session_id).cloned().unwrap_or(cached_session);
        let previous_status = current.session.status.clone();
        let refreshed = Self::merge_cached_session_with_persisted(current, persisted_session);
        sessions.insert(session_id.to_string(), refreshed.clone());
        drop(sessions);
        // A status another writer put in the durable row (an executor of its
        // own process) reaches the lifecycle feed when this process sees it.
        if previous_status != refreshed.session.status {
            let team = self.lifecycle_team_scope(session_id).await;
            self.lifecycle
                .internal_session_updated(&refreshed, Some(&previous_status), team);
        }
        Ok(refreshed)
    }

    async fn merge_persisted_records_over_cache(
        &self,
        records: Vec<SessionRecord>,
        task_tenant: &TenantContext,
        org_id: Option<&str>,
    ) -> anyhow::Result<HashMap<String, Session>> {
        Ok(self
            .merge_persisted_internal_records_over_cache(records, task_tenant, org_id)
            .await?
            .into_iter()
            .map(|(session_id, internal)| (session_id, internal.session))
            .collect())
    }

    /// [`Self::merge_persisted_records_over_cache`], keeping the whole
    /// sessions (their Manager settings, for the roster).
    async fn merge_persisted_internal_records_over_cache(
        &self,
        records: Vec<SessionRecord>,
        task_tenant: &TenantContext,
        org_id: Option<&str>,
    ) -> anyhow::Result<HashMap<String, InternalSession>> {
        // The rows' ids, their tasks' launch parameters and every row's handle
        // (Session-Handles.md SH-AREQ6), off the async worker (production
        // 0.6.18 HF-list-prefix): over a status-filtered list (20,000 rows)
        // these lookups' chunked reads and row decoding held the worker for
        // ~50 ms after `list_filtered_prefix` moved off it. The stores are
        // built inside the blocking read, as `db_task_store` builds them.
        let handle_tenant = Self::tenant_context_for_optional_tenant_id(org_id)?;
        let (records, session_ids, task_records, mut handles) = {
            let db = Arc::clone(&self.db);
            let access = self.database_access;
            let task_tenant = task_tenant.clone();
            let runtime = tokio::runtime::Handle::current();
            crate::handlers::sessions::off_worker(move || {
                runtime.block_on(async move {
                    let session_ids =
                        records.iter().map(|record| record.id.clone()).collect::<Vec<_>>();
                    let task_store = match access {
                        SessionDatabaseAccess::Request => {
                            DbTaskStore::for_database(&db, &task_tenant)
                        }
                        SessionDatabaseAccess::BackgroundWorker => {
                            DbTaskStore::new(db.pool(), &task_tenant)
                        }
                    };
                    let task_records = task_store.list_by_sessions(&session_ids).await?;
                    let handles = crate::session_handles::handle_views(
                        &db,
                        &handle_tenant,
                        &session_ids.iter().map(String::as_str).collect::<Vec<_>>(),
                    )
                    .await?;
                    anyhow::Ok((records, session_ids, task_records, handles))
                })
            })
            .await??
        };
        // Only the listed rows' entries are copied, never the cache (a hash
        // lookup per id under the cache's read lock, which stays here).
        let cached_sessions =
            self.sessions.read().await.copies_of(session_ids.iter().map(String::as_str));

        // A list reads the cache and never writes it (Hub Hot-Path
        // Performance L4): it used to cache every row it listed, which grew
        // the cache to the whole history and took its write lock per list. A
        // session not cached is read from its row, here and by `get_session`.
        //
        // Per record, off the async worker (production 0.6.18 HF6): decoding
        // each row into a session parses its JSON columns, and a
        // status-filtered list merges every row of the store.
        let mut cached_sessions = cached_sessions;
        let org_id = org_id.map(str::to_string);
        let sessions_map = crate::handlers::sessions::off_worker(move || {
            let mut sessions_map = HashMap::new();
            for record in records {
                let session_id = record.id.clone();
                let task_record = task_records.get(&session_id).cloned();
                let mut persisted = Self::record_to_internal_session(record, task_record);
                persisted.session.handle = handles.remove(&session_id);
                let mut internal = if let Some(cached) = cached_sessions.remove(&session_id) {
                    Self::merge_cached_session_with_persisted(cached, persisted)
                } else {
                    persisted
                };

                if let Some(org_id) = org_id.as_deref() {
                    internal.session.org_id = Some(org_id.to_string());
                }

                sessions_map.insert(session_id, internal);
            }
            sessions_map
        })
        .await?;

        Ok(sessions_map)
    }

    /// Claim a queued session for this executor: move its durable status from
    /// `queued` to `provisioning`, only if it is still queued. Returns whether
    /// this call claimed it.
    ///
    /// The compare-and-swap on the session row is what makes "this executor
    /// runs it" exclusive: of two executors over one database, exactly one
    /// claims it. The executor claims operation execution sessions this way,
    /// whose program must run at most once per attempt
    /// (`specs/Graph-Workflows.md` §"Shared operation API").
    pub async fn claim_queued_session(&self, session_id: &str) -> anyhow::Result<bool> {
        let cached = self.sessions.read().await.get(session_id).cloned();
        let tenant = self.tenant_context_for_session_record(session_id, cached.as_ref()).await?;
        // The claiming replica becomes the owner (FHA-M8 G1).
        Ok(self.db_session_store(&tenant).claim_queued(session_id).await?)
    }

    /// `session_id`'s launch parameters as the DATABASE holds them — never the
    /// cache — or `None` while they are not durable.
    ///
    /// A queued session is runnable only once these exist: they carry the
    /// prompt and the labels that decide how it runs (an operation's execution
    /// session runs its pinned program, never an agent). Every create path
    /// writes them last, or in the same transaction as the row, so an executor
    /// that waits for them never launches a session from a partial view of it.
    pub async fn durable_launch_params(
        &self,
        session_id: &str,
    ) -> anyhow::Result<Option<TaskLaunchParamsRecord>> {
        let cached = self.sessions.read().await.get(session_id).cloned();
        let tenant = self.tenant_context_for_session_record(session_id, cached.as_ref()).await?;
        Ok(self.db_task_store(&tenant).get_by_session(session_id).await?)
    }

    /// Whether `session_id` was placed on a hosted executor, so that the
    /// co-resident local executor must never run it.
    ///
    /// Checks the in-process placement mark first (it exists from the moment
    /// the session is cached), then the durable `hosted_executor_assignments`
    /// row, which also covers sessions created before a restart. The durable
    /// read is an unscoped lookup by session id, so it belongs to the
    /// background-worker store the executor runs on. A request-side store
    /// refuses it with an error: there, forced row-level security would hide
    /// the row from an unsigned read, and the answer would be a wrong `false`.
    pub async fn is_placed_on_hosted_executor(&self, session_id: &str) -> anyhow::Result<bool> {
        if self.remotely_placed_session_ids.read().await.contains(session_id) {
            return Ok(true);
        }
        if matches!(self.database_access, SessionDatabaseAccess::Request) {
            anyhow::bail!(
                "hosted executor placement lookup requires the background-worker session store"
            );
        }
        Ok(
            ah_local_db::HostedExecutorAssignmentStore::new(self.db.pool())
                .get(session_id)
                .await?
                .is_some(),
        )
    }

    /// A copy of every cached session, for the readers of the whole list;
    /// a page copies only its own ([`SessionCache::copies_of`]).
    async fn cached_sessions_by_id(&self) -> HashMap<String, InternalSession> {
        self.sessions.read().await.map.clone()
    }

    /// The sessions cached and not yet written to the database (the create
    /// race), of the organization: the cached ids are checked against the
    /// organization's rows, and only the unwritten ones copied.
    async fn cache_only_sessions(
        &self,
        tenant: &TenantContext,
    ) -> anyhow::Result<HashMap<String, InternalSession>> {
        let cached_ids = self.sessions.read().await.keys().cloned().collect::<Vec<_>>();
        // Classify against every persisted row in the organization, not just
        // the rows a team sees: a row owned by team A is absent from team B's
        // scoped query by design, and treating that absence as "cache only"
        // would re-add team A's warm entry after the scoped query left it out.
        let persisted = self.db_session_store(tenant).existing_ids(&cached_ids).await?;
        let unwritten = cached_ids.iter().filter(|session_id| !persisted.contains(*session_id));
        Ok(self.sessions.read().await.copies_of(unwritten.map(String::as_str)))
    }

    pub(crate) fn apply_session_filters(sessions: &mut Vec<Session>, filters: &FilterQuery) {
        if let Some(status_filter) = &filters.status {
            sessions.retain(|session| {
                ah_rest_api_contract::session_status_filter_matches(status_filter, &session.status)
            });
        }
        if let Some(project_id) = &filters.project_id {
            sessions.retain(|session| session.project_id.as_ref() == Some(project_id));
        }
        if let Some(org_id) = &filters.org_id {
            sessions.retain(|session| session.org_id.as_ref() == Some(org_id));
        }
        if let Some(agent) = &filters.agent {
            sessions.retain(|session| {
                session.agent.agent.software.to_string().eq_ignore_ascii_case(agent)
            });
        }
        if filters.has_identity_filter() {
            sessions.retain(|session| {
                crate::session_list_filters::passes_identity_filters(session, filters)
            });
        }
    }

    fn add_cached_sessions_not_in_db(
        sessions_map: &mut HashMap<String, Session>,
        cached_sessions: HashMap<String, InternalSession>,
        cached_team_scopes: &HashMap<String, Option<String>>,
        task_session_ids: Option<&std::collections::HashSet<String>>,
        org_id: Option<&str>,
        selected_team: Option<&str>,
        allow_unscoped: bool,
    ) {
        for (id, internal) in cached_sessions {
            if sessions_map.contains_key(&id) {
                continue;
            }
            if let Some(allowed) = task_session_ids {
                if !allowed.contains(&id) {
                    continue;
                }
            }
            if let Some(org_id) = org_id {
                if !session_matches_tenant(&internal.session, org_id, allow_unscoped) {
                    continue;
                }
            }
            if let Some(selected_team) = selected_team {
                // In a team-scoped request, an explicitly org-level cache row
                // remains visible, while a team-owned row must match exactly.
                // Missing metadata fails closed: every cache-publishing path in
                // this store records the nullable scope before the row itself.
                match cached_team_scopes.get(&id) {
                    Some(Some(owning_team)) if owning_team == selected_team => {}
                    Some(None) => {}
                    _ => continue,
                }
            }
            sessions_map.insert(id, internal.session);
        }
    }

    fn tenant_context(org_id: &str) -> anyhow::Result<TenantContext> {
        let org_id =
            TenantId::new(org_id).map_err(|err| anyhow::anyhow!("invalid tenant id: {err}"))?;
        Ok(TenantContext::new(org_id))
    }

    fn tenant_context_for_optional_tenant_id(
        org_id: Option<&str>,
    ) -> anyhow::Result<TenantContext> {
        match org_id {
            Some(org_id) if !is_legacy_unscoped_session_tenant(org_id) => {
                Self::tenant_context(org_id)
            }
            _ => Ok(TenantContext::default()),
        }
    }

    async fn tenant_context_for_session_record(
        &self,
        session_id: &str,
        session: Option<&InternalSession>,
    ) -> anyhow::Result<TenantContext> {
        if let Some(org_id) = session.and_then(|session| session.session.org_id.as_deref()) {
            return Self::tenant_context_for_optional_tenant_id(Some(org_id));
        }

        match self.database_access {
            SessionDatabaseAccess::Request => Err(anyhow::anyhow!(
                "request session operation for {session_id} has no authenticated organization authority"
            )),
            SessionDatabaseAccess::BackgroundWorker => {
                let org_id =
                    DbSessionStore::tenant_id_for_session(self.db.pool(), session_id).await?;
                Self::tenant_context_for_optional_tenant_id(org_id.as_deref())
            }
        }
    }

    /// Stamp a `SessionStarted` / `SessionResumed` / `SessionLeadershipMigrated`
    /// produced without an account (the lifecycle state machine does not know
    /// the session's credentials) with the session's persisted
    /// `associated_account` (`RAR-AREQ6`), so the durable log and the `.ahr`
    /// stream record the binding each transition happened on and a replay
    /// reconstructs the lineage. A session with no recorded binding, or whose
    /// row this store cannot read, keeps the event as produced.
    async fn with_session_account(
        &self,
        session_id: &str,
        mut event: SessionEvent,
    ) -> SessionEvent {
        let slot = match &mut event {
            SessionEvent::SessionStarted(started) => Some(&mut started.associated_account),
            SessionEvent::SessionResumed(resumed) => Some(&mut resumed.associated_account),
            SessionEvent::SessionLeadershipMigrated(migrated) => {
                Some(&mut migrated.associated_account)
            }
            _ => None,
        };
        let Some(slot) = slot.filter(|slot| slot.is_none()) else {
            return event;
        };
        let cached = self.sessions.read().await.get(session_id).cloned();
        let Ok(tenant) = self.tenant_context_for_session_record(session_id, cached.as_ref()).await
        else {
            return event;
        };
        match DbSessionStore::for_database(&self.db, &tenant)
            .account_affinity(session_id)
            .await
        {
            Ok(Some(affinity)) => {
                *slot = affinity.associated_account.map(String::into_bytes);
                if let SessionEvent::SessionStarted(started) = &mut event {
                    if started.associated_account.is_some() {
                        started.associated_provider =
                            affinity.associated_provider.map(String::into_bytes);
                        let policy = ah_domain_types::SessionLlmPolicySummary {
                            allowed_providers: affinity.effective_allowed_providers,
                            allowed_accounts: affinity.effective_allowed_accounts,
                            history_exposed_repositories: affinity.history_exposed_repositories,
                        };
                        if let SessionEvent::SessionStarted(bound) =
                            SessionEvent::session_started_bound(None, None, Some(&policy), 0)
                        {
                            started.llm_policy = bound.llm_policy;
                        }
                    }
                }
            }
            Ok(None) => {}
            Err(error) => warn!(
                session_id,
                "could not read the session's account affinity for its lifecycle event: {error}"
            ),
        }
        event
    }

    /// Write the session's account handoff into its recording when it differs
    /// from the one this process last wrote there (FM2 Spec Changes record
    /// 20; `specs/Persistent-Agents.md` § Seeding a session, "A seeded
    /// parent's history exposure"): its account and provider, effective
    /// allowed providers and accounts, and exposure record, read from the
    /// session's row, where every writer of the affinity records it. Returns
    /// whether a handoff was written.
    ///
    /// A session whose row holds no account (no associated account,
    /// unrestricted, no exposure) gets the empty handoff: a recording without
    /// one can be neither seeded from nor migrated (FM2 Spec Changes record
    /// 22), so every session's recording carries one from its first refresh.
    /// A session with no row has nothing to read and gets none. A failure to
    /// read the row or to append is logged and writes nothing; the next
    /// refresh tries again.
    pub async fn record_account_handoff(&self, session_id: &str) -> bool {
        let cached = self.sessions.read().await.get(session_id).cloned();
        let Ok(tenant) = self.tenant_context_for_session_record(session_id, cached.as_ref()).await
        else {
            return false;
        };
        let affinity = match DbSessionStore::for_database(&self.db, &tenant)
            .account_affinity(session_id)
            .await
        {
            Ok(Some(affinity)) => affinity,
            Ok(None) => return false,
            Err(error) => {
                warn!(
                    session_id,
                    "could not read the session's account affinity for its handoff: {error}"
                );
                return false;
            }
        };
        // The one rule both writers apply (`ah_rest_api_contract::account_handoff`).
        let Some((event, handoff)) = self.account_handoffs.changed(
            session_id,
            &affinity,
            u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap_or(0),
        ) else {
            return false;
        };
        if let Err(error) = self.push_event(session_id, event).await {
            warn!(
                session_id,
                "could not record the session's account handoff: {error:#}"
            );
            return false;
        }
        self.account_handoffs.written(session_id, handoff);
        true
    }

    /// Drop the session's entry in [`Self::account_handoffs`] (its session
    /// ended).
    fn forget_account_handoff(&self, session_id: &str) {
        self.account_handoffs.forget(session_id);
    }

    /// Publish `event`, the `seq`-th event of `session_id` in this store's
    /// order (its per-session `session_events.seq`; the position a history
    /// read serves it at), to the session's topic (HHP-M4). The caller holds
    /// the session's append lock, so the topic sees the store's order.
    ///
    /// A session with no topic yet enters one from its cached row; a session
    /// this store holds no row for publishes to no topic. `size_hint` is the
    /// event's stored size when the caller has it (its SQL payload), so the
    /// ring is bounded by bytes without encoding the event again.
    ///
    /// The work is boxed, so the futures of the append paths that await it
    /// (some nested deep in request handlers) do not grow by its state.
    async fn publish_to_topic(
        &self,
        session_id: &str,
        seq: usize,
        event: &SessionEvent,
        size_hint: Option<usize>,
    ) {
        Box::pin(self.publish_to_topic_inline(session_id, seq, event, size_hint)).await
    }

    async fn publish_to_topic_inline(
        &self,
        session_id: &str,
        seq: usize,
        event: &SessionEvent,
        size_hint: Option<usize>,
    ) {
        let Some(topic) = self.session_topic_inline(session_id, Some(seq.saturating_sub(1))).await
        else {
            return;
        };
        let size_hint = size_hint.unwrap_or_else(|| encoded_len(event));
        self.seed_topic_prevented_halts(&topic, session_id, seq).await;
        topic.publish_as(seq as u64, event.clone(), size_hint);
    }

    /// Seed `topic`'s prevented-halts level (`specs/Prevented-Halts-Metric.md`
    /// PHM-AREQ1) from the session's events this store holds before `seq`,
    /// when the topic does not know it: a topic entered mid-session (after an
    /// eviction or a restart, or by the roster or a follower) learns the
    /// level of the whole session here, before its next event, so no
    /// follower reads history for it
    /// ([`crate::active_session::ActiveSession::seed_prevented_halts`]).
    ///
    /// Called under the session's append lock, before the event at `seq` is
    /// published, so the store's events cache holds exactly the session's
    /// events before it (its length numbers the appended event). A
    /// producer-numbered (direct) session's uploads are not in that cache,
    /// so its topic is never seeded from it.
    async fn seed_topic_prevented_halts(
        &self,
        topic: &crate::active_session::ActiveSession,
        session_id: &str,
        seq: usize,
    ) {
        if seq <= 1
            || topic.numbering() == Some(crate::active_session::Numbering::Producer)
            || topic.knows_prevented_halts()
        {
            return;
        }
        let halts = {
            // Folded under the cache's read lock rather than copying the
            // events out: once per topic entry, and readers are not blocked.
            let events = self.events.read().await;
            let Some(before) = events.get(session_id).and_then(|events| events.get(..seq - 1))
            else {
                return;
            };
            crate::active_session::TopicPreventedHalts::of_history(session_id, before)
        };
        topic.seed_prevented_halts(seq as u64, halts);
    }

    /// The topic of `session_id`, entered from its cached row if it has none
    /// (a session this store holds no row for has none), with its numbering
    /// fixed from the row ([`topic_numbering`]). A producer-numbered topic
    /// entered without its count (after a restart) is numbered from the
    /// durable log first: the recording's acknowledged producer sequence and
    /// `store_events`, the store's events before the one being published.
    /// An upload passes `None`: its first event numbers the topic itself
    /// ([`crate::active_session::ActiveSession::publish_producer`]), and the
    /// acknowledged mark may already count it.
    async fn session_topic(
        &self,
        session_id: &str,
        store_events: Option<usize>,
    ) -> Option<Arc<crate::active_session::ActiveSession>> {
        Box::pin(self.session_topic_inline(session_id, store_events)).await
    }

    async fn session_topic_inline(
        &self,
        session_id: &str,
        store_events: Option<usize>,
    ) -> Option<Arc<crate::active_session::ActiveSession>> {
        use crate::active_session::{ActiveSessionMeta, Numbering, SEQ_UNKNOWN};
        let topic = match self.active_sessions.get(session_id) {
            Some(topic) => topic,
            None => {
                let cached =
                    self.sessions.read().await.get(session_id).map(|cached| cached.session.clone());
                // A session written without caching it (a direct registration,
                // `PUT /sessions/:id/direct`) is read from its row once: its
                // uploads must reach a topic before any follower reads it.
                let session = match cached {
                    Some(session) => session,
                    None => match self.get_session(session_id).await {
                        Ok(Some(internal)) => internal.session,
                        Ok(None) => return None,
                        Err(error) => {
                            debug!(
                                session_id,
                                "no topic for a session whose row cannot be read: {error:#}"
                            );
                            return None;
                        }
                    },
                };
                // Unsequenced: the first publish sequences it.
                self.active_sessions.get_or_enter(session_id, || {
                    (ActiveSessionMeta::new(session), SEQ_UNKNOWN)
                })
            }
        };
        let numbering = topic.fix_numbering(topic_numbering(&topic.meta().session));
        if let (Numbering::Producer, false, Some(store_events)) =
            (numbering, topic.is_sequenced(), store_events)
        {
            let acknowledged = match RecordingsIndexStore::new(self.db.pool()).get(session_id).await
            {
                Ok(record) => record.map_or(0, |record| record.acknowledged_seq.max(0) as u64),
                Err(error) => {
                    warn!(
                        session_id,
                        "reading a direct session's upload mark for its topic: {error:#}"
                    );
                    0
                }
            };
            topic.sequence_producer_from(acknowledged, store_events as u64);
        }
        Some(topic)
    }

    /// [`Self::publish_to_topic`] for the events a new session's row is
    /// created with (its first `events.len()` positions), under its append
    /// lock, so a first append racing the creation cannot number ahead of
    /// them.
    async fn publish_initial_events_to_topic(&self, session_id: &str, events: &[SessionEvent]) {
        Box::pin(async {
            let append_lock = self.event_append_lock(session_id).await;
            let _append_guard = append_lock.lock().await;
            for (idx, event) in events.iter().enumerate() {
                self.publish_to_topic(session_id, idx + 1, event, None).await;
            }
        })
        .await
    }

    /// An upload's delivery to the live broadcasters and its registered
    /// parents (what `publish_session_event` and `publish_session_event_at`
    /// both do after their topic step).
    async fn broadcast_upload(&self, session_id: &str, event: SessionEvent) -> anyhow::Result<()> {
        // The upload is in the recording already (recording upload writes it
        // before it publishes): a follower tailing the recording reads it now.
        if let Some(topic) = self.active_sessions.get(session_id) {
            topic.notify_recorded();
        }
        self.broadcast_session_event_only(session_id, event.clone()).await;
        if !matches!(event, SessionEvent::SubAgent(_)) {
            self.project_into_registered_parents(session_id, &event).await?;
        }
        Ok(())
    }

    async fn event_append_lock(&self, session_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self.event_append_locks.lock().await;
        Arc::clone(
            locks
                .entry(session_id.to_string())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
        )
    }

    /// Append one event to every session representation before allowing the
    /// next producer for that session to proceed.
    /// Store and broadcast `event`; `false` when it was dropped as a repeat
    /// of the terminal status the session's history already ends its status
    /// events with ([`repeats_the_terminal_status`]).
    async fn append_and_broadcast_event(
        &self,
        session_id: &str,
        event: SessionEvent,
    ) -> anyhow::Result<bool> {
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

        let append_lock = self.event_append_lock(session_id).await;
        let _append_guard = append_lock.lock().await;
        // A deleted session takes no more events: an agent still flushing
        // after `DELETE` would otherwise store a new history under the id,
        // and a server with no recordings directory would find the session
        // again by it.
        if self.deleted_sessions.read().await.contains(session_id)
            || self.recorded_deleted(session_id)
        {
            tracing::debug!(
                session_id = %session_id,
                "DatabaseSessionStore: dropping an event for a deleted session"
            );
            return Ok(false);
        }
        self.seed_event_cache_for_append(session_id).await?;

        // Under the append lock, so two writers of the same terminal status
        // cannot both pass the check.
        if repeats_the_terminal_status(self.events.read().await.get(session_id), &event) {
            tracing::debug!(
                session_id = %session_id,
                event = ?event,
                "DatabaseSessionStore: dropping a repeat of the session's terminal status"
            );
            return Ok(false);
        }

        let event_idx;
        {
            let mut events = self.events.write().await;
            let entry = events.entry(session_id.to_string()).or_default();
            event_idx = entry.len() as u32;
            entry.push(event.clone());
        }
        {
            let mut sessions = self.sessions.write().await;
            if let Some(session) = sessions.get_mut(session_id) {
                session.events.push(event.clone());
                session.touch();
            }
        }

        // On a producer-numbered topic (a direct session) the hub's own event
        // is published first, so its `p.k` id is fixed before the event is
        // stored with its anchor `p` (HHP-M4); on a store-numbered topic it is
        // published after it is stored, at its `session_events.seq`.
        let seq = event_idx as usize + 1;
        let topic = self.session_topic(session_id, Some(event_idx as usize)).await;
        let anchor = match &topic {
            Some(topic)
                if topic.numbering() == Some(crate::active_session::Numbering::Producer) =>
            {
                Some(topic.publish_as(seq as u64, event.clone(), encoded_len(&event)).id().seq)
            }
            _ => None,
        };

        let stored_size = self.persist_event_to_sqlite_anchored(session_id, &event, anchor).await?;

        self.write_event_to_ahr_and_index(session_id, &event, event_idx).await;
        if let Some(topic) = &topic {
            topic.notify_recorded();
        }

        if let (Some(topic), None) = (&topic, anchor) {
            let size_hint = stored_size.unwrap_or_else(|| encoded_len(&event));
            self.seed_topic_prevented_halts(topic, session_id, seq).await;
            topic.publish_as(seq as u64, event.clone(), size_hint);
        }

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
        self.event_observers.notify(session_id, &event);
        if is_terminal_status_event(&event) {
            self.release_ended_session_events(session_id).await;
        }

        Ok(true)
    }

    /// Under the append lock, after a session's terminal status is stored
    /// and broadcast (HF-mem2): its in-memory history is dropped (durable
    /// history answers its reads, and an append after it seeds the entry
    /// again: [`Self::seed_event_cache_for_append`]), and so is its
    /// broadcaster, unless someone is subscribed to it. Only when events are
    /// durable in SQLite: otherwise the cache is the history.
    async fn release_ended_session_events(&self, session_id: &str) {
        if !self.event_storage_policy.writes_to_sqlite() {
            return;
        }
        self.events.write().await.remove(session_id);
        let mut broadcasters = self.broadcasters.write().await;
        if broadcasters.get(session_id).is_some_and(|sender| sender.receiver_count() == 0) {
            broadcasters.remove(session_id);
        }
    }

    /// Broadcast an event whose durable/cache projections are already
    /// complete. Parent fan-out is deliberately separate: delivery recovery
    /// checkpoints each target independently so a transient parent write
    /// cannot cause the child event to be broadcast again on retry.
    async fn broadcast_session_event_only(&self, session_id: &str, event: SessionEvent) {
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
        self.event_observers.notify(session_id, &event);
    }

    /// Persist and publish a parent wrapper in the same order as a normal
    /// append. Durable storage precedes cache/AHR/broadcast publication so an
    /// RLS or database failure cannot poison the cache with an event which was
    /// never committed.
    async fn publish_parent_session_event(
        &self,
        parent_id: &str,
        org_id: &str,
        projection_id: &str,
        projection_event_index: usize,
        wrapped: SessionEvent,
    ) -> anyhow::Result<()> {
        let append_lock = self.event_append_lock(parent_id).await;
        let _append_guard = append_lock.lock().await;

        if self.event_storage_policy.writes_to_sqlite() {
            let (kind, payload) = durable_session_event_kind(&wrapped)?;
            let payload_len = payload.len();
            let event = ah_local_db::SessionDeliveryEvent { kind, payload };
            let store = match self.database_access {
                SessionDatabaseAccess::Request => {
                    DbSessionDeliveryStore::for_database(self.db.as_ref(), org_id)
                }
                SessionDatabaseAccess::BackgroundWorker => {
                    DbSessionDeliveryStore::new(self.db.pool())
                }
            }
            .with_hook(self.sql_wait_state_hook());
            let sequence = store
                .append_projection_event_once(
                    parent_id,
                    projection_id,
                    i64::try_from(projection_event_index)?,
                    &event,
                )
                .await?;
            self.write_delivery_event_to_ahr_and_index(
                parent_id,
                &wrapped,
                sequence,
                projection_id,
                projection_event_index,
            )
            .await?;
            let durable_events = self.load_delivery_projection_events(parent_id, org_id).await?;
            let event_offset = usize::try_from(sequence.checked_sub(1).ok_or_else(|| {
                anyhow::anyhow!("invalid parent delivery event sequence {sequence}")
            })?)?;
            if durable_events.get(event_offset) != Some(&wrapped) {
                return Err(anyhow::anyhow!(
                    "parent delivery event {sequence} for session {parent_id} changed during projection"
                ));
            }
            self.replace_cached_session_events(parent_id, &durable_events).await;
            self.publish_to_topic(
                parent_id,
                usize::try_from(sequence)?,
                &wrapped,
                Some(payload_len),
            )
            .await;
        } else {
            let event_index = self.cached_session_events(parent_id).await.len();
            let sequence = i64::try_from(event_index)? + 1;
            self.write_delivery_event_to_ahr_and_index(
                parent_id,
                &wrapped,
                sequence,
                projection_id,
                projection_event_index,
            )
            .await?;
            self.events
                .write()
                .await
                .entry(parent_id.to_string())
                .or_default()
                .push(wrapped.clone());
            if let Some(parent) = self.sessions.write().await.get_mut(parent_id) {
                parent.events.push(wrapped.clone());
                parent.touch();
            }
            self.publish_to_topic(parent_id, event_index + 1, &wrapped, None).await;
        }
        if let Some(sender) = self.broadcasters.read().await.get(parent_id) {
            let _ = sender.send(wrapped);
        }
        Ok(())
    }

    /// Resolve parent fan-out from both the live registry and the durable DAG.
    /// The registry is process-local, so startup recovery must not rely on it.
    /// Missing or cross-tenant parent rows are ignored: a deleted parent must
    /// not block the child's delivery checkpoint, and a corrupted reference
    /// must never become a cross-organization worker write.
    async fn delivery_projection_parent_ids(
        &self,
        session_id: &str,
        org_id: &str,
    ) -> anyhow::Result<BTreeSet<String>> {
        let mut candidates =
            self.parent_registry.read().await.get(session_id).cloned().unwrap_or_default();
        if let Some(child) = self.get_session_for_tenant(session_id, org_id, false).await? {
            candidates.extend(child.session.parent_session_ids);
        }

        let mut parents = BTreeSet::new();
        for parent_id in candidates {
            if self.get_session_for_tenant(&parent_id, org_id, false).await?.is_some() {
                parents.insert(parent_id);
            }
        }
        self.without_origin_uploaded_parents(session_id, Some(org_id), parents).await
    }

    /// The parents among `candidates` that `child_session_id`'s events are
    /// projected into: all but the sessions whose recording only their
    /// origin node uploads, under recording generations
    /// (Fleet-Session-Archive.md §3, "Session properties" and "Sub-agents and
    /// forks"; today the imported sessions).
    ///
    /// Such a recording's frames, their sequence numbers and its high-water
    /// mark come only from its origin's uploads, under its recording
    /// generation. A wrapped `SubAgent` event appended by the server would
    /// take a sequence number the next upload needs, move the high-water mark
    /// past frames never uploaded, and bypass the generation check, so such a
    /// parent receives none (neither in its recording nor on its broadcast
    /// channel).
    ///
    /// The property is the parent's `sessions.recording_generation`
    /// ([`ah_local_db::SessionStore::recording_generation`]), read through
    /// this store's own database principal: on the hosted platform the
    /// background store connects as the worker login, which reads `sessions`
    /// but holds no grant on the request-signed `imported_sessions`, and both
    /// stores must decide alike.
    ///
    /// The parent is looked up in the child's tenant (`org_id`, else the
    /// child's own): every route that names a parent requires it in the
    /// request's tenant. An error is returned, and nothing is projected, when
    /// the lookup fails, because a parent that cannot be shown to accept
    /// server-written events must not be written to.
    async fn without_origin_uploaded_parents(
        &self,
        child_session_id: &str,
        org_id: Option<&str>,
        candidates: BTreeSet<String>,
    ) -> anyhow::Result<BTreeSet<String>> {
        if candidates.is_empty() {
            return Ok(candidates);
        }
        let tenant = match org_id {
            Some(org_id) => Self::tenant_context_for_optional_tenant_id(Some(org_id))?,
            None => {
                let cached = self.sessions.read().await.get(child_session_id).cloned();
                self.tenant_context_for_session_record(child_session_id, cached.as_ref())
                    .await?
            }
        };
        let sessions = self.db_session_store(&tenant);
        let mut parents = BTreeSet::new();
        for parent_id in candidates {
            let generation = sessions.recording_generation(&parent_id).await.map_err(|error| {
                anyhow::anyhow!("reading the recording generation of parent {parent_id}: {error}")
            })?;
            if generation.is_some() {
                debug!(
                    child_session_id,
                    parent_session_id = %parent_id,
                    "not projecting a sub-session's event into a recording its origin uploads"
                );
            } else {
                parents.insert(parent_id);
            }
        }
        Ok(parents)
    }

    /// The registered fan-out parents of `session_id` (`parent_registry`)
    /// that its events are projected into ([`Self::without_origin_uploaded_parents`]).
    async fn registered_projection_parents(
        &self,
        session_id: &str,
    ) -> anyhow::Result<BTreeSet<String>> {
        let registered =
            self.parent_registry.read().await.get(session_id).cloned().unwrap_or_default();
        self.without_origin_uploaded_parents(session_id, None, registered).await
    }

    async fn push_event(&self, session_id: &str, event: SessionEvent) -> anyhow::Result<()> {
        if !self.append_and_broadcast_event(session_id, event.clone()).await? {
            return Ok(());
        }

        // Fan-out to parent session (if registered). SubAgent events are not
        // fanned out again to avoid recursive wrapping.
        if !matches!(event, SessionEvent::SubAgent(_)) {
            self.project_into_registered_parents(session_id, &event).await?;
        }

        Ok(())
    }

    /// Append `event`, wrapped as a `SubAgent` event, to each registered
    /// fan-out parent of `session_id` but one whose recording its origin
    /// uploads ([`Self::registered_projection_parents`]).
    async fn project_into_registered_parents(
        &self,
        session_id: &str,
        event: &SessionEvent,
    ) -> anyhow::Result<()> {
        for parent_id in self.registered_projection_parents(session_id).await? {
            let wrapped = SessionEvent::sub_agent(
                session_id.to_string(),
                parent_id.clone(),
                serde_json::to_string(event).unwrap_or_default(),
                event.timestamp(),
            );
            let _ = self.append_and_broadcast_event(&parent_id, wrapped).await?;
        }
        Ok(())
    }

    async fn write_event_to_ahr_and_index(
        &self,
        session_id: &str,
        event: &SessionEvent,
        event_idx: u32,
    ) {
        let Some(writers) = self.ahr_event_writers.as_ref() else {
            return;
        };

        if !write_event_to_ahr_off_worker(Some(writers), session_id, event, event_idx).await {
            // The event is in SQL but not in the recording the session's
            // wait state is advanced from: the row is rebuilt from the
            // merged history (review of milestone M16, finding 2).
            if self.wait_state_hook.is_some() {
                crate::wait_state::mark_untrusted(self.db.pool(), session_id, event).await;
            }
            return;
        }

        let event_seq = i64::from(event_idx) + 1;
        // The session's wait-state row is advanced from this recording by
        // the recording-summary maintainer, at the record's place in the file
        // ([`crate::recording_summaries`]), under every storage policy. Not
        // here: `event_idx` comes from this process's in-memory event list,
        // which a restart or a delivery replaces, so it is no durable
        // position (review finding H2 of milestone M16).
        let events_path = crate::ahr_events::events_ahr_path(writers.recordings_dir(), session_id)
            .to_string_lossy()
            .to_string();
        let store = RecordingsIndexStore::new(self.db.pool());

        let update_result: anyhow::Result<()> = async {
            store.ensure_row(session_id, &events_path).await?;
            store.bump_acknowledged_seq(session_id, event_seq).await?;
            Ok(())
        }
        .await;

        if let Err(err) = update_result {
            warn!(
                session_id = %session_id,
                event_seq,
                error = %err,
                "Failed to update recordings_index for REST session event"
            );
        }
    }

    async fn write_delivery_event_to_ahr_and_index(
        &self,
        session_id: &str,
        event: &SessionEvent,
        sequence: i64,
        operation_id: &str,
        operation_event_index: usize,
    ) -> anyhow::Result<()> {
        let Some(writers) = self.ahr_event_writers.as_ref() else {
            return Ok(());
        };
        if !writers.policy().writes_to_ahr() {
            return Ok(());
        }
        let event_idx =
            u32::try_from(sequence.checked_sub(1).ok_or_else(|| {
                anyhow::anyhow!("invalid durable session event sequence {sequence}")
            })?)
            .map_err(|_| {
                anyhow::anyhow!("durable session event sequence {sequence} exceeds AHR")
            })?;
        // The write takes the session's events lock, may reopen its writer
        // (reading the whole recording) and scans the file for the delivery's
        // index: on the blocking pool, never on an async worker
        // (Auto-Daemonization.md § "Event writer lifetime").
        let (_, ahr_event_idx) = {
            let (writers, session_id, event, operation_id) = (
                Arc::clone(writers),
                session_id.to_string(),
                event.clone(),
                operation_id.to_string(),
            );
            tokio::task::spawn_blocking(move || {
                writers.write_delivery_event_once(
                    &session_id,
                    &event,
                    &operation_id,
                    operation_event_index,
                    event_idx,
                )
            })
            .await
            .map_err(|e| anyhow::anyhow!("writing a delivery event to AHR did not finish: {e}"))??
        };

        let events_path = crate::ahr_events::events_ahr_path(writers.recordings_dir(), session_id)
            .to_string_lossy()
            .to_string();
        let store = RecordingsIndexStore::new(self.db.pool());
        store.ensure_row(session_id, &events_path).await?;
        store.bump_acknowledged_seq(session_id, i64::from(ahr_event_idx) + 1).await?;
        Ok(())
    }

    /// Append `event` to the session's durable `session_events` log (when
    /// the storage policy writes SQL). Returns the stored payload's length,
    /// `None` when nothing was stored.
    async fn persist_event_to_sqlite(
        &self,
        session_id: &str,
        event: &SessionEvent,
    ) -> anyhow::Result<Option<usize>> {
        self.persist_event_to_sqlite_anchored(session_id, event, None).await
    }

    /// [`Self::persist_event_to_sqlite`] for the hub's own event on a
    /// producer-numbered session: `anchor` is the producer sequence number it
    /// follows (its id is `anchor.seq`), kept in the stored payload
    /// ([`with_stream_anchor`]) so a history read gives it the same id.
    async fn persist_event_to_sqlite_anchored(
        &self,
        session_id: &str,
        event: &SessionEvent,
        anchor: Option<u64>,
    ) -> anyhow::Result<Option<usize>> {
        if !self.event_storage_policy.writes_to_sqlite() {
            return Ok(None);
        }

        let (kind, payload) = durable_session_event_kind(event)?;
        let payload = match anchor {
            Some(anchor) => with_stream_anchor(payload, anchor),
            None => payload,
        };
        let stored_size = payload.len();
        match self.database_access {
            // Request traffic appends in the session organization's signed
            // tenant transaction, as every other request-side write does. The
            // workspace feed's session producer runs inside the append and
            // reads the session's row, which hosted PostgreSQL's forced
            // row-level security hides from an unsigned request transaction;
            // unsigned, a lifecycle event would never reach the feed.
            SessionDatabaseAccess::Request => {
                let cached = self.sessions.read().await.get(session_id).cloned();
                let tenant = self.tenant_context_for_session_record(session_id, cached.as_ref());
                match tenant.await {
                    Ok(tenant) => {
                        SessionEventStore::for_database(&self.db, tenant.org_id().as_str())
                            .with_hook(self.sql_wait_state_hook())
                            .append(session_id, &kind, Some(&payload))
                            .await?;
                    }
                    Err(error) => {
                        // No organization authority is known for this session,
                        // so the event cannot be signed. Recording it unsigned
                        // keeps the session's own stream complete; the feed's
                        // mirror then reports the session as not visible.
                        tracing::error!(
                            session_id,
                            kind = %kind,
                            "session event appended outside a signed tenant transaction: {error}"
                        );
                        SessionEventStore::new(self.db.pool())
                            .with_hook(self.sql_wait_state_hook())
                            .append(session_id, &kind, Some(&payload))
                            .await?;
                    }
                }
            }
            // The background login reaches every organization's sessions
            // through its named cross-organization policies.
            SessionDatabaseAccess::BackgroundWorker => {
                SessionEventStore::new(self.db.pool())
                    .with_hook(self.sql_wait_state_hook())
                    .append(session_id, &kind, Some(&payload))
                    .await?;
            }
        }
        Ok(Some(stored_size))
    }

    async fn load_session_events_from_sqlite(
        &self,
        session_id: &str,
    ) -> anyhow::Result<Vec<SessionEvent>> {
        let rows = SessionEventStore::new(self.db.pool()).read_after(session_id, 0).await?;
        let mut events = Vec::with_capacity(rows.len());
        for row in rows {
            let Some(payload) = row.payload else {
                continue;
            };
            match serde_json::from_str::<SessionEvent>(&payload) {
                Ok(event) => events.push(event),
                Err(err) => warn!(
                    session_id = %session_id,
                    seq = row.seq,
                    kind = %row.kind,
                    error = %err,
                    "failed to decode durable session event payload"
                ),
            }
        }
        Ok(events)
    }

    /// Read canonical history for a delivery projection under the same
    /// organization that authorized the journal operation. Hosted request
    /// roles cannot use the raw event pool because `session_events` is behind
    /// forced RLS; background/local stores retain their explicit broad path.
    async fn load_delivery_projection_events(
        &self,
        session_id: &str,
        org_id: &str,
    ) -> anyhow::Result<Vec<SessionEvent>> {
        if self.database_access == SessionDatabaseAccess::BackgroundWorker {
            return self.load_session_events_from_sqlite(session_id).await;
        }
        let mut tx = self.db.begin_tenant_tx(org_id).await?;
        let sql = match self.db.backend() {
            ah_local_db::DatabaseBackend::Postgres => {
                "SELECT payload FROM session_events WHERE session_id = $1 ORDER BY seq ASC"
            }
            ah_local_db::DatabaseBackend::Sqlite => {
                "SELECT payload FROM session_events WHERE session_id = ? ORDER BY seq ASC"
            }
        };
        let rows = sqlx::query(sql).bind(session_id).fetch_all(tx.as_mut()).await?;
        let mut events = Vec::with_capacity(rows.len());
        for row in rows {
            let payload: Option<String> = sqlx::Row::try_get(&row, "payload")?;
            let Some(payload) = payload else {
                continue;
            };
            events.push(serde_json::from_str(&payload).map_err(|error| {
                anyhow::anyhow!("failed to decode durable event for session {session_id}: {error}")
            })?);
        }
        tx.commit().await?;
        Ok(events)
    }

    async fn load_session_events_batch(
        &self,
        session_ids: &[String],
    ) -> anyhow::Result<HashMap<String, Vec<SessionEvent>>> {
        if !self.event_storage_policy.writes_to_sqlite() {
            let cached = self.events.read().await;
            return Ok(session_ids
                .iter()
                .map(|id| (id.clone(), cached.get(id).cloned().unwrap_or_default()))
                .collect());
        }

        let durable = SessionEventStore::new(self.db.pool())
            .read_all_for_sessions(session_ids)
            .await?;
        // Appends publish to the cache before durable storage. Sampling the
        // cache after SQL closes the otherwise-visible window where a terminal
        // event could be absent from both snapshots. Only the requested
        // sessions' entries are copied (HF-mem: the whole cache was cloned).
        let cached: HashMap<String, Vec<SessionEvent>> = {
            let cache = self.events.read().await;
            session_ids
                .iter()
                .filter_map(|id| cache.get(id).map(|events| (id.clone(), events.clone())))
                .collect()
        };
        let mut merged = HashMap::with_capacity(session_ids.len());
        for session_id in session_ids {
            let mut durable_events = Vec::new();
            for row in durable.get(session_id).into_iter().flatten() {
                let Some(payload) = row.payload.as_deref() else {
                    continue;
                };
                match serde_json::from_str::<SessionEvent>(payload) {
                    Ok(event) => durable_events.push(event),
                    Err(err) => {
                        return Err(anyhow::anyhow!(
                            "failed to decode durable event {} for session {} (kind {}): {}",
                            row.seq,
                            session_id,
                            row.kind,
                            err
                        ));
                    }
                }
            }
            merged.insert(
                session_id.clone(),
                merge_durable_session_events_with_cache(
                    durable_events,
                    cached.get(session_id).cloned().unwrap_or_default(),
                ),
            );
        }
        let mut cache = self.events.write().await;
        refresh_projected_session_events(&mut merged, &mut cache);
        Ok(merged)
    }

    async fn cached_session_events(&self, session_id: &str) -> Vec<SessionEvent> {
        self.events.read().await.get(session_id).cloned().unwrap_or_default()
    }

    /// A read's refresh of the cache: the entry of a session already cached
    /// (one appending, or created in this process) is replaced; a session
    /// with no entry is not added (HF-mem: every read used to add its whole
    /// history, kept until the session was deleted).
    async fn refresh_cached_session_events(&self, session_id: &str, events: &[SessionEvent]) {
        if let Some(cached) = self.events.write().await.get_mut(session_id) {
            *cached = events.to_vec();
        }
        if let Some(session) = self.sessions.write().await.get_mut(session_id) {
            session.events = events.to_vec();
            session.touch();
        }
    }

    /// Under the session's append lock, before its first append in this
    /// process: seed its cache entry from durable history (HF-mem). The
    /// entry's length numbers the appended event (its AHR index and topic
    /// sequence) and the terminal-status check reads it; reads no longer
    /// create the entry, so a session that was created before a restart has
    /// none until its first append.
    async fn seed_event_cache_for_append(&self, session_id: &str) -> anyhow::Result<()> {
        if !self.event_storage_policy.writes_to_sqlite()
            || self.events.read().await.contains_key(session_id)
        {
            return Ok(());
        }
        let durable = self.load_session_events_from_sqlite(session_id).await?;
        self.events.write().await.entry(session_id.to_string()).or_insert(durable);
        Ok(())
    }

    async fn replace_cached_session_events(&self, session_id: &str, events: &[SessionEvent]) {
        self.events.write().await.insert(session_id.to_string(), events.to_vec());
        if let Some(session) = self.sessions.write().await.get_mut(session_id) {
            session.events = events.to_vec();
            session.touch();
        }
    }
}

/// Publish one process-local delivery target. The child broadcast and every
/// parent fan-out use distinct keys, so retrying a failed parent does not
/// duplicate already successful targets. Concurrent callers share a `OnceCell`:
/// they wait for the active attempt, and only a genuinely failed initializer
/// leaves the target available for retry.
async fn publish_projection_target_once<F, Fut>(
    publications: &DeliveryProjectionRegistry,
    key: DeliveryProjectionKey,
    publish: F,
) -> anyhow::Result<()>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<()>>,
{
    let publication = publications
        .lock()
        .await
        .entry(key)
        .or_insert_with(|| Arc::new(tokio::sync::OnceCell::new()))
        .clone();

    // `OnceCell` distinguishes an in-progress attempt from a completed one.
    // Concurrent recovery callers wait for the owner instead of mistaking its
    // reservation for success and advancing the durable operation checkpoint.
    // A failed initializer leaves the cell empty, so one waiter may perform a
    // real retry while successful publication remains process-idempotent.
    publication.get_or_try_init(publish).await.map(|_| ())
}

impl DatabaseSessionStore {
    /// [`SessionStore::create_session_for_team`], with each session bound to
    /// `task_id` (when given) from its first durable row and before it is
    /// visible in the cache the executor claims from
    /// ([`SessionStore::create_task_sessions`]).
    async fn create_sessions_bound(
        &self,
        request: &CreateTaskRequest,
        team: Option<&ah_local_db::TeamId>,
        task_id: Option<&str>,
    ) -> anyhow::Result<Vec<String>> {
        // Backstop for the handlers' own refusal: a create-task request is a
        // CALLER's label map, and the server-owned launch/workspace labels are
        // never a caller's to write (`crate::sub_session_workspace`).
        crate::sub_session_workspace::refuse_server_owned_launch_labels(&request.labels)
            .map_err(anyhow::Error::msg)?;
        let mut session_ids = Vec::new();
        let owning_team = team.cloned();
        let priority = creation_priority(self, request).await?;
        let origin_front_end = creation_origin_front_end(self, request).await?;

        // Every session's id, before any of them exists.
        let mut planned = Vec::new();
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
                planned.push(session_id);
            }
        }
        // Which sessions the Manager's launch creates, recorded before any of
        // them can be seen, claimed or addressed: afterwards one is told from a
        // session added to the same task by this record alone. A launch of any
        // other caller records nothing.
        if let Some(task_id) = task_id {
            let tenant = Self::tenant_context_for_optional_tenant_id(request.org_id.as_deref())?;
            Box::pin(crate::admission::record_manager_sessions(
                &self.db,
                tenant.org_id().as_str(),
                task_id,
                &planned,
            ))
            .await
            .map_err(anyhow::Error::msg)?;
        }
        // The task's one-off LLM credential, at rest only in the vault
        // (`crate::session_credentials`), never in a session row: sealed for
        // EVERY session before ANY of them is in the cache the executor
        // claims from or in the database. A locked vault (Agent Session
        // Supervision §3.1 rule 3) then refuses the creation before any
        // session exists, even when it locked after the first seal; sealed
        // one session at a time, the sessions before the refused one would
        // be left created, and perhaps launched.
        let mut sealed_ahead = SealedAhead::default();
        let mut held_credentials = Vec::with_capacity(planned.len());
        for session_id in &planned {
            match self.seal_session_credential(session_id, request).await {
                Ok(held) => {
                    if let Some(credentials) = held.as_ref() {
                        sealed_ahead.sealed(credentials, session_id);
                    }
                    held_credentials.push(held);
                }
                Err(error) => {
                    sealed_ahead.forget_now().await;
                    return Err(error);
                }
            }
        }
        let mut planned = planned.into_iter().zip(held_credentials);

        for agent_config in &request.agents {
            for _ in 0..agent_config.count {
                let Some((session_id, held_credential)) = planned.next() else {
                    anyhow::bail!("the sessions planned for the task ran out");
                };

                let serialized_agent_config = serde_json::to_string(agent_config).map_err(|err| {
                    anyhow::anyhow!(
                        "failed to serialize agent configuration for session {session_id}: {err}"
                    )
                })?;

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
                    created_from_request: true,
                    extensions_request: crate::models::StoredExtensionsRequest::from_task_request(
                        request.extensions.as_ref(),
                    ),
                    manager_request: request.manager.clone(),
                    completion_criteria: request.completion_criteria.clone(),
                    provisioned_workspace_cleanup: None,
                    session: Session {
                        cost: None,
                        id: session_id.clone(),
                        org_id: request.org_id.clone(),
                        project_id: request.project_id.clone(),
                        task: TaskInfo {
                            prompt: request.prompt.clone(),
                            attachments: HashMap::new(),
                            labels: request.labels.clone(),
                        },
                        agent: agent_config.clone(),
                        runtime: request.runtime.clone(),
                        workspace: WorkspaceInfo {
                            branch_id: None,
                            // The request's opt-in to continuous snapshots: it names a provider
                            // (`specs/FS-Snapshots/FS-Snapshots-Overview.md` § "Continuous snapshots
                            // are opt-in").
                            continuous_snapshots: Some(
                                crate::auto_snapshot::requested_continuous_snapshots(
                                    request.working_copy_mode.as_deref().unwrap_or("isolated"),
                                ),
                            ),
                            transport: None,
                            // Use working_copy_mode from request, default to "isolated" if not specified
                            snapshot_provider: request
                                .working_copy_mode
                                .clone()
                                .unwrap_or_else(|| "isolated".to_string()),
                            snapshot_preference: request
                                .workspace
                                .as_ref()
                                .map(|workspace| workspace.snapshot_preference.clone())
                                .unwrap_or_default(),
                            mount_path: request
                                .workspace_path
                                .clone()
                                .unwrap_or_else(|| "/tmp/workspace".to_string()),
                            host: None,
                            devcontainer_details: None,

                            bound_clone: None,
                        },
                        vcs: VcsInfo {
                            repo_url: request
                                .repo
                                .url
                                .as_ref()
                                .and_then(|url| redact_remote_url(url.as_str())),
                            branch: request.repo.branch.clone(),
                            commit: request.repo.commit.clone(),
                        },
                        sandbox: request.sandbox.clone(),
                        llm_provider: request.llm_provider.clone(),
                        status: SessionStatus::Queued,
                        created_at: now,
                        updated_at: now,
                        started_at: None,
                        ended_at: None,
                        parent_session_ids: request.parent_session_id.iter().cloned().collect(),
                        continues_from: None,
                        forked_from: None,
                        agentharborfs_branch_id: None,
                        base_snapshot,
                        starting_point_selection,
                        starting_point_fallback_reason: None,
                        head_snapshot: None,
                        activity: Default::default(),
                        description: None,
                        handle: None,
                        withheld: Vec::new(),
                        manager: None,
                        links: SessionLinks {
                            self_link: format!("/api/v1/sessions/{}", session_id),
                            events: format!("/api/v1/sessions/{}/events", session_id),
                            logs: format!("/api/v1/sessions/{}/logs", session_id),
                        },
                        priority,
                        origin_front_end: origin_front_end.clone(),
                        allowed_tools: request.allowed_tools.clone(),
                    },
                    logs: vec![],
                    events: vec![status_event.clone()],
                    observed_timeline: None,
                    output: None,
                    fleet_assignment: None,
                };
                tracing::debug!(
                    session_id = %session_id,
                    snapshot_provider = %internal_session.session.workspace.snapshot_provider,
                    "create_session: caching session with snapshot_provider"
                );

                let runtime_config_json = persisted_runtime_config_json(&internal_session);
                // Taken back out of the cache, and its credential out of the
                // vault, if the row below never commits, as in
                // `insert_session_for_team`.
                let uncommitted =
                    UncommittedSessionCache::new(self, &session_id, request.org_id.as_deref())
                        .holding_credential(held_credential);
                sealed_ahead.handed_over(&session_id);
                // Publish the authoritative nullable team scope before the
                // cache row. A concurrent team-scoped list can therefore never
                // observe a team-owned session as an unscoped cache-only row.
                self.session_team_ids.write().await.insert(
                    session_id.clone(),
                    owning_team.as_ref().map(|team| team.as_str().to_string()),
                );
                // The task binding, likewise before the cache row: the
                // executor claims queued sessions from the cache, and one it
                // claimed before knowing the task would launch without the
                // task's execution contract (`create_task_sessions`).
                if let Some(task_id) = task_id {
                    self.session_task_ids
                        .write()
                        .await
                        .insert(session_id.clone(), task_id.to_string());
                }
                {
                    let mut sessions = self.sessions.write().await;
                    self.deleted_sessions.write().await.remove(&session_id);
                    sessions.insert(session_id.clone(), internal_session.clone());
                }

                // Seed per-session event history and broadcaster (in-memory)
                let (tx, _) = broadcast::channel(128);
                {
                    let mut events = self.events.write().await;
                    events.insert(session_id.clone(), vec![status_event.clone()]);
                }
                self.broadcasters.write().await.insert(session_id.clone(), tx);
                // Its empty, complete wait-state row before its first event,
                // so the event advances it and the session never needs the
                // backfill (review finding M5 of milestone M16).
                self.wait_state_session_created(
                    &internal_session.session,
                    owning_team.as_ref().map(|team| team.as_str().to_string()),
                )
                .await;
                self.write_event_to_ahr_and_index(&session_id, &status_event, 0).await;
                if let Err(error) = self.persist_event_to_sqlite(&session_id, &status_event).await {
                    uncommitted.forget().await;
                    return Err(error);
                }
                self.publish_initial_events_to_topic(
                    &session_id,
                    std::slice::from_ref(&status_event),
                )
                .await;
                if let Some(sender) = self.broadcasters.read().await.get(&session_id) {
                    let _ = sender.send(status_event);
                }

                let persisted: anyhow::Result<()> = async {
                    // DB writes scoped to avoid holding the connection across awaits
                    let tenant =
                        Self::tenant_context_for_optional_tenant_id(request.org_id.as_deref())?;
                    let session_store =
                        self.db_session_store(&tenant).with_team(owning_team.clone());

                    let session_record = SessionRecord {
                        id: session_id.clone(),
                        // The task (its row exists) is in the first durable
                        // row, written together with the launch parameters
                        // that make the session runnable.
                        task_id: task_id.map(str::to_string),
                        role: session_role_from_labels(&request.labels),
                        project_id: request.project_id.clone(),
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
                        agent_config: Some(serialized_agent_config),
                        runtime_config: Some(runtime_config_json),
                        parent_session_ids: ah_local_db::SpawnParentage::from_ids(
                            &request.parent_session_id.iter().cloned().collect::<Vec<_>>(),
                        )
                        .encode(),
                        continues_from: None,
                        forked_from_session_id: request.parent_session_id.clone(),
                        forked_from_moment_id: None,
                        forked_from_snapshot_id: None,
                        agentharborfs_branch_id: None,
                        base_snapshot_id: request.from_snapshot.clone(),
                        head_snapshot_id: None,
                        starting_point_selection_kind: request
                            .from_snapshot
                            .as_ref()
                            .map(|_| "filesystem".to_string()),
                        starting_point_artifact_identity: None,
                        starting_point_fallback_reason: None,
                        associated_account: None,
                        associated_provider: None,
                        account_lineage: Vec::new(),
                        effective_allowed_providers: None,
                        effective_allowed_accounts: None,
                        history_exposed_repositories: Vec::new(),
                        priority,
                        origin_front_end: origin_front_end.clone(),
                        workspace_facts: None,
                        governing_data_sources: Vec::new(),
                    };
                    let task_launch_params = TaskLaunchParamsRecord {
                        id: 0, // Will be set by database
                        session_id: session_id.clone(),
                        prompt: request.prompt.clone(),
                        repo_url: request
                            .repo
                            .url
                            .as_ref()
                            .and_then(|url| redact_remote_url(url.as_str())),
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
                    // One transaction: an executor polling for queued
                    // sessions must never see this one without its labels.
                    session_store
                        .insert_with_launch_params(&session_record, &task_launch_params)
                        .await?;
                    Ok(())
                }
                .await;
                if let Err(error) = persisted {
                    uncommitted.forget().await;
                    return Err(error);
                }
                uncommitted.committed();
                self.lifecycle.internal_session_created(
                    &internal_session,
                    Some(owning_team.as_ref().map(|team| team.as_str().to_string())),
                );
                self.record_session_git(&internal_session.session).await;

                session_ids.push(session_id.clone());
            }
        }

        Ok(session_ids)
    }
}

#[async_trait::async_trait]
impl SessionStore for DatabaseSessionStore {
    fn recorded_deleted(&self, session_id: &str) -> bool {
        DatabaseSessionStore::recorded_deleted(self, session_id)
    }

    async fn cached_session_facts(&self, session_id: &str) -> Option<CachedSessionFacts> {
        Some(CachedSessionFacts {
            held: self.sessions.read().await.contains_key(session_id),
            has_events: self
                .events
                .read()
                .await
                .get(session_id)
                .is_some_and(|events| !events.is_empty()),
        })
    }

    fn bind_repository_nudge(
        &self,
        nudge: Arc<dyn crate::repository_fetcher::SessionRepositoryNudge>,
    ) -> bool {
        self.repository_nudge.bind(nudge)
    }

    fn repository_nudge(
        &self,
    ) -> Option<Arc<dyn crate::repository_fetcher::SessionRepositoryNudge>> {
        self.repository_nudge.get().cloned()
    }

    fn add_event_observer(&self, observer: Arc<dyn SessionEventObserver>) -> bool {
        self.event_observers.add(observer);
        true
    }

    fn session_lifecycle(&self) -> Option<crate::session_lifecycle::SessionLifecycleJournal> {
        Some(self.lifecycle.clone())
    }

    fn active_sessions(&self) -> Option<Arc<crate::active_session::ActiveSessions>> {
        Some(Arc::clone(&self.active_sessions))
    }

    async fn roster_rows(
        &self,
        session_ids: Option<&[String]>,
    ) -> anyhow::Result<Vec<crate::roster::RosterRowRecord>> {
        let org_id = ah_local_db::DEFAULT_TENANT_ID;
        let tenant = Self::tenant_context(org_id)?;
        let session_store = self.db_session_store(&tenant);
        let records = match session_ids {
            Some([]) => return Ok(Vec::new()),
            Some(session_ids) => session_store.list_by_ids(session_ids).await?,
            None => {
                let mut records = Vec::new();
                for status in crate::roster::active_statuses() {
                    records.extend(session_store.list_by_status(&status.to_string()).await?);
                }
                records
            }
        };
        let agent_configs = records
            .iter()
            .map(|record| {
                let state = PersistedAgentConfigState::from_raw(record.agent_config.as_deref());
                state.report_if_invalid(&record.id);
                (record.id.clone(), state)
            })
            .collect::<HashMap<_, _>>();
        let sessions = self
            .merge_persisted_internal_records_over_cache(records, &tenant, Some(org_id))
            .await?;
        // The owning teams this process does not hold, in one read (after a
        // restart it holds none; one read per session made the seed cost a
        // statement per active session).
        let uncached = {
            let cached = self.session_team_ids.read().await;
            sessions
                .keys()
                .filter(|id| !cached.contains_key(*id))
                .cloned()
                .collect::<Vec<_>>()
        };
        let mut read_teams = if uncached.is_empty() {
            HashMap::new()
        } else {
            session_store.team_scopes(&uncached).await?
        };
        let mut rows = Vec::with_capacity(sessions.len());
        for (session_id, internal) in sessions {
            let InternalSession {
                session,
                manager_request,
                ..
            } = internal;
            let cached_team = self.session_team_ids.read().await.get(&session_id).cloned();
            let team = match cached_team {
                Some(team) => Some(team),
                None => read_teams.remove(&session_id),
            };
            rows.push(crate::roster::RosterRowRecord {
                agent_config: agent_configs
                    .get(&session_id)
                    .copied()
                    .unwrap_or(PersistedAgentConfigState::Missing),
                session,
                team,
                manager: manager_request,
            });
        }
        Ok(rows)
    }

    fn session_delivery_pool(&self) -> Option<sqlx::AnyPool> {
        matches!(
            self.database_access,
            SessionDatabaseAccess::BackgroundWorker
        )
        .then(|| self.db.pool().clone())
    }

    fn session_delivery_store(&self, org_id: &str) -> Option<DbSessionDeliveryStore<'_>> {
        Some(
            match self.database_access {
                SessionDatabaseAccess::Request => {
                    DbSessionDeliveryStore::for_database(self.db.as_ref(), org_id)
                }
                SessionDatabaseAccess::BackgroundWorker => {
                    DbSessionDeliveryStore::new(self.db.pool())
                }
            }
            .with_hook(self.delivery_wait_state_hook()),
        )
    }

    fn session_delivery_worker_store(&self) -> Option<DbSessionDeliveryStore<'_>> {
        matches!(
            self.database_access,
            SessionDatabaseAccess::BackgroundWorker
        )
        .then(|| {
            DbSessionDeliveryStore::new(self.db.pool()).with_hook(self.delivery_wait_state_hook())
        })
    }

    async fn publish_delivered_inbound_message(
        &self,
        operation: &ah_local_db::SessionDeliveryOperation,
    ) {
        let Some(publisher) = self.inbound_messages.as_ref() else {
            return;
        };
        let org_id = operation.org_id.clone();
        let outcome = crate::inbound_messages::publish_for_finalized_delivery(
            publisher,
            operation,
            |feedback_id| async move { self.feedback_task_id(&org_id, feedback_id).await },
        )
        .await;
        match outcome {
            Ok(Some(event)) => debug!(
                component = "ah-rest-server",
                operation = "inbound_messages",
                delivery_operation_id = %operation.operation_id,
                recipient_session = %operation.session_id,
                event_id = event.id,
                kind = %event.kind,
                "published a class-3 pointer for a finalized delivery"
            ),
            Ok(None) => {}
            Err(error) => warn!(
                component = "ah-rest-server",
                operation = "inbound_messages",
                delivery_operation_id = %operation.operation_id,
                recipient_session = %operation.session_id,
                "could not publish the class-3 pointer for a finalized delivery: {error}"
            ),
        }
    }

    async fn session_has_active_channel(&self, org_id: &str, session_id: &str) -> bool {
        let Some(publisher) = self.inbound_messages.as_ref() else {
            return false;
        };
        match publisher
            .session_has_active_channel(org_id, session_id, chrono::Utc::now())
            .await
        {
            Ok(active) => active,
            Err(error) => {
                warn!(
                    component = "ah-rest-server",
                    operation = "inbound_messages",
                    %session_id,
                    "could not read whether the session's notification channel is attached; \
                     delivering without it: {error}"
                );
                false
            }
        }
    }

    fn notify_prompt_status(&self, change: PromptStatusChange) {
        // No subscriber is the usual case on a server no hub relays to.
        let _ = self.prompt_status_changes.send(change);
    }

    fn subscribe_prompt_status_changes(
        &self,
    ) -> Option<tokio::sync::broadcast::Receiver<PromptStatusChange>> {
        Some(self.prompt_status_changes.subscribe())
    }

    async fn session_message_reached_agent(
        &self,
        operation: &ah_local_db::SessionDeliveryOperation,
    ) -> Option<bool> {
        let publisher = self.inbound_messages.as_ref()?;
        publisher
            .session_message_reached_agent(
                &operation.org_id,
                &operation.session_id,
                &operation.operation_id,
            )
            .await
            .inspect_err(|error| {
                warn!(
                    component = "ah-rest-server",
                    operation = "inbound_messages",
                    delivery_operation_id = %operation.operation_id,
                    "could not read whether the session.messaged pointer reached the agent: {error}"
                );
            })
            .ok()
            .flatten()
    }

    async fn create_session(&self, request: &CreateTaskRequest) -> anyhow::Result<Vec<String>> {
        self.create_session_for_team(request, None).await
    }

    async fn create_session_for_team(
        &self,
        request: &CreateTaskRequest,
        team: Option<&ah_local_db::TeamId>,
    ) -> anyhow::Result<Vec<String>> {
        self.create_sessions_bound(request, team, None).await
    }

    async fn create_task_sessions(
        &self,
        request: &CreateTaskRequest,
        team: Option<&ah_local_db::TeamId>,
        task_id: &str,
    ) -> anyhow::Result<Vec<String>> {
        self.create_sessions_bound(request, team, Some(task_id)).await
    }

    async fn insert_session(
        &self,
        session: InternalSession,
        task_id: Option<String>,
        launch_params: Option<TaskLaunchParamsRecord>,
    ) -> anyhow::Result<()> {
        self.insert_session_for_team(session, task_id, launch_params, None).await
    }

    async fn insert_session_for_team(
        &self,
        session: InternalSession,
        task_id: Option<String>,
        launch_params: Option<TaskLaunchParamsRecord>,
        team: Option<&ah_local_db::TeamId>,
    ) -> anyhow::Result<()> {
        let session_id = session.session.id.clone();
        let record = Self::record_for_insert(&session, task_id.clone())?;

        // The cache is published before the row commits (see `list_sessions`),
        // so an insert that fails from here on takes it back out: a caller
        // that answered with an error — a branch whose rollback deletes the
        // workspace the session names — must leave no session behind.
        let uncommitted =
            UncommittedSessionCache::new(self, &session_id, session.session.org_id.as_deref());
        self.session_team_ids.write().await.insert(
            session_id.clone(),
            team.map(|team| team.as_str().to_string()),
        );
        if let Some(task_id) = task_id.as_ref() {
            self.session_task_ids.write().await.insert(session_id.clone(), task_id.clone());
        }
        {
            let mut sessions = self.sessions.write().await;
            self.deleted_sessions.write().await.remove(&session_id);
            sessions.insert(session_id.clone(), session.clone());
        }
        let result = self
            .persist_inserted_session(&session, &session_id, &record, launch_params, team)
            .await;
        match result {
            Ok(()) => {
                uncommitted.committed();
                self.lifecycle.internal_session_created(
                    &session,
                    Some(team.map(|team| team.as_str().to_string())),
                );
                self.record_session_git(&session.session).await;
                Ok(())
            }
            Err(error) => {
                uncommitted.forget().await;
                Err(error)
            }
        }
    }

    async fn cache_persisted_session(
        &self,
        session: InternalSession,
        task_id: Option<String>,
    ) -> anyhow::Result<()> {
        self.cache_persisted_session_for_team(session, task_id, None).await
    }

    async fn cache_persisted_session_for_team(
        &self,
        session: InternalSession,
        task_id: Option<String>,
        team: Option<&ah_local_db::TeamId>,
    ) -> anyhow::Result<()> {
        let session_id = session.session.id.clone();
        self.session_team_ids.write().await.insert(
            session_id.clone(),
            team.map(|team| team.as_str().to_string()),
        );
        if let Some(task_id) = task_id {
            self.session_task_ids.write().await.insert(session_id.clone(), task_id);
        }
        {
            let mut sessions = self.sessions.write().await;
            self.deleted_sessions.write().await.remove(&session_id);
            sessions.insert(session_id.clone(), session.clone());
        }

        let (tx, _) = broadcast::channel(128);
        for (idx, event) in session.events.iter().enumerate() {
            let _ = tx.send(event.clone());
            self.persist_event_to_sqlite(&session_id, event).await?;
            self.write_event_to_ahr_and_index(&session_id, event, idx as u32).await;
        }
        self.broadcasters.write().await.insert(session_id.clone(), tx);
        self.events.write().await.insert(session_id.clone(), session.events.clone());
        self.publish_initial_events_to_topic(&session_id, &session.events).await;
        self.lifecycle
            .internal_session_created(&session, Some(team.map(|team| team.as_str().to_string())));
        Ok(())
    }

    async fn cache_remotely_placed_session_for_team(
        &self,
        session: InternalSession,
        task_id: Option<String>,
        team: Option<&ah_local_db::TeamId>,
    ) -> anyhow::Result<()> {
        // Mark first: the local executor lists the cache, and must find the
        // mark for every placed session it can see.
        self.remotely_placed_session_ids
            .write()
            .await
            .insert(session.session.id.clone());
        self.cache_persisted_session_for_team(session, task_id, team).await
    }

    async fn associate_session_with_task(
        &self,
        session_id: &str,
        task_id: &str,
    ) -> anyhow::Result<()> {
        self.session_task_ids
            .write()
            .await
            .insert(session_id.to_string(), task_id.to_string());
        Ok(())
    }

    async fn get_session(&self, session_id: &str) -> anyhow::Result<Option<InternalSession>> {
        // Check in-memory cache first - this preserves fields not stored in DB
        // (e.g., working_copy_mode which becomes snapshot_provider).
        let cache = self.sessions.read().await;
        tracing::debug!(
            session_id = %session_id,
            cache_size = cache.len(),
            "get_session: checking cache"
        );

        if let Some(cached_session) = cache.get(session_id).cloned() {
            let snapshot_provider = &cached_session.session.workspace.snapshot_provider;
            tracing::debug!(
                session_id = %session_id,
                snapshot_provider = %snapshot_provider,
                "get_session: CACHE HIT"
            );
            drop(cache);
            let tenant = self
                .tenant_context_for_session_record(session_id, Some(&cached_session))
                .await?;
            return Ok(Some(
                self.refresh_cached_session_from_db(session_id, cached_session, &tenant).await?,
            ));
        }
        drop(cache);

        tracing::debug!(
            session_id = %session_id,
            "get_session: CACHE MISS - falling back to DB"
        );

        // Fall back to database for sessions created before this server instance.
        let tenant = self.tenant_context_for_session_record(session_id, None).await?;
        if let Some(internal_session) =
            self.load_persisted_session_from_db(session_id, &tenant).await?
        {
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
        org_id: &str,
        allow_unscoped: bool,
    ) -> anyhow::Result<Option<InternalSession>> {
        let cache = self.sessions.read().await;
        if let Some(cached_session) = cache.get(session_id).cloned() {
            if session_matches_tenant(&cached_session.session, org_id, allow_unscoped) {
                drop(cache);
                let tenant = Self::tenant_context(org_id)?;
                let mut refreshed = self
                    .refresh_cached_session_from_db(session_id, cached_session, &tenant)
                    .await?;
                if !allow_unscoped {
                    refreshed.session.org_id = Some(org_id.to_string());
                }
                return Ok(Some(refreshed));
            }
        }
        drop(cache);

        let tenant = Self::tenant_context(org_id)?;
        let Some(mut internal_session) =
            self.load_persisted_session_from_db(session_id, &tenant).await?
        else {
            return Ok(None);
        };
        internal_session.session.org_id = Some(org_id.to_string());
        Ok(Some(internal_session))
    }

    /// Only a session in this store's cache can be held without a row (the
    /// cache-before-DB window), so only the cached ones that match the
    /// organization are asked about, through the full check, which fails
    /// closed as it does for one session. The others cost no query.
    async fn unpersisted_sessions_for_tenant(
        &self,
        session_ids: &[&str],
        org_id: &str,
        allow_unscoped: bool,
    ) -> anyhow::Result<HashSet<String>> {
        let cached: Vec<&str> = {
            let cache = self.sessions.read().await;
            session_ids
                .iter()
                .copied()
                .filter(|id| {
                    cache.get(*id).is_some_and(|cached| {
                        session_matches_tenant(&cached.session, org_id, allow_unscoped)
                    })
                })
                .collect()
        };
        let mut held = HashSet::new();
        for session_id in cached {
            if self
                .session_team_scope_for_tenant(session_id, org_id, allow_unscoped)
                .await?
                .is_some()
            {
                held.insert(session_id.to_string());
            }
        }
        Ok(held)
    }

    async fn session_team_scope_for_tenant(
        &self,
        session_id: &str,
        org_id: &str,
        allow_unscoped: bool,
    ) -> anyhow::Result<Option<Option<String>>> {
        let Some(_) = self.get_session_for_tenant(session_id, org_id, allow_unscoped).await? else {
            return Ok(None);
        };

        let tenant = Self::tenant_context(org_id)?;
        let durable_store = self.db_session_store(&tenant);
        if let Some(scope) = durable_store.team_scope(session_id).await? {
            return Ok(Some(scope));
        }

        // Cache-before-DB window: outer absence is not org-level. It indicates
        // a legacy/unknown cache publisher, so return an authorization error
        // instead of collapsing it into the public `None = missing session`
        // state. The middleware maps this to a fail-closed 500 and never lets
        // the by-id handler read an ambiguously-owned cache row.
        self.session_team_ids
            .read()
            .await
            .get(session_id)
            .cloned()
            .map(Some)
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "cached session {session_id} has no authoritative owning-team metadata"
                )
            })
    }

    async fn publish_recorder_terminal_status(
        &self,
        session_id: &str,
        status: SessionStatus,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(
            status.is_terminal(),
            "recorder publication requires terminal status"
        );
        let snapshot = self
            .get_session(session_id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("unknown session {session_id}"))?;
        if snapshot.session.status.is_terminal() {
            return Ok(());
        }
        let tenant = self.tenant_context_for_session_record(session_id, Some(&snapshot)).await?;
        let previous_status = snapshot.session.status.clone();
        let mut terminal = snapshot.session;
        terminal.status = recorder_terminal_status_over(&previous_status, status.clone());
        self.record_session_git(&terminal).await;
        let ended_at = Utc::now();
        // The status the row now reads: the store keeps an operator's stop in
        // progress over a recorder's `interrupted`
        // (`ah_local_db::SessionStore::publish_terminal_status_returning`).
        let written = self
            .db_session_store(&tenant)
            .publish_terminal_status_returning(
                session_id,
                &Self::session_status_to_string(status.clone()),
                &ended_at.to_rfc3339(),
            )
            .await?;
        if let Some(written) = written {
            let status = Self::string_to_session_status(&written);
            log_terminal_transition(session_id, Some(&previous_status), &status);
            let mut published = terminal;
            published.status = status.clone();
            published.ended_at = Some(ended_at);
            if let Some(cached) = self.sessions.write().await.get_mut(session_id) {
                cached.session.status = status;
                cached.session.ended_at = Some(ended_at);
                cached.touch();
                published = cached.session.clone();
            }
            let team = self.lifecycle_team_scope(session_id).await;
            self.lifecycle.session_updated(&published, Some(&previous_status), team);
        }
        Ok(())
    }

    /// [`SessionStore::transition_session_status`] as one conditional
    /// `UPDATE` of the durable row (`ah_local_db::SessionStore::compare_and_set_status`),
    /// then the cached copy and the status event. A writer that changed the
    /// status between the read and the update makes it a no-op.
    async fn transition_session_status(
        &self,
        session_id: &str,
        from: &[SessionStatus],
        to: SessionStatus,
    ) -> anyhow::Result<bool> {
        if from.is_empty() || self.deleted_sessions.read().await.contains(session_id) {
            return Ok(false);
        }
        let Some(current) = self.get_session(session_id).await? else {
            return Ok(false);
        };
        let tenant = self.tenant_context_for_session_record(session_id, Some(&current)).await?;
        let expected: Vec<String> = from
            .iter()
            .map(|status| Self::session_status_to_string(status.clone()))
            .collect();
        let expected: Vec<&str> = expected.iter().map(String::as_str).collect();
        let moved = self
            .db_session_store(&tenant)
            .compare_and_set_status(
                session_id,
                &expected,
                &Self::session_status_to_string(to.clone()),
            )
            .await?;
        if !moved {
            return Ok(false);
        }
        self.wait_state_status_changed(session_id, to.clone()).await;
        let updated = {
            let mut sessions = self.sessions.write().await;
            sessions.get_mut(session_id).map(|session| {
                let previous = session.session.status.clone();
                session.session.status = to.clone();
                session.touch();
                (session.session.clone(), previous)
            })
        };
        if let Some((session, previous)) = updated {
            log_terminal_transition(session_id, Some(&previous), &session.status);
            let team = self.lifecycle_team_scope(session_id).await;
            self.lifecycle.session_updated(&session, Some(&previous), team);
        }
        self.push_event(
            session_id,
            SessionEvent::status(to, Utc::now().timestamp_millis() as u64),
        )
        .await?;
        Ok(true)
    }

    async fn update_session(
        &self,
        session_id: &str,
        session: &InternalSession,
    ) -> anyhow::Result<()> {
        // Every persisted write is a mutation, so stamp `updated_at` here: this
        // is the single choke point that all status transitions, workspace
        // metadata edits and executor progress updates funnel through.
        if self.deleted_sessions.read().await.contains(session_id) {
            return Ok(());
        }
        self.record_session_git(&session.session).await;
        let mut stamped = session.clone();
        stamped.touch();
        let session = &stamped;
        let tenant = self.tenant_context_for_session_record(session_id, Some(session)).await?;
        let record = Self::internal_session_to_record(session)?;
        // `InternalSession` does not carry its task binding. The cache-side
        // index is published before the session cache and durable row, so it is
        // the authority during that create window. Capture it before touching
        // the database: an executor may advance the cached session while the
        // insert transaction is still pending.
        let cached_task_id = self.session_task_ids.read().await.get(session_id).cloned();

        // Update the in-memory cache — unless the session has been deleted, in
        // which case this is a late write from a copy taken before the delete
        // and must not bring the session back (see `deleted_sessions`).
        let previous_status = {
            let mut sessions = self.sessions.write().await;
            if self.deleted_sessions.read().await.contains(session_id) {
                tracing::debug!(
                    session_id = %session_id,
                    status = %session.session.status,
                    "Ignoring a lifecycle update for a deleted session"
                );
                return Ok(());
            }
            let previous = sessions.get(session_id).map(|existing| existing.session.status.clone());
            sessions.insert(session_id.to_string(), session.clone());
            previous
        };
        log_terminal_transition(
            session_id,
            previous_status.as_ref(),
            &session.session.status,
        );

        {
            let session_store = self.db_session_store(&tenant);
            let mut record = record;
            if let Some(existing) = session_store.get(session_id).await? {
                // A committed non-null binding remains authoritative, including
                // after a legitimate reassignment. A null binding can be the
                // result of the cache-before-database race: an update observes
                // no row, waits behind the insert, then writes a task-less
                // projection over the inserted row. Recover that missing value
                // from the server-owned cache index instead of permanently
                // detaching the running session from its task.
                record.task_id = existing.task_id.or_else(|| cached_task_id.clone());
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
                // "This projection names no parent" must not erase a parent
                // the spawn already recorded. Asked through the shared type
                // rather than by comparing the column to the literal `"[]"`,
                // because a detached session is now written as a NULL column and
                // the literal comparison silently stopped matching it.
                if ah_local_db::SpawnParentage::decode(record.parent_session_ids.as_deref())
                    == ah_local_db::SpawnParentage::Detached
                {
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
                if record.agentharborfs_branch_id.is_none() {
                    record.agentharborfs_branch_id = existing.agentharborfs_branch_id;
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
                // A lifecycle update is often written from a copy of the
                // session read before a concurrent `PATCH` changed its
                // priority. The priority is changed only through
                // `set_session_priority`, so the stored level is kept here.
                record.priority = existing.priority;
            } else {
                // `update` affects no rows in this branch, but carrying the
                // binding closes the read-before-insert TOCTOU when the insert
                // commits before the UPDATE obtains its connection.
                record.task_id = cached_task_id;
            }
            session_store.update(&record).await?;
        }
        self.wait_state_status_changed(session_id, session.session.status.clone()).await;
        let team = self.lifecycle_team_scope(session_id).await;
        self.lifecycle.internal_session_updated(session, previous_status.as_ref(), team);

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

    /// Write the priority alone, to the durable row and to the cached copy.
    ///
    /// Not the default read-modify-write: lifecycle writers hold copies of the
    /// session across awaits, and `update_session` keeps the stored priority
    /// so that none of them can revert a change made here in the meantime.
    async fn set_session_priority(
        &self,
        session_id: &str,
        priority: ah_domain_types::SessionPriority,
    ) -> anyhow::Result<Option<ah_domain_types::SessionPriority>> {
        let Some(current) = self.get_session(session_id).await? else {
            return Ok(None);
        };
        let previous = current.session.priority;
        let tenant = self.tenant_context_for_session_record(session_id, Some(&current)).await?;
        let persisted =
            self.db_session_store(&tenant).update_priority(session_id, priority).await?;
        let cached = {
            let mut sessions = self.sessions.write().await;
            match sessions.get_mut(session_id) {
                Some(session) => {
                    session.session.priority = priority;
                    session.touch();
                    true
                }
                None => false,
            }
        };
        // The only session write that bypasses `update_session` and the
        // lifecycle journal: the roster's copy of the row is told here.
        crate::roster::priority_changed(&self.active_sessions, session_id, priority);
        if !persisted && !cached {
            // Resolved by `get_session` but held by neither: nothing exists
            // that could carry the new level, and saying it changed would be
            // a lie the next read exposes.
            return Ok(None);
        }
        Ok(Some(previous))
    }

    async fn session_llm_credential(
        &self,
        session_id: &str,
    ) -> Result<Option<zeroize::Zeroizing<String>>, String> {
        let Some(credentials) = self.session_credentials.clone() else {
            return Ok(None);
        };
        let id = session_id.to_string();
        tokio::task::spawn_blocking(move || credentials.load(&id))
            .await
            .map_err(|error| format!("reading the vault failed: {error}"))?
            .map(Some)
    }

    async fn check_one_off_key_can_be_held(
        &self,
        request: &CreateTaskRequest,
    ) -> Result<(), crate::session_credentials::VaultLocked> {
        match (
            self.session_credentials.as_ref(),
            crate::session_credentials::one_off_key(request),
        ) {
            (Some(credentials), Some(_)) => {
                crate::session_credentials::check_one_off_key_can_be_held(credentials).await
            }
            _ => Ok(()),
        }
    }

    async fn forget_session_llm_credential(&self, session_id: &str) {
        let Some(credentials) = self.session_credentials.clone() else {
            return;
        };
        let id = session_id.to_string();
        if let Err(error) = tokio::task::spawn_blocking(move || {
            crate::session_credentials::forget_logged(credentials.as_ref(), &id);
        })
        .await
        {
            warn!(session_id = %session_id, %error, "removing the session's LLM credential failed");
        }
    }

    async fn session_llm_credential_reference(&self, session_id: &str) -> Option<String> {
        let credentials = self.session_credentials.clone()?;
        let id = session_id.to_string();
        // Whether the entry exists, read without unlocking the vault. One
        // that cannot be told is recorded as none: recovery then reports the
        // missing credential (§3.1 rule 3) rather than following a reference
        // that may name nothing.
        match tokio::task::spawn_blocking(move || credentials.holds(&id)).await {
            Ok(Ok(true)) => Some(crate::session_credentials::session_credential_reference(
                session_id,
            )),
            Ok(Ok(false)) => None,
            Ok(Err(reason)) => {
                warn!(
                    session_id = %session_id,
                    %reason,
                    "could not tell whether the vault holds the session's LLM credential; its \
                     launch records no reference to it"
                );
                None
            }
            Err(error) => {
                warn!(
                    session_id = %session_id,
                    %error,
                    "looking up the session's LLM credential in the vault failed; its launch \
                     records no reference to it"
                );
                None
            }
        }
    }

    async fn delete_session(&self, session_id: &str) -> anyhow::Result<()> {
        // The last state of a session this store has not cached (a direct
        // session, whose registrations write only its row; any session after
        // a restart), read before it is deleted, so `session_removed`
        // carries it, its origin included (FES-AREQ9, FES-AREQ10). Without
        // it the journal announces only a session it published itself. A
        // failed read only leaves the removal to the fallback.
        let persisted_last = if self.sessions.read().await.contains_key(session_id) {
            None
        } else {
            self.get_session(session_id).await.unwrap_or_else(|error| {
                debug!(
                    session_id = %session_id,
                    "reading a deleted session's last state failed: {error:#}"
                );
                None
            })
        };
        // An event appended after this point is dropped (see
        // `append_and_broadcast_event`); one in flight finishes first, under
        // the same lock, so it is deleted with the rest.
        let append_lock = self.event_append_lock(session_id).await;
        let _append_guard = append_lock.lock().await;
        let removed_session = {
            let mut sessions = self.sessions.write().await;
            self.deleted_sessions.write().await.insert(session_id.to_string());
            sessions.remove(session_id).or(persisted_last)
        };
        self.session_task_ids.write().await.remove(session_id);
        let removed_team = self.session_team_ids.write().await.remove(session_id);
        self.remotely_placed_session_ids.write().await.remove(session_id);
        self.broadcasters.write().await.remove(session_id);
        self.active_sessions.remove(session_id);
        self.events.write().await.remove(session_id);
        self.observed_timelines.write().await.remove(session_id);
        self.parent_registry.write().await.retain(|child_id, parent_ids| {
            parent_ids.remove(session_id);
            child_id != session_id && !parent_ids.is_empty()
        });

        let deleted = async {
            let tenant = self
                .tenant_context_for_session_record(session_id, removed_session.as_ref())
                .await?;
            // Deletes its row and its stored events in one transaction, and
            // on a server that keeps it, records the deletion durably.
            if self.recorded_deletions.is_some() {
                self.db_session_store(&tenant).delete_and_record(session_id).await?;
            } else {
                self.db_session_store(&tenant).delete(session_id).await?;
            }
            anyhow::Ok(tenant)
        }
        .await;
        let tenant = match deleted {
            Ok(tenant) => tenant,
            Err(error) => {
                // The session is still there: it takes events again, or its
                // stream would silently stop while it lives on.
                self.deleted_sessions.write().await.remove(session_id);
                return Err(error);
            }
        };
        if let Some(recorded) = &self.recorded_deletions {
            recorded
                .write()
                .unwrap_or_else(|poison| poison.into_inner())
                .insert(session_id.to_string());
        }
        if self.wait_state_hook.is_some() {
            if let Err(error) = crate::wait_state::delete(self.db.pool(), session_id).await {
                warn!(session_id = %session_id, "deleting the wait-state row failed: {error:#}");
            }
        }
        self.lifecycle.session_removed(
            session_id,
            removed_session.as_ref().map(|removed| &removed.session),
            Some(tenant.org_id().as_str().to_string()),
            removed_team,
        );
        Ok(())
    }

    async fn list_sessions(&self, filters: &FilterQuery) -> anyhow::Result<Vec<Session>> {
        // IMPORTANT: Merge in-memory cache with persisted rows to avoid the create_session race
        // while still making the SQLite lifecycle row authoritative once it exists.
        //
        // Race condition: create_session() caches the session BEFORE inserting to DB.
        // If the executor's poll loop calls list_sessions() between these two operations,
        // reading only from DB would miss newly created sessions that are already in cache.
        let cached_sessions = self.cached_sessions_by_id().await;

        // When filtering by task_id, first get the set of session IDs belonging to
        // that task from the DB, then restrict both cache and DB lookups to that set.
        let tenant = ah_local_db::TenantContext::default();
        let session_store = self.db_session_store(&tenant);

        let session_records = if let Some(ref task_id) = filters.task_id {
            session_store.list_by_task(&ah_local_db::TaskId(task_id.clone())).await?
        } else {
            session_store.list().await?
        };
        let task_session_ids = filters.task_id.as_ref().map(|_| {
            session_records
                .iter()
                .map(|record| record.id.clone())
                .collect::<std::collections::HashSet<_>>()
        });

        let mut sessions_map =
            self.merge_persisted_records_over_cache(session_records, &tenant, None).await?;
        let cached_team_scopes = self.session_team_ids.read().await.clone();
        Self::add_cached_sessions_not_in_db(
            &mut sessions_map,
            cached_sessions,
            &cached_team_scopes,
            task_session_ids.as_ref(),
            None,
            None,
            true,
        );

        let mut sessions: Vec<Session> = sessions_map.into_values().collect();
        Self::apply_session_filters(&mut sessions, filters);

        Ok(sessions)
    }

    async fn list_sessions_for_tenant(
        &self,
        filters: &FilterQuery,
        org_id: &str,
        allow_unscoped: bool,
    ) -> anyhow::Result<Vec<Session>> {
        // The org-level view is the team-aware query with no active team.
        self.list_sessions_for_team(filters, org_id, None, allow_unscoped).await
    }

    async fn list_sessions_for_team(
        &self,
        filters: &FilterQuery,
        org_id: &str,
        team: Option<&str>,
        allow_unscoped: bool,
    ) -> anyhow::Result<Vec<Session>> {
        let tenant = Self::tenant_context(org_id)?;
        // Org-Team OT4: refine the backing store to the active team so `list`
        // returns the team's rows plus org-level (team_id IS NULL) rows. An
        // invalid team id is treated as org-level (fail-open to org, never a
        // cross-org scope — org isolation is enforced by the tenant context).
        let active_team = team.and_then(|t| ah_local_db::TeamId::new(t).ok());
        let session_store = self.db_session_store(&tenant).with_team(active_team);
        let mut cache_only_sessions = self.cache_only_sessions(&tenant).await?;
        if let Some(task_id) = filters.task_id.as_deref() {
            let cache_only_task_ids = self.session_task_ids.read().await;
            cache_only_sessions.retain(|session_id, _| {
                cache_only_task_ids.get(session_id).is_some_and(|cached| cached == task_id)
            });
        }

        // Query all persisted rows in scope, then apply the status filter after
        // merging. Otherwise a stale cached Running status can survive a
        // `?status=running` query even when SQLite has already marked it terminal.
        let session_records = if let Some(ref task_id) = filters.task_id {
            // `SessionStore::list_by_task` is the historical tenant-only lookup.
            // Use the database-native filtered list here so the active-team
            // predicate remains authoritative for the full (unbounded) REST
            // path just as it is for the bounded prefix path below.
            session_store
                .list_filtered_prefix(
                    &SessionListFilter {
                        task_id: Some(task_id.clone()),
                        ..SessionListFilter::default()
                    },
                    None,
                )
                .await?
                .records
        } else {
            session_store.list().await?
        };
        let mut sessions_map = self
            .merge_persisted_records_over_cache(session_records, &tenant, Some(org_id))
            .await?;
        let cached_team_scopes = self.session_team_ids.read().await.clone();
        Self::add_cached_sessions_not_in_db(
            &mut sessions_map,
            cache_only_sessions,
            &cached_team_scopes,
            None,
            Some(org_id),
            team,
            allow_unscoped,
        );

        let mut sessions: Vec<Session> = sessions_map.into_values().collect();
        Self::apply_session_filters(&mut sessions, filters);
        Ok(sessions)
    }

    async fn sessions_by_ids_for_team(
        &self,
        session_ids: &[String],
        filters: &FilterQuery,
        org_id: &str,
        team: Option<&str>,
        allow_unscoped: bool,
    ) -> anyhow::Result<Vec<Session>> {
        if session_ids.is_empty() {
            return Ok(Vec::new());
        }
        // A task filter is answered by the listing's own task query, which
        // this narrower read does not repeat.
        if filters.task_id.is_some() {
            let wanted = session_ids.iter().map(String::as_str).collect::<HashSet<_>>();
            let mut sessions =
                self.list_sessions_for_team(filters, org_id, team, allow_unscoped).await?;
            sessions.retain(|session| wanted.contains(session.id.as_str()));
            return Ok(sessions);
        }
        // The same scope and merge as `list_sessions_for_team`, over the
        // named rows only.
        let tenant = Self::tenant_context(org_id)?;
        let active_team = team.and_then(|t| ah_local_db::TeamId::new(t).ok());
        let session_store = self.db_session_store(&tenant).with_team(active_team);
        let cached_sessions =
            self.sessions.read().await.copies_of(session_ids.iter().map(String::as_str));
        let cached_ids = cached_sessions.keys().cloned().collect::<Vec<_>>();
        let persisted_cached_ids = self.db_session_store(&tenant).existing_ids(&cached_ids).await?;
        let cache_only_sessions = cached_sessions
            .into_iter()
            .filter(|(session_id, _)| !persisted_cached_ids.contains(session_id))
            .collect::<HashMap<_, _>>();
        let session_records = session_store.list_by_ids(session_ids).await?;
        let mut sessions_map = self
            .merge_persisted_records_over_cache(session_records, &tenant, Some(org_id))
            .await?;
        let cached_team_scopes = self.session_team_ids.read().await.clone();
        Self::add_cached_sessions_not_in_db(
            &mut sessions_map,
            cache_only_sessions,
            &cached_team_scopes,
            None,
            Some(org_id),
            team,
            allow_unscoped,
        );
        let mut sessions: Vec<Session> = sessions_map.into_values().collect();
        Self::apply_session_filters(&mut sessions, filters);
        Ok(sessions)
    }

    fn wait_state_stream(&self) -> Option<crate::wait_state::Stream> {
        self.wait_state_hook.as_ref()?;
        Some(if self.sql_wait_state_hook().is_some() {
            crate::wait_state::Stream::Store
        } else {
            crate::wait_state::Stream::Recording
        })
    }

    async fn list_session_prefix_for_team(
        &self,
        filters: &FilterQuery,
        org_id: &str,
        team: Option<&str>,
        allow_unscoped: bool,
        prefix_limit: Option<usize>,
    ) -> anyhow::Result<SessionListSnapshot> {
        if filters.org_id.as_deref().is_some_and(|filter_org_id| filter_org_id != org_id) {
            return Ok(SessionListSnapshot {
                sessions: Vec::new(),
                total: 0,
                persisted_agent_config_states: HashMap::new(),
            });
        }
        let tenant = Self::tenant_context(org_id)?;
        let active_team = team.and_then(|team| ah_local_db::TeamId::new(team).ok());
        let session_store = self.db_session_store(&tenant).with_team(active_team);
        let cached_team_scopes = self.session_team_ids.read().await.clone();
        let cache_only_sessions = self.cache_only_sessions(&tenant).await?;
        let cache_only_task_ids = self.session_task_ids.read().await;
        let cache_only_sessions = if let Some(task_id) = filters.task_id.as_deref() {
            cache_only_sessions
                .into_iter()
                .filter(|(session_id, _)| {
                    cache_only_task_ids.get(session_id).is_some_and(|cached| cached == task_id)
                })
                .collect()
        } else {
            cache_only_sessions
        };
        drop(cache_only_task_ids);

        // Agent software lives in serialized agent_config, so that uncommon
        // filter retains full decoding. Status/project/task are native columns
        // and remain eligible for the bounded production path.
        let mut db_filter = SessionListFilter {
            status: filters.status.clone(),
            project_id: filters.project_id.clone(),
            task_id: filters.task_id.clone(),
            ..SessionListFilter::default()
        };
        // Handle, manager and parent are evaluated in SQL too, so a filtered
        // page costs its matches, not the table.
        crate::session_list_filters::store_filter(filters, &mut db_filter);
        // A keyset page reads the index from the cursor on; the count is the
        // whole list's.
        let cursor = list_cursor(filters)?;
        db_filter.after = cursor.as_ref().map(crate::session_list_cursor::Cursor::store_key);
        let persisted_limit = filters.agent.is_none().then_some(prefix_limit).flatten();
        // The store's read and the decoding of every row it returns (each
        // `AnyRow` into a `SessionRecord`), off the async worker (production
        // 0.6.18 HF-list-prefix): a status-filtered list reads every row of
        // the store, and decoding them on the worker held it for about a
        // third of the list's time (0.5-0.7 s over 20,000 rows; the GET
        // /api/v1/sessions handler was the top blocked-worker unit after a
        // start). The read runs to completion on a blocking-pool thread
        // (`Handle::block_on` there), so no async worker waits on it.
        let page = {
            let filter = db_filter.clone();
            let runtime = tokio::runtime::Handle::current();
            crate::handlers::sessions::off_worker(move || {
                runtime.block_on(session_store.list_filtered_prefix(&filter, persisted_limit))
            })
            .await??
        };
        let page_total = page.total;
        // Per row, off the async worker (production 0.6.18 HF6): a
        // status-filtered list holds every row of the store.
        let (page_record_ids, persisted_agent_config_states, records) =
            crate::handlers::sessions::off_worker(move || {
                let page_record_ids =
                    page.records.iter().map(|record| record.id.clone()).collect::<HashSet<_>>();
                let persisted_agent_config_states = page
                    .records
                    .iter()
                    .map(|record| {
                        let state =
                            PersistedAgentConfigState::from_raw(record.agent_config.as_deref());
                        state.report_if_invalid(&record.id);
                        (record.id.clone(), state)
                    })
                    .collect::<HashMap<_, _>>();
                (page_record_ids, persisted_agent_config_states, page.records)
            })
            .await?;
        let mut sessions_map =
            self.merge_persisted_records_over_cache(records, &tenant, Some(org_id)).await?;
        Self::add_cached_sessions_not_in_db(
            &mut sessions_map,
            cache_only_sessions,
            &cached_team_scopes,
            None,
            Some(org_id),
            team,
            allow_unscoped,
        );

        // The filters, the sort, the count and the cut over the whole list:
        // off the async worker (production 0.6.18 HF6).
        let filters = filters.clone();
        let (sessions, total, persisted_agent_config_states) =
            crate::handlers::sessions::off_worker(move || {
                let mut persisted_agent_config_states = persisted_agent_config_states;
                let mut sessions = sessions_map.into_values().collect::<Vec<_>>();
                Self::apply_session_filters(&mut sessions, &filters);
                sort_sessions_newest_first(&mut sessions);

                let total = if filters.agent.is_some() {
                    sessions.len()
                } else {
                    session_prefix_total(
                        page_total,
                        &page_record_ids,
                        sessions.iter().map(|session| session.id.as_str()),
                    )
                };
                // The sessions only in memory are cut at the cursor as the rows
                // were, after they are counted.
                if let Some(cursor) = cursor.as_ref() {
                    sessions.retain(|session| cursor.precedes(session));
                }
                if let Some(prefix_limit) = prefix_limit {
                    sessions.truncate(prefix_limit);
                }
                let listed_ids =
                    sessions.iter().map(|session| session.id.as_str()).collect::<HashSet<_>>();
                persisted_agent_config_states
                    .retain(|session_id, _| listed_ids.contains(session_id.as_str()));
                (sessions, total, persisted_agent_config_states)
            })
            .await?;

        Ok(SessionListSnapshot {
            sessions,
            total,
            persisted_agent_config_states,
        })
    }

    async fn existing_session_ids_for_team(
        &self,
        session_ids: &[String],
        org_id: &str,
        team: Option<&str>,
        allow_unscoped: bool,
    ) -> anyhow::Result<HashSet<String>> {
        if session_ids.is_empty() {
            return Ok(HashSet::new());
        }
        let tenant = Self::tenant_context(org_id)?;
        let active_team = team.and_then(|team| ah_local_db::TeamId::new(team).ok());
        let mut existing = self
            .db_session_store(&tenant)
            .with_team(active_team)
            .existing_ids(session_ids)
            .await?;
        let candidates = session_ids.iter().map(String::as_str).collect::<HashSet<_>>();
        let cached_team_scopes = self.session_team_ids.read().await.clone();
        for (session_id, internal) in self.sessions.read().await.iter() {
            if candidates.contains(session_id.as_str())
                && session_matches_tenant(&internal.session, org_id, allow_unscoped)
                && team.is_none_or(|selected_team| {
                    matches!(
                        cached_team_scopes.get(session_id),
                        Some(Some(owning_team)) if owning_team == selected_team
                    ) || matches!(cached_team_scopes.get(session_id), Some(None))
                })
            {
                existing.insert(session_id.clone());
            }
        }
        Ok(existing)
    }

    async fn session_ids_by_task_for_team(
        &self,
        task_ids: &[String],
        org_id: &str,
        team: Option<&str>,
        allow_unscoped: bool,
    ) -> anyhow::Result<HashMap<String, HashSet<String>>> {
        let task_ids = task_ids.iter().map(String::as_str).collect::<HashSet<_>>();
        let bindings = self.session_task_ids.read().await;
        let candidates = bindings
            .iter()
            .filter(|(_, task_id)| task_ids.contains(task_id.as_str()))
            .map(|(session_id, task_id)| (session_id.clone(), task_id.clone()))
            .collect::<Vec<_>>();
        drop(bindings);

        let tenant = Self::tenant_context(org_id)?;
        let active_team = team.and_then(|team| ah_local_db::TeamId::new(team).ok());
        let durable = self
            .db_session_store(&tenant)
            .with_team(active_team)
            .list()
            .await?
            .into_iter()
            .map(|record| (record.id.clone(), record))
            .collect::<HashMap<_, _>>();
        // Cache publication records the team scope before the session row.
        // Snapshot each map independently in that order so this read path
        // cannot invert the writer's lock order or retain either guard while
        // evaluating task bindings.
        let cached_team_scopes = self.session_team_ids.read().await.clone();
        let cached = self
            .sessions
            .read()
            .await
            .copies_of(candidates.iter().map(|(session_id, _)| session_id.as_str()));
        let mut by_task = HashMap::<String, HashSet<String>>::new();
        for (session_id, task_id) in candidates {
            let durable_binding_matches = durable
                .get(&session_id)
                .is_some_and(|record| record.task_id.as_deref() == Some(task_id.as_str()));
            let cache_only_binding_matches = !durable.contains_key(&session_id)
                && cached.get(&session_id).is_some_and(|internal| {
                    session_matches_tenant(&internal.session, org_id, allow_unscoped)
                        && team.is_none_or(|selected_team| {
                            matches!(
                                cached_team_scopes.get(&session_id),
                                Some(Some(owning_team)) if owning_team == selected_team
                            ) || matches!(cached_team_scopes.get(&session_id), Some(None))
                        })
                });
            if durable_binding_matches || cache_only_binding_matches {
                by_task.entry(task_id).or_default().insert(session_id);
            }
        }
        Ok(by_task)
    }

    async fn add_session_event(&self, session_id: &str, event: SessionEvent) -> anyhow::Result<()> {
        let event = self.with_session_account(session_id, event).await;
        // FM2 Spec Changes record 20: the recording carries the session's
        // account handoff, written at start and whenever it changes
        // (`ah_rest_api_contract::AccountHandoffRefresh`).
        let refresh = ah_rest_api_contract::AccountHandoffRefresh::of(&event);
        if refresh == ah_rest_api_contract::AccountHandoffRefresh::Before {
            self.record_account_handoff(session_id).await;
        }
        self.push_event(session_id, event.clone()).await?;
        match refresh {
            ah_rest_api_contract::AccountHandoffRefresh::After => {
                self.record_account_handoff(session_id).await;
            }
            ah_rest_api_contract::AccountHandoffRefresh::Forget => {
                self.forget_account_handoff(session_id)
            }
            ah_rest_api_contract::AccountHandoffRefresh::Before
            | ah_rest_api_contract::AccountHandoffRefresh::None => {}
        }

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
                    match auto_snapshot::create_snapshot(
                        &session.session,
                        session.creator(),
                        &event_clone,
                    )
                    .await
                    {
                        Ok(_diff_event) => {
                            // Snapshot created successfully. diff_event is not broadcasted
                            // because we can't access the session store from the background task.
                        }
                        Err(err) => {
                            // `{:#}` rather than `%err`; see `add_session_event`.
                            warn!(error = format!("{err:#}"), "auto snapshot creation failed");
                        }
                    }
                });
            }
        }

        Ok(())
    }

    async fn add_session_log(&self, session_id: &str, log: LogEntry) -> anyhow::Result<()> {
        let timestamp = log.ts.timestamp_millis() as u64;
        let level = map_log_level(log.level.clone());
        let message = log.message.clone();
        {
            let mut sessions = self.sessions.write().await;
            if let Some(session) = sessions.get_mut(session_id) {
                session.logs.push(log);
                session.touch();
            }
        }
        self.push_event(
            session_id,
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
        Ok(sessions.get(session_id).map(|session| session.logs.clone()).unwrap_or_default())
    }

    fn pages_store_events(&self) -> bool {
        self.event_storage_policy.writes_to_sqlite()
    }

    async fn get_session_events_between(
        &self,
        session_id: &str,
        after: i64,
        through: Option<i64>,
        limit: Option<usize>,
    ) -> anyhow::Result<Vec<(i64, SessionEvent)>> {
        // A store that writes its events to SQLite (SqliteIndexed, the
        // default, and Hybrid: both keep each event's payload) reads the page
        // on the key; AhrOnly keeps none there and reads them whole.
        if !self.pages_store_events() {
            let events = self.get_session_events(session_id).await?;
            return Ok((1_i64..)
                .zip(events)
                .filter(|(seq, _)| *seq > after && through.is_none_or(|through| *seq <= through))
                .take(limit.unwrap_or(usize::MAX))
                .collect());
        }
        let limit = limit.map(|limit| i64::try_from(limit).unwrap_or(i64::MAX));
        let rows = SessionEventStore::new(self.db.pool())
            .read_range(session_id, after, through, limit)
            .await?;
        let mut events = Vec::with_capacity(rows.len());
        for row in rows {
            let Some(payload) = row.payload else {
                continue;
            };
            match serde_json::from_str::<SessionEvent>(&payload) {
                Ok(event) => events.push((row.seq, event)),
                Err(err) => warn!(
                    session_id = %session_id,
                    seq = row.seq,
                    kind = %row.kind,
                    error = %err,
                    "failed to decode durable session event payload"
                ),
            }
        }
        crate::handlers::sessions::count_history_gap_read(events.len());
        Ok(events)
    }

    async fn get_session_events(&self, session_id: &str) -> anyhow::Result<Vec<SessionEvent>> {
        let cached_events = self.cached_session_events(session_id).await;
        if !self.event_storage_policy.writes_to_sqlite() {
            return Ok(cached_events);
        }

        let durable_events = self.load_session_events_from_sqlite(session_id).await?;
        let events = merge_durable_session_events_with_cache(durable_events, cached_events);
        if !events.is_empty() {
            self.refresh_cached_session_events(session_id, &events).await;
        }
        Ok(events)
    }

    async fn get_session_events_batch(
        &self,
        session_ids: &[String],
    ) -> anyhow::Result<HashMap<String, Vec<SessionEvent>>> {
        self.load_session_events_batch(session_ids).await
    }

    async fn badge_owner_request_events(
        &self,
        session_id: &str,
    ) -> anyhow::Result<Vec<(String, Vec<SessionEvent>)>> {
        use ah_local_db::BadgeLedgerStore;
        // A database whose request connections see tenant rows only inside a
        // signed organization transaction is the hosted plane's, where no
        // session's workspace is inspected on the server; an owner's sessions
        // across organizations are not read from here.
        if self.db.has_tenant_transaction_context() {
            return Ok(vec![(
                session_id.to_string(),
                self.get_session_events(session_id).await?,
            )]);
        }
        let ownership = {
            let mut conn = self.db.pool().acquire().await?;
            BadgeLedgerStore::session_owner_on(&mut conn, session_id).await?
        };
        let Some(ownership) = ownership else {
            return Ok(Vec::new());
        };
        let Some(owner) = crate::telemetry_badges::BadgeOwner::for_principal(
            self.badge_deployment_mode,
            ownership.created_by_user_id.as_deref(),
        ) else {
            return Ok(Vec::new());
        };
        let ledger = BadgeLedgerStore::new(self.db.pool());
        if !self.event_storage_policy.writes_to_sqlite() {
            // Events kept in memory alone: the owner's sessions' logs are
            // already in this process, and no database row holds them.
            let session_ids: Vec<String> = ledger
                .owned_sessions(&owner.user_id, owner.owns_unattributed_sessions)
                .await?
                .into_iter()
                .map(|owned| owned.session_id)
                .collect();
            let mut events = self.get_session_events_batch(&session_ids).await?;
            return Ok(session_ids
                .into_iter()
                .map(|id| {
                    let session_events = events.remove(&id).unwrap_or_default();
                    (id, session_events)
                })
                .collect());
        }
        // The other sessions' request events, read from the durable log
        // through the partial index that holds those alone, so the read
        // follows the owner's requests rather than everything their sessions
        // ever recorded. Those sessions' events were stored long before this
        // finalization; the finalizing session's own log is read in full
        // below, cache included, as its last events may not be durable yet.
        let rows = ledger
            .owned_request_event_payloads(&owner.user_id, owner.owns_unattributed_sessions)
            .await?;
        let mut sessions: Vec<(String, Vec<SessionEvent>)> = Vec::new();
        for row in rows {
            if row.session_id == session_id {
                continue;
            }
            let event: SessionEvent = serde_json::from_str(&row.payload).map_err(|error| {
                anyhow::anyhow!(
                    "failed to decode a stored request event of session {}: {error}",
                    row.session_id
                )
            })?;
            match sessions.last_mut() {
                Some((id, events)) if *id == row.session_id => events.push(event),
                _ => sessions.push((row.session_id, vec![event])),
            }
        }
        sessions.push((
            session_id.to_string(),
            self.get_session_events(session_id).await?,
        ));
        Ok(sessions)
    }

    async fn badge_request_events_of_owner(
        &self,
        owner: &crate::telemetry_badges::BadgeOwner,
    ) -> anyhow::Result<Vec<(String, Vec<SessionEvent>)>> {
        use ah_local_db::BadgeLedgerStore;
        // The hosted plane inspects no session's workspace on the server, and
        // its request login reads one organization at a time: no periodic
        // detector runs there (`crate::badge_periodic_merge`).
        if self.db.has_tenant_transaction_context() {
            return Ok(Vec::new());
        }
        let ledger = BadgeLedgerStore::new(self.db.pool());
        if !self.event_storage_policy.writes_to_sqlite() {
            // Events kept in memory alone, as in
            // `badge_owner_request_events`.
            let session_ids: Vec<String> = ledger
                .owned_sessions(&owner.user_id, owner.owns_unattributed_sessions)
                .await?
                .into_iter()
                .map(|owned| owned.session_id)
                .collect();
            let mut events = self.get_session_events_batch(&session_ids).await?;
            return Ok(session_ids
                .into_iter()
                .map(|id| {
                    let session_events = events.remove(&id).unwrap_or_default();
                    (id, session_events)
                })
                .collect());
        }
        // Every session's request events from the durable log, through the
        // partial index that holds those alone.
        let rows = ledger
            .owned_request_event_payloads(&owner.user_id, owner.owns_unattributed_sessions)
            .await?;
        let mut sessions: Vec<(String, Vec<SessionEvent>)> = Vec::new();
        for row in rows {
            let event: SessionEvent = serde_json::from_str(&row.payload).map_err(|error| {
                anyhow::anyhow!(
                    "failed to decode a stored request event of session {}: {error}",
                    row.session_id
                )
            })?;
            match sessions.last_mut() {
                Some((id, events)) if *id == row.session_id => events.push(event),
                _ => sessions.push((row.session_id, vec![event])),
            }
        }
        Ok(sessions)
    }

    async fn publish_session_event(
        &self,
        session_id: &str,
        event: SessionEvent,
    ) -> anyhow::Result<()> {
        // HHP-M4: an upload without its number (a recorded session's, or a
        // direct one's from an uploader that does not pass it) cannot take a
        // place in the topic's order: its followers are served from history
        // and the broadcasters from now on. Numbered uploads come through
        // `publish_session_event_at`.
        // Entered from the row if need be: its legacy-stream followers wait
        // on it to read the recording at once ([`Self::broadcast_upload`]).
        if let Some(topic) = self.session_topic(session_id, None).await {
            topic.serve_from_history(crate::active_session::HistoryOnlyReason::SourceChanged);
        }
        self.broadcast_upload(session_id, event).await
    }

    /// HHP-M4: an uploaded event goes to its session's producer-numbered
    /// topic at `seq` (the uploaded AgentEvent's `event_idx`), then to the
    /// live broadcasters and parents as [`Self::publish_session_event`]
    /// sends it. A gap or a store-numbered topic turns the topic history-only
    /// ([`crate::active_session::HistoryOnlyReason`]); the event still
    /// reaches the broadcasters.
    async fn follower_topic(
        &self,
        session_id: &str,
    ) -> Option<Arc<crate::active_session::ActiveSession>> {
        // Unsequenced when entered here: the follower reads the history, and
        // the first publish sequences the topic.
        self.session_topic(session_id, None).await
    }

    async fn publish_session_event_at(
        &self,
        session_id: &str,
        seq: u64,
        event: SessionEvent,
    ) -> anyhow::Result<()> {
        if let Some(topic) = self.session_topic(session_id, None).await {
            topic.publish_producer(seq, event.clone(), encoded_len(&event));
        }
        self.broadcast_upload(session_id, event).await
    }

    async fn project_persisted_delivery_event(
        &self,
        session_id: &str,
        org_id: &str,
        sequence: i64,
        operation_id: &str,
        operation_event_index: usize,
        event: SessionEvent,
    ) -> anyhow::Result<()> {
        let append_lock = self.event_append_lock(session_id).await;
        let _append_guard = append_lock.lock().await;
        let event_offset = usize::try_from(sequence.checked_sub(1).ok_or_else(|| {
            anyhow::anyhow!("invalid durable session event sequence {sequence}")
        })?)?;

        // AHR/index success is part of the projection checkpoint. This strict
        // append is idempotent by the authoritative SQL cursor, so a crash
        // after its flush but before the DB checkpoint cannot duplicate it.
        self.write_delivery_event_to_ahr_and_index(
            session_id,
            &event,
            sequence,
            operation_id,
            operation_event_index,
        )
        .await?;

        let durable_events = self.load_delivery_projection_events(session_id, org_id).await?;
        if durable_events.get(event_offset) != Some(&event) {
            return Err(anyhow::anyhow!(
                "durable event {sequence} for session {session_id} changed during projection"
            ));
        }
        self.replace_cached_session_events(session_id, &durable_events).await;
        // Under the append lock, at its durable sequence number; a retry of
        // this projection republishes it, which the topic ignores.
        self.publish_to_topic(session_id, event_offset + 1, &event, None).await;
        drop(_append_guard);

        publish_projection_target_once(
            self.delivery_projection_publications.as_ref(),
            (
                operation_id.to_string(),
                operation_event_index,
                session_id.to_string(),
            ),
            || async {
                self.broadcast_session_event_only(session_id, event.clone()).await;
                Ok(())
            },
        )
        .await?;

        if !matches!(event, SessionEvent::SubAgent(_)) {
            for parent_id in self.delivery_projection_parent_ids(session_id, org_id).await? {
                let projection_id =
                    parent_delivery_projection_id(operation_id, session_id, &parent_id);
                let wrapped = SessionEvent::sub_agent(
                    session_id.to_string(),
                    parent_id.clone(),
                    serde_json::to_string(&event).unwrap_or_default(),
                    event.timestamp(),
                );
                publish_projection_target_once(
                    self.delivery_projection_publications.as_ref(),
                    (
                        operation_id.to_string(),
                        operation_event_index,
                        parent_id.clone(),
                    ),
                    || {
                        self.publish_parent_session_event(
                            &parent_id,
                            org_id,
                            &projection_id,
                            operation_event_index,
                            wrapped,
                        )
                    },
                )
                .await?;
            }
        }
        Ok(())
    }

    async fn clear_persisted_delivery_publications(&self, operation_id: &str) {
        self.delivery_projection_publications
            .lock()
            .await
            .retain(|(candidate, _, _), _| candidate != operation_id);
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

#[async_trait::async_trait]
impl ah_local_db::session_git_state::Store for InMemorySessionStore {
    async fn inspection_load(&self, id: &str) -> anyhow::Result<Option<String>> {
        self.inspection.inspection_load(id).await
    }
    async fn inspection_cas(
        &self,
        id: &str,
        expected: Option<&str>,
        value: &str,
    ) -> anyhow::Result<bool> {
        self.inspection.inspection_cas(id, expected, value).await
    }
}
#[async_trait::async_trait]
impl ah_local_db::session_git_state::Store for DatabaseSessionStore {
    async fn inspection_load(&self, id: &str) -> anyhow::Result<Option<String>> {
        let tenant = self.tenant_context_for_session_record(id, None).await?;
        self.db_session_store(&tenant).inspection_load(id).await
    }
    async fn inspection_cas(
        &self,
        id: &str,
        expected: Option<&str>,
        value: &str,
    ) -> anyhow::Result<bool> {
        let tenant = self.tenant_context_for_session_record(id, None).await?;
        self.db_session_store(&tenant).inspection_cas(id, expected, value).await
    }
}

/// Log a session's move into a terminal status, naming the code that wrote it.
///
/// A session that ends while something else is still starting it (a resumed
/// launch, a wake) is otherwise hard to explain after the fact: the status is
/// written through the one store from many places. The writer is read from the
/// stack, keeping only this crate's frames (the symbol names, not file paths),
/// and the cost is paid once per session end.
fn log_terminal_transition(
    session_id: &str,
    previous: Option<&SessionStatus>,
    status: &SessionStatus,
) {
    if !status.is_terminal() || previous.is_some_and(|previous| previous == status) {
        return;
    }
    let backtrace = std::backtrace::Backtrace::force_capture().to_string();
    let writer: Vec<&str> = backtrace
        .lines()
        .filter_map(|line| line.trim().split_once(": ").map(|(_, symbol)| symbol))
        .filter(|symbol| {
            // The store's own methods are trait-impl frames
            // (`<ah_rest_server::models::DatabaseSessionStore as …>::…`) and
            // are left out by the prefix; what remains is who called them.
            symbol.starts_with("ah_rest_server::") && !symbol.contains("log_terminal_transition")
        })
        .take(4)
        .collect();
    tracing::info!(
        session_id,
        previous = ?previous,
        status = %status,
        writer = %writer.join(" <- "),
        "the session reached a terminal status"
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_local_db::{CreateTaskParams, Database, TaskId, TaskStore};
    use std::{
        fs::{File, metadata},
        io::Write,
        path::{Path, PathBuf},
    };

    struct TestLog {
        path: PathBuf,
        file: File,
    }

    fn ids(values: &[&str]) -> HashSet<String> {
        values.iter().map(|value| (*value).to_string()).collect()
    }

    /// A session the cache held and whose row the page also read (a create
    /// whose row was committed between the list's existence read and its page
    /// read) is one session, counted once. The count used to classify cache
    /// entries by the earlier read and so counted it twice: the store counted
    /// 1 row, the list added 1 "cache-only" session, and the handler sliced
    /// `[0..2]` out of the one session it held
    /// (`issues/2026-11-21-a-test-daemons-database-reads-fail-with-sqlite-short-read-and-its-session-list-can-panic.org`).
    #[test]
    fn a_listed_row_is_counted_once_even_when_it_was_cached() {
        let page = ids(&["created"]);
        assert_eq!(session_prefix_total(1, &page, ["created"].into_iter()), 1);
    }

    /// The count adds what the cache contributes and drops what the in-memory
    /// filters removed from the page, so it equals the sessions listed when
    /// the page holds every matching row.
    #[test]
    fn the_prefix_total_follows_the_sessions_listed() {
        // Two rows, one dropped by the in-memory filters, one cache-only entry.
        let page = ids(&["row-a", "row-b"]);
        assert_eq!(
            session_prefix_total(2, &page, ["row-a", "cached"].into_iter()),
            2
        );
        // A bounded page: 120 rows match, the page read the newest 2.
        assert_eq!(
            session_prefix_total(120, &page, ["row-a", "row-b"].into_iter()),
            120
        );
        // Only cache entries.
        assert_eq!(
            session_prefix_total(0, &ids(&[]), ["cached"].into_iter()),
            1
        );
    }

    /// An unbounded page holds every matching row, so whatever subset of its
    /// rows the in-memory filters keep and whatever cache entries are added
    /// (the racing create among them, already a row of the page), the total
    /// is exactly the number of sessions listed: the handler's page window
    /// never runs past them.
    #[test]
    fn an_unbounded_page_totals_exactly_the_sessions_listed() {
        let rows = ["row-a", "row-b", "raced"];
        let page = ids(&rows);
        for kept in 0u8..(1 << rows.len()) {
            for cache_only in 0..3usize {
                let cached =
                    (0..cache_only).map(|index| format!("cached-{index}")).collect::<Vec<_>>();
                let listed = rows
                    .iter()
                    .enumerate()
                    .filter(|(index, _)| kept & (1 << index) != 0)
                    .map(|(_, id)| (*id).to_string())
                    .chain(cached)
                    .collect::<Vec<_>>();
                assert_eq!(
                    session_prefix_total(rows.len(), &page, listed.iter().map(String::as_str)),
                    listed.len(),
                    "kept rows {kept:#05b}, {cache_only} cache-only entries"
                );
            }
        }
    }

    /// The durable kinds the owner's request events are read by
    /// ([`ah_local_db::BADGE_REQUEST_EVENT_KINDS`], and the partial index
    /// whose predicate spells them) are the kinds the store writes for the
    /// three request events: a renamed variant would otherwise make the
    /// finalization's merge check silently see no request (or no request's
    /// base branch).
    #[test]
    fn badge_request_event_kinds_are_the_stored_kinds() {
        let attributed = SessionEvent::SessionPullRequestAttributed(
            ah_rest_api_contract::SessionPullRequestAttributedEvent {
                session_id: b"s".to_vec(),
                repo_fingerprint: vec![b'a'; 64],
                forge_kind: ah_rest_api_contract::BadgeForgeKind::Github,
                pr_number: 1,
                head_sha: vec![b'b'; 40],
                state: ah_rest_api_contract::BadgePullRequestState::Opened,
                observed_at: b"2026-11-19T00:00:00Z".to_vec(),
                timestamp: 1,
            },
        );
        let observed = SessionEvent::SessionPullRequestMergeObserved(
            ah_rest_api_contract::SessionPullRequestMergeObservedEvent {
                session_id: b"s".to_vec(),
                repo_fingerprint: vec![b'a'; 64],
                forge_kind: ah_rest_api_contract::BadgeForgeKind::Github,
                pr_number: 1,
                head_sha: vec![b'b'; 40],
                evidence: ah_rest_api_contract::BadgeMergeEvidence::Ancestor,
                timestamp: 1,
            },
        );
        let base = SessionEvent::SessionPullRequestBaseBranch(
            ah_rest_api_contract::SessionPullRequestBaseBranchEvent {
                session_id: b"s".to_vec(),
                repo_fingerprint: vec![b'a'; 64],
                forge_kind: ah_rest_api_contract::BadgeForgeKind::Github,
                pr_number: 1,
                base_branch: b"release".to_vec(),
                timestamp: 1,
            },
        );
        let kinds: Vec<String> = [attributed, observed, base]
            .iter()
            .map(|event| durable_session_event_kind(event).unwrap().0)
            .collect();
        assert_eq!(kinds, ah_local_db::BADGE_REQUEST_EVENT_KINDS);
    }

    /// The list a session is created with is written to its row and read back
    /// from the row, not only from a store's in-memory copy (a relaunch, a
    /// restarted server and a branch read the row).
    #[test]
    fn a_sessions_tool_allow_list_is_stored_in_its_row() {
        let tools = vec!["Read".to_string(), "Edit(./report/**)".to_string()];
        let mut session = crate::handlers::session_continuation::tests_support_internal_session();
        session.session.allowed_tools = Some(tools.clone());
        let record = DatabaseSessionStore::record_for_insert(&session, None).unwrap();
        let read_back = DatabaseSessionStore::record_to_internal_session(record, None);
        assert_eq!(
            read_back.session.allowed_tools,
            Some(tools.clone()),
            "the row carries the list"
        );
        let mut plain = session.clone();
        plain.session.allowed_tools = None;
        let record = DatabaseSessionStore::record_for_insert(&plain, None).unwrap();
        assert_eq!(
            DatabaseSessionStore::record_to_internal_session(record, None)
                .session
                .allowed_tools,
            None
        );
    }

    /// A task's LLM provider is stored with its session as an endpoint only:
    /// read back from the record (a server restart), it names the same
    /// endpoint, style and model, carries no configured credential, and is
    /// marked as having lost it; nothing in the stored record holds the key.
    /// A session's move to a terminal status is logged once, with the code that
    /// wrote it: here this test's own helper, the frame above the store's.
    #[tokio::test]
    #[tracing_test::traced_test]
    #[serial_test::parallel(env)]
    async fn a_session_reaching_a_terminal_status_logs_its_writer() -> anyhow::Result<()> {
        async fn stop_through_the_store(
            store: &DatabaseSessionStore,
            id: &str,
            status: SessionStatus,
        ) -> anyhow::Result<()> {
            let mut session = store.get_session(id).await?.expect("session");
            session.session.status = status;
            store.update_session(id, &session).await
        }
        let db = Arc::new(Database::open_in_memory().await?);
        let store = DatabaseSessionStore::new(Arc::clone(&db));
        let id = store.create_session(&test_request(None)).await?.pop().expect("session id");
        stop_through_the_store(&store, &id, SessionStatus::Running).await?;
        assert!(
            !logs_contain("the session reached a terminal status"),
            "a move to a status that is not terminal is not logged"
        );
        stop_through_the_store(&store, &id, SessionStatus::Stopped).await?;
        assert!(logs_contain("the session reached a terminal status"));
        assert!(logs_contain("status=stopped"));
        // The async test's frames sit between the two names
        // (`…::{{closure}}::stop_through_the_store::{{closure}}`).
        assert!(
            logs_contain(
                "writer=ah_rest_server::models::tests::\
                 a_session_reaching_a_terminal_status_logs_its_writer"
            ),
            "the writer names the calling code"
        );
        assert!(
            logs_contain("stop_through_the_store"),
            "the writer names the function that wrote the status"
        );
        Ok(())
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_stored_llm_provider_keeps_its_endpoint_and_never_its_credential()
    -> anyhow::Result<()> {
        let db = Arc::new(Database::open_in_memory().await?);
        let store = DatabaseSessionStore::new(Arc::clone(&db));
        let secret = "sk-live-credential-7f3a";
        let provider = LlmProviderConfig {
            api_style: LlmApiStyle::Anthropic,
            base_url: url::Url::parse("http://127.0.0.1:18082")?,
            api_key: secret.to_string(),
            api_key_is_placeholder: false,
            model: Some("claude-sonnet-4-5".to_string()),
        };
        let mut task = test_request(None);
        task.llm_provider = Some(provider.clone());
        let id = store.create_session(&task).await?.pop().expect("session id");
        let reread = DatabaseSessionStore::new(Arc::clone(&db));
        let read = reread.get_session(&id).await?.expect("session").session.llm_provider;
        let read = read.expect("the endpoint is stored");
        assert_eq!(read.base_url, provider.base_url);
        assert_eq!(read.api_style, provider.api_style);
        assert_eq!(read.model, provider.model);
        assert!(read.api_key.is_empty(), "the credential is not stored");
        assert!(llm_provider_credential_not_retained(&read));
        let stored: Vec<String> = sqlx::query_scalar(
            "SELECT CAST(runtime_config AS TEXT) FROM sessions WHERE runtime_config IS NOT NULL",
        )
        .fetch_all(db.pool())
        .await?;
        assert!(
            !stored.is_empty(),
            "vacuity guard: the session's record was read"
        );
        assert!(
            stored.iter().all(|config| !config.contains(secret)),
            "the stored record holds the credential: {stored:?}"
        );
        Ok(())
    }

    /// A session the server creates from a request records the request's
    /// opt-in to continuous snapshots (`on` only when it names a provider in
    /// `snapshot_provider`; `specs/FS-Snapshots/FS-Snapshots-Overview.md`
    /// § "Continuous snapshots are opt-in"), and the record survives a reload
    /// from the database by a store whose cache never held the session, as
    /// after a restart, together with the fact that the server created it
    /// (`InternalSession::created_from_request`). The per-event snapshots
    /// follow the record read back.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_requested_provider_records_continuous_snapshots_that_survive_a_reload()
    -> anyhow::Result<()> {
        let db = Arc::new(Database::open_in_memory().await?);
        let store = DatabaseSessionStore::new(Arc::clone(&db));
        for (mode, expected) in [
            (Some("zfs"), ContinuousSnapshots::On),
            (Some("git"), ContinuousSnapshots::On),
            (Some("in_place"), ContinuousSnapshots::Off),
            (Some("overlay"), ContinuousSnapshots::Off),
            (None, ContinuousSnapshots::Off),
        ] {
            let mut task = test_request(None);
            task.working_copy_mode = mode.map(str::to_string);
            let id = store.create_session(&task).await?.pop().expect("session id");
            let cached = store.get_session(&id).await?.expect("session");
            assert_eq!(
                cached.session.workspace.continuous_snapshots,
                Some(expected),
                "{mode:?}"
            );
            assert!(
                cached.created_from_request,
                "{mode:?}: created from a request"
            );
            let reread = DatabaseSessionStore::new(Arc::clone(&db));
            let read = reread.get_session(&id).await?.expect("session");
            assert_eq!(
                read.session.workspace.continuous_snapshots,
                Some(expected),
                "{mode:?}: the opt-in is read back from the stored record"
            );
            assert!(
                read.created_from_request,
                "{mode:?}: that the server created it is read back from the stored record"
            );
            assert_eq!(
                crate::auto_snapshot::session_snapshot_provider(&read.session, read.creator())
                    .is_some(),
                expected == ContinuousSnapshots::On,
                "{mode:?}: per-event snapshots follow the record"
            );
        }
        Ok(())
    }

    /// A task's Extensions request is stored with its session and read back
    /// from the record, and an unreadable one stays unreadable through it.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_stored_extensions_request_survives_the_session_record() -> anyhow::Result<()> {
        let db = Arc::new(Database::open_in_memory().await?);
        let store = DatabaseSessionStore::new(Arc::clone(&db));
        let request = ah_rest_api_contract::ExtensionsRequest {
            with: vec![ah_rest_api_contract::ExtensionsWithEntry::name("probe-ext")],
            ..ah_rest_api_contract::ExtensionsRequest::default()
        };
        let mut task = test_request(None);
        task.extensions = Some(request.clone());
        let id = store.create_session(&task).await?.pop().expect("session id");
        // A fresh store over the same database reads the record, not a cache.
        let reread = DatabaseSessionStore::new(Arc::clone(&db));
        let mut internal = reread.get_session(&id).await?.expect("session");
        assert_eq!(
            internal.extensions_request,
            Some(StoredExtensionsRequest::Request { request })
        );
        internal.extensions_request = Some(StoredExtensionsRequest::Unreadable {
            error: "lost".to_string(),
        });
        reread.update_session(&id, &internal).await?;
        let again = DatabaseSessionStore::new(Arc::clone(&db));
        assert_eq!(
            again.get_session(&id).await?.expect("session").extensions_request,
            Some(StoredExtensionsRequest::Unreadable {
                error: "lost".to_string()
            })
        );
        let plain = store.create_session(&test_request(None)).await?.pop().expect("session id");
        assert_eq!(
            DatabaseSessionStore::new(Arc::clone(&db))
                .get_session(&plain)
                .await?
                .expect("session")
                .extensions_request,
            None
        );
        Ok(())
    }

    /// The cleanup handle of a provisioned workspace survives the session
    /// record: a fresh store over the same database reads it back, and a
    /// record updated without it reads back without it.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_provisioned_workspace_cleanup_handle_survives_the_session_record()
    -> anyhow::Result<()> {
        let db = Arc::new(Database::open_in_memory().await?);
        let store = DatabaseSessionStore::new(Arc::clone(&db));
        let id = store.create_session(&test_request(None)).await?.pop().expect("session id");
        let mut internal = store.get_session(&id).await?.expect("session");
        assert_eq!(internal.provisioned_workspace_cleanup, None);
        let handle = ProvisionedWorkspaceCleanup {
            exec_path: std::path::PathBuf::from("/scratch/cache/ah/git-worktrees/ah_1_2_0_main"),
            cleanup_token: "git:worktree:ah_1_2_0:main".to_string(),
            provider: "git".to_string(),
            workspace_cache_home: Some(std::path::PathBuf::from("/scratch/cache")),
        };
        internal.provisioned_workspace_cleanup = Some(handle.clone());
        store.update_session(&id, &internal).await?;
        // A fresh store over the same database reads the record, not a cache.
        let reread = DatabaseSessionStore::new(Arc::clone(&db));
        let mut internal = reread.get_session(&id).await?.expect("session");
        assert_eq!(internal.provisioned_workspace_cleanup, Some(handle));
        internal.provisioned_workspace_cleanup = None;
        reread.update_session(&id, &internal).await?;
        assert_eq!(
            DatabaseSessionStore::new(Arc::clone(&db))
                .get_session(&id)
                .await?
                .expect("session")
                .provisioned_workspace_cleanup,
            None
        );
        Ok(())
    }

    /// A stored Extensions request reads back as stored, and fails CLOSED: a
    /// value that is not an Extensions request, or one marked unreadable, is
    /// `Unreadable` (the launch is refused), never "no Extensions".
    #[test]
    fn a_persisted_extensions_request_reads_back_and_fails_closed() {
        assert_eq!(persisted_extensions_request(None), None);
        assert_eq!(
            persisted_extensions_request(Some(&serde_json::Value::Null)),
            None
        );
        let request = ah_rest_api_contract::ExtensionsRequest {
            with: vec![ah_rest_api_contract::ExtensionsWithEntry::name("probe-ext")],
            ..ah_rest_api_contract::ExtensionsRequest::default()
        };
        assert_eq!(
            persisted_extensions_request(Some(&serde_json::to_value(&request).unwrap())),
            Some(StoredExtensionsRequest::Request {
                request: request.clone()
            })
        );
        for bad in [
            serde_json::json!("probe-ext"),
            serde_json::json!({ "with": 7 }),
            serde_json::json!({ "extensions": ["probe-ext"] }),
            serde_json::json!({ "unreadable": "lost" }),
        ] {
            assert!(
                matches!(
                    persisted_extensions_request(Some(&bad)),
                    Some(StoredExtensionsRequest::Unreadable { .. })
                ),
                "{bad} must read as unreadable"
            );
        }

        // The writer and the reader agree, through the stored session record:
        // `a_stored_extensions_request_survives_the_session_record`.
    }

    /// A persisted tool allow-list reads back as written, an absent one as
    /// none, and one that cannot be read as the EMPTY list (no tools), never
    /// as "none set", which would relaunch the agent with every tool.
    #[test]
    fn a_persisted_tool_allow_list_reads_back_and_fails_closed() {
        assert_eq!(persisted_allowed_tools(None), None);
        assert_eq!(
            persisted_allowed_tools(Some(&serde_json::Value::Null)),
            None
        );
        assert_eq!(
            persisted_allowed_tools(Some(&serde_json::json!(["Read", "Edit(./r/**)"]))),
            Some(vec!["Read".to_string(), "Edit(./r/**)".to_string()])
        );
        assert_eq!(
            persisted_allowed_tools(Some(&serde_json::json!("Read"))),
            Some(Vec::new())
        );
        assert_eq!(
            persisted_allowed_tools(Some(&serde_json::json!([1, 2]))),
            Some(Vec::new())
        );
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

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn delivery_projection_retries_only_the_failed_publication_target() -> anyhow::Result<()>
    {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let mut log = TestLog::new("delivery-projection-target-retry")?;
        let publications = tokio::sync::Mutex::new(HashMap::new());
        let child_key = ("child".to_string(), 7, "child".to_string());
        let parent_key = ("child".to_string(), 7, "parent".to_string());
        let child_calls = AtomicUsize::new(0);
        let parent_calls = AtomicUsize::new(0);

        for _ in 0..2 {
            publish_projection_target_once(&publications, child_key.clone(), || async {
                child_calls.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
            .await?;
        }
        let first_parent =
            publish_projection_target_once(&publications, parent_key.clone(), || async {
                parent_calls.fetch_add(1, Ordering::SeqCst);
                Err(anyhow::anyhow!("simulated parent persistence failure"))
            })
            .await;
        for _ in 0..2 {
            publish_projection_target_once(&publications, parent_key.clone(), || async {
                parent_calls.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
            .await?;
        }

        let child_calls = child_calls.load(Ordering::SeqCst);
        let parent_calls = parent_calls.load(Ordering::SeqCst);
        let checkpoints = publications.lock().await.keys().cloned().collect::<HashSet<_>>();
        log.record(format!(
            "first_parent={first_parent:?} child_calls={child_calls} parent_calls={parent_calls} checkpoints={checkpoints:?}"
        ))?;

        assert!(first_parent.is_err());
        assert_eq!(
            child_calls, 1,
            "a completed child broadcast must not repeat"
        );
        assert_eq!(
            parent_calls, 2,
            "a failed parent target must retry once and then remain checkpointed"
        );
        assert_eq!(checkpoints, HashSet::from([child_key, parent_key]));
        Ok(())
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn concurrent_delivery_projection_waits_for_the_real_publication_result()
    -> anyhow::Result<()> {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let mut log = TestLog::new("delivery-projection-concurrent-result")?;
        let publications = Arc::new(tokio::sync::Mutex::new(HashMap::new()));
        let key = ("child".to_string(), 11, "parent".to_string());
        let calls = Arc::new(AtomicUsize::new(0));
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();

        let first_publications = Arc::clone(&publications);
        let first_key = key.clone();
        let first_calls = Arc::clone(&calls);
        let first = tokio::spawn(async move {
            publish_projection_target_once(first_publications.as_ref(), first_key, || async move {
                first_calls.fetch_add(1, Ordering::SeqCst);
                let _ = started_tx.send(());
                let _ = release_rx.await;
                Err(anyhow::anyhow!("simulated first publication failure"))
            })
            .await
        });
        started_rx.await?;

        let second_publications = Arc::clone(&publications);
        let second_key = key.clone();
        let second_calls = Arc::clone(&calls);
        let second = tokio::spawn(async move {
            publish_projection_target_once(
                second_publications.as_ref(),
                second_key,
                || async move {
                    second_calls.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                },
            )
            .await
        });
        tokio::task::yield_now().await;
        let returned_before_owner = second.is_finished();
        let _ = release_tx.send(());
        let first_result = first.await?;
        let second_result = second.await?;

        let replay_calls = Arc::clone(&calls);
        let replay_result =
            publish_projection_target_once(publications.as_ref(), key, || async move {
                replay_calls.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
            .await;
        let calls = calls.load(Ordering::SeqCst);
        log.record(format!(
            "returned_before_owner={returned_before_owner} first={first_result:?} \
             second={second_result:?} replay={replay_result:?} calls={calls}"
        ))?;

        assert!(
            !returned_before_owner,
            "a concurrent caller treated in-progress publication as complete"
        );
        assert!(first_result.is_err());
        assert!(second_result.is_ok());
        assert!(replay_result.is_ok());
        assert_eq!(
            calls, 2,
            "failure should retry once; success must remain exact"
        );
        Ok(())
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn delivery_recovery_rehydrates_parent_fanout_from_the_durable_dag() -> anyhow::Result<()>
    {
        let mut log = TestLog::new("delivery-recovery-durable-parent-fanout")?;
        let db = Arc::new(Database::open_in_memory().await?);
        let setup = DatabaseSessionStore::new(Arc::clone(&db));
        let parent_id = setup
            .create_session(&test_request(None))
            .await?
            .pop()
            .expect("parent session id");
        let child_id = setup
            .create_session(&test_request(Some(parent_id.clone())))
            .await?
            .pop()
            .expect("child session id");
        let event = SessionEvent::log(
            SessionLogLevel::Info,
            "recovered child delivery".to_string(),
            None,
            91,
        );
        let (kind, payload) = durable_session_event_kind(&event)?;
        let sequence = SessionEventStore::new(db.pool())
            .append(&child_id, &kind, Some(&payload))
            .await?;

        // Model a fresh process: the parent registry is empty even though the
        // child row still carries its durable DAG parents.
        let recovery = DatabaseSessionStore::new(Arc::clone(&db));
        assert!(recovery.parent_registry.read().await.is_empty());
        recovery
            .project_persisted_delivery_event(
                &child_id,
                TenantContext::default().org_id().as_str(),
                sequence,
                "durable-parent-recovery-operation",
                0,
                event.clone(),
            )
            .await?;
        // A second fresh process models a crash after parent SQL/AHR commit but
        // before the source operation's projection checkpoint.
        let replay = DatabaseSessionStore::new(Arc::clone(&db));
        replay
            .project_persisted_delivery_event(
                &child_id,
                TenantContext::default().org_id().as_str(),
                sequence,
                "durable-parent-recovery-operation",
                0,
                event,
            )
            .await?;
        let parent_history = replay.get_session_events(&parent_id).await?;
        log.record(format!(
            "parent={parent_id} child={child_id} sequence={sequence} parent_history={parent_history:?}"
        ))?;

        assert_eq!(
            parent_history
                .iter()
                .filter(|event| matches!(event, SessionEvent::SubAgent(sub_agent)
                    if sub_agent.sub_agent_id == child_id.as_bytes()
                        && sub_agent.parent_session_id == parent_id.as_bytes()))
                .count(),
            1,
            "startup delivery recovery must reconstruct parent fan-out from persisted DAG metadata"
        );
        Ok(())
    }

    #[test]
    #[serial_test::parallel(env)]
    fn historical_task_launch_agent_config_classifier_is_exact() -> anyhow::Result<()> {
        let mut log = TestLog::new("historical-task-launch-agent-config-classifier")?;
        let accepted = [
            serde_json::json!({
                "delivery": "branch",
                "notifications": false,
                "fleet": null,
                "labels": [],
            }),
            serde_json::json!({
                "delivery": "patch",
                "notifications": true,
                "fleet": "reviewers",
                "labels": [["role", "reviewer"], ["scope", "security"]],
            }),
            serde_json::json!({
                "delivery": "pr",
                "notifications": false,
                "fleet": "",
                "labels": [["", ""]],
            }),
        ];
        for value in accepted {
            let serialized = value.to_string();
            log.record(format!("accepted historical shape: {serialized}"))?;
            assert_eq!(
                PersistedAgentConfigState::from_raw(Some(&serialized)),
                PersistedAgentConfigState::LegacyTaskLaunch,
                "every value the historical writer could emit must be recognized"
            );
        }

        let rejected = [
            "{not-json".to_string(),
            serde_json::json!({
                "delivery": "merge",
                "notifications": false,
                "fleet": null,
                "labels": [],
            })
            .to_string(),
            serde_json::json!({
                "delivery": "branch",
                "notifications": "false",
                "fleet": null,
                "labels": [],
            })
            .to_string(),
            serde_json::json!({
                "delivery": "branch",
                "notifications": false,
                "fleet": 7,
                "labels": [],
            })
            .to_string(),
            serde_json::json!({
                "delivery": "branch",
                "notifications": false,
                "fleet": null,
                "labels": {"role": "reviewer"},
            })
            .to_string(),
            serde_json::json!({
                "delivery": "branch",
                "notifications": false,
                "fleet": null,
                "labels": [["role"]],
            })
            .to_string(),
            serde_json::json!({
                "delivery": "branch",
                "notifications": false,
                "fleet": null,
                "labels": [["role", 7]],
            })
            .to_string(),
            serde_json::json!({
                "delivery": "branch",
                "notifications": false,
                "fleet": null,
                "labels": [],
                "unknown": true,
            })
            .to_string(),
            r#"{"delivery":"branch","delivery":"branch","notifications":false,"fleet":null,"labels":[]}"#
                .to_string(),
            serde_json::json!({
                "delivery": "branch",
                "notifications": false,
                "labels": [],
            })
            .to_string(),
        ];
        for serialized in rejected {
            log.record(format!("rejected malformed lookalike: {serialized}"))?;
            assert_eq!(
                PersistedAgentConfigState::from_raw(Some(&serialized)),
                PersistedAgentConfigState::Invalid,
                "malformed lookalikes must not authorize recording provenance"
            );
        }

        assert_eq!(
            PersistedAgentConfigState::from_raw(None),
            PersistedAgentConfigState::Missing
        );
        Ok(())
    }

    fn test_request(parent_session_id: Option<String>) -> CreateTaskRequest {
        CreateTaskRequest {
            execution_profile: None,
            budget: None,
            org_id: None,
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
                tier: None,
            }],
            llm_provider: None,
            statistics: None,
            delivery: None,
            output: OutputConfig::default(),
            task_executor: None,
            extensions: None,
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
            requires: Vec::new(),
            origin: None,
            sub_session_launch: None,
            priority: None,
            origin_front_end: None,
            allowed_tools: None,
            completion_criteria: None,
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

    /// HHP-M4: mark `session_id` direct (its row withholds fields, as a
    /// direct registration's does) and drop its topic, so its next publish
    /// enters a producer-numbered topic.
    async fn as_direct_session(store: &DatabaseSessionStore, session_id: &str) {
        store.active_sessions.remove(session_id);
        let mut sessions = store.sessions.write().await;
        let cached = sessions.get_mut(session_id).expect("the session is cached");
        cached.session.withheld =
            vec![ah_rest_api_contract::SESSION_WITHHELD_WORKSPACE.to_string()];
    }

    /// HHP-M4: a direct session's topic is numbered by its uploads; the hub's
    /// own event on it gets `p.k` (the upload it follows, its store number)
    /// and is stored with that anchor, so a history read rebuilds its id.
    #[tokio::test]
    async fn uploads_number_a_direct_sessions_topic_and_hub_events_get_p_dot_k()
    -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        let db = Arc::new(Database::open_in_memory().await?);
        let store =
            recording_store_with_policy(Arc::clone(&db), tmp.path(), EventStoragePolicy::default())
                .await;
        let session_id =
            store.create_session(&test_request(None)).await?.pop().expect("session id");
        let topics = store.active_sessions().expect("the database store has topics");
        assert_eq!(
            topics.get(&session_id).expect("topic").numbering(),
            Some(crate::active_session::Numbering::Store),
            "a session the hub drives is numbered by the store"
        );
        as_direct_session(&store, &session_id).await;

        let upload =
            |n: u64| SessionEvent::log(SessionLogLevel::Info, format!("upload {n}"), None, n);
        store.publish_session_event_at(&session_id, 1, upload(1)).await?;
        store.publish_session_event_at(&session_id, 2, upload(2)).await?;
        let hub_event = SessionEvent::log(SessionLogLevel::Info, "from the hub".into(), None, 50);
        store.push_event(&session_id, hub_event.clone()).await?;
        store.publish_session_event_at(&session_id, 3, upload(3)).await?;

        let topic = topics.get(&session_id).expect("topic");
        assert_eq!(
            topic.numbering(),
            Some(crate::active_session::Numbering::Producer)
        );
        let ids: Vec<String> =
            topic.subscribe(None).backlog.iter().map(|e| e.id().to_string()).collect();
        // The hub's event is the store's second (after the creation status).
        assert_eq!(ids, ["1", "2", "2.2", "3"]);

        let rows = SessionEventStore::new(db.pool()).read_after(&session_id, 0).await?;
        let stored = rows.last().and_then(|row| row.payload.clone()).expect("the hub event's row");
        assert_eq!(stream_anchor_of(&stored), Some(2));
        assert_eq!(serde_json::from_str::<SessionEvent>(&stored)?, hub_event);
        assert_eq!(
            stream_anchor_of(rows[0].payload.as_deref().expect("payload")),
            None
        );
        Ok(())
    }

    /// HHP-M4 (the wake): every store write that reaches the recording, an
    /// upload or the hub's own event, signals the session's topic at once,
    /// so a follower on the legacy recording tail never waits for its poll.
    /// The poll stays only for writers outside the store.
    #[tokio::test]
    async fn every_recording_write_through_the_store_signals_the_topic_at_once()
    -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        let store = recording_store(tmp.path()).await?;
        let session_id =
            store.create_session(&test_request(None)).await?.pop().expect("session id");
        // A session the store has not cached, with no topic yet: the upload
        // enters one from the row.
        store.active_sessions.remove(&session_id);
        store.sessions.write().await.remove(&session_id);
        let upload = SessionEvent::log(SessionLogLevel::Info, "uploaded".into(), None, 1);
        store.publish_session_event(&session_id, upload).await?;
        let topic = store.active_sessions().and_then(|t| t.get(&session_id)).expect("entered");
        let mut recorded = topic.watch_recorded();
        assert!(
            recorded.borrow_and_update().wrapping_add(0) > 0,
            "the upload signalled"
        );

        let quick = std::time::Duration::from_millis(20);
        store
            .publish_session_event(
                &session_id,
                SessionEvent::log(SessionLogLevel::Info, "again".into(), None, 2),
            )
            .await?;
        tokio::time::timeout(quick, recorded.changed()).await??;
        store
            .push_event(
                &session_id,
                SessionEvent::log(SessionLogLevel::Info, "from the hub".into(), None, 3),
            )
            .await?;
        tokio::time::timeout(quick, recorded.changed()).await??;
        Ok(())
    }

    /// HHP-M4 2b.1: an uploader that numbers every frame (PTY data too) has
    /// gaps in its agent events' numbers; they are published to the topic,
    /// which stays producer-numbered, and still reach the broadcaster.
    #[tokio::test]
    async fn uploads_numbered_with_gaps_stay_on_a_direct_sessions_topic() -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        let store = recording_store(tmp.path()).await?;
        let session_id =
            store.create_session(&test_request(None)).await?.pop().expect("session id");
        as_direct_session(&store, &session_id).await;
        let mut live = store
            .subscribe_session_events(&session_id)
            .await
            .expect("a live session's events");
        let upload =
            |n: u64| SessionEvent::log(SessionLogLevel::Info, format!("upload {n}"), None, n);
        store.publish_session_event_at(&session_id, 1, upload(1)).await?;
        store.publish_session_event_at(&session_id, 3, upload(3)).await?;
        let topic = store.active_sessions().and_then(|t| t.get(&session_id)).expect("topic");
        assert_eq!(topic.history_only(), None);
        let ids: Vec<String> =
            topic.subscribe(None).backlog.iter().map(|e| e.id().to_string()).collect();
        assert_eq!(ids, ["1", "3"]);
        for n in [1, 3] {
            let received =
                tokio::time::timeout(std::time::Duration::from_secs(5), live.recv()).await??;
            assert_eq!(received, upload(n));
        }
        Ok(())
    }

    /// HHP-M4 2b.1 (the harness floor): one uploaded event reaches a follower
    /// of a direct session's topic within 20 ms, and no topic turns
    /// history-only on the way.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_upload_reaches_a_topic_follower_within_20_ms() -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        let store = recording_store(tmp.path()).await?;
        let session_id =
            store.create_session(&test_request(None)).await?.pop().expect("session id");
        as_direct_session(&store, &session_id).await;
        let history_only = || {
            ["gap", "source_changed", "producer_restarted"]
                .iter()
                .map(|reason| {
                    ah_hub_metrics::hub()
                        .topic_history_only_total
                        .get(&[reason])
                        .map_or(0, |counter| counter.get())
                })
                .sum::<u64>()
        };
        let before = history_only();
        // Numbered as the harness numbers them: every frame takes a number.
        store
            .publish_session_event_at(
                &session_id,
                4,
                SessionEvent::log(SessionLogLevel::Info, "first".into(), None, 1),
            )
            .await?;
        let topic = store.follower_topic(&session_id).await.expect("the follower's topic");
        let mut follower = topic.subscribe(topic.last_id());
        let started = std::time::Instant::now();
        store
            .publish_session_event_at(
                &session_id,
                9,
                SessionEvent::log(SessionLogLevel::Info, "hpb:1".into(), None, 2),
            )
            .await?;
        let delivered =
            tokio::time::timeout(std::time::Duration::from_secs(5), follower.recv()).await?;
        let elapsed = started.elapsed();
        match delivered {
            Some(crate::active_session::Delivery::Event(event)) => {
                assert_eq!(event.id().to_string(), "9");
            }
            other => panic!("expected the upload, got {other:?}"),
        }
        assert!(
            elapsed < std::time::Duration::from_millis(20),
            "took {elapsed:?}"
        );
        assert_eq!(history_only(), before, "no topic turned history-only");
        Ok(())
    }

    /// HHP-M6: a store-numbered session's history gap is read on the
    /// `(session_id, seq)` key alone: the events with `after < seq <= through`,
    /// each with its seq (the id its topic gives it), and nothing else of the
    /// history; counted as one gap read of that many events.
    #[tokio::test]
    async fn a_history_gap_is_read_alone_with_its_store_seqs() -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        // A store that keeps the events' payloads in SQLite.
        let store = recording_store_with_policy(
            Arc::new(Database::open_in_memory().await?),
            tmp.path(),
            EventStoragePolicy::Hybrid,
        )
        .await;
        let session_id =
            store.create_session(&test_request(None)).await?.pop().expect("session id");
        let before: Vec<(i64, SessionEvent)> =
            store.get_session_events_between(&session_id, 0, None, None).await?;
        let first_new = before.last().map_or(1, |(seq, _)| seq + 1);
        for n in 0..10 {
            store
                .add_session_event(
                    &session_id,
                    SessionEvent::log(SessionLogLevel::Info, format!("line {n}"), None, 100 + n),
                )
                .await?;
        }
        let all = store.get_session_events_between(&session_id, 0, None, None).await?;
        let seqs: Vec<i64> = all.iter().map(|(seq, _)| *seq).collect();
        assert_eq!(
            seqs,
            (1..=seqs.len() as i64).collect::<Vec<_>>(),
            "gap-free seqs"
        );

        let reads = || {
            ah_hub_metrics::hub()
                .history_gap_reads_total
                .get(&[])
                .map_or(0, |counter| counter.get())
        };
        let events = || {
            ah_hub_metrics::hub()
                .history_gap_read_events_total
                .get(&[])
                .map_or(0, |counter| counter.get())
        };
        let (reads_before, events_before) = (reads(), events());
        let gap = store
            .get_session_events_between(&session_id, first_new + 2, Some(first_new + 5), None)
            .await?;
        assert_eq!(
            gap.iter().map(|(seq, _)| *seq).collect::<Vec<_>>(),
            vec![first_new + 3, first_new + 4, first_new + 5],
            "only the gap, at the store's seqs"
        );
        assert_eq!(
            gap.iter().map(|(_, event)| event.clone()).collect::<Vec<_>>(),
            all.iter()
                .filter(|(seq, _)| (first_new + 3..=first_new + 5).contains(seq))
                .map(|(_, event)| event.clone())
                .collect::<Vec<_>>(),
            "the same events the whole history holds there"
        );
        assert!(reads() > reads_before, "counted as a gap read");
        assert!(events() >= events_before + 3, "of its events");
        let page = store
            .get_session_events_between(&session_id, first_new + 2, None, Some(2))
            .await?;
        assert_eq!(
            page.iter().map(|(seq, _)| *seq).collect::<Vec<_>>(),
            vec![first_new + 3, first_new + 4],
            "a page: the first `limit` of the gap"
        );
        assert!(
            store.pages_store_events(),
            "a Hybrid store pages its events"
        );
        Ok(())
    }

    /// HHP-M4: a session the store has not cached (a direct registration
    /// writes only its row) still enters its topic on its first upload, from
    /// its row, so uploads reach followers before anyone reads the session.
    #[tokio::test]
    async fn an_upload_for_an_uncached_session_enters_its_topic_from_the_row() -> anyhow::Result<()>
    {
        let tmp = tempfile::tempdir()?;
        let store = recording_store(tmp.path()).await?;
        let session_id =
            store.create_session(&test_request(None)).await?.pop().expect("session id");
        let topics = store.active_sessions().expect("the database store has topics");
        topics.remove(&session_id);
        store.sessions.write().await.remove(&session_id);

        let upload = SessionEvent::log(SessionLogLevel::Info, "uploaded".into(), None, 1);
        store.publish_session_event_at(&session_id, 1, upload).await?;
        assert!(
            topics.get(&session_id).is_some(),
            "the upload entered the session's topic"
        );
        Ok(())
    }

    #[test]
    fn a_stream_anchor_rides_in_the_payload_and_decoding_ignores_it() {
        let event = SessionEvent::log(SessionLogLevel::Info, "x".into(), None, 1);
        let (_, payload) = durable_session_event_kind(&event).expect("kind");
        let anchored = with_stream_anchor(payload.clone(), 41);
        assert_eq!(stream_anchor_of(&anchored), Some(41));
        assert_eq!(stream_anchor_of(&payload), None);
        assert_eq!(
            serde_json::from_str::<SessionEvent>(&anchored).expect("decode"),
            event
        );
        assert_eq!(with_stream_anchor("{}".into(), 3), "{\"stream_anchor\":3}");
    }

    /// An uploaded event published at its producer's number reaches the
    /// session's live subscribers (the seam recording upload calls, HHP-M4).
    #[tokio::test]
    async fn an_event_published_at_its_producer_seq_reaches_live_subscribers() -> anyhow::Result<()>
    {
        let tmp = tempfile::tempdir()?;
        let store = recording_store(tmp.path()).await?;
        let session_id =
            store.create_session(&test_request(None)).await?.pop().expect("session id");
        let mut live = store
            .subscribe_session_events(&session_id)
            .await
            .expect("a live session's events");
        let uploaded = SessionEvent::log(SessionLogLevel::Info, "uploaded".into(), None, 7);
        store.publish_session_event_at(&session_id, 7, uploaded.clone()).await?;
        let received =
            tokio::time::timeout(std::time::Duration::from_secs(5), live.recv()).await??;
        assert_eq!(received, uploaded);
        Ok(())
    }

    /// HHP-M4: every event the store appends is published to the session's
    /// topic at its durable per-session `session_events.seq`, the position a
    /// history read serves it at, so a follower's `Last-Event-ID` means the
    /// same event in the ring and in history.
    #[tokio::test]
    async fn appended_events_are_published_to_the_topic_at_their_durable_seq() -> anyhow::Result<()>
    {
        let tmp = tempfile::tempdir()?;
        let db = Arc::new(Database::open_in_memory().await?);
        let store =
            recording_store_with_policy(Arc::clone(&db), tmp.path(), EventStoragePolicy::default())
                .await;
        let session_id =
            store.create_session(&test_request(None)).await?.pop().expect("session id");
        let topics = store.active_sessions().expect("the database store has topics");
        let topic = topics.get(&session_id).expect("the new session entered its topic");
        // The creation's status event is the session's first.
        assert_eq!(topic.last_seq(), Some(1));

        for n in 0..5u64 {
            store
                .push_event(
                    &session_id,
                    SessionEvent::log(SessionLogLevel::Info, format!("line {n}"), None, 100 + n),
                )
                .await?;
        }
        let renumbers = crate::active_session::topic_renumbers_total();
        let rows = SessionEventStore::new(db.pool()).read_after(&session_id, 0).await?;
        let backlog = topic.subscribe(None).backlog;
        assert_eq!(backlog.len(), rows.len());
        for (published, row) in backlog.iter().zip(&rows) {
            assert_eq!(published.seq(), row.seq as u64);
            let stored: SessionEvent =
                serde_json::from_str(row.payload.as_deref().expect("payload"))?;
            assert_eq!(published.event(), &stored);
        }
        assert_eq!(crate::active_session::topic_renumbers_total(), renumbers);

        store.delete_session(&session_id).await?;
        assert!(
            topics.get(&session_id).is_none(),
            "a deleted session's topic is removed"
        );
        Ok(())
    }

    async fn recording_store_with_policy(
        db: Arc<Database>,
        recordings_dir: &Path,
        policy: EventStoragePolicy,
    ) -> DatabaseSessionStore {
        let writers = Arc::new(AhrEventWriterRegistry::new(
            recordings_dir.to_path_buf(),
            policy,
        ));
        DatabaseSessionStore::with_ahr_writers(db, writers)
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

    // Real file-backed SQLite and production store/cache/reload. No store,
    // filesystem, database, configuration or wait result is substituted.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn session_output_survives_durable_reload_cache_and_legacy_absence() -> anyhow::Result<()>
    {
        use sqlx::Row;
        let directory = tempfile::tempdir()?;
        let url = format!(
            "sqlite://{}?mode=rwc",
            directory.path().join("output.sqlite").display()
        );
        let db = Arc::new(Database::open(&url, &Default::default()).await?);
        let store = DatabaseSessionStore::new(Arc::clone(&db));
        let id = store.create_session(&test_request(None)).await?.pop().expect("task session");
        let mut session = store.get_session(&id).await?.expect("task session");
        assert_eq!(
            session.output, None,
            "task creation keeps its legacy one-turn mode"
        );
        assert!(session.non_interactive());
        for output in [
            Some(OutputConfig::default()),
            Some(OutputConfig {
                non_interactive: true,
                format: OutputFormatConfig::StreamJson,
                flavor: OutputFlavorConfig::Ah,
            }),
            None,
        ] {
            session.output = output;
            // Write through another real store, leaving this store's previous
            // cache intact until its next read reconciles the durable value.
            let writer = DatabaseSessionStore::new(Arc::clone(&db));
            writer.update_session(&id, &session).await?;
            let row = sqlx::query("SELECT runtime_config FROM sessions WHERE id = ?")
                .bind(&id)
                .fetch_one(db.pool())
                .await?;
            let raw: String = row.try_get("runtime_config")?;
            let value: serde_json::Value = serde_json::from_str(&raw)?;
            assert_eq!(
                value.get("output").cloned(),
                output.map(|mode| serde_json::to_value(mode).unwrap())
            );
            // A new database connection and empty store cache must restore the
            // real durable value, including non-default format/flavor and None.
            let reopened = Arc::new(Database::open(&url, &Default::default()).await?);
            let cold = DatabaseSessionStore::new(reopened);
            let restored = cold.get_session(&id).await?.expect("durable session");
            assert_eq!(restored.output, output);
            assert_eq!(
                restored.non_interactive(),
                output.is_none_or(|mode| mode.non_interactive)
            );
            assert_eq!(
                cold.get_session(&id).await?.expect("cached reload").output,
                output
            );
            // Existing cache must also reconcile an authoritative durable change.
            assert_eq!(
                store.get_session(&id).await?.expect("merged cache").output,
                output
            );
        }
        Ok(())
    }

    #[test]
    #[serial_test::parallel(env)]
    fn batch_event_refresh_preserves_an_event_appended_after_the_snapshot() -> anyhow::Result<()> {
        let mut log = TestLog::new("batch-event-refresh-concurrent-append")?;
        let session_id = "session-concurrent-terminal".to_string();
        let running = SessionEvent::status(SessionStatus::Running, 1_000);
        let completed = SessionEvent::status(SessionStatus::Completed, 2_000);
        let mut projected = HashMap::from([(session_id.clone(), vec![running.clone()])]);
        let mut cache = HashMap::from([(session_id.clone(), vec![running, completed])]);

        refresh_projected_session_events(&mut projected, &mut cache);
        log.record(format!(
            "refreshed statuses: {:?}",
            statuses(&projected[&session_id])
        ))?;

        assert_eq!(
            statuses(&projected[&session_id]),
            vec![SessionStatus::Running, SessionStatus::Completed],
            "the response projection must retain the event published after its first cache snapshot"
        );
        assert_eq!(
            cache.get(&session_id),
            projected.get(&session_id),
            "refreshing the cache must not erase the concurrently published terminal event"
        );
        Ok(())
    }

    async fn mark_persisted_session_status(
        db: &Database,
        session_id: &str,
        status: &str,
        ended_at: Option<DateTime<Utc>>,
    ) -> anyhow::Result<()> {
        let tenant = TenantContext::default();
        let db_store = DbSessionStore::new(db.pool(), &tenant);
        let mut record = db_store.get(session_id).await?.expect("session record");
        record.status = status.to_string();
        record.ended_at = ended_at.map(|timestamp| timestamp.to_rfc3339());
        db_store.update(&record).await?;
        Ok(())
    }

    async fn mark_cached_session_status(
        store: &DatabaseSessionStore,
        session_id: &str,
        status: SessionStatus,
        ended_at: Option<DateTime<Utc>>,
    ) {
        let mut sessions = store.sessions.write().await;
        let session = sessions.get_mut(session_id).expect("cached session");
        session.session.status = status;
        session.session.ended_at = ended_at;
    }

    #[test]
    #[serial_test::parallel(env)]
    fn persisted_starting_point_build_is_discarded_when_canonical_identity_differs()
    -> anyhow::Result<()> {
        let mut log = TestLog::new("discard-stale-starting-point-build-metadata")?;
        let canonical = StartingPointSelection::image_backed(
            "sp-canonical",
            "sp-artifact-sha256-canonical",
            None,
        );
        let persisted =
            StartingPointSelection::image_backed("sp-canonical", "sp-artifact-sha256-stale", None)
                .with_build(StartingPointBuildMetadata {
                    status: StartingPointBuildStatus::CacheHit,
                    materialization_key: Some("stale-materialization-key".to_string()),
                });

        let restored =
            retain_persisted_starting_point_build(Some(canonical.clone()), Some(persisted))
                .expect("canonical selection must be retained");
        assert_eq!(restored, canonical);
        assert!(
            restored.build.is_none(),
            "a runtime envelope for another artifact must not override canonical DB provenance"
        );
        log.record("stale runtime-envelope build metadata discarded")?;

        Ok(())
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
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

    /// A session update that names no parent must not erase the parent the
    /// spawn recorded.
    ///
    /// `InternalSession` carries parentage as a `Vec<String>`, and a projection
    /// an executor writes while advancing a session's status does not know what
    /// spawned it, so it names nothing. `update_session` therefore merges:
    /// a record that names no parent keeps the parent the row already holds.
    ///
    /// The merge asks `ah_local_db::SpawnParentage` whether the incoming record
    /// names a parent, and that is load-bearing rather than stylistic.
    /// `SpawnParentage::Detached` writes NO column, so the guard this replaced
    /// — comparing the column against the literal `"[]"` — stopped matching the
    /// detached projection the moment the shared encoding landed, and silently
    /// let that projection overwrite a recorded parent with nothing. The
    /// erasure is invisible to every other assertion in this suite, which is
    /// why it is pinned here.
    ///
    /// @tag fanout
    /// @tag ah-rest-server
    /// @spec specs/Task-Orchestration-SDK.md
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_a_projection_naming_no_parent_does_not_erase_a_recorded_parent()
    -> anyhow::Result<()> {
        let mut log = TestLog::new("projection-must-not-erase-recorded-parentage")?;
        let db = Arc::new(Database::open_in_memory().await?);
        let store = DatabaseSessionStore::new(Arc::clone(&db));
        let spawner = "the-session-that-spawned-this-one";

        let session_id = store
            .create_session(&test_request(Some(spawner.to_string())))
            .await?
            .pop()
            .expect("session id");

        let tenant = TenantContext::default();
        let db_store = DbSessionStore::new(db.pool(), &tenant);
        let spawned = db_store.get(&session_id).await?.expect("the spawned row");
        log.record(format!(
            "row after the spawn: {:?}",
            spawned.parent_session_ids
        ))?;
        // The premise, asserted rather than assumed: without a recorded parent
        // there is nothing for the merge to erase and the test would pass for
        // the wrong reason.
        assert_eq!(
            ah_local_db::SpawnParentage::decode(spawned.parent_session_ids.as_deref()),
            ah_local_db::SpawnParentage::of_spawner(spawner),
            "the spawn must record its parent before the merge can be tested"
        );

        // What an executor sends when the session starts running: the session
        // as it knows it, which is without the parentage it never carried.
        let mut projection = store.get_session(&session_id).await?.expect("the cached session");
        projection.session.parent_session_ids = Vec::new();
        projection.session.status = SessionStatus::Running;
        store.update_session(&session_id, &projection).await?;

        let merged = db_store.get(&session_id).await?.expect("the row after the update");
        log.record(format!(
            "row after the projection: {:?}",
            merged.parent_session_ids
        ))?;
        assert_eq!(
            ah_local_db::SpawnParentage::decode(merged.parent_session_ids.as_deref()),
            ah_local_db::SpawnParentage::of_spawner(spawner),
            "a projection that names no parent erased the parentage the spawn recorded"
        );

        Ok(())
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
        cached.session.starting_point_selection = Some(
            StartingPointSelection::image_backed(
                starting_point_id,
                selected_artifact_identity,
                Some(fallback_reason.to_string()),
            )
            .with_build(StartingPointBuildMetadata {
                status: StartingPointBuildStatus::Built,
                materialization_key: Some("materialization-m64-cold-reload".to_string()),
            }),
        );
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
        assert_eq!(
            selection.build,
            Some(StartingPointBuildMetadata {
                status: StartingPointBuildStatus::Built,
                materialization_key: Some("materialization-m64-cold-reload".to_string()),
            }),
            "cold reload must preserve launch-time Layer-4 build metadata"
        );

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
        assert_eq!(
            json.pointer("/startingPointSelection/build/status")
                .and_then(|value| value.as_str()),
            Some("built")
        );
        assert_eq!(
            json.pointer("/startingPointSelection/build/materializationKey")
                .and_then(|value| value.as_str()),
            Some("materialization-m64-cold-reload")
        );

        Ok(())
    }

    #[test]
    #[serial_test::parallel(env)]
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
            agentharborfs_branch_id: None,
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
            result: None,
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

    /// A late lifecycle write for a deleted session must not bring it back.
    ///
    /// `DELETE /sessions/{id}` cancels the session and then deletes it, but the
    /// executor's own bookkeeping for that session (the reaper recording how
    /// the agent exited, a status transition already in flight) can land
    /// afterwards, holding a copy taken before the delete. `update_session`
    /// used to insert that copy into the cache unconditionally, so the deleted
    /// session came back: `get_session` served it from the cache (in whatever
    /// status the stale copy carried, typically `completed`), the unfiltered
    /// listing showed it again, and its status change was appended to the
    /// event log, which is what a dormant `GET /sessions/{id}` is rebuilt from.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn database_store_late_update_does_not_resurrect_a_deleted_session() -> anyhow::Result<()>
    {
        let mut log = TestLog::new("late-update-does-not-resurrect-deleted-session")?;
        let db = Arc::new(Database::open_in_memory().await?);
        let store = DatabaseSessionStore::new(Arc::clone(&db));
        let session_id =
            store.create_session(&test_request(None)).await?.pop().expect("session id");
        let mut stale = store.get_session(&session_id).await?.expect("the created session");
        let events_before = store.get_session_events(&session_id).await?.len();
        log.record(format!(
            "created {session_id} with {events_before} event(s)"
        ))?;

        store.delete_session(&session_id).await?;
        assert!(store.get_session(&session_id).await?.is_none());

        // The executor finishes with the session using the copy it read before
        // the delete: a progress write, then the reaper recording the exit.
        store.update_session(&session_id, &stale).await?;
        stale.session.status = SessionStatus::Completed;
        stale.session.ended_at = Some(Utc::now());
        store.update_session(&session_id, &stale).await?;
        log.record("applied two late updates from a pre-delete copy")?;

        let resurrected = store.get_session(&session_id).await?;
        assert!(
            resurrected.is_none(),
            "a late update brought the deleted session back as {:?}; see {}",
            resurrected.map(|session| session.session.status),
            log.path.display()
        );
        let listed = store.list_sessions(&FilterQuery::default()).await?;
        assert!(
            listed.iter().all(|session| session.id != session_id),
            "the deleted session is listed again; see {}",
            log.path.display()
        );
        assert!(
            store.get_session_events(&session_id).await?.iter().all(|event| !matches!(
                event,
                SessionEvent::Status(status) if status.status == SessionStatus::Completed
            )),
            "the late update appended a status event to a deleted session's history; see {}",
            log.path.display()
        );
        Ok(())
    }

    /// A read that refreshes the cache while a writer updates the session
    /// keeps the writer's cache-only fields. The interleaving is the one a
    /// concurrent `get_session` hits: it copies the cached entry, an
    /// `update_session` lands (here, the workspace mount path, which the
    /// durable row does not carry), and only then does the read write its
    /// merged copy back. Driven step by step through the store's own refresh,
    /// so the race is reproduced deterministically; real in-memory database.
    #[tokio::test]
    async fn database_store_refresh_keeps_a_concurrent_update() -> anyhow::Result<()> {
        let db = Arc::new(Database::open_in_memory().await?);
        let store = DatabaseSessionStore::new(Arc::clone(&db));
        let session_id =
            store.create_session(&test_request(None)).await?.pop().expect("session id");

        // The reader's copy, taken before the update.
        let reader_copy = store.sessions.read().await.get(&session_id).cloned().expect("cached");
        let tenant =
            store.tenant_context_for_session_record(&session_id, Some(&reader_copy)).await?;

        let mut updated = store.get_session(&session_id).await?.expect("the created session");
        updated.session.workspace.mount_path = "/workspaces/updated".to_string();
        store.update_session(&session_id, &updated).await?;

        let refreshed =
            store.refresh_cached_session_from_db(&session_id, reader_copy, &tenant).await?;
        assert_eq!(
            refreshed.session.workspace.mount_path,
            "/workspaces/updated"
        );
        let read_back = store.get_session(&session_id).await?.expect("the session");
        assert_eq!(
            read_back.session.workspace.mount_path, "/workspaces/updated",
            "a refresh that raced the update wrote its older copy back"
        );
        Ok(())
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn database_store_get_session_refreshes_stale_cached_lifecycle_from_db()
    -> anyhow::Result<()> {
        let mut log = TestLog::new("get-session-refreshes-stale-cache")?;
        let db = Arc::new(Database::open_in_memory().await?);
        let store = DatabaseSessionStore::new(Arc::clone(&db));
        let session_id =
            store.create_session(&test_request(None)).await?.pop().expect("session id");
        let ended_at = DateTime::parse_from_rfc3339("2026-07-06T00:02:20Z")?.with_timezone(&Utc);
        log.record(format!("created session {session_id}"))?;

        mark_persisted_session_status(db.as_ref(), &session_id, "completed", Some(ended_at))
            .await?;
        mark_cached_session_status(&store, &session_id, SessionStatus::Provisioning, None).await;

        let loaded = store.get_session(&session_id).await?.expect("session should be readable");
        assert_eq!(loaded.session.status, SessionStatus::Completed);
        assert_eq!(loaded.session.ended_at, Some(ended_at));

        let cached = store
            .sessions
            .read()
            .await
            .get(&session_id)
            .expect("refreshed cache should be present")
            .clone();
        assert_eq!(cached.session.status, SessionStatus::Completed);
        assert_eq!(cached.session.ended_at, Some(ended_at));

        Ok(())
    }

    /// A session's Manager consent written to its row after the server cached
    /// it (a direct launch's daemon registering it again, BRM6) is the one
    /// the store answers, which is what the evaluation scheduler enforces
    /// (`specs/Manager-Agent.md` FM-AREQ8).
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn database_store_get_session_reads_the_rows_manager_consent_over_the_cache()
    -> anyhow::Result<()> {
        let db = Arc::new(Database::open_in_memory().await?);
        let store = DatabaseSessionStore::new(Arc::clone(&db));
        let session_id =
            store.create_session(&test_request(None)).await?.pop().expect("session id");
        store
            .sessions
            .write()
            .await
            .get_mut(&session_id)
            .expect("cached")
            .manager_request = None;

        let tenant = TenantContext::default();
        let db_store = DbSessionStore::new(db.pool(), &tenant);
        let mut record = db_store.get(&session_id).await?.expect("session record");
        let mut config: serde_json::Value =
            serde_json::from_str(record.runtime_config.as_deref().unwrap_or("{}"))?;
        config[PERSISTED_MANAGER_REQUEST_KEY] = serde_json::json!({ "autoAnswer": ["questions"] });
        record.runtime_config = Some(config.to_string());
        db_store.update(&record).await?;

        let loaded = store.get_session(&session_id).await?.expect("session should be readable");
        assert_eq!(
            loaded.manager_request,
            Some(ah_rest_api_contract::ManagerRequest {
                auto_answer: vec![ah_domain_types::AutoAnswerCategory::Questions],
                question_automation: None,
                auto_answer_timing: None,
            })
        );
        Ok(())
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn database_store_get_session_for_tenant_refreshes_stale_unscoped_cache_from_db()
    -> anyhow::Result<()> {
        let mut log = TestLog::new("get-session-for-tenant-refreshes-stale-cache")?;
        let db = Arc::new(Database::open_in_memory().await?);
        let store = DatabaseSessionStore::new(Arc::clone(&db));
        let session_id =
            store.create_session(&test_request(None)).await?.pop().expect("session id");
        let ended_at = DateTime::parse_from_rfc3339("2026-07-06T00:03:20Z")?.with_timezone(&Utc);
        log.record(format!("created unscoped session {session_id}"))?;

        mark_persisted_session_status(db.as_ref(), &session_id, "completed", Some(ended_at))
            .await?;
        mark_cached_session_status(&store, &session_id, SessionStatus::Running, None).await;

        let tenant = TenantContext::default();
        let loaded = store
            .get_session_for_tenant(&session_id, tenant.org_id().as_str(), true)
            .await?
            .expect("single-user tenant lookup should read unscoped session");
        assert_eq!(loaded.session.status, SessionStatus::Completed);
        assert_eq!(loaded.session.ended_at, Some(ended_at));

        Ok(())
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn database_store_list_sessions_for_tenant_filters_after_refreshing_stale_cache()
    -> anyhow::Result<()> {
        let mut log = TestLog::new("list-sessions-for-tenant-refreshes-stale-cache")?;
        let db = Arc::new(Database::open_in_memory().await?);
        let store = DatabaseSessionStore::new(Arc::clone(&db));
        let session_id =
            store.create_session(&test_request(None)).await?.pop().expect("session id");
        let ended_at = DateTime::parse_from_rfc3339("2026-07-06T00:04:20Z")?.with_timezone(&Utc);
        log.record(format!("created session {session_id}"))?;

        mark_persisted_session_status(db.as_ref(), &session_id, "completed", Some(ended_at))
            .await?;
        mark_cached_session_status(&store, &session_id, SessionStatus::Running, None).await;

        let tenant = TenantContext::default();
        let running_filter = FilterQuery {
            status: Some("running".to_string()),
            ..FilterQuery::default()
        };
        let running = store
            .list_sessions_for_tenant(&running_filter, tenant.org_id().as_str(), true)
            .await?;
        assert!(
            running.is_empty(),
            "stale cached running status must not survive tenant list filtering: {running:?}"
        );

        let completed_filter = FilterQuery {
            status: Some("completed".to_string()),
            ..FilterQuery::default()
        };
        let completed = store
            .list_sessions_for_tenant(&completed_filter, tenant.org_id().as_str(), true)
            .await?;
        assert_eq!(completed.len(), 1);
        assert_eq!(completed[0].id, session_id);
        assert_eq!(completed[0].status, SessionStatus::Completed);
        assert_eq!(completed[0].ended_at, Some(ended_at));

        let bounded_running = store
            .list_session_prefix_for_team(
                &running_filter,
                tenant.org_id().as_str(),
                None,
                true,
                Some(1),
            )
            .await?;
        assert_eq!(bounded_running.total, 0);
        assert!(
            bounded_running.sessions.is_empty(),
            "SQL-excluded persisted rows must not be re-added from stale warm cache"
        );

        Ok(())
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn database_store_session_prefix_does_not_readd_another_team_from_warm_cache()
    -> anyhow::Result<()> {
        let mut log = TestLog::new("database-session-prefix-team-cache-isolation")?;
        let db = Arc::new(Database::open_in_memory().await?);
        let store = DatabaseSessionStore::new(Arc::clone(&db));
        let tenant = TenantContext::default();
        let team_a = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
        let team_b = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";

        let session_a = store
            .create_session(&test_request(None))
            .await?
            .pop()
            .expect("team A session id");
        let session_b = store
            .create_session(&test_request(None))
            .await?
            .pop()
            .expect("team B session id");
        for (session_id, team_id) in [(&session_a, team_a), (&session_b, team_b)] {
            sqlx::query("UPDATE sessions SET team_id = ? WHERE id = ?")
                .bind(team_id)
                .bind(session_id)
                .execute(db.pool())
                .await?;
        }
        log.record("persisted two cached sessions under separate teams in one organization")?;

        for (team_id, expected_id, rejected_id) in [
            (team_a, &session_a, &session_b),
            (team_b, &session_b, &session_a),
        ] {
            let snapshot = store
                .list_session_prefix_for_team(
                    &FilterQuery::default(),
                    tenant.org_id().as_str(),
                    Some(team_id),
                    false,
                    None,
                )
                .await?;
            assert_eq!(snapshot.total, 1, "selected team must have one session");
            assert_eq!(
                snapshot.sessions.iter().map(|session| session.id.as_str()).collect::<Vec<_>>(),
                vec![expected_id.as_str()],
                "switching teams must not re-add {rejected_id} from the warm cache"
            );
        }

        Ok(())
    }

    /// Hub Hot-Path Performance L4: the cache holds the sessions that have
    /// not ended plus at most `ENDED_SESSIONS_CACHED` ended ones, while
    /// sessions are created, ended and listed; a dropped session is read
    /// from its row; the sessions that have not ended are never dropped.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn the_session_cache_never_exceeds_its_bound() -> anyhow::Result<()> {
        let db = Arc::new(Database::open_in_memory().await?);
        let store = DatabaseSessionStore::new(Arc::clone(&db));
        let tenant = TenantContext::default();
        let mut running = Vec::new();
        let mut ended = Vec::new();
        let bound = |running: usize| running + ENDED_SESSIONS_CACHED;
        for index in 0..(ENDED_SESSIONS_CACHED * 4) {
            let mut request = test_request(None);
            request.prompt = format!("session {index:04}");
            let session_id = store.create_session(&request).await?.remove(0);
            if index % 50 == 0 {
                let mut session = store.get_session(&session_id).await?.expect("created");
                session.session.status = SessionStatus::Running;
                store.update_session(&session_id, &session).await?;
                running.push(session_id);
            } else {
                let mut session = store.get_session(&session_id).await?.expect("created");
                session.session.status = SessionStatus::Completed;
                store.update_session(&session_id, &session).await?;
                ended.push(session_id);
            }
            if index % 64 == 0 {
                store
                    .list_session_prefix_for_team(
                        &FilterQuery::default(),
                        tenant.org_id().as_str(),
                        None,
                        false,
                        Some(50),
                    )
                    .await?;
            }
            let cached = store.sessions.read().await.len();
            assert!(
                cached <= bound(running.len()) + 1,
                "after {index}: {cached} cached, {} running",
                running.len()
            );
        }
        let cache = store.sessions.read().await;
        assert!(
            cache.len() <= bound(running.len()),
            "{} cached",
            cache.len()
        );
        assert!(
            running.iter().all(|session_id| cache.contains_key(session_id)),
            "a session that has not ended stays cached"
        );
        let oldest_ended = ended.first().expect("ended sessions").clone();
        assert!(
            !cache.contains_key(&oldest_ended),
            "the oldest ended session is dropped"
        );
        drop(cache);
        let read = store.get_session(&oldest_ended).await?.expect("read from its row");
        assert_eq!(read.session.status, SessionStatus::Completed);
        assert_eq!(read.session.task.prompt, "session 0001");
        Ok(())
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn database_store_session_prefix_decodes_only_requested_persisted_rows()
    -> anyhow::Result<()> {
        let mut log = TestLog::new("database-session-prefix-bounds-decoding")?;
        let db = Arc::new(Database::open_in_memory().await?);
        let writer = DatabaseSessionStore::new(Arc::clone(&db));
        for index in 0..120u32 {
            let mut request = test_request(None);
            request.prompt = format!("historical session {index:03}");
            writer.create_session(&request).await?;
        }
        log.record("persisted 120 sessions through the production store")?;

        let fresh_store = DatabaseSessionStore::new(Arc::clone(&db));
        let tenant = TenantContext::default();
        let snapshot = fresh_store
            .list_session_prefix_for_team(
                &FilterQuery::default(),
                tenant.org_id().as_str(),
                None,
                false,
                Some(3),
            )
            .await?;

        assert_eq!(snapshot.total, 120);
        assert_eq!(snapshot.sessions.len(), 3);
        assert!(
            fresh_store.sessions.read().await.is_empty(),
            "a list reads the cache and never fills it (Hub Hot-Path Performance L4)"
        );
        Ok(())
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn database_store_session_prefix_preserves_cache_only_create_race() -> anyhow::Result<()>
    {
        let mut log = TestLog::new("database-session-prefix-cache-only-race")?;
        let db = Arc::new(Database::open_in_memory().await?);
        let store = DatabaseSessionStore::new(Arc::clone(&db));
        let session_id =
            store.create_session(&test_request(None)).await?.pop().expect("session id");
        let tenant = TenantContext::default();
        DbSessionStore::new(db.pool(), &tenant).delete(&session_id).await?;
        log.record(format!(
            "removed persisted row for cached session {session_id}"
        ))?;

        let snapshot = store
            .list_session_prefix_for_team(
                &FilterQuery::default(),
                tenant.org_id().as_str(),
                None,
                true,
                Some(1),
            )
            .await?;
        assert_eq!(snapshot.total, 1);
        assert_eq!(snapshot.sessions.len(), 1);
        assert_eq!(snapshot.sessions[0].id, session_id);
        Ok(())
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn database_store_session_prefix_preserves_task_filtered_cache_only_create_race()
    -> anyhow::Result<()> {
        let mut log = TestLog::new("database-session-prefix-task-cache-only-race")?;
        let source_db = Arc::new(Database::open_in_memory().await?);
        let source = DatabaseSessionStore::new(Arc::clone(&source_db));
        let session_id =
            source.create_session(&test_request(None)).await?.pop().expect("session id");
        let internal =
            source.get_session(&session_id).await?.expect("source session should be cached");

        let db = Arc::new(Database::open_in_memory().await?);
        let store = DatabaseSessionStore::new(Arc::clone(&db));
        let task_id = "task-cache-only-race";
        let tenant = TenantContext::default();
        TaskStore::new(db.pool(), &tenant)
            .create(&CreateTaskParams {
                id: Some(TaskId(task_id.to_string())),
                prompt: "cache-only task filter regression".to_string(),
                workspace_path: None,
                created_by_user_id: None,
            })
            .await?;
        store.insert_session(internal, Some(task_id.to_string()), None).await?;
        DbSessionStore::new(db.pool(), &tenant).delete(&session_id).await?;
        log.record(format!(
            "removed persisted row for task-bound cached session {session_id}"
        ))?;

        let matching = store
            .list_session_prefix_for_team(
                &FilterQuery {
                    task_id: Some(task_id.to_string()),
                    ..FilterQuery::default()
                },
                tenant.org_id().as_str(),
                None,
                true,
                Some(1),
            )
            .await?;
        assert_eq!(matching.total, 1);
        assert_eq!(matching.sessions.len(), 1);
        assert_eq!(matching.sessions[0].id, session_id);

        let nonmatching = store
            .list_session_prefix_for_team(
                &FilterQuery {
                    task_id: Some("different-task".to_string()),
                    ..FilterQuery::default()
                },
                tenant.org_id().as_str(),
                None,
                true,
                Some(1),
            )
            .await?;
        assert_eq!(nonmatching.total, 0);
        assert!(nonmatching.sessions.is_empty());
        Ok(())
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn database_store_cache_only_create_race_stays_with_owning_team_before_and_after_row()
    -> anyhow::Result<()> {
        let mut log = TestLog::new("database-session-cache-only-owning-team-race")?;
        let source_db = Arc::new(Database::open_in_memory().await?);
        let source = DatabaseSessionStore::new(Arc::clone(&source_db));
        let source_id = source
            .create_session(&test_request(None))
            .await?
            .pop()
            .expect("source session id");
        let mut internal =
            source.get_session(&source_id).await?.expect("source session should be cached");
        internal.events.clear();

        let db = Arc::new(Database::open_in_memory().await?);
        let store = DatabaseSessionStore::new(Arc::clone(&db));
        let tenant = TenantContext::default();
        internal.session.org_id = Some(tenant.org_id().as_str().to_string());
        let team_a = ah_local_db::TeamId::new("aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa")?;
        let team_b = ah_local_db::TeamId::new("bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb")?;
        for (team, slug) in [(&team_a, "cache-race-a"), (&team_b, "cache-race-b")] {
            sqlx::query(
                "INSERT INTO teams (id, org_id, name, slug, status) VALUES (?, ?, ?, ?, 'active')",
            )
            .bind(team.as_str())
            .bind(tenant.org_id().as_str())
            .bind(slug)
            .bind(slug)
            .execute(db.pool())
            .await?;
        }
        let task_id = "task-team-a-cache-only-race";
        TaskStore::new(db.pool(), &tenant)
            .with_team(Some(team_a.clone()))
            .create(&CreateTaskParams {
                id: Some(TaskId(task_id.to_string())),
                prompt: "team A cache-only ownership regression".to_string(),
                workspace_path: None,
                created_by_user_id: None,
            })
            .await?;

        // This is the production hosted-BYO ordering: task is durable, then the
        // live session + task mapping are cached, while no `sessions` row exists.
        store
            .cache_persisted_session_for_team(
                internal.clone(),
                Some(task_id.to_string()),
                Some(&team_a),
            )
            .await?;
        assert!(
            DbSessionStore::new(db.pool(), &tenant)
                .get(&internal.session.id)
                .await?
                .is_none(),
            "regression fixture must exercise the real cache-before-row window"
        );
        log.record("cached team-A hosted session with task mapping and no sessions row")?;

        let candidate_ids = vec![internal.session.id.clone()];
        assert!(
            store
                .existing_session_ids_for_team(
                    &candidate_ids,
                    tenant.org_id().as_str(),
                    Some(team_b.as_str()),
                    false,
                )
                .await?
                .is_empty(),
            "Team B must not validate Team A's cache-only session ID"
        );
        let team_a_bindings = store
            .session_ids_by_task_for_team(
                &[task_id.to_string()],
                tenant.org_id().as_str(),
                Some(team_a.as_str()),
                false,
            )
            .await?;
        assert_eq!(
            team_a_bindings.get(task_id),
            Some(&HashSet::from([internal.session.id.clone()])),
            "the owning team must validate the cache-before-row task binding"
        );
        assert!(
            store
                .session_ids_by_task_for_team(
                    &[task_id.to_string()],
                    tenant.org_id().as_str(),
                    Some(team_b.as_str()),
                    false,
                )
                .await?
                .get(task_id)
                .is_none_or(HashSet::is_empty),
            "another team must not validate the cache-before-row task binding"
        );

        let filter = FilterQuery {
            task_id: Some(task_id.to_string()),
            ..FilterQuery::default()
        };
        for bounded in [false, true] {
            let team_b_sessions = if bounded {
                store
                    .list_session_prefix_for_team(
                        &filter,
                        tenant.org_id().as_str(),
                        Some(team_b.as_str()),
                        false,
                        None,
                    )
                    .await?
                    .sessions
            } else {
                store
                    .list_sessions_for_team(
                        &filter,
                        tenant.org_id().as_str(),
                        Some(team_b.as_str()),
                        false,
                    )
                    .await?
            };
            assert!(
                team_b_sessions.is_empty(),
                "same-org Team B must not observe Team A's cache-only session"
            );
            let team_a_sessions = if bounded {
                store
                    .list_session_prefix_for_team(
                        &filter,
                        tenant.org_id().as_str(),
                        Some(team_a.as_str()),
                        false,
                        None,
                    )
                    .await?
                    .sessions
            } else {
                store
                    .list_sessions_for_team(
                        &filter,
                        tenant.org_id().as_str(),
                        Some(team_a.as_str()),
                        false,
                    )
                    .await?
            };
            assert_eq!(
                team_a_sessions.iter().map(|session| session.id.as_str()).collect::<Vec<_>>(),
                vec![internal.session.id.as_str()],
                "owning Team A must retain cache-only create-race visibility"
            );
        }

        let mut record = DatabaseSessionStore::internal_session_to_record(&internal)?;
        record.task_id = Some(task_id.to_string());
        DbSessionStore::new(db.pool(), &tenant)
            .with_team(Some(team_a.clone()))
            .insert(&record)
            .await?;
        log.record("inserted the durable team-stamped sessions row")?;

        for bounded in [false, true] {
            let team_b_sessions = if bounded {
                store
                    .list_session_prefix_for_team(
                        &filter,
                        tenant.org_id().as_str(),
                        Some(team_b.as_str()),
                        false,
                        None,
                    )
                    .await?
                    .sessions
            } else {
                store
                    .list_sessions_for_team(
                        &filter,
                        tenant.org_id().as_str(),
                        Some(team_b.as_str()),
                        false,
                    )
                    .await?
            };
            assert!(
                team_b_sessions.is_empty(),
                "same-org Team B must not observe Team A after the row is durable"
            );
            let team_a_sessions = if bounded {
                store
                    .list_session_prefix_for_team(
                        &filter,
                        tenant.org_id().as_str(),
                        Some(team_a.as_str()),
                        false,
                        None,
                    )
                    .await?
                    .sessions
            } else {
                store
                    .list_sessions_for_team(
                        &filter,
                        tenant.org_id().as_str(),
                        Some(team_a.as_str()),
                        false,
                    )
                    .await?
            };
            assert_eq!(
                team_a_sessions.iter().map(|session| session.id.as_str()).collect::<Vec<_>>(),
                vec![internal.session.id.as_str()],
                "owning Team A must retain visibility after the row is durable"
            );
        }

        let reassigned_task_id = "task-team-a-reassigned";
        TaskStore::new(db.pool(), &tenant)
            .with_team(Some(team_a.clone()))
            .create(&CreateTaskParams {
                id: Some(TaskId(reassigned_task_id.to_string())),
                prompt: "durable reassignment authority regression".to_string(),
                workspace_path: None,
                created_by_user_id: None,
            })
            .await?;
        sqlx::query("UPDATE sessions SET task_id = ? WHERE id = ?")
            .bind(reassigned_task_id)
            .bind(&internal.session.id)
            .execute(db.pool())
            .await?;
        assert!(
            store
                .session_ids_by_task_for_team(
                    &[task_id.to_string()],
                    tenant.org_id().as_str(),
                    Some(team_a.as_str()),
                    false,
                )
                .await?
                .get(task_id)
                .is_none_or(HashSet::is_empty),
            "a stale cache binding must not override a durable task reassignment"
        );

        let mut lifecycle_update = internal.clone();
        lifecycle_update.session.status = SessionStatus::Completed;
        store.update_session(&internal.session.id, &lifecycle_update).await?;
        let binding_after_update = DbSessionStore::new(db.pool(), &tenant)
            .get(&internal.session.id)
            .await?
            .expect("reassigned session remains durable")
            .task_id;
        log.record(format!(
            "binding after lifecycle update: {binding_after_update:?}"
        ))?;
        assert_eq!(
            binding_after_update.as_deref(),
            Some(reassigned_task_id),
            "a lifecycle update must prefer the non-null durable binding over the stale cache index"
        );

        store.delete_session(&internal.session.id).await?;
        assert!(
            !store.session_team_ids.read().await.contains_key(&internal.session.id),
            "delete must remove cache-side ownership metadata"
        );
        Ok(())
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn database_store_session_prefix_rejects_mismatched_org_filter() -> anyhow::Result<()> {
        let mut log = TestLog::new("database-session-prefix-org-filter")?;
        let db = Arc::new(Database::open_in_memory().await?);
        let store = DatabaseSessionStore::new(Arc::clone(&db));
        store.create_session(&test_request(None)).await?;
        let tenant = TenantContext::default();
        log.record(format!("authorized org is {}", tenant.org_id().as_str()))?;

        let snapshot = store
            .list_session_prefix_for_team(
                &FilterQuery {
                    org_id: Some("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa".to_string()),
                    ..FilterQuery::default()
                },
                tenant.org_id().as_str(),
                None,
                true,
                Some(1),
            )
            .await?;
        assert_eq!(snapshot.total, 0);
        assert!(snapshot.sessions.is_empty());
        Ok(())
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn session_prefix_sort_is_stable_for_equal_timestamps() -> anyhow::Result<()> {
        let mut log = TestLog::new("session-prefix-stable-equal-timestamps")?;
        let db = Arc::new(Database::open_in_memory().await?);
        let store = DatabaseSessionStore::new(db);
        let mut sessions = Vec::new();
        for id in ["session-a", "session-c", "session-b"] {
            let session_id =
                store.create_session(&test_request(None)).await?.pop().expect("session id");
            let mut session =
                store.get_session(&session_id).await?.expect("created session").session;
            session.id = id.to_string();
            session.started_at = None;
            sessions.push(session);
        }
        log.record("constructed three equal-timestamp candidates")?;

        sort_sessions_newest_first(&mut sessions);
        assert_eq!(
            sessions.iter().map(|session| session.id.as_str()).collect::<Vec<_>>(),
            vec!["session-c", "session-b", "session-a"]
        );
        Ok(())
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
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
            created_from_request: false,
            extensions_request: None,
            manager_request: None,
            provisioned_workspace_cleanup: None,
            session: Session {
                cost: None,
                id: session_id.to_string(),
                org_id: Some("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa".to_string()),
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
                    tier: None,
                },
                runtime: RuntimeConfig {
                    runtime_type: RuntimeType::Devcontainer,
                    devcontainer_path: Some(image.to_string()),
                    resources: None,
                },
                workspace: WorkspaceInfo {
                    branch_id: None,
                    continuous_snapshots: None,
                    transport: None,
                    snapshot_provider: "devcontainer".to_string(),
                    snapshot_preference: Vec::new(),
                    mount_path: "/home/agent/agent-harbor".to_string(),
                    host: Some(image.to_string()),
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
                status: SessionStatus::Running,
                created_at: chrono::Utc::now(),
                updated_at: chrono::Utc::now(),
                started_at: Some(now),
                ended_at: None,
                parent_session_ids: Vec::new(),
                continues_from: None,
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
            events: Vec::new(),
            observed_timeline: None,
            output: None,
            fleet_assignment: None,
            completion_criteria: None,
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
            loaded.session.org_id.as_deref(),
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
    #[serial_test::parallel(env)]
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
            .list_sessions_for_tenant(&filters, tenant.org_id().as_str(), false)
            .await?;

        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].id, running_id);
        assert_eq!(sessions[0].task.prompt, "running session prompt");
        assert_eq!(sessions[0].status, SessionStatus::Running);
        assert_ne!(sessions[0].id, stopped_id);

        // FES-AREQ9: several statuses separated by commas match any of them,
        // in SQL (`status IN`) as in memory; the stopped session is still
        // left out (negative control).
        let mut queued_request = test_request(None);
        queued_request.prompt = "queued session prompt".to_string();
        let queued_id =
            store.create_session(&queued_request).await?.pop().expect("queued session id");
        log.record(format!("created queued session {queued_id}"))?;
        let fresh_store = DatabaseSessionStore::new(Arc::clone(&db));
        let either = FilterQuery {
            status: Some("running, queued".to_string()),
            ..FilterQuery::default()
        };
        let mut listed: Vec<String> = fresh_store
            .list_sessions_for_tenant(&either, tenant.org_id().as_str(), false)
            .await?
            .into_iter()
            .map(|session| session.id)
            .collect();
        listed.sort();
        let mut expected = vec![running_id.clone(), queued_id.clone()];
        expected.sort();
        log.record(format!("running,queued listed {listed:?}"))?;
        assert_eq!(
            listed, expected,
            "a status list matches any of its statuses"
        );
        let mut cached = vec![running.session.clone(), stopped.session.clone()];
        DatabaseSessionStore::apply_session_filters(&mut cached, &either);
        assert_eq!(cached.len(), 1, "the in-memory filter reads the list too");

        Ok(())
    }

    /// A session's transition into a final status is written once, though
    /// its status writers report it three times: a REST transition, the
    /// status its recorder publishes, a second transition (issue
    /// `2026-11-29-a-failed-session-writes-its-terminal-status-event-three-times-so-its-history-grows-after-it-reads-failed`).
    /// Negative control: a resume in between makes a later `failed` a new
    /// transition, written again.
    ///
    /// @tag ah-rest-server sessions
    /// @spec specs/Session-Lifecycle.md
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_terminal_status_reported_three_times_is_written_once() -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        let store = recording_store(tmp.path()).await?;
        let session_id =
            store.create_session(&test_request(None)).await?.pop().expect("session id");
        let events_path = crate::ahr_events::events_ahr_path(tmp.path(), &session_id);

        let any = [
            SessionStatus::Queued,
            SessionStatus::Running,
            SessionStatus::Failed,
        ];
        store
            .transition_session_status(&session_id, &any, SessionStatus::Failed)
            .await?;
        store
            .add_session_event(&session_id, SessionEvent::status(SessionStatus::Failed, 2))
            .await?;
        store
            .transition_session_status(&session_id, &any, SessionStatus::Failed)
            .await?;
        let events = crate::ahr_events::reconstruct_session_events(&events_path)?;
        assert_eq!(
            statuses(&events),
            vec![SessionStatus::Queued, SessionStatus::Failed],
            "a repeated terminal status was written again"
        );

        store
            .add_session_event(&session_id, SessionEvent::status(SessionStatus::Running, 3))
            .await?;
        store
            .add_session_event(&session_id, SessionEvent::status(SessionStatus::Failed, 4))
            .await?;
        let events = crate::ahr_events::reconstruct_session_events(&events_path)?;
        assert_eq!(
            statuses(&events),
            vec![
                SessionStatus::Queued,
                SessionStatus::Failed,
                SessionStatus::Running,
                SessionStatus::Failed
            ],
            "a terminal status after a resume is a new transition"
        );
        Ok(())
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
    async fn database_store_indexes_session_events_for_default_policy() -> anyhow::Result<()> {
        let mut log = TestLog::new("indexes-session-events-default-policy")?;
        let db = Arc::new(Database::open_in_memory().await?);
        let tmp = tempfile::tempdir()?;
        let store =
            recording_store_with_policy(Arc::clone(&db), tmp.path(), EventStoragePolicy::default())
                .await;
        let session_id =
            store.create_session(&test_request(None)).await?.pop().expect("session id");
        log.record(format!("created session {session_id}"))?;

        store
            .add_session_event(
                &session_id,
                SessionEvent::log(
                    SessionLogLevel::Warn,
                    "sqlite durable log mirrors REST events".into(),
                    None,
                    100,
                ),
            )
            .await?;

        let rows = SessionEventStore::new(db.pool()).read_after(&session_id, 0).await?;
        assert_eq!(
            rows.len(),
            2,
            "queued status and log event should be indexed"
        );
        assert_eq!(rows[0].seq, 1);
        assert_eq!(rows[0].kind, "status");
        assert_eq!(rows[1].seq, 2);
        assert_eq!(rows[1].kind, "log");

        let status_payload = rows[0].payload.as_deref().expect("status payload");
        let status_event: SessionEvent = serde_json::from_str(status_payload)?;
        assert!(
            matches!(status_event, SessionEvent::Status(status) if status.status == SessionStatus::Queued),
            "status payload should round-trip as a typed SessionEvent: {status_payload}"
        );

        let log_payload = rows[1].payload.as_deref().expect("log payload");
        let log_event: SessionEvent = serde_json::from_str(log_payload)?;
        assert!(
            matches!(log_event, SessionEvent::Log(log) if log.level == SessionLogLevel::Warn && log.message == b"sqlite durable log mirrors REST events"),
            "log payload should round-trip as a typed SessionEvent: {log_payload}"
        );

        let ahr_events = crate::ahr_events::reconstruct_session_events(
            &crate::ahr_events::events_ahr_path(tmp.path(), &session_id),
        )?;
        assert_eq!(
            ahr_events.len(),
            rows.len(),
            "default policy should keep AHR and the durable SQLite event log aligned"
        );

        store
            .add_session_event(
                &session_id,
                SessionEvent::status(SessionStatus::Completed, 200),
            )
            .await?;

        let rows = SessionEventStore::new(db.pool()).read_after(&session_id, 0).await?;
        assert_eq!(
            rows.len(),
            3,
            "terminal status should be persisted after queued status and log"
        );

        let recording_index = RecordingsIndexStore::new(db.pool())
            .get(&session_id)
            .await?
            .expect("recordings_index row should be maintained for REST AHR writes");
        let expected_events_path = crate::ahr_events::events_ahr_path(tmp.path(), &session_id)
            .to_string_lossy()
            .to_string();
        assert_eq!(recording_index.events_ahr_path, expected_events_path);
        assert_eq!(recording_index.acknowledged_seq, 3);
        assert!(
            !recording_index.finalized,
            "terminal REST status must flush AHR without sealing recording uploads"
        );
        assert_eq!(recording_index.final_event_seq, None);
        assert_eq!(recording_index.finalized_at, None);

        store
            .add_session_event(
                &session_id,
                SessionEvent::status(SessionStatus::Running, 300),
            )
            .await?;
        let recording_index = RecordingsIndexStore::new(db.pool())
            .get(&session_id)
            .await?
            .expect("recordings_index row should remain available after status recovery");
        assert_eq!(recording_index.acknowledged_seq, 4);
        assert!(
            !recording_index.finalized,
            "a newer Running transition must remain writable after a terminal status"
        );

        Ok(())
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn database_store_serializes_concurrent_session_event_producers() -> anyhow::Result<()> {
        const PRODUCER_COUNT: usize = 48;

        let mut log = TestLog::new("serializes-concurrent-session-event-producers")?;
        let db = Arc::new(Database::open_in_memory().await?);
        let tmp = tempfile::tempdir()?;
        let store = Arc::new(
            recording_store_with_policy(Arc::clone(&db), tmp.path(), EventStoragePolicy::default())
                .await,
        );
        let session_id =
            store.create_session(&test_request(None)).await?.pop().expect("session id");
        log.record(format!("created session {session_id}"))?;

        // Release every producer together. This reproduces the native main-file
        // and sub-agent watchers racing executor events for the same session.
        let barrier = Arc::new(tokio::sync::Barrier::new(PRODUCER_COUNT + 1));
        let mut producers = tokio::task::JoinSet::new();
        for producer in 0..PRODUCER_COUNT {
            let store = Arc::clone(&store);
            let session_id = session_id.clone();
            let barrier = Arc::clone(&barrier);
            producers.spawn(async move {
                barrier.wait().await;
                store
                    .add_session_event(
                        &session_id,
                        SessionEvent::log(
                            SessionLogLevel::Info,
                            format!("concurrent-producer-{producer}"),
                            None,
                            1_000 + producer as u64,
                        ),
                    )
                    .await
            });
        }
        barrier.wait().await;

        while let Some(result) = producers.join_next().await {
            result??;
        }

        // The cache before the end: the terminal status releases it (HF-mem2).
        let cached_events = store.cached_session_events(&session_id).await;

        // A terminal event flushes buffered AHR frames before reconstruction.
        store
            .add_session_event(
                &session_id,
                SessionEvent::status(SessionStatus::Completed, 2_000),
            )
            .await?;

        let rows = SessionEventStore::new(db.pool()).read_after(&session_id, 0).await?;
        let durable_events = rows
            .iter()
            .map(|row| {
                serde_json::from_str::<SessionEvent>(
                    row.payload.as_deref().expect("durable event payload"),
                )
            })
            .collect::<Result<Vec<_>, _>>()?;
        let ahr_events = crate::ahr_events::reconstruct_session_events(
            &crate::ahr_events::events_ahr_path(tmp.path(), &session_id),
        )?;

        assert_eq!(durable_events.len(), PRODUCER_COUNT + 2);
        assert_eq!(
            durable_events[..PRODUCER_COUNT + 1],
            cached_events[..],
            "the cache and durable sequence must share one producer order"
        );
        assert_eq!(
            durable_events, ahr_events,
            "the durable sequence and AHR indexes must share one producer order"
        );
        for (index, row) in rows.iter().enumerate() {
            assert_eq!(
                row.seq,
                index as i64 + 1,
                "durable sequence must be gap-free"
            );
        }

        log.record(format!(
            "persisted all {PRODUCER_COUNT} concurrent events in cache, SQLite, and AHR"
        ))?;
        Ok(())
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn shared_runtime_state_delivers_worker_events_to_serving_subscribers()
    -> anyhow::Result<()> {
        let mut log = TestLog::new("shared-runtime-worker-event-delivery")?;
        let temp_dir = tempfile::tempdir()?;
        let database_url = format!("sqlite:{}", temp_dir.path().join("state.sqlite").display());
        let serving_db = Arc::new(Database::open(&database_url, &Default::default()).await?);
        let worker_db = Arc::new(Database::open(&database_url, &Default::default()).await?);
        let serving_store = DatabaseSessionStore::new(serving_db);
        let worker_store = serving_store.with_shared_runtime_state_background(worker_db);

        let session_id = serving_store
            .create_session(&test_request(None))
            .await?
            .pop()
            .expect("session id");
        let mut receiver = serving_store
            .subscribe_session_events(&session_id)
            .await
            .expect("serving subscriber must observe the shared broadcaster");
        log.record(format!("subscribed serving store to session {session_id}"))?;

        let worker_event = SessionEvent::status(SessionStatus::Running, 1_234);
        worker_store.add_session_event(&session_id, worker_event.clone()).await?;
        let received = tokio::time::timeout(std::time::Duration::from_secs(2), receiver.recv())
            .await
            .expect("worker event must reach the serving subscriber before timeout")?;
        log.record(format!("received event from worker store: {received:?}"))?;

        assert_eq!(received, worker_event);
        assert!(
            serving_store.get_session_events(&session_id).await?.contains(&worker_event),
            "the serving cache must share the worker's appended event history"
        );
        Ok(())
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn database_store_get_session_events_prefers_durable_sqlite_history_over_stale_cache()
    -> anyhow::Result<()> {
        let mut log = TestLog::new("get-session-events-prefers-durable-history")?;
        let db = Arc::new(Database::open_in_memory().await?);
        let store = DatabaseSessionStore::new(Arc::clone(&db));
        let session_id =
            store.create_session(&test_request(None)).await?.pop().expect("session id");
        log.record(format!("created session {session_id}"))?;

        let sqlite_store = SessionEventStore::new(db.pool());
        for event in [
            SessionEvent::status(SessionStatus::Provisioning, 1_783_302_414_254),
            SessionEvent::status(SessionStatus::Running, 1_783_302_414_281),
        ] {
            let (kind, payload) = durable_session_event_kind(&event)?;
            sqlite_store.append(&session_id, &kind, Some(&payload)).await?;
        }

        let cached_before = store.cached_session_events(&session_id).await;
        assert_eq!(
            statuses(&cached_before),
            vec![SessionStatus::Queued],
            "the repro needs a stale in-memory event cache before reading durable history"
        );

        let loaded = store.get_session_events(&session_id).await?;
        assert_eq!(
            statuses(&loaded),
            vec![
                SessionStatus::Queued,
                SessionStatus::Provisioning,
                SessionStatus::Running,
            ],
            "session detail reconciliation must see durable lifecycle events, not stale cache-only status"
        );

        let cached_after = store.cached_session_events(&session_id).await;
        assert_eq!(
            statuses(&cached_after),
            statuses(&loaded),
            "reading durable history should repair the in-memory event cache"
        );

        Ok(())
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn database_store_keeps_sqlite_event_log_empty_for_ahr_only_policy() -> anyhow::Result<()>
    {
        let mut log = TestLog::new("ahr-only-sqlite-event-log-empty")?;
        let db = Arc::new(Database::open_in_memory().await?);
        let tmp = tempfile::tempdir()?;
        let store =
            recording_store_with_policy(Arc::clone(&db), tmp.path(), EventStoragePolicy::AhrOnly)
                .await;
        let session_id =
            store.create_session(&test_request(None)).await?.pop().expect("session id");
        log.record(format!("created AHR-only session {session_id}"))?;

        store
            .add_session_event(
                &session_id,
                SessionEvent::log(
                    SessionLogLevel::Info,
                    "AHR-only should not populate session_events".into(),
                    None,
                    101,
                ),
            )
            .await?;

        let rows = SessionEventStore::new(db.pool()).read_after(&session_id, 0).await?;
        assert!(
            rows.is_empty(),
            "AhrOnly policy should not populate SQLite session_events: {rows:?}"
        );

        let ahr_events = crate::ahr_events::reconstruct_session_events(
            &crate::ahr_events::events_ahr_path(tmp.path(), &session_id),
        )?;
        assert_eq!(
            ahr_events.len(),
            2,
            "AhrOnly should still persist queued status and log events to AHR"
        );

        Ok(())
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn database_store_delete_session_removes_cached_tenant_session() -> anyhow::Result<()> {
        let mut log = TestLog::new("delete-session-removes-cached-tenant-session")?;
        let db = Arc::new(Database::open_in_memory().await?);
        let store = DatabaseSessionStore::new(Arc::clone(&db));
        let org_id = "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa";

        let mut request = test_request(None);
        request.org_id = Some(org_id.to_string());
        let session_id = store.create_session(&request).await?.pop().expect("session id");
        log.record(format!("created tenant session {session_id}"))?;

        let cached = store.get_session(&session_id).await?.expect("session should be cached");
        assert_eq!(cached.session.org_id.as_deref(), Some(org_id));

        let tenant_ctx = TenantContext::new(TenantId::new(org_id)?);
        let db_session_store = DbSessionStore::new(db.pool(), &tenant_ctx);
        assert!(
            db_session_store.get(&session_id).await?.is_some(),
            "creation must persist the session directly in its tenant scope"
        );
        let default_session_store = DbSessionStore::new(db.pool(), &TenantContext::default());
        assert!(
            default_session_store.get(&session_id).await?.is_none(),
            "tenant creation must not leak a durable row into the default tenant"
        );
        assert!(
            store.get_session_for_tenant(&session_id, org_id, false).await?.is_some(),
            "tenant should be able to read the session before deletion"
        );

        store.delete_session(&session_id).await?;

        assert!(
            store.get_session_for_tenant(&session_id, org_id, false).await?.is_none(),
            "deleted tenant session must not remain reachable from the in-memory cache"
        );
        assert!(
            db_session_store.get(&session_id).await?.is_none(),
            "deleted tenant session must not remain in tenant-scoped DB rows"
        );

        Ok(())
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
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

    /// Auto-Daemonization.md § "Event writer lifetime": a session that
    /// reaches a terminal status releases its cached `events.ahr` writer, so a
    /// long-lived server does not hold one descriptor per finished session
    /// (the fleet hub held 39 after 21 hours). A late event still lands after
    /// the terminal status. Real in-memory SQLite and real recording files;
    /// nothing is substituted.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn terminal_status_releases_the_sessions_events_writer() -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        let store = recording_store(tmp.path()).await?;
        let session_id =
            store.create_session(&test_request(None)).await?.pop().expect("session id");
        store
            .add_session_event(&session_id, SessionEvent::status(SessionStatus::Running, 1))
            .await?;
        let events_path = crate::ahr_events::events_ahr_path(tmp.path(), &session_id);
        let open_descriptors = || {
            let target = events_path.canonicalize().expect("canonicalize events.ahr");
            std::fs::read_dir("/proc/self/fd")
                .expect("list /proc/self/fd")
                .flatten()
                .filter(|entry| std::fs::read_link(entry.path()).is_ok_and(|link| link == target))
                .count()
        };
        assert_eq!(
            open_descriptors(),
            1,
            "a running session's writer is cached"
        );

        store
            .add_session_event(
                &session_id,
                SessionEvent::status(SessionStatus::Completed, 2),
            )
            .await?;
        assert_eq!(
            open_descriptors(),
            0,
            "a completed session keeps no events.ahr descriptor open"
        );

        store
            .add_session_event(
                &session_id,
                SessionEvent::log(SessionLogLevel::Info, "late event".into(), None, 3),
            )
            .await?;
        let events = crate::ahr_events::reconstruct_session_events(&events_path)?;
        let recorded = statuses(&events);
        assert!(
            recorded.ends_with(&[SessionStatus::Running, SessionStatus::Completed]),
            "the statuses before the late event are intact: {recorded:?}"
        );
        assert!(
            matches!(events.last(), Some(SessionEvent::Log(log)) if log.message == b"late event"),
            "the late event is appended after the terminal status: {events:?}"
        );
        Ok(())
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn database_store_add_session_log_preserves_history_and_activity() -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        let store = recording_store(tmp.path()).await?;
        let session_id =
            store.create_session(&test_request(None)).await?.pop().expect("session id");
        let before = store
            .get_session(&session_id)
            .await?
            .expect("cached session before log")
            .updated_at();
        let log_ts = DateTime::parse_from_rfc3339("2026-07-05T20:39:00Z")?.with_timezone(&Utc);

        store
            .add_session_log(
                &session_id,
                LogEntry {
                    level: LogLevel::Warn,
                    message: "inner loop reached focused verification".to_string(),
                    ts: log_ts,
                },
            )
            .await?;

        let logs = store
            .get_session_logs(
                &session_id,
                &LogQuery {
                    tail: None,
                    level: None,
                    since: None,
                },
            )
            .await?;
        assert_eq!(logs.len(), 1, "database store should retain session logs");
        assert_eq!(logs[0].level, LogLevel::Warn);
        assert_eq!(logs[0].message, "inner loop reached focused verification");
        assert_eq!(logs[0].ts, log_ts);

        let cached = store.get_session(&session_id).await?.expect("cached session after log");
        assert!(
            cached.updated_at() > before,
            "live log activity should refresh cached session.updated_at"
        );

        let events = store.get_session_events(&session_id).await?;
        assert!(
            events.iter().any(|event| matches!(
                event,
                SessionEvent::Log(log)
                    if log.level == SessionLogLevel::Warn
                        && log.message == b"inner loop reached focused verification"
                        && log.timestamp == log_ts.timestamp_millis() as u64
            )),
            "database event history should expose log events for /sessions/:id/logs: {events:?}"
        );

        let ahr_events = crate::ahr_events::reconstruct_session_events(
            &crate::ahr_events::events_ahr_path(tmp.path(), &session_id),
        )?;
        assert!(
            ahr_events.iter().any(|event| matches!(event, SessionEvent::Log(_))),
            "log events should be durable in AHR history: {ahr_events:?}"
        );

        Ok(())
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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

    /// HF-mem: a store that did not create the sessions (the hub after a
    /// restart) reads their histories, one by one and in a batch, and keeps
    /// none of them in memory.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn reading_histories_adds_no_session_to_the_event_cache() -> anyhow::Result<()> {
        let mut log = TestLog::new("hf-mem-reads-add-no-cache-entry")?;
        let db = Arc::new(Database::open_in_memory().await?);
        let writer = DatabaseSessionStore::new(Arc::clone(&db));
        let mut ids = Vec::new();
        for n in 0..4 {
            let id = writer.create_session(&test_request(None)).await?.pop().expect("session id");
            writer
                .push_event(&id, SessionEvent::status(SessionStatus::Running, 1_000 + n))
                .await?;
            writer
                .push_event(
                    &id,
                    SessionEvent::status(SessionStatus::Completed, 2_000 + n),
                )
                .await?;
            ids.push(id);
        }
        let reader = DatabaseSessionStore::new(Arc::clone(&db));
        for id in &ids {
            let history = reader.get_session_events(id).await?;
            assert!(
                statuses(&history).ends_with(&[SessionStatus::Running, SessionStatus::Completed]),
                "a read still answers the durable history, got {:?}",
                statuses(&history)
            );
        }
        let batch = reader.get_session_events_batch(&ids).await?;
        for id in &ids {
            assert_eq!(
                batch[id],
                reader.get_session_events(id).await?,
                "the batch answers each"
            );
        }
        let cached = reader.events.read().await;
        log.record(format!(
            "reader cache: {} sessions, {} events",
            cached.len(),
            cached.values().map(Vec::len).sum::<usize>()
        ))?;
        assert!(
            cached.is_empty(),
            "reads must not add sessions to the event cache; it holds {:?}",
            cached.keys().collect::<Vec<_>>()
        );
        drop(cached);
        let rendered = ah_hub_metrics::hub().render();
        assert!(
            rendered.contains("ah_hub_session_event_cache_sessions")
                && rendered.contains("ah_hub_session_event_cache_events"),
            "the cache gauges are rendered"
        );
        Ok(())
    }

    /// HF-mem: with reads no longer seeding the cache, a session's first
    /// append in a new process seeds its entry from durable history, so the
    /// event is numbered after that history, not from zero.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn an_append_after_a_restart_numbers_from_the_durable_history() -> anyhow::Result<()> {
        let mut log = TestLog::new("hf-mem-append-after-restart")?;
        let db = Arc::new(Database::open_in_memory().await?);
        let before = DatabaseSessionStore::new(Arc::clone(&db));
        let id = before.create_session(&test_request(None)).await?.pop().expect("session id");
        before
            .push_event(&id, SessionEvent::status(SessionStatus::Running, 1_000))
            .await?;

        let after = DatabaseSessionStore::new(Arc::clone(&db));
        // Not a terminal status: the end releases the entry (HF-mem2).
        let appended = SessionEvent::status(SessionStatus::Running, 2_000);
        after.push_event(&id, appended.clone()).await?;

        let durable = after.load_session_events_from_sqlite(&id).await?;
        let cached = after.cached_session_events(&id).await;
        log.record(format!(
            "durable {} events, cached {}",
            durable.len(),
            cached.len()
        ))?;
        assert_eq!(durable.last(), Some(&appended), "the event is appended");
        assert!(durable.len() >= 2, "running, then the appended event");
        assert_eq!(
            cached, durable,
            "the appending store's entry is the whole history, so the append was numbered after it"
        );
        Ok(())
    }

    /// HF-mem: the session the cache already holds (created here) is still
    /// refreshed by a read, and a batch read of other sessions copies none
    /// of them in.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_read_refreshes_only_a_session_the_cache_already_holds() -> anyhow::Result<()> {
        let mut log = TestLog::new("hf-mem-read-refreshes-held-entry")?;
        let db = Arc::new(Database::open_in_memory().await?);
        let other = DatabaseSessionStore::new(Arc::clone(&db));
        let foreign = other.create_session(&test_request(None)).await?.pop().expect("session id");
        let store = DatabaseSessionStore::new(Arc::clone(&db));
        let held = store.create_session(&test_request(None)).await?.pop().expect("session id");
        let (kind, payload) =
            durable_session_event_kind(&SessionEvent::status(SessionStatus::Running, 1_000))?;
        SessionEventStore::new(db.pool()).append(&held, &kind, Some(&payload)).await?;

        let batch = store.get_session_events_batch(&[held.clone(), foreign.clone()]).await?;
        log.record(format!(
            "batch sizes {} {}",
            batch[&held].len(),
            batch[&foreign].len()
        ))?;
        let cached = store.events.read().await;
        assert_eq!(
            statuses(&cached[&held]).last(),
            Some(&SessionStatus::Running),
            "the held session's entry is refreshed from durable history"
        );
        assert!(
            !cached.contains_key(&foreign),
            "the other session is not added"
        );
        Ok(())
    }

    /// HF-mem2: a session's terminal status drops its in-memory history and
    /// its unsubscribed broadcaster; reads answer from durable history, and
    /// an append after the end is numbered after that history.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn an_ended_session_keeps_no_history_in_memory() -> anyhow::Result<()> {
        let mut log = TestLog::new("hf-mem2-ended-session-released")?;
        let db = Arc::new(Database::open_in_memory().await?);
        let store = DatabaseSessionStore::new(Arc::clone(&db));
        let id = store.create_session(&test_request(None)).await?.pop().expect("session id");
        store
            .push_event(&id, SessionEvent::status(SessionStatus::Running, 1_000))
            .await?;
        assert!(
            store.events.read().await.contains_key(&id),
            "a running session is cached"
        );
        store
            .push_event(&id, SessionEvent::status(SessionStatus::Completed, 2_000))
            .await?;

        let cached = store.events.read().await.contains_key(&id);
        let broadcaster = store.broadcasters.read().await.contains_key(&id);
        log.record(format!(
            "after the end: cached {cached}, broadcaster {broadcaster}"
        ))?;
        assert!(
            !cached,
            "the ended session's history is dropped from memory"
        );
        assert!(
            !broadcaster,
            "its broadcaster, with no subscriber, is dropped"
        );
        assert!(
            statuses(&store.get_session_events(&id).await?)
                .ends_with(&[SessionStatus::Running, SessionStatus::Completed]),
            "a read answers the durable history"
        );
        assert!(
            !store.events.read().await.contains_key(&id),
            "and does not cache it"
        );

        let resumed = SessionEvent::status(SessionStatus::Running, 3_000);
        store.push_event(&id, resumed.clone()).await?;
        let durable = store.load_session_events_from_sqlite(&id).await?;
        assert_eq!(durable.last(), Some(&resumed));
        assert_eq!(
            store.cached_session_events(&id).await,
            durable,
            "an append after the end is numbered after the durable history"
        );
        Ok(())
    }

    /// HF-mem2: a subscribed broadcaster outlives the session's end, and its
    /// subscriber receives the terminal status.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_subscribed_broadcaster_outlives_the_end() -> anyhow::Result<()> {
        let db = Arc::new(Database::open_in_memory().await?);
        let store = DatabaseSessionStore::new(Arc::clone(&db));
        let id = store.create_session(&test_request(None)).await?.pop().expect("session id");
        let mut receiver = store.subscribe_session_events(&id).await.expect("a broadcaster");
        let completed = SessionEvent::status(SessionStatus::Completed, 2_000);
        store.push_event(&id, completed.clone()).await?;
        assert!(
            store.broadcasters.read().await.contains_key(&id),
            "a subscriber keeps it"
        );
        assert!(
            !store.events.read().await.contains_key(&id),
            "the history is still dropped"
        );
        let mut received = Vec::new();
        while let Ok(event) = receiver.try_recv() {
            received.push(event);
        }
        assert_eq!(
            received.last(),
            Some(&completed),
            "the subscriber saw the end"
        );
        Ok(())
    }
}
