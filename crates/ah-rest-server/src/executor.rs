// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Task execution engine for running agent tasks
//!
//! This module implements the task lifecycle state machine:
//! queued → provisioning → running → completed/failed

use crate::feedback_relay::{HandoffFeedbackRelay, RelayedFeedback, RemoteFeedbackError};
use crate::models::{
    DatabaseSessionStore, InternalSession, ProvisionedWorkspaceCleanup, SessionStore,
};
use crate::starting_point_image_launcher::{
    ProviderNativeImageLaunchHandoff, ProviderNativeImageLaunchOutcome,
    ProviderNativeImageLaunchRequest, ProviderNativeImageLauncher,
};
use ah_agents::{
    CommandTraceBridge, CommandTraceBridgeConfig,
    llm_credentials::{self, AgentCredential, CredentialRole},
};
use ah_command_trace_proto::messages::{
    CommandChunk as ProtoCommandChunk, CommandEnd as ProtoCommandEnd,
    CommandStart as ProtoCommandStart, FileWrite as ProtoFileWrite,
};
use ah_core::{
    AgentExecutionConfig, AgentExecutor, ShimEventAdapter, WorkingCopyMode,
    agent_executor::AgentProcessHandle,
    expected_events::{ApiFormat, ExpectedEvent},
    expected_events_client::{ExpectedEventRequest, ExpectedEventsClient},
    filtered_snapshot_policy::{FilteredSnapshotPolicy, MatchingConfig, SnapshotDecision},
    observed_events::{AgentType, ObservedEvent, ObservedEventKind, SessionMetadata},
    structured_prompt::{
        PromptSubscriberRegistry, StructuredPromptDeliveryError, exchange_prompt_request,
    },
    task_manager_ipc::{BoxedIpcStream, IpcListener},
    task_manager_wire::{
        MAX_TASK_MANAGER_FRAME_BYTES, MAX_TASK_MANAGER_REGISTRATION_BYTES,
        TASK_MANAGER_REGISTRATION_TIMEOUT, TaskManagerMessage, portable_socket_path, socket_dir,
    },
};
use ah_domain_types::starting_point::{
    ProviderNativeArtifactRef, StartingPointArchitecture, StartingPointArtifact,
    StartingPointArtifactKind, StartingPointExecutionEnvironment,
    StartingPointExecutionEnvironmentKind,
};
use ah_domain_types::{AcpLaunchCommand, AgentSoftware};
use ah_local_db::starting_point_selection::{
    ExactStartingPointImageSelectionError, StartingPointImageSelectionMode,
    StartingPointRuntimeSelector, StartingPointSourceSelector, image_backed_layer4_record,
    record_created_sort_key, record_matches_runtime, record_matches_source,
    select_image_backed_layer4_record, validate_exact_image_backed_layer4_record,
};
use ah_local_db::{
    Database, SessionRecord, SessionStore as DbSessionStore, StartingPointRecord,
    StartingPointStore, TaskId, TaskStore, TenantContext, TenantId,
};
use ah_repo::VcsRepo;
use ah_rest_api_contract::{
    CreateTaskRequest, CreateTaskResponse, LlmProviderConfig, OutputConfig, RepoConfig, RepoMode,
    RuntimeType, Session, SessionEvent, SessionLogLevel, SessionStatus, SessionToolStatus,
    SnapshotReference, StartingPointSelection,
};
use ah_snapshot_service::SnapshotRequest;
use ah_starting_point::branch_maintenance::{
    BranchMaintenanceKey, BranchMaintenanceOutcome, BranchMaintenancePolicy,
    BranchMaintenanceService, RefreshTrigger,
};
use ah_workspace_delta::compute::{DeltaConfig, WorkspaceDelta, compute_workspace_delta};
use anyhow::{Context, Result};
use async_trait::async_trait;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::io::AsyncReadExt;
use tokio::sync::{Mutex, RwLock, broadcast, mpsc};
use tokio::time::{Duration, sleep};
use tracing::{debug, error, info, warn};
use uuid;

#[cfg(test)]
use ah_core::task_manager_wire::{PromptDeliveryAckPayload, PromptOperationPayload};

const OPENCODE_REST_PROVIDER_ID: &str = "agent-harbor";
const REMOTE_REST_HANDOFF_CLEANUP_POLL_INTERVAL: Duration = Duration::from_secs(5);
const REMOTE_REST_HANDOFF_CLEANUP_COMPLETED_KIND: &str = "remote_rest_handoff_cleanup_completed";
/// How long a stop made while a session's recorder control connection was not
/// attached is kept for that recorder (`TaskExecutor::send_stop_to_recorder`).
/// A running recorder reconnects at least every 5 s and waits at most 10 s
/// for its verdict (`RECONNECT_MAX`, `VERDICT_TIMEOUT` in
/// `crates/ah-tui/src/recorder_control_link.rs`), so one that is still alive
/// attaches well within this. The bound keeps the kept stops few, and narrows
/// to this interval the stops a recorder that never attached leaves behind.
/// A resume within it does not receive such a stop: the stop is kept with
/// its time, and one that a resume recorded its start after is dropped
/// ([`KeptRecorderStop`]).
#[cfg(unix)]
const UNDELIVERED_RECORDER_STOP_TTL: Duration = Duration::from_secs(60);

/// A stop kept for a session's recorder whose control connection was not
/// attached when the stop was made (`TaskExecutor::send_stop_to_recorder`).
///
/// The recorder the stop was meant for cannot be named when the stop is
/// kept: a recorder mints its own identity
/// (`ah_core::recorder_control::RecorderControlCapability`), and the daemon
/// first learns it when the recorder attaches. What ties the stop to its
/// execution is the session's log instead: every resume records its start
/// there before the session runs again (the reservation's `resuming`, a
/// delivery's `session_resumed`, a local fork's attempt-started marker;
/// `specs/Session-Activity-States.md` § "A stop or a lost execution does not
/// end a session"), so a resume recorded at or after `made_at_ms` started a
/// later execution, which the stop was not made for
/// ([`records_a_resume`]). The row's status alone could not tell: a resume
/// whose recorder attaches before the resume writes the row finds the row
/// still `stopped`.
#[derive(Debug, Clone, Copy)]
#[cfg_attr(not(unix), allow(dead_code))]
struct KeptRecorderStop {
    /// When the stop was made, for [`UNDELIVERED_RECORDER_STOP_TTL`].
    made_at: tokio::time::Instant,
    /// The same moment on the wall clock, in the milliseconds since the Unix
    /// epoch that the session log's own event timestamps use.
    made_at_ms: u64,
}

impl KeptRecorderStop {
    /// A stop made now.
    #[cfg(unix)]
    fn now() -> Self {
        Self {
            made_at: tokio::time::Instant::now(),
            made_at_ms: chrono::Utc::now().timestamp_millis().max(0) as u64,
        }
    }
}

/// Whether `event` is a resume's record of its start: a `resuming` status
/// (the reservation), a `session_resumed` event (a delivery), or a local
/// fork's resume attempt-started marker. Every resume path appends one of
/// them before the session runs again (`specs/Session-Activity-States.md`
/// § "A stop or a lost execution does not end a session"; the daemon's
/// start-up reconciliation reads the same records,
/// `crate::startup_reconciliation`).
///
/// A `running` status is not one: activation appends it after the
/// reservation, and a recorder appends its own on its first connection,
/// which may come after a stop made for that very recorder. Nor is a local
/// fork's attempt-launched marker
/// ([`crate::session_delivery::RESUME_ATTEMPT_LAUNCHED`]): it closes an
/// attempt whose start (its reservation's `resuming`, its attempt-started
/// marker) is already in the log, and is appended only once the launch
/// returns, so a stop made while that execution was launching precedes it.
#[cfg(unix)]
fn records_a_resume(event: &SessionEvent) -> bool {
    match event {
        SessionEvent::Status(status) => matches!(status.status, SessionStatus::Resuming),
        SessionEvent::SessionResumed(_) => true,
        SessionEvent::Orchestration(marker) => {
            marker.kind.as_slice() == crate::session_delivery::RESUME_ATTEMPT_STARTED.as_bytes()
        }
        _ => false,
    }
}

/// How long a resume waits for a finished launch to be swept from
/// `running_tasks` before reading it as still running: several runs of the
/// once-a-second sweep.
const FINISHED_LAUNCH_SWEEP_WAIT: Duration = Duration::from_secs(10);

/// Request cooperative retirement and join it.
///
/// Awaiting an [`AgentProcessHandle`] resolves only after its owner has
/// finished physical cleanup (process retirement plus output-reader joins), so
/// this returning is the caller's barrier: once it does, the agent process tree
/// is already gone. Both callers (`stop_task`, `cancel_task`) proceed straight
/// to `cleanup_provisioned_workspace`, which shells out to
/// `ah agent workspace cleanup`, so nothing may still touch that workspace at
/// the instant this returns.
///
/// A join failure (owner panic) is NOT retirement proof; it is reported as an
/// error so the caller keeps the owner registered for a retry instead of
/// tearing provider resources down on an unproven assumption.
async fn abort_and_join_agent_process_task(
    session_id: &str,
    handle: AgentProcessHandle,
) -> Result<()> {
    handle.abort();
    match handle.await {
        Ok(outcome) => {
            debug!(
                %session_id,
                success = outcome.success,
                "agent process owner joined after retirement request"
            );
        }
        Err(error) => {
            warn!(%session_id, %error, "agent process task join failed during cancellation");
            anyhow::bail!("agent process retirement was not confirmed: {error}");
        }
    }
    Ok(())
}

/// Retain the discoverable owner until physical retirement is joined. Cancelling
/// this HTTP waiter must not let a second stop mistake pending cleanup for absence.
async fn retire_registered_agent_process(
    session_id: &str,
    tasks: &Arc<RwLock<HashMap<String, AgentProcessHandle>>>,
) -> Result<()> {
    let owner = {
        let tasks = tasks.read().await;
        tasks.get(session_id).map(|owner| {
            // Publish intent while still registered, ordered against the
            // completion collector's write-locked removal decision.
            owner.abort();
            owner.clone()
        })
    };
    if let Some(owner) = owner {
        abort_and_join_agent_process_task(session_id, owner.clone()).await?;
        let mut tasks = tasks.write().await;
        if let Some(current) = tasks.get(session_id) {
            anyhow::ensure!(
                current.same_owner(&owner),
                "agent owner changed during retirement"
            );
            tasks.remove(session_id);
        }
    }
    Ok(())
}

/// The private launch directory of a REST-launched session: its child
/// sockets, its prompt snapshot and its task configuration inputs
/// (`crate::task_config`).
#[cfg(unix)]
pub(crate) fn rest_child_socket_dir(session_id: &str) -> PathBuf {
    let short_session_id = session_id
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .take(12)
        .collect::<String>();
    let suffix = if short_session_id.is_empty() {
        uuid::Uuid::new_v4().as_simple().to_string()[..12].to_string()
    } else {
        short_session_id
    };
    PathBuf::from("/tmp").join(format!("ah-rest-{}-{suffix}", std::process::id()))
}

/// The private launch directory of a REST-launched session (see the Unix
/// variant).
#[cfg(not(unix))]
pub(crate) fn rest_child_socket_dir(session_id: &str) -> PathBuf {
    let short_session_id = session_id
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .take(12)
        .collect::<String>();
    let suffix = if short_session_id.is_empty() {
        uuid::Uuid::new_v4().as_simple().to_string()[..12].to_string()
    } else {
        short_session_id
    };
    std::env::temp_dir().join(format!("ah-rest-{}-{suffix}", std::process::id()))
}

/// The follower socket a REST-launched session's recorder listens on, under
/// `socket_dir` when the executor was given one ([`TaskExecutor::with_socket_dir`])
/// and under the process-configured socket directory otherwise.
fn rest_session_socket_path(socket_dir: Option<&Path>, session_id: &str) -> PathBuf {
    let short = session_id.chars().take(20).collect::<String>();
    #[cfg(unix)]
    {
        executor_socket_path(socket_dir, &format!("sess-{short}.sock"))
    }
    #[cfg(windows)]
    {
        // A named pipe has no directory to place it under.
        let _ = socket_dir;
        std::path::PathBuf::from(format!(r"\\.\pipe\agent-harbor-session-{short}"))
    }
}

/// A portable IPC socket path for `file_name`: under `socket_dir` when the
/// executor was given one, under the process-configured socket directory
/// (`AH_SOCKET_DIR`, the platform runtime directory) otherwise.
fn executor_socket_path(socket_dir: Option<&Path>, file_name: &str) -> PathBuf {
    match socket_dir {
        Some(dir) => ah_core::task_manager_wire::portable_socket_path_in(dir, file_name),
        None => portable_socket_path(file_name),
    }
}

/// Dispatches a task creation request to a remote REST executor access point.
#[async_trait]
pub trait RemoteRestTaskDispatcher: Send + Sync {
    async fn dispatch_create_task(
        &self,
        target_rest_url: &str,
        request: CreateTaskRequest,
    ) -> Result<CreateTaskResponse>;

    async fn get_session_status(
        &self,
        _target_rest_url: &str,
        _session_id: &str,
    ) -> Result<SessionStatus> {
        anyhow::bail!("remote REST session status reads are not supported by this dispatcher")
    }

    /// The feedback requests of a handed-off task, for the feedback relay
    /// (`crate::feedback_relay`).
    async fn list_task_feedback(
        &self,
        _target_rest_url: &str,
        _remote_task_id: &str,
    ) -> std::result::Result<Vec<ah_rest_api_contract::FeedbackResponse>, RemoteFeedbackError> {
        Err(RemoteFeedbackError::Unavailable(
            "this dispatcher does not relay feedback".to_string(),
        ))
    }

    /// Answer a relayed feedback request on the server it was raised on.
    async fn respond_to_feedback(
        &self,
        _relayed: &RelayedFeedback,
        _request: &ah_rest_api_contract::RespondToFeedbackRequest,
    ) -> std::result::Result<ah_rest_api_contract::RespondToFeedbackResponse, RemoteFeedbackError>
    {
        Err(RemoteFeedbackError::Unavailable(
            "this dispatcher does not relay feedback".to_string(),
        ))
    }

    /// Read a content file of a relayed feedback request from the server it
    /// was raised on; `Ok(None)` when that server has no such file.
    async fn read_feedback_content(
        &self,
        _relayed: &RelayedFeedback,
        _path: &str,
    ) -> std::result::Result<Option<Vec<u8>>, RemoteFeedbackError> {
        Err(RemoteFeedbackError::Unavailable(
            "this dispatcher does not relay feedback".to_string(),
        ))
    }
}

/// Production remote-task dispatcher backed by `ah-rest-client`.
#[derive(Debug, Clone, Default)]
pub struct RestClientRemoteRestTaskDispatcher {
    auth_config: ah_rest_client::AuthConfig,
}

impl RestClientRemoteRestTaskDispatcher {
    pub fn new(auth_config: ah_rest_client::AuthConfig) -> Self {
        Self { auth_config }
    }
}

#[async_trait]
impl RemoteRestTaskDispatcher for RestClientRemoteRestTaskDispatcher {
    async fn dispatch_create_task(
        &self,
        target_rest_url: &str,
        request: CreateTaskRequest,
    ) -> Result<CreateTaskResponse> {
        let client =
            ah_rest_client::RestClient::from_url(target_rest_url, self.auth_config.clone())
                .with_context(|| {
                    format!("create REST client for target access point '{target_rest_url}'")
                })?;
        client.create_task(&request).await.with_context(|| {
            format!("POST /api/v1/tasks to target access point '{target_rest_url}'")
        })
    }

    async fn get_session_status(
        &self,
        target_rest_url: &str,
        session_id: &str,
    ) -> Result<SessionStatus> {
        let client =
            ah_rest_client::RestClient::from_url(target_rest_url, self.auth_config.clone())
                .with_context(|| {
                    format!("create REST client for target access point '{target_rest_url}'")
                })?;
        let session = client.get_session(session_id).await.with_context(|| {
            format!(
                "GET /api/v1/sessions/{session_id} from target access point '{target_rest_url}'"
            )
        })?;
        Ok(session.status)
    }

    async fn list_task_feedback(
        &self,
        target_rest_url: &str,
        remote_task_id: &str,
    ) -> std::result::Result<Vec<ah_rest_api_contract::FeedbackResponse>, RemoteFeedbackError> {
        let client = self.feedback_client(target_rest_url)?;
        client
            .list_task_feedback(remote_task_id)
            .await
            .map(|list| list.items)
            .map_err(RemoteFeedbackError::from_rest_client)
    }

    async fn respond_to_feedback(
        &self,
        relayed: &RelayedFeedback,
        request: &ah_rest_api_contract::RespondToFeedbackRequest,
    ) -> std::result::Result<ah_rest_api_contract::RespondToFeedbackResponse, RemoteFeedbackError>
    {
        let client = self.feedback_client(&relayed.target_rest_url)?;
        client
            .respond_to_feedback(
                &relayed.remote_task_id,
                &relayed.remote_feedback_id,
                request,
            )
            .await
            .map_err(RemoteFeedbackError::from_rest_client)
    }

    async fn read_feedback_content(
        &self,
        relayed: &RelayedFeedback,
        path: &str,
    ) -> std::result::Result<Option<Vec<u8>>, RemoteFeedbackError> {
        let client = self.feedback_client(&relayed.target_rest_url)?;
        client
            .read_feedback_content(&relayed.remote_task_id, &relayed.remote_feedback_id, path)
            .await
            .map_err(RemoteFeedbackError::from_rest_client)
    }
}

impl RestClientRemoteRestTaskDispatcher {
    /// A client for the hand-off target, with the credentials the task was
    /// created there with.
    fn feedback_client(
        &self,
        target_rest_url: &str,
    ) -> std::result::Result<ah_rest_client::RestClient, RemoteFeedbackError> {
        ah_rest_client::RestClient::from_url(target_rest_url, self.auth_config.clone()).map_err(
            |error| {
                RemoteFeedbackError::Unavailable(format!(
                    "create REST client for target access point '{target_rest_url}': {error}"
                ))
            },
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum WorkspaceProvisioningOutcome {
    LocalExecution {
        provisioned_workspace: Option<PathBuf>,
        cleanup: Option<ProvisionedWorkspaceCleanup>,
    },
    RemoteRestExecution {
        target_rest_url: String,
        target_workspace_identity: String,
    },
    /// The session ran as a child VM session in a cloud VM launched from its
    /// image ([`ProviderNativeImageLaunchHandoff::DelegatedVmSession`]).
    DelegatedVmSession(DelegatedVmSessionOutcome),
}

/// What a cloud VM image launch reports about the child VM session that ran
/// the agent ([`ProviderNativeImageLaunchHandoff::DelegatedVmSession`]).
#[derive(Debug, Clone, PartialEq, Eq)]
struct DelegatedVmSessionOutcome {
    child_session_id: String,
    executor_id: String,
    status: String,
    exit_code: Option<i32>,
    detail: String,
}

impl DelegatedVmSessionOutcome {
    /// The child ran the agent to a zero exit.
    fn succeeded(&self) -> bool {
        self.status == "agent_exited" && self.exit_code == Some(0)
    }
}

impl ProvisionedWorkspaceCleanup {
    fn from_output(output: &ah_domain_types::WorkspacePrepareOutput) -> Option<Self> {
        output.cleanup_token.as_ref().map(|cleanup_token| Self {
            exec_path: output.exec_path.clone(),
            cleanup_token: cleanup_token.clone(),
            provider: output.provider.clone(),
            workspace_cache_home: None,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RemoteRestHandoffCleanupRecord {
    source_session_id: String,
    target_rest_url: String,
    remote_task_id: String,
    remote_session_ids: Vec<String>,
    remote_status: SessionStatus,
}

impl WorkspaceProvisioningOutcome {
    fn local(provisioned_workspace: Option<PathBuf>) -> Self {
        Self::LocalExecution {
            provisioned_workspace,
            cleanup: None,
        }
    }

    fn local_with_cleanup(
        provisioned_workspace: Option<PathBuf>,
        cleanup: Option<ProvisionedWorkspaceCleanup>,
    ) -> Self {
        Self::LocalExecution {
            provisioned_workspace,
            cleanup,
        }
    }

    fn remote_rest(
        target_rest_url: impl Into<String>,
        target_workspace_identity: impl Into<String>,
    ) -> Result<Self> {
        let target_rest_url = target_rest_url.into().trim().to_string();
        let target_workspace_identity = target_workspace_identity.into().trim().to_string();
        if target_rest_url.is_empty() {
            anyhow::bail!("remote provider-native launch returned an empty target REST URL");
        }
        if target_workspace_identity.is_empty() {
            anyhow::bail!("remote provider-native launch returned an empty workspace identity");
        }
        Ok(Self::RemoteRestExecution {
            target_rest_url,
            target_workspace_identity,
        })
    }

    #[cfg(test)]
    fn into_local_workspace(self) -> Result<Option<PathBuf>> {
        match self {
            Self::LocalExecution {
                provisioned_workspace,
                ..
            } => Ok(provisioned_workspace),
            Self::RemoteRestExecution {
                target_rest_url,
                target_workspace_identity,
            } => anyhow::bail!(
                "expected local workspace provisioning outcome, got target REST access point '{}' \
                 with workspace identity '{}'",
                target_rest_url,
                target_workspace_identity
            ),
            Self::DelegatedVmSession(outcome) => anyhow::bail!(
                "expected local workspace provisioning outcome, got delegated VM session '{}'",
                outcome.child_session_id
            ),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ResolvedStartingPointLaunch {
    RepositoryBranch {
        fallback_reason: Option<String>,
    },
    FilesystemSnapshot {
        selector: String,
        selected_starting_point_id: Option<String>,
        selected_artifact_id: Option<String>,
        fallback_reason: Option<String>,
    },
    ImageArtifact {
        selected_starting_point_id: String,
        selected_artifact_id: String,
        artifact_kind: StartingPointArtifactKind,
        provider_ref: ProviderNativeArtifactRef,
        fallback_reason: Option<String>,
    },
    DirtySourceOnlyDelta {
        selected_dirty_starting_point_id: String,
        selected_dirty_artifact_id: String,
        dirty_artifact_kind: StartingPointArtifactKind,
        dirty_provider_ref: ProviderNativeArtifactRef,
        selected_clean_starting_point_id: String,
        selected_clean_artifact_id: String,
        clean_artifact_kind: StartingPointArtifactKind,
        clean_provider_ref: ProviderNativeArtifactRef,
        ancestor_commit: String,
        fallback_reason: Option<String>,
    },
    UnsupportedDirtySourceOnlyDelta {
        selected_starting_point_id: String,
        selected_artifact_id: String,
        artifact_kind: StartingPointArtifactKind,
        provider_ref: ProviderNativeArtifactRef,
        reason: String,
    },
    UnsupportedCrossEnvironmentDirtySourceOnlyDelta {
        reason: String,
    },
}

impl ResolvedStartingPointLaunch {
    fn fallback_reason(&self) -> Option<&str> {
        match self {
            Self::RepositoryBranch { fallback_reason }
            | Self::FilesystemSnapshot {
                fallback_reason, ..
            }
            | Self::ImageArtifact {
                fallback_reason, ..
            }
            | Self::DirtySourceOnlyDelta {
                fallback_reason, ..
            } => fallback_reason.as_deref(),
            Self::UnsupportedDirtySourceOnlyDelta { .. }
            | Self::UnsupportedCrossEnvironmentDirtySourceOnlyDelta { .. } => None,
        }
    }
}

const DIRTY_SOURCE_ONLY_DELTA_ANCESTOR_SEARCH_MAX_DEPTH: usize = 1000;

#[derive(Debug, Clone)]
pub struct SourceOnlyDeltaApplyRequest {
    pub session_id: Option<String>,
    pub tenant: TenantContext,
    pub project_id: Option<String>,
    pub runtime_type: RuntimeType,
    pub source_workspace_path: PathBuf,
    pub target_workspace_path: PathBuf,
    pub delta_apply_rest_url: Option<String>,
    pub selected_dirty_starting_point_id: String,
    pub selected_dirty_artifact_id: String,
    pub selected_clean_starting_point_id: String,
    pub selected_clean_artifact_id: String,
    pub delta: WorkspaceDelta,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceOnlyDeltaApplyOutcome {
    pub layers_applied: usize,
    pub untracked_files_written: usize,
    pub binary_files_written: usize,
}

#[async_trait]
pub trait SourceOnlyDeltaApplier: Send + Sync {
    async fn apply_source_only_delta(
        &self,
        request: SourceOnlyDeltaApplyRequest,
    ) -> Result<SourceOnlyDeltaApplyOutcome>;
}

#[derive(Debug, Default)]
pub struct RestSourceOnlyDeltaApplier;

impl RestSourceOnlyDeltaApplier {
    pub fn new() -> Self {
        Self
    }
}

#[async_trait]
impl SourceOnlyDeltaApplier for RestSourceOnlyDeltaApplier {
    async fn apply_source_only_delta(
        &self,
        request: SourceOnlyDeltaApplyRequest,
    ) -> Result<SourceOnlyDeltaApplyOutcome> {
        let rest_url = request
            .delta_apply_rest_url
            .as_deref()
            .map(str::trim)
            .filter(|url| !url.is_empty())
            .with_context(|| {
                format!(
                    "source-only delta application for dirty starting point '{}' selected artifact '{}' \
                     to clean starting point '{}' selected artifact '{}' requires a target REST URL",
                    request.selected_dirty_starting_point_id,
                    request.selected_dirty_artifact_id,
                    request.selected_clean_starting_point_id,
                    request.selected_clean_artifact_id
                )
            })?;
        let target_workspace_path = request.target_workspace_path.to_str().with_context(|| {
            format!(
                "target workspace path '{}' for source-only delta application is not valid UTF-8",
                request.target_workspace_path.display()
            )
        })?;

        let response = ah_workspace_delta::apply_delta_remote(
            rest_url,
            target_workspace_path,
            &request.delta,
        )
        .await
        .with_context(|| {
            format!(
                "apply source-only delta through remote REST endpoint '{}' for workspace '{}'",
                rest_url,
                request.target_workspace_path.display()
            )
        })?;
        if !response.success {
            let mut diagnostic = response
                .error
                .unwrap_or_else(|| "remote delta application reported success=false".to_string());
            if let Some(conflict_layer) = response.conflict_layer {
                diagnostic.push_str(&format!(" (conflict layer: {conflict_layer})"));
            }
            anyhow::bail!(
                "remote source-only delta application failed for workspace '{}' via '{}': {}",
                request.target_workspace_path.display(),
                rest_url,
                diagnostic
            );
        }

        Ok(SourceOnlyDeltaApplyOutcome {
            layers_applied: response.layers_applied,
            untracked_files_written: response.untracked_files_written,
            binary_files_written: response.binary_files_written,
        })
    }
}

enum LaunchLayer4BuildOutcome {
    Selected(Box<StartingPointRecord>),
    Unavailable(String),
}

/// The task request that hands `session` off to another Agent Harbor server.
///
/// `origin` is the channel the source task arrived on. It is forwarded so the
/// remote task records where the work came from (a task created over REST
/// without one would be recorded as `rest_api`, which is false); the feedback
/// the remote agent raises is still delivered by THIS server, which mirrors it
/// (`crate::feedback_relay`), because only this server has the user's channels.
///
/// Refused for a session launched under its task's launch envelope: the
/// envelope (sandbox, accounts, supervisor) is this daemon's record on the
/// task row, the remote executor has no copy of it, and delegating would launch
/// the session there with the launcher defaults. The server-owned
/// `ah.launch.*` / `ah.workspace.*` labels describe THIS daemon's launch and
/// workspace and are not forwarded (the target would refuse them anyway).
///
/// `extensions` is the Extension selection stored with the session
/// ([`stored_task_extensions_request`]). It is delivered unresolved as the
/// target's `extensions`, which the target server resolves at its own launch, so
/// the task is never started there without it (Department SaaS Connectors
/// M8; platform TPWI § "Department SaaS connector hosts through the out-of-uid
/// broker", rule 11, decision 13). A selection whose serialized `extensions` is
/// over 1 MiB refuses the hand-off before anything is sent (decision 20;
/// [`ah_extensions::handoff::remote_rest_handoff_extensions`]).
fn remote_rest_create_task_request_for_session(
    session: &Session,
    target_workspace_identity: &str,
    origin: Option<ah_rest_api_contract::ChannelOrigin>,
    under_launch_envelope: bool,
    extensions: Option<&ah_rest_api_contract::ExtensionsRequest>,
) -> Result<CreateTaskRequest> {
    if under_launch_envelope {
        anyhow::bail!(
            "session {} runs under its task's launch envelope, which a remote executor cannot \
             apply; refusing to delegate it rather than launch it there with the launcher defaults",
            session.id
        );
    }
    // A tool allow-list is not forwarded: a target server that predates the
    // field drops it without an error (`CreateTaskRequest` denies no unknown
    // field) and would run the agent with every tool, and this hop cannot tell
    // which kind of server it reaches. Refused like a launch envelope.
    if session.allowed_tools.is_some() {
        anyhow::bail!(
            "session {} runs under a tool allow-list (allowedTools), which this delegation \
             cannot be sure the remote executor enforces; refusing to delegate it",
            session.id
        );
    }
    // The refusal is folded into the error's own message rather than wrapped
    // as a context layer: the session's recorded failure is the error's
    // `Display` (`record_remote_rest_dispatch_error`), which prints only the
    // outermost layer, so a `session …` context would hide the reason.
    let extensions = ah_extensions::handoff::remote_rest_handoff_extensions(
        &format!("the remote REST target for workspace '{target_workspace_identity}'"),
        extensions,
    )
    .map_err(|refusal| anyhow::anyhow!("session {}: {refusal}", session.id))?;
    let mut agent = session.agent.clone();
    agent.count = 1;
    let output = OutputConfig {
        non_interactive: true,
        ..OutputConfig::default()
    };

    Ok(CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: session.org_id.clone(),
        project_id: session.project_id.clone(),
        prompt: session.task.prompt.clone(),
        repo: RepoConfig {
            // The provider-native image launch has already materialized the
            // requested source into the target workspace. Sending the source
            // repository URL to the target would make the target executor try
            // its own starting-point selection/build-on-miss path instead of
            // running in the mounted workspace.
            mode: RepoMode::None,
            url: None,
            branch: session.vcs.branch.clone(),
            commit: session.vcs.commit.clone(),
        },
        runtime: session.runtime.clone(),
        workspace: None,
        workspace_path: Some(target_workspace_identity.to_string()),
        working_copy_mode: Some("in_place".to_string()),
        sandbox: session.sandbox.clone(),
        secret_shielding: None,
        sudo: None,
        agents: vec![agent],
        // Placeholder provenance is trusted in-process state and is never a
        // public REST credential claim. Do not serialize it into a second
        // server's task request: the target must inject its own operator-pinned
        // default endpoint/model (and mark that clone trusted locally). A real
        // configured credential remains an intentional caller value and is
        // forwarded unchanged.
        llm_provider: session
            .llm_provider
            .as_ref()
            .filter(|provider| !provider.api_key_is_placeholder)
            .cloned(),
        statistics: None,
        delivery: None,
        output,
        task_executor: None,
        extensions,
        manager: None,
        labels: session
            .task
            .labels
            .iter()
            .filter(|(key, _)| !crate::sub_session_workspace::is_server_owned_launch_label(key))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect(),
        webhooks: Vec::new(),
        fleet: None,
        from_snapshot: None,
        context_files: None,
        task_context_files: None,
        with_desktop: None,
        allow_desktop_sharing: false,
        parent_session_id: None,
        requires: Vec::new(),
        origin,
        sub_session_launch: None,
        // The delegated copy is the same work: it keeps the session's level.
        priority: Some(session.priority),
        origin_front_end: None,
        allowed_tools: None,
        completion_criteria: None,
    })
}

/// Refuse an image launch that may run the session in a delegated VM
/// ([`ProviderNativeImageLauncher::may_run_in_delegated_vm`]) for a session
/// whose sandbox hides or overlays a place: the launch request carries no
/// sandbox settings
/// (`ah_config_types::sandbox::path_lists_refusal`).
///
/// Department SaaS Connectors M7f S2: refuse it also when the
/// connector check before provisioning did not assume that route
/// (`delegated_vm_checked` is false), so did not refuse the task's
/// pattern-declaring connectors for it. Reached only when the starting point
/// resolved differently at the launch than at the check.
fn refuse_unchecked_delegated_vm_launch(
    launcher: &dyn ProviderNativeImageLauncher,
    delegated_vm_checked: bool,
    session: &Session,
    artifact_kind: StartingPointArtifactKind,
    provider: &str,
    starting_point_id: &str,
) -> Result<()> {
    let runtime_type = &session.runtime.runtime_type;
    if !launcher.may_run_in_delegated_vm(runtime_type, artifact_kind, provider) {
        return Ok(());
    }
    let session_id = &session.id;
    if let Some(sandbox) = session.sandbox.as_ref() {
        if let Some((_, why)) = ah_config_types::sandbox::path_lists_refusal(
            ah_config_types::sandbox::PathListLauncher::Neither("an agent in a cloud VM"),
            &sandbox.blacklist_paths,
            &sandbox.overlay_paths,
        ) {
            anyhow::bail!("refusing to launch session {session_id}: {why}");
        }
    }
    if delegated_vm_checked {
        return Ok(());
    }
    anyhow::bail!(
        "refusing to launch session {session_id}: its image starting point '{starting_point_id}' \
         ({provider}) may run the session in a cloud VM, which is not delivered the task's \
         Extension selection, and the connector check before provisioning assumed a launch \
         that does not (the starting point resolved differently since)"
    )
}

fn task_status_is_terminal(status: &str) -> bool {
    matches!(status, "completed" | "failed" | "cancelled")
}

/// Whether a raw `sessions.status` column means the session has ended.
///
/// Reads the COLUMN rather than a projection of it, which is deliberate: the
/// task status this derives must not depend on a parse that could default. It
/// delegates to the notification channel's classifier, which is the same
/// vocabulary `ah agent notifications` exits on, so a session that is terminal for a
/// reader is terminal for the task that owns it. A status this binary has
/// never heard of is NOT terminal, and a task over it stays open.
fn session_record_status_is_terminal(status: &str) -> bool {
    ah_notification_routing::lifecycle_of_status(status)
        == ah_notification_routing::SessionLifecycle::Ended
}

/// The status a task takes from its own sessions, or `None` when its sessions
/// do not decide it.
///
/// A task's sessions decide its fate only when the TASK launched them. A session
/// spawned through the SDK (`POST /tasks/{id}/sub-sessions`) is a *sub*-session
/// of a manager that is still running, and the manager ends the task itself —
/// `ah exec` closes the task it opened on every path out, which is what revokes
/// the task-scoped SDK token.
///
/// So a task whose sessions are ALL sub-sessions has nothing here to derive a
/// status from, and saying otherwise is actively wrong: an `ah spec refine`
/// campaign spawns one apply session per round, and reading the first one's
/// completion as the task's completion revoked the loop's credential in the gap
/// between two rounds — the loop then failed on its next SDK call with "SDK
/// token expired because task is terminal", one round into a campaign it was
/// running correctly. `ah exec`'s own note that "the only automatic writer of
/// `tasks.status` is the executor's per-session reconcile, which a session-less
/// workflow task never triggers" was true only while no loop had ever spawned a
/// session.
///
/// A task that launched a session of its own still counts every sub-session's
/// status alongside it. Its owner has no SDK role, or is a CLI run parent whose
/// reserved role and session id identify the task that it owns.
pub(crate) fn final_task_status_from_session_records(
    sessions: &[SessionRecord],
) -> Option<&'static str> {
    if sessions.is_empty()
        || sessions
            .iter()
            .any(|session| !session_record_status_is_terminal(&session.status))
    {
        return None;
    }

    // CLI run parents have a role too; unlike SDK workers, they own the
    // task's lifetime and explicitly publish its final outcome.
    if sessions.iter().all(|session| {
        session.role.is_some()
            && !(matches!(
                session.role.as_deref(),
                Some("detached-launch" | "foreground-launch" | "review-run")
            ) && session.task_id.as_deref() == Some(session.id.as_str()))
    }) {
        return None;
    }

    if sessions.iter().any(|session| {
        matches!(
            session.status.as_str(),
            "failed" | "stopped" | "interrupted"
        )
    }) {
        Some("failed")
    } else if sessions.iter().any(|session| session.status == "cancelled") {
        Some("cancelled")
    } else {
        Some("completed")
    }
}

/// Settle a task after a CLI or executor session ends, preserving the loop
/// driver's authority between phases and SDK callers' ownership of their tasks.
pub async fn reconcile_parent_task_after_session_terminal(
    db: &ah_local_db::Database,
    session_id: &str,
) -> Result<()> {
    let org_id = DbSessionStore::tenant_id_for_session(db.pool(), session_id).await?;
    let tenant = org_id
        .as_deref()
        .and_then(|id| TenantId::new(id).ok())
        .map(TenantContext::new)
        .unwrap_or_default();
    let session_store = DbSessionStore::new(db.pool(), &tenant);
    let Some(session_record) = session_store.get(session_id).await? else {
        return Ok(());
    };
    let Some(task_id) = session_record.task_id else {
        return Ok(());
    };

    let task_id = TaskId(task_id);
    let task_store = TaskStore::new(db.pool(), &tenant);
    let Some(task) = task_store.get(&task_id).await? else {
        return Ok(());
    };
    if task_status_is_terminal(&task.status) {
        return Ok(());
    }

    let sessions = task_store.get_sessions(&task_id).await?;
    let Some(final_status) = final_task_status_from_session_records(&sessions) else {
        return Ok(());
    };

    // A loop-driver task is finished when its driver says so, never when its
    // sessions happen to all be terminal. The driver runs one phase session
    // at a time, so between two phases every session it has started is
    // terminal and the next one does not exist yet — which is exactly the
    // shape `final_task_status_from_session_records` reads as a final
    // status. Writing it here ended tasks that were still working: the
    // delayed-feedback editor suites caught a task reported `completed`
    // while its supervisor was still blocked on an unanswered question, and
    // because a terminal task keeps the status it reached, nothing later
    // undoes it. See
    // `issues/2026-10-07-a-live-loop-driver-task-is-reported-completed-between-phases.md`.
    if let Some(workspace_path) = task.workspace_path.as_deref() {
        let session_ids = sessions.iter().map(|session| session.id.clone()).collect::<Vec<_>>();
        let loop_state = crate::handlers::tasks::read_loop_state_metadata(
            workspace_path,
            task_id.0.as_str(),
            &session_ids,
        );
        if loop_state.is_live() {
            return Ok(());
        }
    }

    task_store.compare_and_set_status(&task_id, &task.status, final_status).await?;
    Ok(())
}

/// Parse a working copy mode string to the WorkingCopyMode enum.
///
/// Supports the following modes:
/// - "isolated" → WorkingCopyMode::Isolated
/// - "in_place" / "in-place" / "InPlace" → WorkingCopyMode::InPlace
/// - "git_worktree" / "worktree" / "Worktree" → WorkingCopyMode::Worktree
/// - "overlay" / "cow_overlay" / "cow-overlay" / "CowOverlay" → WorkingCopyMode::CowOverlay
/// - Any other value defaults to Isolated
fn parse_working_copy_mode(mode_str: &str) -> WorkingCopyMode {
    match mode_str.to_lowercase().as_str() {
        "isolated" => WorkingCopyMode::Isolated,
        "in_place" | "in-place" | "inplace" => WorkingCopyMode::InPlace,
        "git_worktree" | "git-worktree" | "worktree" => WorkingCopyMode::Worktree,
        "overlay" | "cow_overlay" | "cow-overlay" | "cowoverlay" | "overlay_fskit"
        | "overlay-fskit" | "overlay_interpose" | "overlay-interpose" => {
            WorkingCopyMode::CowOverlay
        }
        "snapshot" => WorkingCopyMode::Isolated, // Snapshot is handled by Auto with ZFS/Btrfs
        _ => {
            warn!(
                "Unknown working_copy_mode '{}', defaulting to Auto",
                mode_str
            );
            WorkingCopyMode::Isolated
        }
    }
}

/// Translate the REST API compatibility names to the canonical CLI values.
///
/// The task CLI historically serializes WorkingCopyMode::Isolated as
/// 'snapshot' on the REST boundary. The branch CLI has never accepted that
/// compatibility spelling, so it must be normalized before subprocess launch.
pub(crate) fn cli_working_copy_mode(mode: &str) -> &str {
    match mode {
        "snapshot" | "isolated" | "auto" | "Isolated" => "isolated",
        "in_place" | "in-place" | "inplace" | "InPlace" => "in-place",
        "git_worktree" | "git-worktree" | "worktree" | "Worktree" => "worktree",
        "overlay" | "overlay_fskit" | "overlay-fskit" | "overlay_interpose"
        | "overlay-interpose" | "cow_overlay" | "cow-overlay" | "cowoverlay" | "CowOverlay" => {
            "cow-overlay"
        }
        other => other,
    }
}

/// Whether `session` gets a Git worktree of its own. Of the working copy modes
/// only this one always gives another folder: a copy that AgentHarborFS makes by
/// interposition has the path of its source, and this server, which stands outside
/// that view, would write into the source.
pub(crate) fn works_in_its_own_git_worktree(session: &Session) -> bool {
    cli_working_copy_mode(&session.workspace.snapshot_provider) == "worktree"
}

/// The folder that an agent is started in, where the files of its session's
/// Extensions go too.
struct LaunchFolder<'a> {
    folder: &'a Path,
    /// The folders that aren't the session's own: the one that its record names
    /// before this launch, and its task's.
    not_its_own: [Option<&'a str>; 2],
}

impl LaunchFolder<'_> {
    /// Whether the folder is a Git worktree that was made for this launch. The
    /// session's mode alone doesn't say so: its worktree may never have been made.
    fn is_a_git_worktree_of_its_own(&self) -> bool {
        let Ok(folder) = std::fs::canonicalize(self.folder) else {
            return false;
        };
        let linked = std::fs::read_to_string(folder.join(".git")).is_ok_and(|text| {
            text.strip_prefix("gitdir:")
                .and_then(|entry| Path::new(entry.trim()).parent())
                .is_some_and(|entries| entries.ends_with("worktrees"))
        });
        linked
            && self
                .not_its_own
                .iter()
                .flatten()
                .all(|other| match std::fs::canonicalize(other) {
                    Ok(other) => other != folder,
                    Err(error) => error.kind() == std::io::ErrorKind::NotFound,
                })
    }
}

fn is_agy_acp_launch_command(command: Option<&AcpLaunchCommand>) -> bool {
    let Some(command) = command else {
        return false;
    };
    let binary_name = command.binary.file_name().and_then(|name| name.to_str()).unwrap_or("");
    matches!(binary_name, "agy" | "agy.exe") && command.args.first().is_some_and(|arg| arg == "acp")
}

fn is_grok_acp_launch_command(command: Option<&AcpLaunchCommand>) -> bool {
    let Some(command) = command else {
        return false;
    };
    let binary_name = command.binary.file_name().and_then(|name| name.to_str()).unwrap_or("");
    matches!(binary_name, "grok" | "grok.exe")
        && command.args.first().is_some_and(|arg| arg == "agent")
        && command.args.iter().any(|arg| arg == "stdio")
}

/// Extract the human-readable text of a core session event for the M4 eager
/// link scanner (thoughts, log lines, and command output). Returns `None` for
/// events with no free-text content worth scanning for path tokens.
fn core_event_activity_text(event: &ah_core::task_manager::SessionEvent) -> Option<String> {
    use ah_core::task_manager::SessionEvent as CoreEvent;
    match event {
        CoreEvent::Thought { thought, .. } => Some(thought.clone()),
        CoreEvent::Log { message, .. } => Some(message.clone()),
        CoreEvent::CommandChunk { data, .. } => Some(String::from_utf8_lossy(data).into_owned()),
        _ => None,
    }
}

fn session_event_kind(event: &SessionEvent) -> &'static str {
    match event {
        SessionEvent::Status(_) => "status",
        SessionEvent::Log(_) => "log",
        SessionEvent::Error(_) => "error",
        SessionEvent::Thought(_) => "thought",
        SessionEvent::ToolUse(_) => "tool_use",
        SessionEvent::ToolResult(_) => "tool_result",
        SessionEvent::FileEdit(_) => "file_edit",
        SessionEvent::FileRead(_) => "file_read",
        SessionEvent::Diff(_) => "diff",
        SessionEvent::UserInput(_) => "user_input",
        SessionEvent::Plan(_) => "plan",
        SessionEvent::TurnComplete(_) => "turn_complete",
        SessionEvent::Workspace(_) => "workspace",
        SessionEvent::SubAgent(_) => "sub_agent",
        SessionEvent::Delegation(_) => "delegation",
        SessionEvent::Orchestration(_) => "orchestration",
        SessionEvent::LlmRequest(_) => "llm_request",
        SessionEvent::ContextFiles(_) => "context_files",
        SessionEvent::FleetFence(_) => "fleet_fence",
        SessionEvent::FleetHost(_) => "fleet_host",
        SessionEvent::SessionStarted(_) => "session_started",
        SessionEvent::SessionAwaitingInput(_) => "session_awaiting_input",
        SessionEvent::SessionResumed(_) => "session_resumed",
        SessionEvent::SessionEnded(_) => "session_ended",
        SessionEvent::ProxyCredentialRotated(_) => "proxy_credential_rotated",
        SessionEvent::ProxyRateLimitAbsorbed(_) => "proxy_rate_limit_absorbed",
        SessionEvent::SpendWarning(_) => "spend_warning",
        SessionEvent::BudgetCircuitBreakerTripped(_) => "budget_circuit_breaker_tripped",
        SessionEvent::BudgetOverrideApproved(_) => "budget_override_approved",
        SessionEvent::BudgetConstraintExpired(_) => "budget_constraint_expired",
        SessionEvent::DispatcherRestarted(_) => "dispatcher_restarted",
        SessionEvent::AntiHaltingResumeConfirmed(_) => "anti_halting_resume_confirmed",
        SessionEvent::SessionLeadershipMigrated(_) => "session_leadership_migrated",
        SessionEvent::AgentQuestion(_) => "agent_question",
        SessionEvent::Participant(_) => "participant",
        SessionEvent::ContextInjection(_) => "context_injection",
        SessionEvent::LoginRequired(_) => "login_required",
        SessionEvent::ApprovalRequired(_) => "approval_required",
        SessionEvent::LinkSpans(_) => "link_spans",
        SessionEvent::SessionWaitingForRateLimitReset(_) => "session_waiting_for_rate_limit_reset",
        SessionEvent::SessionRateLimitWaitCompleted(_) => "session_rate_limit_wait_completed",
        SessionEvent::SessionAccountSwitched(_) => "session_account_switched",
        SessionEvent::PriorityChanged(_) => "priority_changed",
        SessionEvent::LlmTraffic(_) => "llm_traffic",
        SessionEvent::LlmTrafficCapReached(_) => "llm_traffic_cap_reached",
        SessionEvent::ProxySilence(_) => "proxy_silence",
        SessionEvent::InvestigationVerdict(_) => "investigation_verdict",
        SessionEvent::SessionActivityObservation(_) => "session_activity_observation",
        SessionEvent::SessionAwaitingInputKind(_) => "session_awaiting_input_kind",
        SessionEvent::ProxyRateLimitAbsorbedReason(_) => "proxy_rate_limit_absorbed_reason",
        SessionEvent::SessionResumedKind(_) => "session_resumed_kind",
        SessionEvent::SessionGitCommitAttributed(_) => "session_git_commit_attributed",
        SessionEvent::SessionPullRequestAttributed(_) => "session_pull_request_attributed",
        SessionEvent::SessionRepoInventorySample(_) => "session_repo_inventory_sample",
        SessionEvent::SessionDeepResearchCompleted(_) => "session_deep_research_completed",
        SessionEvent::SessionGitCommitPatchId(_) => "session_git_commit_patch_id",
        SessionEvent::SessionGitCommitMessageDigest(_) => "session_git_commit_message_digest",
        SessionEvent::SessionPullRequestMergeObserved(_) => "session_pull_request_merge_observed",
        SessionEvent::SessionPullRequestBaseBranch(_) => "session_pull_request_base_branch",
        SessionEvent::AgentCacheReport(_) => "agent_cache_report",
        SessionEvent::LlmUsage(_) => "llm_usage",
        SessionEvent::AgentSessionReport(_) => "agent_session_report",
        SessionEvent::LlmUsageTiming(_) => "llm_usage_timing",
        SessionEvent::PreventedHalts(_) => "prevented_halts",
        SessionEvent::RunnerReport(_) => "runner_report",
        SessionEvent::ProxyOverloadHold(_) => "proxy_overload_hold",
        SessionEvent::OverloadResume(_) => "overload_resume",
        SessionEvent::SessionAccountHandoff(_) => "session_account_handoff",
        SessionEvent::CommandHandedToPerson(_) => "command_handed_to_person",
        SessionEvent::CommandReturned(_) => "command_returned",
        SessionEvent::SessionSupervision(_) => "session_supervision",
        SessionEvent::AntiHalting(_) => "anti_halting",
    }
}

fn uses_launcher_sandbox_semantics(session: &Session) -> bool {
    session.agent.acp_stdio_launch_command.is_some()
        || session.agent.agent.software.has_direct_launcher()
}

/// Whether a session's task asked to run without a sandbox:
/// `sandbox.profile = "disabled"`, the one way a REST caller that needs the
/// host says so. A task with no `sandbox` runs under the launcher's default
/// profile, `local` (`specs/CLI/sandbox.md` § Sandbox Profile Selection and
/// Shared Flags, decided 2026-12-01; `specs/REST-Service/API.md`, `sandbox`).
fn session_requests_no_sandbox(session: &Session) -> bool {
    session.sandbox.as_ref().and_then(|config| config.profile.as_deref())
        == Some(ah_core::agent_executor::DISABLED_SANDBOX_PROFILE)
}

/// Whether a task's `sandbox` names the local profile itself. Without a name
/// the launcher takes the profile that its own configuration selects.
pub(crate) fn names_the_local_sandbox(config: &ah_rest_api_contract::SandboxConfig) -> bool {
    config.profile.as_deref() == Some("local")
}

/// The `ah.sandbox_type` of a session launched on this host: the host's
/// local sandbox unless the session asked for none, `unrestricted` then
/// (`specs/OpenTelemetry-Observability-Export.md`, the session context
/// attribute table).
fn session_sandbox_type(session: &Session) -> &'static str {
    if session_requests_no_sandbox(session) {
        "unrestricted"
    } else if cfg!(target_os = "macos") {
        "macos-seatbelt"
    } else if cfg!(windows) {
        "windows-sandbox"
    } else {
        "linux-sandbox"
    }
}

/// The launcher flags of a session's sandbox request. No `sandbox` selects
/// nothing, so the launcher resolves its default (`local`); a request naming
/// `disabled` is `--no-sandbox` alone, since nothing else in it can apply to
/// an unsandboxed launch.
///
/// # Errors
///
/// The session's sandbox names a profile the server does not support
/// (`handlers::tasks::sandbox_profile_problem`), or hides or overlays a place
/// its launch would not apply (`handlers::tasks::path_lists_problem`). A stored
/// sandbox can be older than those rules, and a forked or a spawned session is
/// given a copy of one.
fn sandbox_extra_cli_args_for_session(session: &Session) -> anyhow::Result<Vec<String>> {
    if session_requests_no_sandbox(session) {
        return Ok(vec!["--no-sandbox".to_string()]);
    }
    let Some(ref sandbox_config) = session.sandbox else {
        return Ok(Vec::new());
    };
    if let Some(why) = crate::handlers::tasks::sandbox_profile_problem(Some(sandbox_config)) {
        anyhow::bail!("refusing to launch session {}: {why}", session.id);
    }
    if let Some(why) = crate::handlers::tasks::path_lists_problem(
        Some(sandbox_config),
        std::slice::from_ref(&session.agent),
    ) {
        anyhow::bail!("refusing to launch session {}: {why}", session.id);
    }

    let mut args = if uses_launcher_sandbox_semantics(session) {
        vec!["__enable_sandbox".to_string()]
    } else {
        vec!["--sandbox".to_string()]
    };
    args.extend(ah_core::AgentExecutor::sandbox_config_to_cli_args(
        sandbox_config,
    ));
    args.extend(sandbox_posture_cli_args(session, sandbox_config));
    Ok(args)
}

/// The sandbox posture a session's task asked for, as launcher flags: the
/// local profile, if the task names it (`--sandbox-profile local`, which the
/// launcher takes over its configuration's and its environment's), the
/// mode (`--sandbox-mode static`), each `rw-paths` entry (`--mount-rw`), a
/// read-only workspace (`--read-only-workspace`), each `blacklist-paths` entry
/// (`--blacklist`), each `overlay-paths` entry (`--overlay`) and each `ro-paths`
/// entry (`--mount-ro`).
///
/// `ah agent start` and the direct launchers (`ah claude`, …) are given them.
/// An agent over ACP (`ah acp client`) is given none; what is refused for one
/// is in `handlers::tasks::validate_sandbox_posture` for `POST /tasks` and in
/// `session_sandbox_over_acp` for `POST /sessions`. The keys are documented in
/// `specs/REST-Service/API.md`.
fn sandbox_posture_cli_args(
    session: &Session,
    config: &ah_rest_api_contract::SandboxConfig,
) -> Vec<String> {
    if session_launches_through_acp(session) {
        return Vec::new();
    }
    let mut args = Vec::new();
    if names_the_local_sandbox(config) {
        args.push("--sandbox-profile".to_string());
        args.push("local".to_string());
    }
    if config.mode == Some(ah_rest_api_contract::SandboxMode::Static) {
        args.push("--sandbox-mode".to_string());
        args.push("static".to_string());
    }
    for path in &config.rw_paths {
        args.push("--mount-rw".to_string());
        args.push(path.clone());
    }
    if config.read_only_workspace == Some(true) {
        args.push("--read-only-workspace".to_string());
    }
    // Before these two were passed, a task's `blacklist-paths` was kept on the
    // session and never reached the sandbox, so nothing it named was hidden.
    // The task route has checked them (`handlers::tasks::validate_sandbox_posture`),
    // and the launcher refuses a launch that could not enforce them.
    for path in &config.blacklist_paths {
        args.push("--blacklist".to_string());
        args.push(path.clone());
    }
    for path in &config.overlay_paths {
        args.push("--overlay".to_string());
        args.push(path.clone());
    }
    for path in &config.ro_paths {
        args.push("--mount-ro".to_string());
        args.push(path.clone());
    }
    args
}

/// Whether a session's agent is launched as `ah acp client`, which is given
/// no sandbox posture ([`sandbox_posture_cli_args`]).
pub(crate) fn session_launches_through_acp(session: &Session) -> bool {
    crate::handlers::tasks::launches_through_acp(&session.agent)
}

/// The launcher flag that carries a session's tool allow-list
/// (`CreateTaskRequest::allowed_tools`), or nothing when the task set none.
///
/// The list travels as one JSON array so that an entry holding a comma, a
/// space or parentheses (a path-scoped rule such as `Edit(./report/**)`)
/// reaches the launcher exactly as the caller wrote it, and an EMPTY list
/// (no tool at all) is still a flag rather than an absent one. Shared by a
/// session's first launch and its relaunch after a dormant continuation, so a
/// relaunch cannot come back with every tool of the CLI.
fn allowed_tools_cli_args(session: &Session) -> Vec<String> {
    match &session.allowed_tools {
        None => Vec::new(),
        Some(tools) => vec![
            "--allowed-tools".to_string(),
            serde_json::to_string(tools).expect("a list of strings serializes"),
        ],
    }
}

/// The launcher flags that carry the account a session's agent entry chose
/// (ACCP-AREQ2): `--account NAME` for `settings.account`,
/// `--accounts-strategy NAME` for `settings.accountsStrategy` other than the
/// default, nothing for the default `balanced`
/// ([`ah_domain_types::AccountChoice::cli_args`], the rule the local launch
/// path applies too).
///
/// Shared by a session's first launch and its relaunch after a dormant
/// continuation, so a relaunch cannot come back on another account than the
/// one the task named. A choice that cannot be read (the request was
/// validated at creation, so only a stored row written by something else) or
/// that the launcher has no flag for (`ah acp client`) is an error: the agent
/// is not started on an account nobody chose.
fn account_choice_cli_args(session: &Session) -> anyhow::Result<Vec<String>> {
    let choice = session
        .agent
        .account_choice()
        .map_err(|error| anyhow::anyhow!("the session's account choice is invalid: {error}"))?;
    let args = choice.cli_args();
    if !args.is_empty() && session_launches_through_acp(session) {
        anyhow::bail!("an account choice is not supported for an agent launched over ACP");
    }
    Ok(args)
}

/// Claude Code's own arguments for a process of the Manager's proxy-fed
/// baseline conversation, from the agent entry's `managerFeed` setting
/// (`specs/Manager-Agent.md` § "the proxy-fed baseline host"): `--session-id
/// S` to start it, `--resume S` to feed it, `--resume S --fork-session` to
/// fork it, after the launcher's `--`, then `--strict-mcp-config`, so each
/// launch of the conversation has the same MCP servers (FM-AREQ38). Empty for
/// every other launch. They go
/// last on the launcher's command line, since everything after `--` is the
/// agent's. The `--resume S` is rendered from the recovery capability
/// registry ([`manager_feed_resume_selection`]).
///
/// `launched_by_manager` is whether the session is a Manager session
/// ([`crate::admission::manager_session_contract`]). This is the
/// check that holds whatever route stored the setting: task creation refuses
/// it from other callers (`handlers::tasks::validate_manager_feed`), but a
/// session created by `POST /api/v1/sessions` outside the Manager's task would
/// otherwise start, resume or fork the Manager's conversation by its id. In
/// the Manager's task the setting is taken off such a session instead
/// ([`ignore_manager_settings`]), with the same effect on the conversation.
///
/// So the setting on any other launch, on an agent other than Claude Code, a
/// stored setting that does not parse, or one on a session that also resumes
/// a branch (which ends the launcher's options itself) is an error: the agent
/// is not started as some other conversation than the one named.
fn manager_feed_cli_args(
    session: &Session,
    launched_by_manager: bool,
    resumes_branch: bool,
) -> anyhow::Result<Vec<String>> {
    manager_feed_cli_args_in(
        ah_recovery_capability::registry(),
        session,
        launched_by_manager,
        resumes_branch,
    )
}

/// [`manager_feed_cli_args`] with the resume rendered from `registry`, so a
/// test can change the registry's recipe and see the launch follow it.
fn manager_feed_cli_args_in(
    registry: &ah_recovery_capability::Registry,
    session: &Session,
    launched_by_manager: bool,
    resumes_branch: bool,
) -> anyhow::Result<Vec<String>> {
    let Some(launch) = ah_domain_types::manager_feed_launch::ManagerFeedLaunch::from_settings(
        &session.agent.settings,
    )?
    else {
        return Ok(Vec::new());
    };
    if !launched_by_manager {
        anyhow::bail!("settings.managerFeed is honoured only on the Manager's own launches");
    }
    if session.agent.agent.software != AgentSoftware::Claude {
        anyhow::bail!("settings.managerFeed names a Claude Code conversation");
    }
    if resumes_branch {
        anyhow::bail!("settings.managerFeed cannot be combined with a branch resume");
    }
    // The proxy's feed stage, in the launcher's own options, then the Claude
    // Code arguments after the `--`.
    let spec = launch.to_feed_spec()?;
    let mut args = Vec::new();
    // A baseline launched from the command line (its launch configuration,
    // `ah manager tui`) keeps its conversation in the launching user's own
    // home (`--home-isolation host`), so each fork of it runs there too, or
    // Claude Code finds no conversation to resume. The host's own baseline
    // and its forks stay in the AH-managed agent home they share.
    if launch.launch_config.is_some() {
        args.extend(["--home-isolation".to_string(), "host".to_string()]);
    }
    args.extend(["--manager-feed".to_string(), serde_json::to_string(&spec)?]);
    args.extend(
        launch.cli_args(|conversation| manager_feed_resume_selection(registry, conversation))?,
    );
    // Every launch of the conversation starts with its MCP servers fixed
    // (FM-AREQ38): only those of the `--mcp-config` file the launcher writes
    // for the session, never a user-level or project server, which could
    // join partway through and rewrite the whole cache.
    args.push("--strict-mcp-config".to_string());
    Ok(args)
}

/// Whether `contract` was admitted for the launch caller `manager`. Asked of a
/// task's contract only, for whether the task is the Manager's; which of its
/// sessions are the Manager's is
/// [`crate::admission::manager_session_contract`]'s answer.
fn admitted_for_manager(contract: &crate::admission::AdmittedContract) -> bool {
    contract.stored.caller_kind
        == ah_rest_api_contract::execution_profiles::LaunchCallerKind::Manager.as_str()
}

/// Take the Manager's own launch settings
/// ([`ah_domain_types::manager_feed_launch::MANAGER_LAUNCH_SETTINGS`]) off a
/// session of the Manager's task that is not a Manager session. A branch, or
/// any other session whose agent was copied from the Manager's, starts as an
/// ordinary session. A branch is created without them; this covers the rows
/// stored before that and an agent a request copied. Nothing reads the settings
/// before this, so none of them reaches the agent's environment, its arguments
/// or a server the session is handed to. A variable that may not be dropped
/// unsaid refuses the launch, as it refuses the branch
/// ([`ah_domain_types::manager_feed_launch::drop_manager_launch_settings`]).
///
/// `resumes` is the native conversation a relaunch continues. When it is one
/// `settings.managerFeed` names, the session ran the Manager's own
/// conversation, and without the setting the relaunch would resume it by its
/// id as an ordinary session: that is refused, as is a relaunch whose setting
/// cannot be read to tell. A first launch names no conversation once the
/// setting is gone. A session outside the Manager's task keeps the settings,
/// and [`manager_launch_options`] refuses it.
fn ignore_manager_settings(
    session: &mut Session,
    context: &TaskLaunchContext,
    resumes: Option<&str>,
) -> anyhow::Result<()> {
    use ah_domain_types::manager_feed_launch::{ManagerFeedLaunch, drop_manager_launch_settings};
    if !context.joined_managers_task {
        return Ok(());
    }
    if let Some(resumed) = resumes {
        let names_it =
            ManagerFeedLaunch::from_settings(&session.agent.settings)?.is_some_and(|feed| {
                std::iter::once(&feed.conversation)
                    .chain(&feed.fork_conversation)
                    .any(|conversation| conversation.eq_ignore_ascii_case(resumed))
            });
        if names_it {
            anyhow::bail!(
                "settings.managerFeed names the conversation this session would resume, which \
                 only the Manager's own launches may continue"
            );
        }
    }
    drop_manager_launch_settings(&mut session.agent.settings)?;
    Ok(())
}

/// The environment variables and the launcher arguments of
/// [`manager_launch_options`], in that order.
type ManagerLaunchOptions = (Vec<(String, String)>, Vec<String>);

/// What the Manager's own settings add to `session`'s launch: the environment
/// ([`manager_model_fallback_env`]) and the launcher arguments
/// ([`manager_feed_cli_args`]). Both honour those settings on a Manager session
/// only. A session that joined the Manager's task has none left here
/// ([`ignore_manager_settings`]); any other session that carries one is
/// refused.
fn manager_launch_options(
    session: &Session,
    context: &TaskLaunchContext,
    resumes_branch: bool,
) -> anyhow::Result<ManagerLaunchOptions> {
    let launched_by_manager = context.manager.is_some();
    Ok((
        manager_model_fallback_env(session, launched_by_manager)?,
        manager_feed_cli_args(session, launched_by_manager, resumes_branch)?,
    ))
}

/// Put `manager` into the agent environment of a session the Manager host
/// launched ([`crate::manager_session::MANAGER_ROLE_LABEL`];
/// [`ah_domain_types::ORIGIN_FRONT_END_ENV`], `specs/Session-Lifecycle.md`
/// FES-AREQ10), so every worker the Manager's agent starts with an `ah`
/// launcher (`ah claude`, `ah task create`, `ah session new`) records
/// `manager`. Every other session's agent gets none: the launcher would take
/// any other value out of its agent's environment anyway, and a session its
/// agent starts records `cli`. Applied after the operator's overrides, which
/// therefore cannot name an origin.
fn push_origin_front_end_env(env_vars: &mut Vec<(String, String)>, session: &Session) {
    env_vars.retain(|(key, _)| key != ah_domain_types::ORIGIN_FRONT_END_ENV);
    if crate::handlers::changes::is_manager_session(&session.task.labels, None) {
        env_vars.push((
            ah_domain_types::ORIGIN_FRONT_END_ENV.to_string(),
            ah_domain_types::OriginFrontEnd::Manager.to_string(),
        ));
    }
}

/// The variables a Manager baseline's launch configuration adds to its
/// agent's environment (`specs/Manager-Agent.md` § "The seed script", "One
/// launch configuration"), empty for every other launch. Placed before the
/// variables the launch sets itself, so those win. Validated with the
/// setting, which only the Manager's own launches may carry
/// ([`manager_feed_cli_args`] refuses it on any other).
fn manager_feed_launch_env(session: &Session) -> anyhow::Result<Vec<(String, String)>> {
    let Some(launch) = ah_domain_types::manager_feed_launch::ManagerFeedLaunch::from_settings(
        &session.agent.settings,
    )?
    else {
        return Ok(Vec::new());
    };
    Ok(launch
        .launch_env()
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect())
}

/// The variable an unseeded Manager session's `settings.modelFallback =
/// false` stands for (`manager.model-fallback`): Claude Code fails a turn
/// whose model is refused rather than continue on another. Honoured only on
/// the Manager's own launches, as `managerFeed` is; empty for every other
/// launch.
fn manager_model_fallback_env(
    session: &Session,
    launched_by_manager: bool,
) -> anyhow::Result<Vec<(String, String)>> {
    use ah_domain_types::manager_feed_launch::{MODEL_FALLBACK_SETTING, NO_MODEL_FALLBACK_ENV};
    match session.agent.settings.get(MODEL_FALLBACK_SETTING) {
        None | Some(serde_json::Value::Null) | Some(serde_json::Value::Bool(true)) => {
            Ok(Vec::new())
        }
        Some(serde_json::Value::Bool(false)) => {
            if !launched_by_manager {
                anyhow::bail!(
                    "settings.modelFallback is honoured only on the Manager's own launches"
                );
            }
            Ok(vec![(NO_MODEL_FALLBACK_ENV.to_string(), "1".to_string())])
        }
        Some(_) => anyhow::bail!("settings.modelFallback must be a boolean"),
    }
}

/// The words that resume Claude Code conversation `conversation`, as an
/// `ah claude` launcher hands them to the agent after `--`: the passthrough
/// rendering of the resume recipe of Claude Code's native CLI entry in
/// `registry` (`ResumeRecipe::passthrough_args`), the spelling every resume of
/// Claude Code uses (`specs/Agent-Session-Supervision.md` §6, "argument
/// construction").
///
/// The entry is the registry's classification of Claude Code
/// (`Registry::native_resume`), chosen without probing the installed
/// version: the managerFeed launch runs whatever `claude` the launcher finds,
/// as it did before its resume came from the registry, and selecting a
/// version-tested entry here would refuse a version no entry tests yet.
fn manager_feed_resume_selection(
    registry: &ah_recovery_capability::Registry,
    conversation: &str,
) -> anyhow::Result<Vec<String>> {
    let resume = registry
        .native_resume(AgentSoftware::Claude)
        .context("settings.managerFeed: Claude Code has no native resume recipe")?;
    resume.passthrough_args(conversation).with_context(|| {
        format!("settings.managerFeed: Claude Code cannot resume conversation {conversation:?}")
    })
}

/// The largest prompt the executor passes as an argv element. Linux refuses a
/// single argument over `MAX_ARG_STRLEN` (32 pages, 128 KiB); half of that
/// leaves room for the multi-byte expansion of a prompt's encoding on any
/// platform and keeps every prompt under every platform's limit.
const PROMPT_ARGV_LIMIT_BYTES: usize = 64 * 1024;

/// The OpenTelemetry part of a session launch
/// ([`TaskExecutor::session_telemetry_env`]).
#[derive(Debug, Default, PartialEq, Eq)]
struct SessionTelemetryEnv {
    /// Variables the launched process gets.
    set: Vec<(String, String)>,
    /// Inherited variables it must not see: the daemon's own
    /// [`ah_otel::LAUNCHER_SCOPED_VARIABLES`], always. Removed before `set`
    /// is applied, so a variable in both is the session's value.
    remove: Vec<String>,
}

/// What a launch adds because its session's task declared a launch envelope.
///
/// THE one rendering of a launch plan onto a process, shared by a session's
/// first launch (`start_task_inner`) and its relaunch after a dormant
/// continuation (`resumed_launch_inputs`), so the two cannot drift apart.
#[derive(Debug, Default, PartialEq, Eq)]
struct EnvelopeLaunch {
    /// Launcher flags (the plan's, `__enable_sandbox` sentinel included). They
    /// belong to the launcher, so they go before any `--` that hands the rest
    /// of the command line to the native agent.
    args: Vec<String>,
    /// Inherited variables the launched process must not see.
    env_remove: Vec<String>,
}

/// Apply `plan` to a launch of `agent_cli` (`AgentSoftware::cli_arg`): its
/// supervisor environment is added to `env_vars`, and every inherited
/// credential variable that agent's CLI does not read is scrubbed
/// ([`llm_credentials::unrelated_credential_env_vars`]). The daemon's
/// environment is whatever started it — for a daemon a CLI auto-started, the
/// operator's whole shell, `GITHUB_TOKEN` and every provider key included —
/// and a reviewer `ah review` launched itself used to have the unrelated ones
/// removed. A variable the launch sets explicitly is still set: removal
/// happens before `env_vars` is applied (`AgentExecutor::spawn_agent_process_with_env_scrubbed`).
///
/// No plan (the task declared no envelope): nothing is added or removed.
fn envelope_launch(
    plan: Option<&crate::sub_session_workspace::SubSessionLaunchPlan>,
    agent_cli: &str,
    env_vars: &mut Vec<(String, String)>,
) -> EnvelopeLaunch {
    let Some(plan) = plan else {
        return EnvelopeLaunch::default();
    };
    env_vars.extend(plan.env.iter().cloned());
    EnvelopeLaunch {
        args: plan.args.clone(),
        env_remove: llm_credentials::unrelated_credential_env_vars(agent_cli)
            .into_iter()
            .filter(|name| !env_vars.iter().any(|(key, _)| key == name))
            .map(str::to_string)
            .collect(),
    }
}

/// The variables by which a launcher is told of sudo and network permissions.
/// None of them reaches a session unless this server sets it.
fn is_permission_var(name: &str) -> bool {
    // Windows ignores the case of a variable's name.
    let name = name.to_ascii_uppercase();
    name.starts_with("AH_SUDO_") || name.starts_with("AH_NET_")
}

/// The permission variables this process was started with, which a launch removes.
fn inherited_permission_vars() -> Vec<String> {
    std::env::vars_os()
        .filter_map(|(name, _)| name.into_string().ok())
        .filter(|name| is_permission_var(name))
        .collect()
}

/// The last step of a launch's environment: hand the launcher the sudo settings
/// the server decided on for the session, and say that they are all of them, so
/// that it adds none of its own. No other permission variable stays, whatever
/// part of the launch named it.
fn settle_permission_vars(
    env_vars: &mut Vec<(String, String)>,
    sandbox: Option<&ah_rest_api_contract::SandboxConfig>,
) -> anyhow::Result<()> {
    env_vars.retain(|(name, _)| !is_permission_var(name));
    let settled = ah_config_types::sudo::SUDO_SETTLED_VAR;
    env_vars.push((settled.to_string(), "1".to_string()));
    let sudo = sandbox.and_then(|sandbox| sandbox.sudo.as_ref());
    if let Some(sudo) = sudo.filter(|sudo| sudo.is_armed()) {
        env_vars.push((
            "AH_SUDO_CONFIG_JSON".to_string(),
            serde_json::to_string(sudo).context("encode the session's sudo settings")?,
        ));
    }
    Ok(())
}

/// Everything a dormant-session relaunch hands the agent executor.
#[derive(Debug)]
struct ResumedLaunchInputs {
    agent_type: String,
    /// The model the first launch ran with (`rest_launch_model`).
    model: String,
    /// The launch prompt: the turn a resumed agent takes, or the replayed
    /// turns of a replay restore (`AgentLaunchConfig::launch_prompt`); empty
    /// when there is nothing to deliver.
    prompt: String,
    env_vars: Vec<(String, String)>,
    env_remove: Vec<String>,
    extra_cli_args: Vec<String>,
}

/// The name of the prompt file [`large_prompt_file`] writes in a session's
/// private socket directory; removed again when the session ends
/// ([`TaskExecutor::cleanup_session_socket`]).
const LARGE_PROMPT_FILE_NAME: &str = "prompt.md";

/// Make `dir` an owner-only directory this process can trust, or refuse.
///
/// The session's child socket directory has a PREDICTABLE name under `/tmp`
/// (`ah-rest-<pid>-<session>`), so another local user could create it first —
/// or plant a symlink there — and receive the session's sockets and its prompt
/// file. A fresh directory is created `0700`; one that already exists is
/// accepted only if it is a real directory (not a symlink), owned by this
/// process's effective user, with no group or other permission bits.
#[cfg(unix)]
fn ensure_private_dir(dir: &Path) -> Result<()> {
    use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _};
    match std::fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => return Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => {
            return Err(error).with_context(|| format!("create {}", dir.display()));
        }
    }
    let metadata = std::fs::symlink_metadata(dir)
        .with_context(|| format!("inspect the existing {}", dir.display()))?;
    // SAFETY: `geteuid` has no preconditions and cannot fail.
    let euid = unsafe { libc::geteuid() };
    if !metadata.file_type().is_dir() {
        anyhow::bail!(
            "refusing to use {}: it exists and is not a directory (a symlink or file planted \
             at a predictable path)",
            dir.display()
        );
    }
    if metadata.uid() != euid {
        anyhow::bail!(
            "refusing to use {}: it is owned by uid {}, not by this daemon (uid {euid})",
            dir.display(),
            metadata.uid()
        );
    }
    if metadata.mode() & 0o077 != 0 {
        anyhow::bail!(
            "refusing to use {}: its mode {:o} gives access beyond its owner",
            dir.display(),
            metadata.mode() & 0o777
        );
    }
    Ok(())
}

#[cfg(not(unix))]
fn ensure_private_dir(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))
}

/// Write a prompt too large for argv to an owner-only file in the session's
/// private socket directory, for the launcher's `--prompt-file`.
///
/// Only for direct launchers (`ah claude`, `ah codex`, …), which all accept
/// `--prompt-file` and prefer it to `--prompt`; any other agent type keeps
/// its `--prompt`.
///
/// The directory is checked with [`ensure_private_dir`]; the file is created
/// fresh (`O_EXCL`, never following a symlink) with mode `0600`, after
/// removing any copy a previous launch of the same session left — safe,
/// because nobody else can write in a directory that check accepted.
fn large_prompt_file(
    direct_launcher: bool,
    socket_dir: &Path,
    prompt: &str,
) -> Result<Option<PathBuf>> {
    if prompt.len() <= PROMPT_ARGV_LIMIT_BYTES || !direct_launcher {
        return Ok(None);
    }
    ensure_private_dir(socket_dir)
        .with_context(|| format!("prepare {} for the prompt file", socket_dir.display()))?;
    let path = socket_dir.join(LARGE_PROMPT_FILE_NAME);
    match std::fs::remove_file(&path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(error)
                .with_context(|| format!("remove the stale prompt file {}", path.display()));
        }
    }
    write_new_private_file(&path, prompt.as_bytes(), "the prompt file")?;
    Ok(Some(path))
}

/// Create `path` fresh (`O_EXCL`, never following a symlink) with mode `0600`
/// and write `bytes`. The caller has checked its directory with
/// [`ensure_private_dir`] and removed any previous copy.
fn write_new_private_file(path: &Path, bytes: &[u8], what: &str) -> Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = options
        .open(path)
        .with_context(|| format!("create {what} {}", path.display()))?;
    std::io::Write::write_all(&mut file, bytes)
        .with_context(|| format!("write {what} {}", path.display()))?;
    Ok(())
}

/// The file name of a session's Extension MCP configuration, in its private
/// directory ([`rest_child_socket_dir`]).
const EXTENSION_MCP_CONFIG_FILE_NAME: &str = "extension-mcp.json";

/// Write the MCP servers a session's Extensions deliver through its launch
/// (Claude Code; [`crate::extensions_consume::ConsumedExtensions::launch_mcp_servers`])
/// into an owner-only file in the session's private directory, for
/// `ah agent start --mcp-config`. The launcher merges it into the session's own
/// `--mcp-config` under the agent's home, so the servers reach the agent
/// without a file in the workspace: a repository's own `.mcp.json` is left
/// alone, and a session under a tool allow-list (which loads no project file)
/// still gets them. With no servers, a file a previous launch of the session
/// left is removed and `None` is returned.
///
/// Every launch writes it afresh from the request stored with the session
/// ([`stored_task_extensions_request`]): the first launch, and a relaunch, which
/// cannot reuse the first launch's file because a park removes it
/// ([`TaskExecutor::cleanup_session_socket`]) and a restarted server may run
/// with another private directory.
fn session_extension_mcp_config(
    session_id: &str,
    servers: &[ah_agents::mcp_config::McpServerConfig],
) -> Result<Option<PathBuf>> {
    let dir = rest_child_socket_dir(session_id);
    let path = dir.join(EXTENSION_MCP_CONFIG_FILE_NAME);
    match std::fs::remove_file(&path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(error).with_context(|| {
                format!(
                    "remove the stale Extension MCP configuration {}",
                    path.display()
                )
            });
        }
    }
    if servers.is_empty() {
        return Ok(None);
    }
    ensure_private_dir(&dir).with_context(|| {
        format!(
            "prepare {} for the Extension MCP configuration",
            dir.display()
        )
    })?;
    let config = ah_domain_types::mcp::McpServersConfig {
        mcp_servers: servers
            .iter()
            .map(|server| (server.name.clone(), server.to_entry()))
            .collect(),
    };
    let bytes = serde_json::to_vec_pretty(&config)
        .context("serialize the session's Extension MCP configuration")?;
    write_new_private_file(&path, &bytes, "the Extension MCP configuration")?;
    Ok(Some(path))
}

/// Hand the task's connectors that declare a credential or `shield_patterns`
/// (their Extension directories,
/// [`crate::extensions_consume::ConsumedExtensions::handed_off_connectors`]) to the
/// launcher this server spawns, in
/// [`ah_extensions::gateway_launch::HANDED_OFF_CONNECTORS_ENV`]. For the
/// credentialed ones the launcher starts the session's egress broker,
/// materializes their credentials as broker placeholders and gives their
/// servers its proxy and CA (Department SaaS Connectors M7d); the patterns of
/// the pattern-declaring ones it hands to the session's LLM proxy, or it
/// refuses the launch (M7f). Nothing is added when there are none.
///
/// Only this server's own resolution of the task's set may name connectors
/// there: the launcher brokers whatever the variable lists and gives the
/// servers of those names the broker's proxy secret, so a value from an
/// operator's `agent_env_overrides` is dropped here, and the spawn removes the
/// variable from the environment the launcher would inherit from this process
/// (`HANDED_OFF_CONNECTORS_ENV` in its `env_remove`).
fn push_handed_off_connectors_env(
    env_vars: &mut Vec<(String, String)>,
    connectors: &[PathBuf],
) -> Result<()> {
    let name = ah_extensions::gateway_launch::HANDED_OFF_CONNECTORS_ENV;
    env_vars.retain(|(key, _)| key != name);
    if connectors.is_empty() {
        return Ok(());
    }
    let list = std::env::join_paths(connectors)
        .context("a connector's Extension directory cannot be put into a path list")?;
    env_vars.push((name.to_string(), list.to_string_lossy().into_owned()));
    Ok(())
}

/// The Extensions request stored with a session
/// ([`crate::models::InternalSession::extensions_request`]): `None` when its task
/// named no Extension, an error naming the reason when one was stored but
/// cannot be read. Every launch of the session reads it from there (the first,
/// and a relaunch after a park or a server restart), so none of them runs
/// without the Extensions its task asked for.
fn stored_task_extensions_request(
    internal_session: &crate::models::InternalSession,
    session_id: &str,
) -> Result<Option<ah_rest_api_contract::ExtensionsRequest>> {
    match internal_session.extensions_request.as_ref() {
        None => Ok(None),
        Some(crate::models::StoredExtensionsRequest::Request { request }) => {
            Ok(Some(request.clone()))
        }
        Some(crate::models::StoredExtensionsRequest::Unreadable { error }) => Err(anyhow::anyhow!(
            "refusing to launch session {session_id}: its task named Extensions, and the \
             stored request cannot be read ({error})"
        )),
    }
}

fn ensure_fs_snapshots_arg(extra_cli_args: &mut Vec<String>, provider: &str) {
    if !extra_cli_args.iter().any(|a| a == "--fs-snapshots") {
        extra_cli_args.push("--fs-snapshots".to_string());
        extra_cli_args.push(provider.to_string());
    }
}

fn cow_overlay_provider(original_mode: &str, snapshot_preference: &[String]) -> String {
    if original_mode.contains("fskit") {
        return "agentharborfs-fskit".to_string();
    }
    if original_mode.contains("interpose") {
        return "agentharborfs-interpose".to_string();
    }
    // The legacy `overlay` spelling specifically denotes AgentHarborFS. Only the
    // explicit cow-overlay mode may opt into a native provider preference.
    if original_mode == "overlay" {
        return "agentharborfs".to_string();
    }

    snapshot_preference
        .first()
        .filter(|provider| !provider.trim().is_empty())
        .cloned()
        .unwrap_or_else(|| "agentharborfs".to_string())
}

/// Resolve the shared, daemon-provisioned FSKit mount so a delegated
/// `overlay_fskit` agent can REUSE it instead of creating a throwaway *owned*
/// mount.
///
/// An owned FSKit mount cannot hand off cleanup ownership across the
/// launcher/agent process boundary (see
/// `AgentHarborFsProvider::release_cleanup_ownership`), so `ah branch create` fails
/// with "this AgentHarborFS session owns process-local resources and cannot be handed
/// off". The reusable mount, by contrast, is `owns_mount == false` and hands off
/// cleanly. The agent launcher runs with an isolated `HOME`, so the
/// `~/.cache/agent-harbor/fskit_mount.current` pointer it would normally resolve
/// is invisible to it — we resolve it here (in the executor's real `HOME`) and
/// pin the result via `AGENTHARBORFS_FSKIT_MOUNT_POINT`, which is the highest-priority
/// discovery source (mirrors the canonical `branch_m14_e2e` handoff test).
fn resolve_shared_fskit_mount() -> Option<PathBuf> {
    if let Some(explicit) = std::env::var_os("AGENTHARBORFS_FSKIT_MOUNT_POINT") {
        if !explicit.is_empty() {
            return Some(PathBuf::from(explicit));
        }
    }
    let home = std::env::var_os("HOME")?;
    let cache = PathBuf::from(home).join(".cache").join("agent-harbor");
    ah_fs_snapshots::fskit_mount_paths::resolve_current_mount_point(
        &cache.join("fskit_mount.current"),
        Some(&cache.join("fskit_mount")),
        // Bounded stat: an unbounded `is_dir()` against a wedged AgentHarborFS FSKit
        // extension parks this thread in a vnode op that SIGKILL cannot reap. A
        // wedge must degrade to "no shared mount" — the caller then reports the
        // handoff failure — instead of hanging the executor.
        |p| {
            ah_fs_snapshots::fskit_mount_paths::is_mount_dir_bounded(p).unwrap_or_else(|reason| {
                tracing::warn!(
                    path = %p.display(),
                    %reason,
                    "shared FSKit mount failed a bounded stat"
                );
                false
            })
        },
    )
}

/// The environment variable the Grok adapter reads its non-interactive turn
/// limit from (`ah-agents` `grok.rs`).
const GROK_MAX_TURNS_ENV: &str = "AH_GROK_MAX_TURNS";

/// Hand a Grok session's `max_turns` agent setting to the launched agent as
/// [`GROK_MAX_TURNS_ENV`] in its environment, replacing any inherited value.
/// Returns the applied value, or `None` when the session sets none.
///
/// The value travels in the environment, which the `ah grok` launcher carries
/// to the adapter (Grok's forwarded variables in `ah-cli`'s
/// `agent_launchers.rs`). It must not be a `KEY=VALUE` argument after `--`:
/// those arguments are handed to the Grok CLI verbatim
/// (`specs/CLI/direct-launchers.md` §"Arguments after `--`"), so the setting
/// would become a stray Grok argument and never reach the adapter.
fn apply_grok_max_turns_env(
    session: &Session,
    env_vars: &mut Vec<(String, String)>,
) -> Option<u64> {
    let max_turns = grok_max_turns_setting(session)?;
    env_vars.retain(|(key, _)| key != GROK_MAX_TURNS_ENV);
    env_vars.push((GROK_MAX_TURNS_ENV.to_string(), max_turns.to_string()));
    Some(max_turns)
}

/// The `ah <agent>` launcher word of a resumed launch: the program of the
/// agent's native resume recipe in the recovery capability registry
/// (`ah_core::resume_recipe`), spelled as the launcher's canonical name. The
/// two differ where the native executable is a launcher alias (MiniMax
/// Code's `mcode`, the alias of `ah minimax-code`), so a program that names
/// an agent is answered with that agent's [`AgentSoftware::cli_arg`]. An
/// agent without a recipe there (no registry entry, a protocol-only resume,
/// the test mock) is refused: there is no production executable to resume
/// it.
pub fn resumed_agent_cli_name(agent_type: &AgentType) -> anyhow::Result<&'static str> {
    if *agent_type == AgentType::MockAgent {
        anyhow::bail!("mock agent has no production resume executable");
    }
    let recipe = ah_core::resume_recipe(agent_type).map_err(|reason| {
        anyhow::anyhow!("{} cannot be resumed: {reason}", agent_type.display_name())
    })?;
    let program = recipe.recipe.program.as_str();
    Ok(program.parse::<AgentSoftware>().map_or(program, |software| software.cli_arg()))
}

/// The environment of a resumed launch: the agent's own resume environment
/// (`AgentLaunchConfig::env_vars`) applied over `env_vars`.
///
/// `HOME` is left as it is. The launcher runs the agent in its own home (the
/// AH-managed agent home, or the caller's with `--home-isolation host`), where
/// its configuration and credentials are, and carries the seeded session
/// there (`--resume-session-file`, [`resumed_agent_cli_args`]); a `HOME`
/// pointed at the workspace would cost the agent its authentication.
fn apply_resume_launch_env(
    env_vars: &mut Vec<(String, String)>,
    config: &ah_core::AgentLaunchConfig,
) {
    env_vars.retain(|(key, _)| !config.env_vars.iter().any(|(k, _)| k == key));
    env_vars.extend(config.env_vars.iter().cloned());
}

/// Name the file of a launch's task configuration inputs to its launcher
/// ([`crate::task_config::TASK_CONFIG_ENV`]), replacing whatever an operator's
/// `agent_env_overrides` set for it: the inputs are this launch's own.
fn push_task_config_env(env_vars: &mut Vec<(String, String)>, file: &Path) {
    env_vars.retain(|(key, _)| key != crate::task_config::TASK_CONFIG_ENV);
    env_vars.push((
        crate::task_config::TASK_CONFIG_ENV.to_string(),
        file.to_string_lossy().into_owned(),
    ));
}

/// Turn a session branch child's first launch into a resumed one
/// (`crate::branch_resume`): the resume environment, the seeded session the
/// launcher carries, and the agent-native resume arguments after a `--` that
/// must end the launcher's options, so it is appended last.
fn append_branch_resume_launch(
    env_vars: &mut Vec<(String, String)>,
    extra_cli_args: &mut Vec<String>,
    resume: &ah_core::AgentLaunchConfig,
) -> Result<(), ah_core::ResumeArgsError> {
    apply_resume_launch_env(env_vars, resume);
    extra_cli_args.extend(resumed_agent_cli_args(resume)?);
    Ok(())
}

/// The launcher arguments that resume `config`'s session: the seeded session
/// file (`--resume-session-file`), which the launcher carries into the home and
/// working directory it runs the agent with before the agent starts, and the
/// lost execution a relaunch continues (`--resume-recover-cwd`,
/// [`ah_core::AgentLaunchConfig::recover_from_cwd`]), then a
/// `--` and the agent-native resume arguments
/// ([`ah_core::AgentLaunchConfig::resume_args`], rendered from the recovery
/// capability registry) and the configuration's extra arguments. No `--cwd`:
/// the launch's own working directory is the fork's.
///
/// # Errors
///
/// The resume cannot be rendered ([`ah_core::ResumeArgsError`]).
pub fn resumed_agent_cli_args(
    config: &ah_core::AgentLaunchConfig,
) -> Result<Vec<String>, ah_core::ResumeArgsError> {
    let native = config.resume_args()?;
    let mut launcher = Vec::with_capacity(native.len() + config.extra_args.len() + 3);
    if config.resume_mode {
        if let Some(session_file) = &config.session_file_path {
            launcher.push("--resume-session-file".to_string());
            launcher.push(session_file.to_string_lossy().into_owned());
        }
    }
    // A relaunch names the execution it continues, whose own transcript the
    // launcher resumes when the recorded history is behind it, including when
    // the history held nothing to seed a resume with (`resume_mode` false).
    if let Some(lost_cwd) = &config.recover_from_cwd {
        launcher.push("--resume-recover-cwd".to_string());
        launcher.push(lost_cwd.to_string_lossy().into_owned());
    }
    launcher.push("--".to_string());
    launcher.extend(native);
    launcher.extend(config.extra_args.iter().cloned());
    Ok(launcher)
}

fn grok_max_turns_setting(session: &Session) -> Option<u64> {
    if session.agent.agent.software != AgentSoftware::Grok {
        return None;
    }

    session
        .agent
        .settings
        .get("max_turns")
        .and_then(|value| {
            value
                .as_u64()
                .or_else(|| value.as_str().and_then(|text| text.parse::<u64>().ok()))
        })
        .filter(|turns| *turns > 0)
}

/// The credential roles understood at the REST executor boundary.
///
/// The direct ask/session launchers share the five-agent table in
/// `ah_agents::llm_credentials`. The REST executor supports additional agent
/// families, so it adds only those extra roles here while reusing the shared
/// precedence algorithm for every role.
fn rest_provider_credential_roles(agent_software: &AgentSoftware) -> &'static [CredentialRole] {
    let shared = llm_credentials::credential_roles(agent_software.cli_arg());
    if !shared.is_empty() {
        return shared;
    }

    match agent_software {
        AgentSoftware::Opencode => &[llm_credentials::OPENCODE_API_KEY_ROLE],
        AgentSoftware::Goose | AgentSoftware::Qwen => &[llm_credentials::OPENAI_API_KEY_ROLE],
        AgentSoftware::Grok => &[llm_credentials::XAI_API_KEY_ROLE],
        AgentSoftware::Muse => &[llm_credentials::META_API_KEY_ROLE],
        AgentSoftware::MinimaxCode => &[llm_credentials::MINIMAX_CODE_API_KEY_ROLE],
        // `cursor-agent` reads `CURSOR_API_KEY` (specs/3rd-Party-Agents/Cursor-CLI.md
        // "API key authentication"), the credential its recovery registry
        // entry declares; `ah cursor-cli` passes it on in the environment.
        AgentSoftware::CursorCli => &[llm_credentials::CURSOR_API_KEY_ROLE],
        // Keep the historical generic OpenAI fallback for agent families
        // without a dedicated REST-provider contract. The endpoint mapping is
        // likewise generic in `configure_llm_provider_env_vars` below.
        _ => &[CredentialRole {
            vars: &["OPENAI_API_KEY"],
            equivalents: &[],
        }],
    }
}

/// Interpret only trusted in-process provenance, never an API-key-shaped value.
fn provider_credential(llm_provider: &LlmProviderConfig) -> AgentCredential {
    if llm_provider.api_key_is_placeholder {
        AgentCredential::Placeholder(llm_provider.api_key.clone())
    } else {
        AgentCredential::Configured(llm_provider.api_key.clone())
    }
}

/// Whether the REST boundary has a complete agent-specific credential mapping.
///
/// For these agents the resolved credential can stay out of argv: the outer
/// recorder process receives it in its environment, and the nested launcher
/// applies the same provenance-aware precedence before spawning the real CLI.
/// Other agent families keep the legacy `--llm-api-key` handoff until they gain
/// an explicit endpoint/credential contract; dropping it globally would turn a
/// configured key into AgentStart's synthetic placeholder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RestProviderCredentialTransport {
    /// Both TaskExecutor and AgentStart have an agent-specific environment
    /// contract, so no credential needs to appear in argv.
    EnvironmentComplete,
    /// The nested launcher has no complete contract yet; preserve the legacy
    /// `--llm-api-key` handoff until that family gains one.
    CompatibilityArgv,
}

fn rest_provider_credential_transport(
    agent_software: &AgentSoftware,
) -> RestProviderCredentialTransport {
    // Deliberately exhaustive. A newly added AgentSoftware variant must make a
    // conscious transport choice before it can compile; defaulting it into the
    // argv-removal branch could silently drop the only credential handoff.
    match agent_software {
        AgentSoftware::Claude
        | AgentSoftware::Codex
        | AgentSoftware::Copilot
        | AgentSoftware::Gemini
        | AgentSoftware::Amp
        | AgentSoftware::Opencode
        | AgentSoftware::Goose
        | AgentSoftware::Qwen
        | AgentSoftware::Grok
        // Muse reads `META_API_KEY` (`llm_credentials::META_API_KEY_ROLE`,
        // released by `configure_llm_provider_env_vars`) and `ah muse` applies
        // the same precedence to it before spawning `muse` (Muse campaign M4).
        | AgentSoftware::Muse
        // MiniMax Code reads its key as `MCODE_PROVIDER_API_KEY`
        // (`llm_credentials::MINIMAX_CODE_API_KEY_ROLE`); `ah minimax-code`
        // applies the same precedence and writes it into the launch home's
        // `config.yaml` custom provider, never into argv (MiniMax Code campaign
        // M19).
        | AgentSoftware::MinimaxCode
        // Supported recovery entries (M2 P9b, Agent-Session-Supervision D2:
        // no credential in a launch argv, where any local user can read it).
        // Cursor CLI reads `CURSOR_API_KEY`, as its registry entry declares;
        // `ah cursor-cli` leaves an exported key in place of its custom-endpoint
        // placeholder and passes it to `cursor-agent` in the environment
        // (`AgentStartArgs::exported_credential_reaches_custom_endpoint`).
        | AgentSoftware::CursorCli
        // `agy` has no API-key surface at all: it authenticates with its own
        // stored login (specs/3rd-Party-Agents/AntiGravity.md), and its
        // launcher never read the `--llm-api-key` it was handed.
        | AgentSoftware::AntiGravity => RestProviderCredentialTransport::EnvironmentComplete,
        // ZCode reads no key variable (its endpoint and key live in
        // `provider_config.json`, which the adapter writes); its REST launch
        // contract arrives with the ZCode campaign's M19.
        AgentSoftware::Zcode
        | AgentSoftware::Cursor
        | AgentSoftware::Antigravity
        | AgentSoftware::Acp
        | AgentSoftware::CloudCodex
        | AgentSoftware::CloudCopilot
        | AgentSoftware::CloudCursor => RestProviderCredentialTransport::CompatibilityArgv,
    }
}

/// Append the public provider endpoint and only the credential transport that
/// this agent family has explicitly classified.
///
/// Keeping the transport decision beside argv construction gives the
/// exhaustive classification test a production-shaped boundary to exercise:
/// complete launchers must never regress to putting their secret in argv,
/// while compatibility launchers must not silently lose their only supported
/// second-stage handoff.
fn append_rest_provider_cli_args(
    agent_software: &AgentSoftware,
    llm_provider: &LlmProviderConfig,
    extra_cli_args: &mut Vec<String>,
) {
    extra_cli_args.push("--llm-api".to_string());
    extra_cli_args.push(llm_provider.base_url.as_str().to_string());
    if rest_provider_credential_transport(agent_software)
        == RestProviderCredentialTransport::CompatibilityArgv
    {
        extra_cli_args.push("--llm-api-key".to_string());
        extra_cli_args.push(llm_provider.api_key.clone());
    }
}

/// Configure agent-specific environment variables based on LLM provider configuration.
///
/// Different agents require different environment variables for LLM backend configuration:
///
/// | Agent       | Environment Variables                                          |
/// |-------------|----------------------------------------------------------------|
/// | OpenCode    | `OPENAI_BASE_URL` (with `/v1` suffix), `OPENAI_API_KEY`        |
/// | Codex       | `OPENAI_BASE_URL` (with `/v1` suffix), `OPENAI_API_KEY`, `CODEX_API_KEY` |
/// | Claude Code | `ANTHROPIC_BASE_URL` (without `/v1` suffix), `ANTHROPIC_API_KEY` |
/// | Goose       | `OPENAI_HOST` (host only, no path), `OPENAI_API_KEY`           |
/// | Grok        | `GROK_CLI_CHAT_PROXY_BASE_URL`, `GROK_API_BASE_URL`, `GROK_MODELS_BASE_URL`, `XAI_API_KEY` |
/// | Copilot     | `COPILOT_PROVIDER_BASE_URL` (with `/v1` suffix), `COPILOT_PROVIDER_TYPE`, `COPILOT_PROVIDER_API_KEY`, `GH_TOKEN`, `GITHUB_TOKEN`, `COPILOT_MODEL` |
/// | Gemini      | `GOOGLE_GEMINI_BASE_URL` (without `/v1` suffix), `GEMINI_API_KEY`, `GOOGLE_API_KEY` |
/// | Amp         | `AMP_URL`, `AMP_API_KEY`                                       |
/// | Muse        | `META_API_KEY` (the endpoint is the launcher's `--llm-api`)    |
/// | MiniMax Code | `MCODE_PROVIDER_API_KEY` (the endpoint is the launcher's `--llm-api`) |
///
/// An agent with no arm here falls through to the generic OpenAI names, which
/// is right only for the agents that actually read them. Copilot, Gemini and
/// Amp read none of them, so they were silently UNPINNED: the deployment's
/// endpoint was declared, the session ignored it, and the agent went to its own
/// provider on the developer's own credentials. That failure is invisible from
/// the request — the task is created, the session starts — which is why the
/// arms are enumerated here rather than left to the fallback.
///
/// # Arguments
/// * `agent_software` - The agent software type being configured
/// * `llm_provider` - The LLM provider configuration from the session
/// * `env_vars` - The environment variables vector to append to
///
/// Returns whether a credential value (configured, or the operator's own for a
/// placeholder) was placed in `env_vars`: a release of a credential to the
/// session, which the side-effect counters count.
fn configure_llm_provider_env_vars(
    agent_software: &AgentSoftware,
    llm_provider: &LlmProviderConfig,
    env_vars: &mut Vec<(String, String)>,
) -> Result<bool> {
    configure_llm_provider_env_vars_with(
        agent_software,
        llm_provider,
        env_vars,
        &llm_credentials::exported_in_process_env,
    )
}

/// [`configure_llm_provider_env_vars`], with `operator_env` answering what the
/// operator exported (the process environment, for a launch on this host).
fn configure_llm_provider_env_vars_with(
    agent_software: &AgentSoftware,
    llm_provider: &LlmProviderConfig,
    env_vars: &mut Vec<(String, String)>,
    operator_env: &dyn Fn(&str) -> Option<String>,
) -> Result<bool> {
    // Copilot BYOK has no meaningful model default: without an explicit model
    // it refuses to launch. Validate at the production TaskExecutor boundary,
    // before any environment mutation, so an inherited COPILOT_MODEL cannot
    // silently select a model this session did not authorize.
    let copilot_model = if *agent_software == AgentSoftware::Copilot {
        Some(
            llm_provider
                .model
                .as_deref()
                .map(str::trim)
                .filter(|model| !model.is_empty())
                .context(
                    "Copilot BYOK provider requires a non-empty explicit model before agent launch",
                )?,
        )
    } else {
        None
    };

    let credential = provider_credential(llm_provider);
    let credential_env = llm_credentials::credential_env_for_roles(
        rest_provider_credential_roles(agent_software),
        &credential,
        &|name| {
            env_vars
                .iter()
                .rev()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.trim().to_string())
                .filter(|value| !value.is_empty())
                .or_else(|| operator_env(name))
        },
    );
    let base_url = llm_provider.base_url.as_str();

    match agent_software {
        AgentSoftware::Opencode => {
            // OpenCode's current provider model requires custom endpoints to be
            // described in config, not only via generic OpenAI environment vars.
            let url = ensure_v1_suffix(base_url);
            env_vars.push(("OPENAI_BASE_URL".to_string(), url));
            let resolved_api_key = credential_env
                .iter()
                .find_map(|(key, value)| (key == "OPENAI_API_KEY").then_some(value.as_str()))
                .context("OpenCode REST provider requires a resolved API credential")?;
            env_vars.extend(opencode_llm_provider_env_vars(
                llm_provider,
                resolved_api_key,
            ));
            debug!("Configured OpenCode with inline provider config and OpenAI env fallback");
        }
        AgentSoftware::Codex => {
            // Codex versions and wrappers differ on whether they consult the
            // generic OpenAI or Codex-prefixed names, so publish both aliases.
            let url = ensure_v1_suffix(base_url);
            env_vars.push(("OPENAI_BASE_URL".to_string(), url.clone()));
            env_vars.push(("OPENAI_API_BASE".to_string(), url.clone()));
            env_vars.push(("CODEX_API_BASE".to_string(), url));
            debug!("Configured Codex with OpenAI and Codex-compatible API env vars");
        }
        AgentSoftware::Claude => {
            // Claude Code uses ANTHROPIC_BASE_URL (without /v1 suffix) and ANTHROPIC_API_KEY
            let url = strip_v1_suffix(base_url);
            env_vars.push(("ANTHROPIC_BASE_URL".to_string(), url));
            debug!("Configured Claude Code with ANTHROPIC_BASE_URL and ANTHROPIC_API_KEY");
        }
        AgentSoftware::Goose => {
            // Goose uses OPENAI_HOST (host-only URL) and OPENAI_API_KEY
            let url = extract_host_url(base_url);
            env_vars.push(("OPENAI_HOST".to_string(), url));
            // Also set Goose-specific provider and model env vars
            env_vars.push(("GOOSE_PROVIDER".to_string(), "openai".to_string()));
            if let Some(ref model) = llm_provider.model {
                env_vars.push(("GOOSE_MODEL".to_string(), model.clone()));
            }
            debug!("Configured Goose with OPENAI_HOST and OPENAI_API_KEY");
        }
        AgentSoftware::Grok => {
            env_vars.push((
                "GROK_CLI_CHAT_PROXY_BASE_URL".to_string(),
                base_url.to_string(),
            ));
            env_vars.push(("GROK_API_BASE_URL".to_string(), base_url.to_string()));
            env_vars.push(("GROK_MODELS_BASE_URL".to_string(), base_url.to_string()));
            debug!(
                "Configured Grok with GROK_CLI_CHAT_PROXY_BASE_URL, GROK_API_BASE_URL, GROK_MODELS_BASE_URL, and XAI_API_KEY"
            );
        }
        AgentSoftware::Copilot => {
            // Copilot reads none of the generic OpenAI variables. A custom
            // endpoint is a BYOK provider, declared through its own three
            // `COPILOT_PROVIDER_*` names — and the base URL is used VERBATIM as
            // the prefix of `/chat/completions` and `/models/{id}`, so the `/v1`
            // has to be part of it. Handed the generic `OPENAI_BASE_URL` and
            // nothing else, a proxied Copilot session ignored the deployment's
            // endpoint entirely and fell back to the developer's own GitHub
            // credentials.
            env_vars.push((
                "COPILOT_PROVIDER_BASE_URL".to_string(),
                ensure_v1_suffix(base_url),
            ));
            env_vars.push(("COPILOT_PROVIDER_TYPE".to_string(), "openai".to_string()));
            // Not a preference — BYOK exits with "BYOK providers require an
            // explicit model" without it. The preflight above guarantees this
            // is the session-authorized model, never an ambient fallback.
            env_vars.push((
                "COPILOT_MODEL".to_string(),
                copilot_model.unwrap().to_string(),
            ));
            debug!("Configured Copilot with COPILOT_PROVIDER_* BYOK env vars");
        }
        AgentSoftware::Gemini => {
            // Gemini's SDK composes `{base}/v1beta/models/...` itself, so it
            // takes the endpoint's root. `GOOGLE_API_KEY` is an alias the CLI
            // accepts beside `GEMINI_API_KEY`, and it PREFERS the alias when
            // both are set — so setting only one leaves whatever the ambient
            // environment had in the variable that wins.
            env_vars.push((
                "GOOGLE_GEMINI_BASE_URL".to_string(),
                strip_v1_suffix(base_url),
            ));
            debug!("Configured Gemini with GOOGLE_GEMINI_BASE_URL and both key aliases");
        }
        AgentSoftware::Amp => {
            env_vars.push(("AMP_URL".to_string(), strip_v1_suffix(base_url)));
            debug!("Configured Amp with AMP_URL and AMP_API_KEY");
        }
        AgentSoftware::Muse => {
            // Muse has no endpoint variable: the base URL reaches it as
            // `--base-url` (from the launcher's `--llm-api`, which
            // `append_rest_provider_cli_args` always passes). The generic
            // OpenAI names would be stripped by the adapter anyway, so none
            // are published; only `META_API_KEY` (added below) is.
            debug!("Configured Muse with META_API_KEY; the endpoint travels as --llm-api");
        }
        AgentSoftware::MinimaxCode => {
            // MiniMax Code reads its endpoint only from `config.yaml`, which
            // the adapter writes from the launcher's `--llm-api`; the generic
            // OpenAI names would only be noise. Only the key
            // (`MCODE_PROVIDER_API_KEY`, added below) is published.
            debug!(
                "Configured MiniMax Code with MCODE_PROVIDER_API_KEY; the endpoint travels as \
                 --llm-api"
            );
        }
        _ => {
            // For other agents, fall back to generic OpenAI-style env vars
            let url = ensure_v1_suffix(base_url);
            env_vars.push(("OPENAI_BASE_URL".to_string(), url));
            debug!(agent = ?agent_software, "Configured agent with generic OpenAI env vars");
        }
    }

    // Credential values are added last so a deployment-configured credential
    // deliberately displaces operator environment aliases, while a placeholder
    // has already resolved to the operator's value (or to itself only when no
    // operator credential exists). No value is logged.
    // The placeholder resolving to itself is no credential at all.
    let placeholder = llm_provider.api_key_is_placeholder.then_some(llm_provider.api_key.as_str());
    let released = credential_env.iter().any(|(_, value)| Some(value.as_str()) != placeholder);
    env_vars.extend(credential_env);
    Ok(released)
}

/// The environment a cloud VM guest's agent gets from the session's own LLM
/// provider: the same endpoint and credential variables a launch on this host
/// gets ([`configure_llm_provider_env_vars`]), built from the session's
/// configured key alone.
///
/// CVA-AREQ2 (`specs/Cloud-VM-Adapters.md`, operator decision 2026-11-15): a
/// REST `cloud-vm-image` launch sends the guest only the session's provider
/// key, and never the operator's own credentials. So the operator's
/// environment is never consulted here, and a provider whose key is only a
/// placeholder (which on this host resolves to the operator's own
/// credential) is refused, as is one whose configured key is not in hand
/// (read back after a restart; the caller fills it from the session's vault
/// first). An agent whose provider contract needs the command line
/// (`--llm-api-key`, or the `--llm-api` endpoint of Muse, Cursor CLI and
/// MiniMax Code) is
/// refused too: a cloud VM session launch carries environment variables to
/// the agent, not arguments. So is `agy`, which reads no provider endpoint or
/// key at all. Each error names what cannot be carried, so the caller can
/// refuse the launch before anything is booted.
pub fn cloud_guest_llm_provider_env(
    agent_software: &AgentSoftware,
    llm_provider: &LlmProviderConfig,
) -> Result<Vec<(String, String)>> {
    let agent = agent_software.cli_arg();
    if llm_provider.api_key_is_placeholder {
        anyhow::bail!(
            "the session's LLM provider ({}) carries no key of its own, only a placeholder \
             for the operator's own credential, which is never sent to a cloud VM",
            llm_provider.base_url
        );
    }
    if crate::models::llm_provider_credential_not_retained(llm_provider) {
        anyhow::bail!(
            "the session's LLM provider ({}) key is not in hand",
            llm_provider.base_url
        );
    }
    if rest_provider_credential_transport(agent_software)
        == RestProviderCredentialTransport::CompatibilityArgv
    {
        anyhow::bail!(
            "agent `{agent}` takes its LLM provider key only on the command line \
             (`--llm-api-key`), which a cloud VM session launch does not carry"
        );
    }
    // Muse and Cursor CLI read no endpoint variable: the launcher's `--llm-api`
    // becomes their `--base-url` / `--endpoint`. MiniMax Code reads its
    // endpoint only from the `config.yaml` its adapter writes from `--llm-api`.
    if matches!(
        agent_software,
        AgentSoftware::Muse | AgentSoftware::CursorCli | AgentSoftware::MinimaxCode
    ) {
        anyhow::bail!(
            "agent `{agent}` takes its LLM provider endpoint only on the command line \
             (`--llm-api`), which a cloud VM session launch does not carry"
        );
    }
    if *agent_software == AgentSoftware::AntiGravity {
        anyhow::bail!(
            "agent `{agent}` reads no LLM provider endpoint or key; it authenticates with its \
             own stored login, so a cloud VM session launch cannot pin it to the session's provider"
        );
    }
    let mut env_vars = Vec::new();
    let released =
        configure_llm_provider_env_vars_with(agent_software, llm_provider, &mut env_vars, &|_| {
            None
        })?;
    if !released {
        anyhow::bail!(
            "the session's LLM provider ({}) yielded no key for agent `{agent}`",
            llm_provider.base_url
        );
    }
    Ok(env_vars)
}

fn opencode_model_parts(model: Option<&str>) -> (String, String) {
    let model = model.and_then(|model| {
        let trimmed = model.trim();
        (!trimmed.is_empty()).then_some(trimmed)
    });

    match model.and_then(|model| model.split_once('/')) {
        Some((provider, model_id)) if !provider.is_empty() && !model_id.is_empty() => {
            (provider.to_string(), model_id.to_string())
        }
        Some(_) => (
            OPENCODE_REST_PROVIDER_ID.to_string(),
            ah_domain_types::model_defaults::provider_model("openai"),
        ),
        None => (
            OPENCODE_REST_PROVIDER_ID.to_string(),
            model
                .map(str::to_string)
                .unwrap_or_else(|| ah_domain_types::model_defaults::provider_model("openai")),
        ),
    }
}

fn normalize_opencode_model_for_llm_provider(
    model: &str,
    llm_provider: Option<&LlmProviderConfig>,
) -> String {
    if llm_provider.is_none() || model.contains('/') {
        return model.to_string();
    }

    let trimmed = model.trim();
    if trimmed.is_empty() {
        return model.to_string();
    }

    format!("{OPENCODE_REST_PROVIDER_ID}/{trimmed}")
}

/// Select the model passed to the nested agent launcher.
///
/// A WebUI catalog choice (often the literal `default`) describes which agent
/// build was selected. When a session carries an LLM provider, its non-blank
/// model is the model that endpoint authorized and must win at launch.
fn rest_launch_model(
    agent_software: &AgentSoftware,
    agent_catalog_model: &str,
    llm_provider: Option<&LlmProviderConfig>,
    acp_launch_command: Option<&AcpLaunchCommand>,
) -> String {
    if is_grok_acp_launch_command(acp_launch_command)
        || is_agy_acp_launch_command(acp_launch_command)
    {
        return String::new();
    }

    let provider_model = llm_provider
        .and_then(|provider| provider.model.as_deref())
        .map(str::trim)
        .filter(|model| !model.is_empty());
    if *agent_software == AgentSoftware::Opencode {
        normalize_opencode_model_for_llm_provider(
            provider_model.unwrap_or(agent_catalog_model),
            llm_provider,
        )
    } else {
        provider_model.unwrap_or(agent_catalog_model).to_string()
    }
}

fn opencode_llm_provider_env_vars(
    llm_provider: &LlmProviderConfig,
    api_key: &str,
) -> Vec<(String, String)> {
    let base_url = ensure_v1_suffix(llm_provider.base_url.as_str());
    let (provider_id, model_id) = opencode_model_parts(llm_provider.model.as_deref());
    let model = format!("{provider_id}/{model_id}");
    let config = serde_json::json!({
        "$schema": "https://opencode.ai/config.json",
        "provider": {
            provider_id: {
                "name": "Agent Harbor REST LLM provider",
                "npm": "@ai-sdk/openai-compatible",
                "options": {
                    "baseURL": base_url,
                    "apiKey": api_key,
                },
                "models": {
                    model_id.clone(): {
                        "id": model_id,
                        "tool_call": true,
                        "limit": {
                            "context": 128000,
                            "output": 4096,
                        },
                    },
                },
            },
        },
        "model": model,
        "small_model": model,
        "lsp": false,
        "disabled_providers": ["anthropic", "openai", "google"],
    });

    vec![
        ("OPENCODE_CONFIG_CONTENT".to_string(), config.to_string()),
        (
            "OPENCODE_DISABLE_PROJECT_CONFIG".to_string(),
            "true".to_string(),
        ),
        (
            "OPENCODE_DISABLE_MODELS_FETCH".to_string(),
            "true".to_string(),
        ),
        (
            "OPENCODE_DISABLE_DEFAULT_PLUGINS".to_string(),
            "true".to_string(),
        ),
    ]
}

/// Ensure URL ends with /v1 suffix for OpenAI-compatible APIs.
fn ensure_v1_suffix(url: &str) -> String {
    let url = url.trim_end_matches('/');
    if url.ends_with("/v1") {
        url.to_string()
    } else {
        format!("{}/v1", url)
    }
}

/// Strip /v1 suffix from URL for Anthropic-style APIs.
fn strip_v1_suffix(url: &str) -> String {
    let url = url.trim_end_matches('/');
    if let Some(stripped) = url.strip_suffix("/v1") {
        stripped.to_string()
    } else {
        url.to_string()
    }
}

/// Extract host-only URL (scheme + host + port) for Goose.
fn extract_host_url(url: &str) -> String {
    // Parse the URL to extract scheme, host, and port
    if let Ok(parsed) = url::Url::parse(url) {
        let port_str = parsed.port().map(|p| format!(":{}", p)).unwrap_or_default();
        format!(
            "{}://{}{}",
            parsed.scheme(),
            parsed.host_str().unwrap_or("localhost"),
            port_str
        )
    } else {
        // Fallback: return as-is if parsing fails
        url.to_string()
    }
}

/// Observe the completed-owner snapshot without changing cleanup decisions.
#[cfg(test)]
#[derive(Default)]
struct CompletionSweepTestProbe {
    /// Signalled once the collector has taken its read-locked snapshot of
    /// finished owners, before it acts on any of them.
    entered: tokio::sync::Notify,
    /// Holds the collector at that boundary while a test races a stop against it.
    release: tokio::sync::Notify,
}

/// Task executor for managing the lifecycle of agent tasks
pub struct TaskExecutor {
    db: Arc<Database>,
    /// The database the executor reads execution contracts from and
    /// re-authorizes them against at dispatch (`specs/Execution-Profiles.md`
    /// § "Admission"), in the session's organization's signed request
    /// transaction. `None`: [`Self::db`]. A real hosted server runs the
    /// executor on its background worker login, which holds no grant on
    /// `execution_contracts`, `workspaces` or `team_members` and must not
    /// (`specs/Hosted-Tenant-Isolation.md`): it gives the executor its request
    /// database here instead ([`Self::with_admission_database`]).
    admission_db: Option<Arc<Database>>,
    /// Prepares the workspace of a session whose admitted contract pins a
    /// dependency closure (WA3, [`crate::contract_preparation`]). `None`: such
    /// a session is refused at dispatch, never launched in an unprepared
    /// workspace ([`Self::with_contract_preparer`]).
    contract_preparer: Option<Arc<crate::contract_preparation::ContractWorkspacePreparer>>,
    /// NSP5: the named starting points sessions admitted from one are
    /// prepared from ([`Self::with_named_sessions`]).
    named_sessions: Option<Arc<crate::named_starting_point_sessions::NamedSessions>>,
    /// The instance's side-effect counters ([`crate::side_effects`]): clones
    /// (workspace provisioning), process starts and credential release are
    /// counted where they happen.
    side_effects: Arc<crate::side_effects::SideEffectCounters>,
    session_store: Arc<DatabaseSessionStore>,
    running_tasks: Arc<RwLock<HashMap<String, AgentProcessHandle>>>,
    resuming_tasks: Arc<std::sync::Mutex<HashSet<String>>>,
    /// The launches in progress, which a stop or cancel that arrives before
    /// the agent process is registered in [`Self::running_tasks`] records
    /// itself on (`crate::launch_fence`).
    launch_fences: Arc<crate::launch_fence::LaunchFences>,
    /// Test-support seam into each launch (`crate::launch_fence::LaunchProbe`).
    #[cfg(feature = "test-support")]
    launch_probe: Option<Arc<dyn crate::launch_fence::LaunchProbe>>,
    /// Cleanup ownership returned by local workspace provisioning, retained
    /// until an explicit stop/cancel releases the task's isolated workspace.
    /// The fast path: every handle here is also on its session's record
    /// ([`InternalSession::provisioned_workspace_cleanup`]), which is what a
    /// release consults when this map — empty in a restarted server — has
    /// nothing for the session, and what [`Self::reconcile_provisioned_workspaces`]
    /// re-establishes it from on start.
    provisioned_workspace_cleanups: Arc<Mutex<HashMap<String, ProvisionedWorkspaceCleanup>>>,
    /// Sessions whose provisioned workspace was handed over to a continuation
    /// ([`Self::transfer_provisioned_workspace`]). A workspace is handed over
    /// once: a second continuation of the same predecessor would be a second
    /// agent in a tree the first continuation is working in. Only touched
    /// while holding [`Self::provisioned_workspace_cleanups`].
    handed_over_workspaces: Arc<Mutex<HashSet<String>>>,
    max_concurrent_tasks: usize,
    /// The starting point provider for workspace provisioning and snapshot management.
    /// This replaces the old SnapshotCache and provides a unified API for creating,
    /// finding, and restoring workspace starting points backed by filesystem snapshots.
    starting_point_provider: Arc<dyn ah_starting_point::StartingPointProvider>,
    /// Optional launch-time Layer-4 build coordinator for image-backed starts.
    ///
    /// When configured, `--starting-point clean` and `auto` misses can reuse the
    /// branch-maintenance service's per-key serialization before re-querying the
    /// durable starting-point artifact store.
    launch_layer4_build_service: Option<Arc<BranchMaintenanceService>>,
    /// Optional provider-native launcher for image-backed starting points.
    ///
    /// Production/default dependencies wire the devcontainer/OCI launcher.
    /// Other image families continue to fail closed until their launchers are
    /// explicitly added.
    provider_native_image_launcher: Option<Arc<dyn ProviderNativeImageLauncher>>,
    /// Optional boundary for applying a host-computed source-only delta to a
    /// provider-native workspace that was materialized from a compatible clean image.
    source_only_delta_applier: Option<Arc<dyn SourceOnlyDeltaApplier>>,
    /// Boundary for delegating task execution to a provider-native workspace
    /// exposed by another REST executor.
    remote_rest_task_dispatcher: Option<Arc<dyn RemoteRestTaskDispatcher>>,
    /// Relays the feedback a handed-off task raises on the remote server back
    /// onto the source task, for delivery on its origin channel. `None` leaves
    /// such feedback on the remote server, where no channel of the user's is.
    handoff_feedback_relay: Option<Arc<HandoffFeedbackRelay>>,
    /// Source sessions whose retained provider-native launches are owned by a
    /// successful remote REST handoff cleanup monitor.
    remote_rest_handoff_cleanup_sessions: Arc<RwLock<HashSet<String>>>,
    remote_rest_handoff_cleanup_poll_interval: Duration,
    provisioning_lock: Arc<Mutex<()>>,
    agent_executor: Arc<AgentExecutor>,
    task_manager_listener: Arc<Mutex<Option<Arc<Mutex<IpcListener>>>>>,
    recorder_senders: Arc<Mutex<HashMap<String, mpsc::UnboundedSender<TaskManagerMessage>>>>,
    /// The recorders that type delivered prompts at the agent's boundary, and
    /// the prompts sent to them (`crate::boundary_prompts`).
    boundary_prompts: crate::boundary_prompts::BoundaryPrompts,
    /// Launcher side-connections that consume `SendPrompt` as structured ACP
    /// turns. Kept separate from recorders, which only consume PTY controls.
    prompt_subscribers: PromptSubscriberRegistry,
    /// Each session's ACP client turn-control link
    /// (`TaskManagerMessage::RegisterTurnControl`), which takes
    /// `InterruptTurn` and sends the agent `session/cancel`.
    turn_controls: TurnControls,
    accept_loop_running: Arc<Mutex<bool>>,
    task_socket_hub: Arc<crate::task_socket::TaskSocketHub>,
    task_manager_socket_path: PathBuf,
    /// The directory the executor allocates its own IPC endpoints under (the
    /// task-manager socket, each session's follower socket, the command-trace
    /// sockets), when it was given one ([`Self::with_socket_dir`]). `None`: the
    /// process-configured socket directory (`AH_SOCKET_DIR`, the platform
    /// runtime directory), read when each endpoint is allocated.
    socket_dir: Option<PathBuf>,
    /// The `[supervision]` settings of the runners this executor starts
    /// through the managed launch, resolved by the daemon from the host's own
    /// layers (Agent Session Supervision §3.3,
    /// `ah_session_supervision::runner_settings`). Defaults when the host gave
    /// none.
    runner_supervision: ah_session_supervision::runner_settings::RunnerSupervisionSettings,
    /// Whether the managed launch starts each runner as a transient systemd
    /// user service of its own where a user manager answers
    /// (`specs/Live-Upgrades.md` § Who starts the runner, rule 1), rather than
    /// as this process's child. Set by the per-user daemon
    /// ([`Self::with_runner_units`]); an executor built for anything else
    /// (a test, the standalone REST server) keeps its runners its children.
    runner_units: bool,
    /// The per-user daemon's stable task-manager socket, whose path does not
    /// depend on the daemon's process id: the address a supervised runner
    /// reconnects to (Agent Session Supervision §4, operator decision
    /// 2026-12-06, requirement 2). Set by the per-user daemon
    /// ([`Self::with_daemon_task_manager_socket`]); `None` elsewhere.
    daemon_task_manager_socket: Option<PathBuf>,
    /// The runners' heartbeats held in memory (RA-M12, §3.3 rule 3): the
    /// daemon's one ledger, which its recording aggregator also uses, so both
    /// sockets gate a beat alike.
    runner_beats: Arc<ah_session_supervision::runner_beats::RunnerBeatLedger>,
    session_socket_paths: Arc<Mutex<HashMap<String, PathBuf>>>,
    /// What [`Self::attach_recorder_control`] registered per session, so a
    /// live registration is only replaced by its own owner and
    /// [`Self::detach_recorder_control`] undoes exactly what was added.
    recorder_control_attachments: Arc<Mutex<HashMap<String, RecorderControlAttachment>>>,
    /// Sessions an operator stopped or cancelled while no recorder control
    /// connection was attached ([`Self::send_stop_to_recorder`]), with when
    /// the stop was made ([`KeptRecorderStop`]): the stop is delivered to the
    /// session's recorder when its connection attaches
    /// ([`Self::attach_recorder_control`]) within
    /// [`UNDELIVERED_RECORDER_STOP_TTL`], unless a resume was recorded since.
    /// Written under the
    /// `recorder_senders` lock, so a stop and an attach that race cannot both
    /// miss each other. In memory only: a daemon restart forgets these, which
    /// leaves such a stop undelivered (as it was before stops were kept) and
    /// never stops a run nobody asked to stop.
    undelivered_recorder_stops: Arc<Mutex<HashMap<String, KeptRecorderStop>>>,
    /// Whether command tracing is enabled for spawned agents.
    /// When enabled, a CommandTraceBridge is started for each task to capture
    /// command execution events from the shim and forward them to SSE clients.
    enable_command_tracing: bool,
    /// Active command trace bridges indexed by session ID.
    /// These are cleaned up when the corresponding task ends.
    command_trace_bridges: Arc<Mutex<HashMap<String, CommandTraceBridge>>>,
    /// Shim event adapters for converting trace events to ObservedEvents.
    ///
    /// When command tracing is enabled, each session gets a ShimEventAdapter that
    /// converts low-level shim events (CommandStart, CommandChunk, CommandEnd, FileWrite)
    /// into ObservedEvents for the ObservedEventTimeline. This timeline is used for
    /// session forking support.
    shim_event_adapters: Arc<Mutex<HashMap<String, ShimEventAdapter>>>,
    /// The `--version` probe of each recording session's agent
    /// ([`recorded_agent_version`]), which records the version in that
    /// session's [`ShimEventAdapter`]. It runs beside the launch rather than
    /// delaying it, and [`Self::cleanup_command_trace_bridge`] waits for it
    /// before persisting the final timeline.
    recording_version_probes: Arc<Mutex<HashMap<String, tokio::task::JoinHandle<()>>>>,
    /// Whether filtered snapshot policy is enabled.
    ///
    /// When enabled, snapshots are only taken for observed events that match expected
    /// events from the LLM proxy. This filters out spurious agent-internal behavior
    /// like health checks and state file writes.
    enable_filtered_snapshot_policy: bool,
    /// Filtered snapshot policies indexed by session ID.
    ///
    /// Each session gets its own policy that tracks expected events from the LLM
    /// and decides whether observed events should trigger snapshots.
    filtered_snapshot_policies: Arc<Mutex<HashMap<String, FilteredSnapshotPolicy>>>,
    /// Path to the expected events notification socket.
    ///
    /// When set, the executor will connect to this socket to receive expected events
    /// from the LLM proxy as they are extracted from LLM responses.
    expected_events_socket_path: Option<PathBuf>,
    /// Environment variables injected into spawned agent processes.
    ///
    /// Workspace provisioning and the launched recorder/agent process receive
    /// the same task-scoped overrides.
    agent_env_overrides: Vec<(String, String)>,
    /// SDS5: mints the session capability token (and names the daemon's
    /// session listener) for every session this executor launches locally.
    /// `None` for executors built without a token issuer (tests, embedders).
    session_capabilities: Option<crate::data_auth::SessionCapabilities>,
    /// The base URL (`…/api/v1`) at which the launchers of the sessions this
    /// executor places reach this server to register their session connector
    /// record ([`Self::with_session_registration_url`]). `None`: no
    /// registration token is minted, so a launch under a third-party grant is
    /// refused by its launcher.
    session_registration_url: Option<String>,
    /// Whether the proxy -> AHR tool-event bridge is enabled
    /// (Agent-Test-Matrix-Completion M4).
    ///
    /// When true (and [`Self::expected_events_socket_path`] is set), each
    /// session connects to the LLM proxy's notification socket, buffers the
    /// proxy-observed tool calls, and — at session end, only when no
    /// authoritative source already wrote tool events — mirrors them into the
    /// AHR as `ToolUse` events. This is the sole tool-boundary source for a
    /// non-ACP agent with no recorder-supported native source (gemini/qwen/copilot).
    enable_proxy_ahr_tool_bridge: bool,
    /// Proxy-observed tool calls buffered per session, keyed by session ID.
    ///
    /// Populated by the per-session expected-events client task and drained
    /// once at session end by [`Self::flush_proxy_tool_events_to_ahr`].
    proxy_tool_event_buffers: Arc<Mutex<HashMap<String, Vec<ProxyObservedTool>>>>,
    /// The paid-Extra entitlement source consulted when materializing a task's
    /// structured `ExtensionsRequest` server-side (EX9). Production wires the real
    /// platform HTTP client
    /// ([`crate::extensions_entitlement::PlatformEntitlementSource`]) via
    /// [`Self::with_entitlement_source`]; the default is the fail-closed empty
    /// in-memory source, so a paid Extra is refused unless a real source is
    /// injected — never an always-allow. Free Extras never consult it.
    entitlement_source: Arc<dyn ah_extensions::EntitlementSource + Send + Sync>,
    /// Whether this executor may claim and start sessions at all. False in a
    /// hosted deployment ([`crate::hosted_placement::local_execution_allowed`]):
    /// there every session runs on its organization's executor, and this one
    /// claims nothing — the defence in depth behind per-path placement.
    local_execution_allowed: bool,
    /// Why this executor starts no session at all, when the deployment serves
    /// several people and its administrator has not allowed their tasks here
    /// ([`crate::hosted_placement::other_peoples_tasks_refusal`]); `None` when
    /// it may.
    other_peoples_tasks_refusal: Option<String>,
    /// How this executor runs durable operations' EXECUTION sessions — pinned
    /// scripts and registered workflow commands (`crate::operation_execution`):
    /// the command registry, the execution lease and this executor's identity
    /// in the leases it renews.
    execution_settings: crate::operation_execution::ExecutionSettings,
    /// The SQLite file this server keeps its sessions (and their agent
    /// notification queues) in, when it is one. Handed to each session's
    /// `ah agent record` as `AH_DAEMON_DB_PATH`, beside the session's
    /// organization as `AH_TENANT_ID`: the recorder runs the session's live
    /// Anti-Halting Monitor and publishes its conclusions to the session's
    /// queue, resolving it exactly as `ah agent notifications` does — so the two
    /// have to name this file, not whatever the recorder's environment would
    /// otherwise default to.
    session_database_path: Option<PathBuf>,
    /// OpenTelemetry (M5): the exporters the `ah.campaign` root span of each
    /// campaign this executor runs is emitted through
    /// ([`Self::emit_campaign_span_if_root`]).
    campaign_telemetry: Arc<crate::campaign_telemetry::CampaignTelemetry>,
    /// The notification store whose queues the sessions' `ah agent notifications`
    /// reads, for `completion.unmet` (`specs/Task-Completion-Criteria.md`
    /// TCC-AREQ7; [`Self::with_notification_store`]).
    notification_store: Option<ah_notification_routing::NotificationStore>,
    /// Per-session completion-criteria state (`completion_gate`).
    completion_gate: Arc<completion_gate::CompletionGate>,
    /// How a not-met exit is continued; `None` is the production delivery.
    completion_continuation: Option<Arc<dyn completion_gate::CompletionContinuation>>,
    /// Observation only: production builds contain no alternate sweep path.
    #[cfg(test)]
    completion_sweep_test_probe: Option<Arc<CompletionSweepTestProbe>>,
}

// Set on a session's recorder when this server's database is not a SQLite
// file, so the recorder's live Anti-Halting Monitor publishes nowhere rather
// than into a default database the session's readers do not open.
use ah_notification_routing::agent_session_anti_halting::NOTIFICATION_QUEUE_UNAVAILABLE_ENV;

/// The environment that lets a session's recorder publish its live
/// Anti-Halting Monitor's conclusions to the session's notification queue:
/// the organization, and the server's session database when it is a file —
/// or, when it is not, the statement that there is no queue.
fn anti_halting_recorder_env(
    session_database: Option<&std::path::Path>,
    org_id: &str,
) -> Vec<(String, String)> {
    let mut env = vec![("AH_TENANT_ID".to_string(), org_id.to_string())];
    match session_database {
        Some(database) => env.push((
            "AH_DAEMON_DB_PATH".to_string(),
            database.to_string_lossy().into_owned(),
        )),
        None => env.push((
            NOTIFICATION_QUEUE_UNAVAILABLE_ENV.to_string(),
            "the server's database is not a SQLite file (PostgreSQL or in memory), and agent \
             notification queues are kept only in SQLite"
                .to_string(),
        )),
    }
    env
}

/// Put [`anti_halting_recorder_env`] into a session's recorder environment,
/// replacing what an operator's `agent_env_overrides` set for the same
/// names: the session's organization and database are the session's, and an
/// override naming another is ignored, with a warning.
fn apply_anti_halting_recorder_env(
    env_vars: &mut Vec<(String, String)>,
    session_database: Option<&std::path::Path>,
    org_id: &str,
) {
    for (key, value) in anti_halting_recorder_env(session_database, org_id) {
        env_vars.retain(|(existing, existing_value)| {
            if *existing != key {
                return true;
            }
            if *existing_value != value {
                warn!(
                    key = %key,
                    overridden = %existing_value,
                    used = %value,
                    "An agent environment override names another value for a session-scoped \
                     variable; the session's own is used"
                );
            }
            false
        });
        env_vars.push((key, value));
    }
    // A database override is meaningless once the server states there is no
    // queue, and a "no queue" statement once there is one.
    if session_database.is_some() {
        env_vars.retain(|(key, _)| key != NOTIFICATION_QUEUE_UNAVAILABLE_ENV);
    } else {
        env_vars.retain(|(key, _)| key != "AH_DAEMON_DB_PATH");
    }
}

/// A single tool call the LLM proxy observed in a model response, captured for
/// the proxy -> AHR tool-event bridge (Agent-Test-Matrix-Completion M4).
#[derive(Debug, Clone)]
struct ProxyObservedTool {
    /// Sequential index in the proxy's expected-event timeline. Used to emit
    /// synthetic tool-use events in the order the proxy observed the calls.
    event_index: u32,
    /// Tool name as observed by the proxy (e.g. `write_file`, `run_command`).
    tool_name: String,
    /// Tool-use / call id from the LLM response, used as the AHR event's
    /// `tool_execution_id` and to de-duplicate repeated notifications.
    tool_use_id: String,
}

impl TaskExecutor {
    /// Create a new task executor
    pub fn new(
        db: Arc<Database>,
        session_store: Arc<DatabaseSessionStore>,
        config_file: Option<String>,
    ) -> Self {
        Self::with_options(db, session_store, config_file, false, false, None)
    }

    /// Create a task executor with environment overrides for spawned agents.
    pub fn with_agent_env_overrides(
        db: Arc<Database>,
        session_store: Arc<DatabaseSessionStore>,
        config_file: Option<String>,
        agent_env_overrides: Vec<(String, String)>,
    ) -> Self {
        let mut executor = Self::new(db, session_store, config_file);
        executor.agent_env_overrides = agent_env_overrides;
        executor
    }

    /// SDS5: give every session this executor launches locally its session
    /// capability token (`AH_SESSION_TOKEN`) and the daemon's session listener
    /// (`AH_DAEMON_SESSION_URL`). See `crate::data_auth::SessionCapabilities`.
    pub fn with_session_capabilities(
        mut self,
        capabilities: crate::data_auth::SessionCapabilities,
    ) -> Self {
        self.session_capabilities = Some(capabilities);
        self
    }

    /// Hand every session this executor launches a single-use registration
    /// token for its connector record, to be presented at `url` (this
    /// server's `…/api/v1` base) by the session's launcher before the agent
    /// starts (platform TPWI connector hosts rule 5, decision 21;
    /// [`crate::session_connector_record`]). `None` mints none.
    pub fn with_session_registration_url(mut self, url: Option<String>) -> Self {
        self.session_registration_url = url;
        self
    }

    /// The W3C trace context environment (`AH_TRACEPARENT`) for a session
    /// launch (OpenTelemetry export, milestone M1).
    ///
    /// The campaign is the root of the session's spawn DAG, found by following
    /// each session's first parent. Its trace id and the session's span id are
    /// **derived** from those ids ([`ah_otel::SessionTraceIds::derive`]), so a
    /// sub-session spawned later and a relaunch after a daemon restart land in
    /// the same trace without the id being stored. A parent that cannot be
    /// read ends the walk at the last known ancestor (the trace then starts
    /// there, which is still one connected tree for everything below it).
    /// `specs/OpenTelemetry-Observability-Export.md` § "W3C Trace Context
    /// Propagation Across Process Boundaries".
    async fn session_trace_env(
        &self,
        session_id: &str,
        parent_session_ids: &[String],
    ) -> Vec<(String, String)> {
        let root = self.campaign_root(session_id, parent_session_ids).await;
        ah_otel::SessionTraceIds::derive(&root, session_id).session.env_pairs()
    }

    /// The root of `session_id`'s spawn DAG (its campaign key), found by
    /// following each session's first parent (see [`Self::session_trace_env`]).
    async fn campaign_root(&self, session_id: &str, parent_session_ids: &[String]) -> String {
        /// Bound on the ancestor walk: spawn DAGs are shallow, and a corrupt
        /// parent chain must not stall a launch.
        const MAX_DEPTH: usize = 64;
        let mut root = session_id.to_string();
        let mut parents = parent_session_ids.to_vec();
        let mut seen = std::collections::HashSet::from([root.clone()]);
        for _ in 0..MAX_DEPTH {
            let Some(parent) = parents.first().cloned() else {
                break;
            };
            if !seen.insert(parent.clone()) {
                break;
            }
            root = parent.clone();
            match self.session_store.get_session(&parent).await {
                Ok(Some(found)) => parents = found.session.parent_session_ids.clone(),
                _ => break,
            }
        }
        root
    }

    /// The OpenTelemetry launch environment of `session` (milestone M4,
    /// `specs/OpenTelemetry-Observability-Export.md` § "Exporter Lifecycle"):
    ///
    /// - `AH_TELEMETRY_SESSION`: what this executor knows of the session and
    ///   its recorder cannot observe — its organization and team, its campaign
    ///   (the root of the spawn DAG, which is also the trace's campaign key),
    ///   its parent session, its role (the `sdk.role` / `role` task label) and
    ///   its sandbox type;
    /// - `AH_TELEMETRY_OTEL`: the session's `[telemetry.otel]` table, when the
    ///   configuration of its task — resolved from `task`, its inputs
    ///   (`crate::task_config`), with the layers' `enforced` pins applied —
    ///   sets one.
    ///
    /// The launched process never inherits the daemon's own
    /// [`ah_otel::LAUNCHER_SCOPED_VARIABLES`]: they are always in
    /// [`SessionTelemetryEnv::remove`] (removal happens before `set` is
    /// applied). A daemon serves every repository on the host, so its table
    /// must not choose where another repository's session exports, or what
    /// content it carries; a session whose configuration sets no table
    /// exports nothing.
    ///
    /// Telemetry never stops a launch, and fails closed: a configuration that
    /// cannot be read, or a table that fails validation, is logged and the
    /// session is handed a disabled table, so that its processes do not fall
    /// back to a resolution of their own that lacks the database layers'
    /// pins.
    async fn session_telemetry_env(
        &self,
        session: &Session,
        task: &crate::task_config::TaskConfigInputs,
    ) -> SessionTelemetryEnv {
        let root = self.campaign_root(&session.id, &session.parent_session_ids).await;
        let scope = self.session_scope(session).await;
        let attributes = ah_otel::LaunchSessionAttributes {
            org_id: Some(scope.org_id.clone()),
            team_id: scope.team_id.clone(),
            campaign_id: Some(root.clone()),
            milestone_id: None,
            role: session
                .task
                .labels
                .get("sdk.role")
                .or_else(|| session.task.labels.get("role"))
                .map(|role| role.trim().to_string())
                .filter(|role| !role.is_empty()),
            parent_session_id: session.parent_session_ids.first().cloned(),
            sandbox_type: Some(session_sandbox_type(session).to_string()),
            campaign_key: Some(root),
        };
        let mut env: Vec<(String, String)> = attributes.env_pair().into_iter().collect();
        let table = crate::session_otel::task_otel_table(&session.id, task.clone()).await;
        let refused = match table {
            Ok(Some(table)) => match ah_otel::launch::launch_env(&table, None) {
                Ok(pairs) => {
                    env.extend(pairs);
                    false
                }
                Err(error) => {
                    warn!(
                        session_id = %session.id,
                        %error,
                        "the session's [telemetry.otel] table is refused; its processes export nothing"
                    );
                    true
                }
            },
            Ok(None) => false,
            Err(error) => {
                warn!(
                    session_id = %session.id,
                    %error,
                    "cannot resolve the session's [telemetry.otel] configuration; its processes export nothing"
                );
                true
            }
        };
        if refused {
            env.extend(
                ah_otel::launch::launch_env(
                    &ah_config_types::telemetry::OtelConfig::default(),
                    None,
                )
                .expect("the default, disabled table is valid"),
            );
        }
        SessionTelemetryEnv {
            set: env,
            remove: ah_otel::LAUNCHER_SCOPED_VARIABLES
                .iter()
                .map(|name| name.to_string())
                .collect(),
        }
    }

    /// The configuration scope of `session` ([`crate::session_otel::session_scope`]).
    async fn session_scope(&self, session: &Session) -> ah_local_db::SessionConfigScope {
        crate::session_otel::session_scope(&self.db, session).await
    }

    /// The `[telemetry.otel]` table of `session`'s own configuration
    /// ([`crate::session_otel::session_otel_table`]).
    async fn session_otel_table(
        &self,
        session: &Session,
        scope: &ah_local_db::SessionConfigScope,
    ) -> Result<Option<ah_config_types::telemetry::OtelConfig>, String> {
        crate::session_otel::session_otel_table(&self.db, session, scope).await
    }

    /// Emit the `ah.campaign` span of the campaign `session_id` is the root
    /// of — a session with no parent — now that it ended
    /// (`specs/OpenTelemetry-Observability-Export.md` § "Exporter
    /// Lifecycle", [`crate::campaign_telemetry`]). Through the root's own
    /// `[telemetry.otel]` table, once per campaign; nothing for a sub-session,
    /// a session without an enabled, valid table, or one already emitted.
    /// Never fails: telemetry never stops the executor.
    async fn emit_campaign_span_if_root(&self, session_id: &str) {
        let Ok(Some(session)) = self.session_store.get_session(session_id).await else {
            return;
        };
        let session = session.session;
        if !session.parent_session_ids.is_empty() {
            return;
        }
        let scope = self.session_scope(&session).await;
        let table = match self.session_otel_table(&session, &scope).await {
            Ok(Some(table)) if table.enabled => table,
            Ok(_) => return,
            Err(error) => {
                warn!(
                    session_id = %session.id,
                    %error,
                    "cannot resolve the campaign's [telemetry.otel] configuration; no campaign span"
                );
                return;
            }
        };
        if let Err(error) = table.validate() {
            warn!(session_id = %session.id, %error, "the campaign's [telemetry.otel] table is refused");
            return;
        }
        if !self.campaign_telemetry.claim(&session.id) {
            return;
        }
        // FHA-M8 (G5): once per campaign across hub replicas, not only in
        // this process. One replica may stop the root while another observes
        // its end; the shared claim decides which one emits. A claim that
        // cannot be written emits nothing, since a missing span is better
        // than a duplicate root.
        match ah_local_db::EffectClaimStore::new(self.db.pool())
            .claim(ah_local_db::EffectClaimStore::CAMPAIGN_SPAN, &session.id)
            .await
        {
            Ok(true) => {}
            Ok(false) => return,
            Err(error) => {
                warn!(
                    session_id = %session.id,
                    %error,
                    "could not claim the campaign span; emitting none"
                );
                return;
            }
        }
        let span = crate::campaign_telemetry::campaign_span(
            &session,
            &scope.org_id,
            scope.team_id.as_deref(),
        );
        self.campaign_telemetry.emit(&table, span, &|name| {
            ah_proc_contain::server_secrets::var(name).ok()
        });
    }

    /// The session capability environment for `session_id`, appended after
    /// the operator's overrides so an override can never substitute another
    /// session's token.
    fn push_session_capability_env(
        &self,
        env_vars: &mut Vec<(String, String)>,
        session_id: &str,
        contract: Option<&crate::admission::AdmittedContract>,
    ) -> anyhow::Result<()> {
        let Some(capabilities) = self.session_capabilities.as_ref() else {
            return Ok(());
        };
        let entries =
            capabilities
                .environment(session_id, &contract_data_source_grant(contract))
                .map_err(|error| anyhow::anyhow!("mint the session capability token: {error}"))?;
        // SDS10: nor an endpoint URL, which would point the session at a
        // broker the daemon did not start for it.
        env_vars.retain(|(key, _)| {
            key != crate::data_auth::SESSION_TOKEN_ENV
                && key != crate::data_auth::SESSION_URL_ENV
                && key != crate::data_auth::DATA_SOURCE_GRANT_ENV
                && !ah_config_types::data_sources::endpoints::is_endpoint_url_env(key)
        });
        env_vars.extend(entries);
        Ok(())
    }

    /// The environment [`Self::push_manager_credential_env`] gives session
    /// `session_id` of `org_id`, read from the session's stored Manager
    /// record as a launch reads it: a test's window onto what a launch
    /// would hand the agent.
    #[cfg(feature = "test-support")]
    pub async fn manager_credential_env_for_test(
        &self,
        org_id: &str,
        session_id: &str,
    ) -> anyhow::Result<Vec<(String, String)>> {
        let tenant = ah_local_db::TenantContext::new(
            ah_local_db::TenantId::new(org_id).map_err(|error| anyhow::anyhow!("{error}"))?,
        );
        let task_id = ah_local_db::SessionStore::for_database(self.db.as_ref(), &tenant)
            .get(session_id)
            .await?
            .and_then(|record| record.task_id);
        let contract =
            crate::admission::contract_for_launch(&self.db, org_id, session_id, task_id.as_deref())
                .await
                .map_err(|error| anyhow::anyhow!("{error}"))?;
        let manager = crate::admission::manager_session_contract(
            &self.db,
            self.deployment_mode(),
            org_id,
            session_id,
            task_id.as_deref(),
        )
        .await
        .map_err(|error| anyhow::anyhow!("{error}"))?;
        let launch_context = TaskLaunchContext {
            plan: None,
            task_workspace: None,
            contract,
            manager,
            joined_managers_task: false,
        };
        let mut env = Vec::new();
        self.push_manager_credential_env(&mut env, session_id, org_id, &launch_context)
            .await;
        Ok(env)
    }

    /// FM23 (B38): the Manager session's credentials for the ordinary CLI,
    /// `AH_JWT` and `AH_API_BASE_URL`, appended after the session capability
    /// environment so no override can substitute them. Only a Manager session
    /// gets them ([`TaskLaunchContext::manager`]); any other session's
    /// environment is left as it is, whatever contract it launches under. A
    /// launch that
    /// cannot be given them (no URL a session reaches the server by, no
    /// signing key, no installer) goes without and logs why; the credential
    /// itself is never logged. The credential lives as long as the session's
    /// capability token from this launch (FM23 step 5, Q4,
    /// [`crate::manager_consent::ManagerCredentials::for_session_tokens`])
    /// and is minted anew by every launch, relaunch included: the launch is
    /// the session's renewal point. Its `sub` is the installer stored with the
    /// session's durable record, so a restarted server still names it.
    async fn push_manager_credential_env(
        &self,
        env_vars: &mut Vec<(String, String)>,
        session_id: &str,
        org_id: &str,
        launch_context: &TaskLaunchContext,
    ) {
        let Some(credentials) = self
            .session_capabilities
            .as_ref()
            .and_then(|capabilities| capabilities.manager_credentials())
        else {
            return;
        };
        let Some(manager) = launch_context.manager.as_ref() else {
            return;
        };
        // Whatever the operator's overrides or the launch plan put under these
        // names is not the Manager's credential.
        env_vars.retain(|(key, _)| {
            key != crate::manager_consent::MANAGER_JWT_ENV
                && key != crate::manager_consent::API_BASE_URL_ENV
        });
        let principal = manager.stored.principal.as_deref();
        // The installer stored with the session is read through the database
        // admission writes with (the request login on a hosted server).
        match credentials
            .environment(self.admission_database(), session_id, org_id, principal)
            .await
        {
            Ok(entries) => {
                // The session and organization only: the credential is a
                // secret and is never logged, nor is its payload.
                info!(
                    session_id = %session_id,
                    org_id = %org_id,
                    "minted Manager session credentials (AH_JWT, AH_API_BASE_URL)"
                );
                env_vars.extend(entries);
            }
            Err(why) => warn!(
                session_id = %session_id,
                org_id = %org_id,
                "no Manager session credentials: {why}; the session's CLI has no credential"
            ),
        }
    }

    /// Create a new task executor with command tracing option.
    ///
    /// When `enable_command_tracing` is true, each spawned agent will have a
    /// CommandTraceBridge started that captures command execution events from
    /// the shim and forwards them to SSE clients via the session store.
    ///
    /// When `enable_filtered_snapshot_policy` is true, the executor will only
    /// take snapshots for observed events that match expected events from the
    /// LLM proxy. This filters out spurious agent-internal behavior.
    ///
    /// The `expected_events_socket_path` specifies the Unix socket path where
    /// the LLM proxy sends expected event notifications. If None, expected events
    /// will not be received from the proxy (useful for testing with manual events).
    pub fn with_options(
        db: Arc<Database>,
        session_store: Arc<DatabaseSessionStore>,
        config_file: Option<String>,
        enable_command_tracing: bool,
        enable_filtered_snapshot_policy: bool,
        expected_events_socket_path: Option<PathBuf>,
    ) -> Self {
        let boundary_prompts = boundary_prompts_recording_to(Arc::clone(&session_store));
        // Create default starting point provider using a stub filesystem snapshot backend.
        // Production deployments will supply a real provider via a future
        // `with_starting_point_provider()` builder method.
        let starting_point_provider: Arc<dyn ah_starting_point::StartingPointProvider> =
            Arc::new(ah_starting_point::HostFsStartingPointProvider::new(
                Box::new(ah_starting_point::StubFsSnapshotProvider::new()),
            ));

        // Create agent executor configuration
        let config = AgentExecutionConfig {
            config_file,
            mcp_config_path: None, // TODO: Get MCP config path from request or global config
            recording_disabled: false, // TODO: Check fs-snapshots setting from request or global config
        };

        let agent_executor = Arc::new(AgentExecutor::new(config));
        let task_manager_socket_path = Self::task_manager_socket_path_under(None);

        // Debug: trace socket path creation to diagnose potential executor reuse issues
        debug!(
            socket_path = %task_manager_socket_path.display(),
            process_id = std::process::id(),
            "TaskExecutor::with_options: created new task manager socket path"
        );

        Self {
            db,
            session_store,
            running_tasks: Arc::new(RwLock::new(HashMap::new())),
            resuming_tasks: Arc::new(std::sync::Mutex::new(HashSet::new())),
            launch_fences: Arc::default(),
            #[cfg(feature = "test-support")]
            launch_probe: None,
            provisioned_workspace_cleanups: Arc::new(Mutex::new(HashMap::new())),
            handed_over_workspaces: Arc::new(Mutex::new(HashSet::new())),
            max_concurrent_tasks: 5, // Default max concurrent tasks
            starting_point_provider,
            launch_layer4_build_service: None,
            provider_native_image_launcher: None,
            source_only_delta_applier: None,
            side_effects: Arc::default(),
            remote_rest_task_dispatcher: Some(Arc::new(
                RestClientRemoteRestTaskDispatcher::default(),
            )),
            handoff_feedback_relay: None,
            admission_db: None,
            contract_preparer: None,
            named_sessions: None,
            remote_rest_handoff_cleanup_sessions: Arc::new(RwLock::new(HashSet::new())),
            remote_rest_handoff_cleanup_poll_interval: REMOTE_REST_HANDOFF_CLEANUP_POLL_INTERVAL,
            provisioning_lock: Arc::new(Mutex::new(())),
            agent_executor,
            task_manager_listener: Arc::new(Mutex::new(None)),
            recorder_senders: Arc::new(Mutex::new(HashMap::new())),
            boundary_prompts,
            prompt_subscribers: PromptSubscriberRegistry::new(),
            turn_controls: TurnControls::default(),
            accept_loop_running: Arc::new(Mutex::new(false)),
            task_socket_hub: Arc::new(crate::task_socket::TaskSocketHub::new()),
            task_manager_socket_path,
            socket_dir: None,
            runner_supervision: Default::default(),
            runner_units: false,
            daemon_task_manager_socket: None,
            runner_beats: Arc::new(ah_session_supervision::runner_beats::RunnerBeatLedger::new(
                std::time::Instant::now(),
            )),
            session_socket_paths: Arc::new(Mutex::new(HashMap::new())),
            recorder_control_attachments: Arc::new(Mutex::new(HashMap::new())),
            undelivered_recorder_stops: Arc::new(Mutex::new(HashMap::new())),
            enable_command_tracing,
            command_trace_bridges: Arc::new(Mutex::new(HashMap::new())),
            shim_event_adapters: Arc::new(Mutex::new(HashMap::new())),
            recording_version_probes: Arc::new(Mutex::new(HashMap::new())),
            enable_filtered_snapshot_policy,
            filtered_snapshot_policies: Arc::new(Mutex::new(HashMap::new())),
            expected_events_socket_path,
            agent_env_overrides: Vec::new(),
            session_capabilities: None,
            session_registration_url: None,
            enable_proxy_ahr_tool_bridge: false,
            proxy_tool_event_buffers: Arc::new(Mutex::new(HashMap::new())),
            // Fail-closed default: an empty in-memory source refuses every paid
            // Extra (free Extras never consult it). Production overrides this with
            // the real platform HTTP client via `with_entitlement_source`.
            entitlement_source: Arc::new(ah_extensions::InMemoryEntitlementSource::new()),
            local_execution_allowed: true,
            other_peoples_tasks_refusal: None,
            execution_settings: crate::operation_execution::ExecutionSettings::new(
                Arc::new(crate::operation_registry::OperationsConfig::default()),
                crate::config::DEFAULT_OPERATION_EXECUTION_LEASE,
            ),
            session_database_path: None,
            campaign_telemetry: Arc::default(),
            notification_store: None,
            completion_gate: Arc::default(),
            completion_continuation: None,
            #[cfg(test)]
            completion_sweep_test_probe: None,
        }
    }

    /// A fresh task-manager socket path under `socket_dir` (or the
    /// process-configured socket directory). Kept short to satisfy SUN_LEN
    /// (104 on macOS).
    fn task_manager_socket_path_under(socket_dir: Option<&Path>) -> PathBuf {
        let short_uuid = uuid::Uuid::new_v4().as_simple().to_string();
        let short_uuid = &short_uuid[..8];
        executor_socket_path(
            socket_dir,
            &format!("tm-{}-{}.sock", std::process::id(), short_uuid),
        )
    }

    /// Allocate this executor's IPC endpoints under `socket_dir` instead of
    /// the process-configured socket directory (`AH_SOCKET_DIR`, the platform
    /// runtime directory).
    ///
    /// The executor otherwise reads that process-wide setting whenever it
    /// allocates an endpoint, so what it binds can change under it when
    /// anything else in the process changes the environment. Call this before
    /// the task-manager listener is started; the listener's path is chosen
    /// again here.
    pub fn with_socket_dir(mut self, socket_dir: impl Into<PathBuf>) -> Self {
        let socket_dir = socket_dir.into();
        self.task_manager_socket_path = Self::task_manager_socket_path_under(Some(&socket_dir));
        self.socket_dir = Some(socket_dir);
        self
    }

    /// Give the runners this executor starts the `[supervision]` settings
    /// `settings` (Agent Session Supervision §3.3): the daemon resolves them
    /// from the host's own layers once, when it starts.
    pub fn with_runner_supervision(
        mut self,
        settings: ah_session_supervision::runner_settings::RunnerSupervisionSettings,
    ) -> Self {
        self.runner_supervision = settings;
        self
    }

    /// Start each runner as a transient systemd user service of its own,
    /// `ah-runner-<session id>-<generation>`, where a systemd user manager
    /// answers (`specs/Live-Upgrades.md` § Who starts the runner, rules 1 and
    /// 2; Agent Session Supervision §3.2 rule 3), so it outlives this process
    /// and a stop of this process's unit. Without a user manager the runner
    /// stays this process's child, and the launch logs why. The per-user
    /// daemon sets it.
    pub fn with_runner_units(mut self, enabled: bool) -> Self {
        self.runner_units = enabled;
        self
    }

    /// Give the supervised runners this executor launches `socket`, the
    /// daemon's stable task-manager socket, to reconnect to (Agent Session
    /// Supervision §4, operator decision 2026-12-06, requirement 2). The
    /// per-user daemon sets it; `None` passes no address.
    pub fn with_daemon_task_manager_socket(mut self, socket: Option<PathBuf>) -> Self {
        self.daemon_task_manager_socket = socket;
        self
    }

    /// Store the runners' heartbeats through `ledger`, the one the daemon's
    /// recording aggregator holds (RA-M12).
    #[must_use]
    pub fn with_runner_beats_if(
        self,
        ledger: Option<Arc<ah_session_supervision::runner_beats::RunnerBeatLedger>>,
    ) -> Self {
        match ledger {
            Some(ledger) => self.with_runner_beats(ledger),
            None => self,
        }
    }

    /// Write the runners' latest heartbeats this executor holds in memory
    /// (Agent Session Supervision §3.3 rule 3), with the time they arrived.
    /// The per-user daemon flushes its shared ledger itself; a server that
    /// runs this executor on its own calls this at its shutdown.
    pub async fn flush_runner_beats(&self) {
        self.runner_beats.flush(self.db.pool()).await;
    }

    /// [`Self::with_runner_beats`] for a ledger given or not.
    #[must_use]
    pub fn with_runner_beats(
        mut self,
        ledger: Arc<ah_session_supervision::runner_beats::RunnerBeatLedger>,
    ) -> Self {
        self.runner_beats = ledger;
        self
    }

    /// The directory this executor allocates IPC endpoints directly under:
    /// the one it was given ([`Self::with_socket_dir`]), created if missing, or
    /// the process-configured socket directory.
    fn socket_dir(&self) -> PathBuf {
        match &self.socket_dir {
            Some(dir) => {
                if let Err(error) = std::fs::create_dir_all(dir) {
                    warn!(socket_dir = %dir.display(), %error, "could not create the executor socket directory");
                }
                dir.clone()
            }
            None => socket_dir(),
        }
    }

    /// Install a [`crate::launch_fence::LaunchProbe`] (tests that stop or
    /// cancel a session at a chosen point of its launch only).
    #[cfg(feature = "test-support")]
    #[doc(hidden)]
    pub fn with_launch_probe(mut self, probe: Arc<dyn crate::launch_fence::LaunchProbe>) -> Self {
        self.launch_probe = Some(probe);
        self
    }

    /// Tell the launch probe, if one is installed, that `session_id`'s launch
    /// reached `stage`.
    async fn launch_reached(&self, session_id: &str, stage: crate::launch_fence::LaunchStage) {
        #[cfg(feature = "test-support")]
        if let Some(probe) = &self.launch_probe {
            probe.reached(session_id, stage).await;
        }
        #[cfg(not(feature = "test-support"))]
        let _ = (session_id, stage);
    }

    /// End a launch that a stop or cancel reached before its agent process
    /// was started (`crate::launch_fence`): release what the launch acquired
    /// so far and leave the session in `status`.
    ///
    /// `status` is `None` when the launch only saw the session moved to
    /// `stopping` by a stop or cancel still in progress: that caller writes
    /// the terminal status itself. Otherwise the status is written here even
    /// when the canceller already wrote it, because the launch's own earlier
    /// writes (made from its copy of the session) may have replaced it.
    async fn abandon_withdrawn_launch(
        &self,
        session_id: &str,
        status: Option<SessionStatus>,
    ) -> Result<()> {
        info!(
            %session_id,
            ?status,
            "stopped or cancelled before its agent started; abandoning the launch"
        );
        self.cleanup_session_socket(session_id).await;
        self.cleanup_command_trace_bridge(session_id, TraceBridgeTeardown::Interrupted)
            .await;
        if let Some(session) = self.session_store.get_session(session_id).await? {
            self.cleanup_session_snapshots(&session.session).await?;
        }
        self.cleanup_provisioned_workspace(session_id).await?;
        self.cleanup_provider_native_image_launch(session_id).await?;
        if let Some(status) = status {
            self.transition_session_status(session_id, status, Some(chrono::Utc::now()))
                .await?;
        }
        let _ = self
            .session_store
            .add_session_event(
                session_id,
                SessionEvent::log(
                    SessionLogLevel::Info,
                    "the session was stopped or cancelled before its agent started; it was not \
                     started"
                        .to_string(),
                    None,
                    chrono::Utc::now().timestamp_millis() as u64,
                ),
            )
            .await;
        Ok(())
    }

    /// [`Self::abandon_withdrawn_launch`] for an operation's execution
    /// session: its operation learns the program did not start
    /// (`ExecutionOutcome::NotStarted`), and its prepared run directory is
    /// removed.
    async fn abandon_withdrawn_execution(
        &self,
        session_id: &str,
        target: &crate::operation_execution::ExecutionTarget,
        run_dir: &Path,
        withdrawal: crate::launch_fence::Withdrawal,
    ) -> Result<()> {
        let _ = std::fs::remove_dir_all(run_dir);
        crate::operation_execution::record_report(
            self.db.as_ref(),
            target,
            crate::task_operations::ExecutionOutcome::NotStarted {
                detail: "the session was stopped or cancelled before its program started"
                    .to_string(),
            },
        )
        .await?;
        self.abandon_withdrawn_launch(session_id, Some(withdrawal.status())).await
    }

    /// Configure how this executor runs operation execution sessions: the
    /// registered workflow commands it may run and the lease it renews on a
    /// running execution (`ServerConfig::operations`,
    /// `ServerConfig::operation_execution_lease`).
    pub fn with_operation_execution(
        mut self,
        operations: Arc<crate::operation_registry::OperationsConfig>,
        lease: Duration,
    ) -> Self {
        let sdk = self.execution_settings.sdk.take();
        self.execution_settings =
            crate::operation_execution::ExecutionSettings::new(operations, lease);
        self.execution_settings.sdk = sdk;
        self
    }

    /// Give the executions of registered workflow commands this executor
    /// runs an SDK token bound to their own operation
    /// ([`crate::operation_execution::ExecutionSdk`]), reaching the server at
    /// `base_url`.
    pub fn with_execution_sdk(
        mut self,
        issuer: Arc<crate::sdk_auth::SdkTokenIssuer>,
        base_url: String,
    ) -> Self {
        self.execution_settings.sdk =
            Some(crate::operation_execution::ExecutionSdk { issuer, base_url });
        self
    }

    /// Inject the paid-Extra entitlement source consulted during server-side
    /// Extras materialization (EX9). Production wires the real platform HTTP
    /// client ([`crate::extensions_entitlement::PlatformEntitlementSource`]); the
    /// default is the fail-closed empty in-memory source.
    pub fn with_entitlement_source(
        mut self,
        source: Arc<dyn ah_extensions::EntitlementSource + Send + Sync>,
    ) -> Self {
        self.entitlement_source = source;
        self
    }

    /// Forbid (`false`) or allow this executor to claim and start sessions.
    ///
    /// A hosted deployment builds its executor with `false`
    /// ([`crate::hosted_placement::local_execution_allowed`]): it then polls for
    /// nothing and [`Self::start_task`] refuses, so a `queued` session that some
    /// path failed to place is never run on the hosted server.
    pub fn with_local_execution_allowed(mut self, allowed: bool) -> Self {
        self.local_execution_allowed = allowed;
        self
    }

    /// Refuse every session this executor would start, with `refusal`, or
    /// none (`None`). A deployment that serves several people builds its
    /// executor with [`crate::hosted_placement::other_peoples_tasks_refusal`].
    pub fn with_other_peoples_tasks_refusal(mut self, refusal: Option<String>) -> Self {
        self.other_peoples_tasks_refusal = refusal;
        self
    }

    /// The SQLite file this server keeps its sessions in, when it is one —
    /// see the `session_database_path` field.
    pub fn with_session_database(mut self, path: Option<PathBuf>) -> Self {
        self.session_database_path = path;
        self
    }

    /// Refuse to start (or resume) a session on this server when the
    /// deployment serves several people without its administrator's setting,
    /// or runs sessions only on organizations' executors. Every start of this
    /// executor passes here: a created, scheduled or forked session through
    /// [`Self::start_task`], a resumed one through [`Self::reserve_resumed_task`]
    /// and [`Self::launch_resumed_task`]. The orchestrated engines, which the
    /// task handler starts itself, are refused there with the same decision.
    fn ensure_local_execution_allowed(&self, session_id: &str) -> anyhow::Result<()> {
        if let Some(refusal) = &self.other_peoples_tasks_refusal {
            anyhow::bail!("{refusal}; session '{session_id}' is not started");
        }
        if self.local_execution_allowed {
            return Ok(());
        }
        anyhow::bail!(
            "this deployment runs sessions only on an organization's own executors; \
             the server's executor does not start session '{session_id}'"
        )
    }

    /// Enable the proxy -> AHR tool-event bridge for a non-ACP agent that has
    /// no recorder-supported native source (Agent-Test-Matrix-Completion M4).
    ///
    /// When `socket_path` is `Some`, the executor connects to the LLM proxy's
    /// expected-events notification socket for every session and, at session
    /// end, mirrors the proxy-observed tool calls into the AHR — but only when
    /// no authoritative source (ACP bridge / recorder-owned native ingestion) has
    /// already written tool events, so agents with native recordings are left
    /// untouched (no double-emit). `None` leaves the bridge disabled (the
    /// default), so production and unrelated tests are unaffected.
    pub fn with_expected_events_bridge(mut self, socket_path: Option<PathBuf>) -> Self {
        if socket_path.is_some() {
            self.enable_proxy_ahr_tool_bridge = true;
            self.expected_events_socket_path = socket_path;
        }
        self
    }

    /// Access the starting point provider for workspace snapshot management.
    ///
    /// The provider implements the `StartingPointProvider` trait from `ah-starting-point`
    /// and can be used to list, find, create, and restore workspace starting points.
    /// The actual integration with `provision_workspace()` is planned for a future milestone.
    pub fn starting_point_provider(&self) -> &dyn ah_starting_point::StartingPointProvider {
        self.starting_point_provider.as_ref()
    }

    #[cfg(test)]
    pub(crate) fn has_launch_layer4_build_service(&self) -> bool {
        self.launch_layer4_build_service.is_some()
    }

    #[cfg(test)]
    pub(crate) fn has_source_only_delta_applier(&self) -> bool {
        self.source_only_delta_applier.is_some()
    }

    #[cfg(test)]
    pub(crate) fn has_provider_native_image_launcher(&self) -> bool {
        self.provider_native_image_launcher.is_some()
    }

    #[cfg(test)]
    pub(crate) fn provider_native_image_launcher_for_testing(
        &self,
    ) -> Option<Arc<dyn ProviderNativeImageLauncher>> {
        self.provider_native_image_launcher.clone()
    }

    /// Configure a launch-time Layer-4 build service for image-backed starts.
    pub fn with_launch_layer4_build_service(
        mut self,
        service: Arc<BranchMaintenanceService>,
    ) -> Self {
        self.launch_layer4_build_service = Some(service);
        self
    }

    /// Configure a provider-native launcher for image-backed starting points.
    pub fn with_provider_native_image_launcher(
        mut self,
        launcher: Arc<dyn ProviderNativeImageLauncher>,
    ) -> Self {
        self.provider_native_image_launcher = Some(launcher);
        self
    }

    /// Count this executor's side effects into the server instance's counters.
    pub fn with_side_effects(
        mut self,
        side_effects: Arc<crate::side_effects::SideEffectCounters>,
    ) -> Self {
        self.side_effects = side_effects;
        self
    }

    /// Configure source-only delta application for cross-environment dirty starts.
    pub fn with_source_only_delta_applier(
        mut self,
        applier: Arc<dyn SourceOnlyDeltaApplier>,
    ) -> Self {
        self.source_only_delta_applier = Some(applier);
        self
    }

    /// Configure the dispatcher used for remote REST task handoffs.
    pub fn with_remote_rest_task_dispatcher(
        mut self,
        dispatcher: Arc<dyn RemoteRestTaskDispatcher>,
    ) -> Self {
        self.remote_rest_task_dispatcher = Some(dispatcher);
        self
    }

    /// Relay the feedback requests of handed-off tasks back onto their source
    /// tasks (see `crate::feedback_relay`).
    pub fn with_handoff_feedback_relay(mut self, relay: HandoffFeedbackRelay) -> Self {
        self.handoff_feedback_relay = Some(Arc::new(relay));
        self
    }

    /// How often a remote REST hand-off is polled, both for its sessions'
    /// status and for the feedback the relay mirrors. Production keeps the
    /// default; tests shorten it so a relayed request arrives promptly.
    pub fn with_remote_rest_handoff_cleanup_poll_interval(
        mut self,
        poll_interval: Duration,
    ) -> Self {
        self.remote_rest_handoff_cleanup_poll_interval = poll_interval;
        self
    }

    /// Read execution contracts, and re-authorize them at dispatch, through
    /// `db` (the request database) instead of the executor's own database.
    /// A real hosted server needs this: its executor runs on the background
    /// worker login, which holds no grant on the relations admission reads.
    pub fn with_admission_database(mut self, db: Arc<Database>) -> Self {
        self.admission_db = Some(db);
        self
    }

    /// Prepare sessions admitted from a named starting point (NSP5) through
    /// `sessions`.
    pub fn with_named_sessions(
        mut self,
        sessions: crate::named_starting_point_sessions::NamedSessions,
    ) -> Self {
        self.named_sessions = Some(Arc::new(sessions));
        self
    }

    /// Prepare the workspaces of sessions whose contract pins a dependency
    /// closure with `preparer` ([`crate::contract_preparation`]).
    pub fn with_contract_preparer(
        mut self,
        preparer: crate::contract_preparation::ContractWorkspacePreparer,
    ) -> Self {
        self.contract_preparer = Some(Arc::new(preparer));
        self
    }

    /// The server's deployment mode, from the configuration the Manager's
    /// credentials are minted from. An executor without it mints none, and
    /// then the stricter mode holds: no session is a Manager session without
    /// its record.
    fn deployment_mode(&self) -> crate::config::DeploymentMode {
        self.session_capabilities
            .as_ref()
            .and_then(|capabilities| capabilities.manager_credentials())
            .map_or(crate::config::DeploymentMode::MultiTenant, |credentials| {
                credentials.deployment_mode()
            })
    }

    /// [`Self::task_launch_context`] of a session that is about to be started,
    /// for the first time, after a restart or to resume the native conversation
    /// `resumes`. Every launch reads its context here, so none starts a session
    /// that joined the Manager's task with the Manager's settings
    /// ([`ignore_manager_settings`]), whoever stored them and when.
    async fn context_for_launch(
        &self,
        session: &mut Session,
        resumes: Option<&str>,
    ) -> Result<TaskLaunchContext> {
        let context = Box::pin(self.task_launch_context(session)).await?;
        ignore_manager_settings(session, &context, resumes)?;
        Ok(context)
    }

    fn admission_database(&self) -> &Database {
        self.admission_db.as_deref().unwrap_or(self.db.as_ref())
    }

    /// Run at most `max` sessions at once (at least one); the rest stay
    /// queued until a slot frees up.
    pub fn with_max_concurrent_tasks(mut self, max: usize) -> Self {
        self.max_concurrent_tasks = max.max(1);
        self
    }

    #[cfg(test)]
    fn without_remote_rest_task_dispatcher(mut self) -> Self {
        self.remote_rest_task_dispatcher = None;
        self
    }

    fn clone_for_background_task(&self) -> Arc<Self> {
        Arc::new(Self {
            db: Arc::clone(&self.db),
            side_effects: Arc::clone(&self.side_effects),
            session_store: Arc::clone(&self.session_store),
            running_tasks: Arc::clone(&self.running_tasks),
            resuming_tasks: Arc::clone(&self.resuming_tasks),
            launch_fences: Arc::clone(&self.launch_fences),
            #[cfg(feature = "test-support")]
            launch_probe: self.launch_probe.clone(),
            provisioned_workspace_cleanups: Arc::clone(&self.provisioned_workspace_cleanups),
            handed_over_workspaces: Arc::clone(&self.handed_over_workspaces),
            max_concurrent_tasks: self.max_concurrent_tasks,
            starting_point_provider: Arc::clone(&self.starting_point_provider),
            launch_layer4_build_service: self.launch_layer4_build_service.clone(),
            provider_native_image_launcher: self.provider_native_image_launcher.clone(),
            source_only_delta_applier: self.source_only_delta_applier.clone(),
            remote_rest_task_dispatcher: self.remote_rest_task_dispatcher.clone(),
            handoff_feedback_relay: self.handoff_feedback_relay.clone(),
            admission_db: self.admission_db.clone(),
            contract_preparer: self.contract_preparer.clone(),
            named_sessions: self.named_sessions.clone(),
            remote_rest_handoff_cleanup_sessions: Arc::clone(
                &self.remote_rest_handoff_cleanup_sessions,
            ),
            remote_rest_handoff_cleanup_poll_interval: self
                .remote_rest_handoff_cleanup_poll_interval,
            provisioning_lock: Arc::clone(&self.provisioning_lock),
            agent_executor: Arc::clone(&self.agent_executor),
            task_manager_listener: Arc::clone(&self.task_manager_listener),
            recorder_senders: Arc::clone(&self.recorder_senders),
            boundary_prompts: self.boundary_prompts.clone(),
            prompt_subscribers: self.prompt_subscribers.clone(),
            turn_controls: self.turn_controls.clone(),
            accept_loop_running: Arc::clone(&self.accept_loop_running),
            task_socket_hub: Arc::clone(&self.task_socket_hub),
            task_manager_socket_path: self.task_manager_socket_path.clone(),
            socket_dir: self.socket_dir.clone(),
            runner_supervision: self.runner_supervision.clone(),
            runner_units: self.runner_units,
            daemon_task_manager_socket: self.daemon_task_manager_socket.clone(),
            runner_beats: Arc::clone(&self.runner_beats),
            session_socket_paths: Arc::clone(&self.session_socket_paths),
            recorder_control_attachments: Arc::clone(&self.recorder_control_attachments),
            undelivered_recorder_stops: Arc::clone(&self.undelivered_recorder_stops),
            enable_command_tracing: self.enable_command_tracing,
            command_trace_bridges: Arc::clone(&self.command_trace_bridges),
            shim_event_adapters: Arc::clone(&self.shim_event_adapters),
            recording_version_probes: Arc::clone(&self.recording_version_probes),
            enable_filtered_snapshot_policy: self.enable_filtered_snapshot_policy,
            filtered_snapshot_policies: Arc::clone(&self.filtered_snapshot_policies),
            expected_events_socket_path: self.expected_events_socket_path.clone(),
            agent_env_overrides: self.agent_env_overrides.clone(),
            session_capabilities: self.session_capabilities.clone(),
            session_registration_url: self.session_registration_url.clone(),
            enable_proxy_ahr_tool_bridge: self.enable_proxy_ahr_tool_bridge,
            proxy_tool_event_buffers: Arc::clone(&self.proxy_tool_event_buffers),
            entitlement_source: Arc::clone(&self.entitlement_source),
            local_execution_allowed: self.local_execution_allowed,
            other_peoples_tasks_refusal: self.other_peoples_tasks_refusal.clone(),
            execution_settings: self.execution_settings.clone(),
            session_database_path: self.session_database_path.clone(),
            campaign_telemetry: Arc::clone(&self.campaign_telemetry),
            notification_store: self.notification_store.clone(),
            completion_gate: Arc::clone(&self.completion_gate),
            completion_continuation: self.completion_continuation.clone(),
            #[cfg(test)]
            completion_sweep_test_probe: self.completion_sweep_test_probe.clone(),
        })
    }

    async fn resolve_session_starting_point_launch(
        &self,
        session: &Session,
    ) -> Result<ResolvedStartingPointLaunch> {
        let requested_selector = session_starting_point_selector(session).map(str::to_string);
        let normalized_selector =
            requested_selector.as_deref().map(normalize_starting_point_selector);
        let repo_url = session
            .vcs
            .repo_url
            .as_deref()
            .or_else(|| repo_from_selector(requested_selector.as_deref()));
        let tenant = tenant_context_for_launch(session)?;
        let store = StartingPointStore::new(self.db.pool(), &tenant);

        if let Some(selector) = normalized_selector {
            if !matches!(selector, "auto" | "clean" | "dirty") {
                return resolve_specific_starting_point(&store, selector, session).await;
            }
        }

        let Some(repo_url) = repo_url else {
            return Ok(ResolvedStartingPointLaunch::RepositoryBranch {
                fallback_reason: Some(
                    "starting-point selector did not include a repository; using repository branch"
                        .to_string(),
                ),
            });
        };

        let mut records = store
            .list_by_repo(repo_url)
            .await
            .with_context(|| format!("query starting points for {repo_url}"))?;
        // CVA-AREQ1 (`specs/Cloud-VM-Adapters.md`, operator decision
        // 2026-11-15): automatic selection never picks a cloud VM image,
        // because every launch of one costs money. Only an exact selection
        // (`resolve_specific_starting_point` above) reaches one. The runtime
        // selectors already map no runtime to a cloud image; this keeps the
        // rule independent of how they grow.
        records.retain(|record| !record_is_cloud_vm_image(record));

        let mode = normalized_selector.unwrap_or("auto");
        let selection = match mode {
            "dirty" => {
                if let Some(record) = select_best_image_record(
                    &records,
                    session,
                    StartingPointImageSelectionMode::Dirty,
                ) {
                    Some(record)
                } else if let Some(record) = select_best_source_matching_image_record(
                    &records,
                    session,
                    StartingPointImageSelectionMode::Dirty,
                ) {
                    return dirty_source_only_delta_launch(record, &records, session).await;
                } else if dirty_mode_requires_source_only_delta(session) {
                    return Ok(
                        ResolvedStartingPointLaunch::UnsupportedCrossEnvironmentDirtySourceOnlyDelta {
                            reason: format!(
                                "cross-environment dirty starting point for runtime {:?} requires \
                                 source-only delta launch, but no source-matching dirty image-backed \
                                 starting point is available; legacy filesystem dirty snapshots are \
                                 not portable across execution environments",
                                session.runtime.runtime_type
                            ),
                        },
                    );
                } else {
                    None
                }
            }
            "clean" => select_clean_launch_record(&records, session),
            "auto" => select_auto_launch_record(&records, session),
            _ => None,
        };

        if let Some(record) = selection {
            return launch_from_record(record, session);
        }

        let mut miss_reason = image_backed_miss_reason(mode);
        if matches!(mode, "clean" | "auto") {
            match self.build_layer4_on_launch_miss(&store, session, repo_url, mode).await? {
                LaunchLayer4BuildOutcome::Selected(record) => {
                    return launch_from_record(record.as_ref(), session);
                }
                LaunchLayer4BuildOutcome::Unavailable(reason) => {
                    miss_reason = format!("{miss_reason}; {reason}");
                }
            }
        }

        let selector = match mode {
            "dirty" => "dirty",
            "clean" => "clean",
            _ => {
                return Ok(ResolvedStartingPointLaunch::RepositoryBranch {
                    fallback_reason: Some(miss_reason),
                });
            }
        };

        Ok(ResolvedStartingPointLaunch::FilesystemSnapshot {
            selector: selector.to_string(),
            selected_starting_point_id: None,
            selected_artifact_id: None,
            fallback_reason: Some(format!("{miss_reason}; using filesystem snapshot selector")),
        })
    }

    async fn build_layer4_on_launch_miss(
        &self,
        store: &StartingPointStore,
        session: &Session,
        repo_url: &str,
        mode: &str,
    ) -> Result<LaunchLayer4BuildOutcome> {
        let Some(service) = self.launch_layer4_build_service.as_ref() else {
            return Ok(LaunchLayer4BuildOutcome::Unavailable(
                "launch-time Layer-4 build-on-miss is not configured".to_string(),
            ));
        };
        let Some(key) = launch_layer4_build_key(session, repo_url) else {
            return Ok(LaunchLayer4BuildOutcome::Unavailable(
                "launch-time Layer-4 build-on-miss is not possible because the session has no supported runtime ref"
                    .to_string(),
            ));
        };

        let refresh = service
            .refresh(
                key,
                BranchMaintenancePolicy::default(),
                RefreshTrigger::Manual,
            )
            .await;
        let Some(result) = refresh.status.last_result.as_ref() else {
            return Ok(LaunchLayer4BuildOutcome::Unavailable(
                "launch-time Layer-4 build-on-miss returned no status result".to_string(),
            ));
        };

        match result.outcome {
            BranchMaintenanceOutcome::Built | BranchMaintenanceOutcome::AlreadyCurrent => {
                let records = store
                    .list_by_repo(repo_url)
                    .await
                    .with_context(|| format!("re-query starting points for {repo_url}"))?;
                let selection = match mode {
                    "clean" => select_clean_launch_record(&records, session),
                    "auto" => select_auto_launch_record(&records, session),
                    _ => None,
                };
                if let Some(record) = selection {
                    return Ok(LaunchLayer4BuildOutcome::Selected(Box::new(record.clone())));
                }

                let reported_artifact = result
                    .artifact
                    .as_ref()
                    .map(|artifact| artifact.artifact_identity.as_str())
                    .unwrap_or("<none>");
                Ok(LaunchLayer4BuildOutcome::Unavailable(format!(
                    "launch-time Layer-4 build-on-miss completed but reported artifact {reported_artifact} was not found as a matching active image-backed {mode} starting point after re-query"
                )))
            }
            BranchMaintenanceOutcome::Failed | BranchMaintenanceOutcome::BackingOff => {
                Ok(LaunchLayer4BuildOutcome::Unavailable(format!(
                    "launch-time Layer-4 build-on-miss failed: {}",
                    result.message
                )))
            }
        }
    }

    /// Ensure the task manager socket listener is running to receive recorder connections.
    async fn ensure_task_manager_listener(&self) -> anyhow::Result<()> {
        let mut running = self.accept_loop_running.lock().await;
        if *running {
            info!("Task manager socket listener already running");
            return Ok(());
        }

        let socket_path = self.task_manager_socket_path.clone();
        info!(
            socket_path = %socket_path.display(),
            "Task manager socket: starting listener"
        );
        #[cfg(unix)]
        let _ = std::fs::remove_file(socket_path.clone());
        let listener = IpcListener::bind(&socket_path)?;
        info!(
            socket_path = %socket_path.display(),
            "Task manager socket: listener bound successfully"
        );
        let listener = Arc::new(Mutex::new(listener));

        {
            let mut guard = self.task_manager_listener.lock().await;
            *guard = Some(Arc::clone(&listener));
        }

        *running = true;

        let routes = self.recorder_routes();
        let prompt_subscribers = self.prompt_subscribers.clone();
        let accept_loop_running = Arc::clone(&self.accept_loop_running);
        let session_store = Arc::clone(&self.session_store) as Arc<dyn SessionStore>;
        let listener_root = Arc::clone(&listener);
        // M8c: the durable event-append-store pool so the recorder (gateway)
        // ingest can durably append every executor frame BEFORE acking it.
        let append_pool = self.db.pool().clone();
        // M8c: the gateway-side drop-policy gate config. Default spool marks +
        // the production pause hook (the same runtime-controller pause as the
        // REST `/pause` path). `required_recording = true` so a required-recording
        // frame at the hard mark pauses the session rather than silently dropping
        // it. Counters are surfaced for metrics. A per-connection gate is built
        // inside `handle_recorder_connection`.
        let pause_hook: Arc<dyn RecorderPauseHook> = Arc::new(ExecutorPauseHook {
            db: Arc::clone(&self.db),
            session_store: Arc::clone(&self.session_store) as Arc<dyn SessionStore>,
            recorder_senders: Arc::clone(&self.recorder_senders),
            running_tasks: Arc::clone(&self.running_tasks),
        });
        info!("Task manager socket: accept loop spawned, waiting for connections");
        tokio::spawn(async move {
            loop {
                if !*accept_loop_running.lock().await {
                    info!("Task manager socket: accept loop stopping");
                    break;
                }

                let accept_result = {
                    let mut listener = listener_root.lock().await;
                    listener.accept_with_peer().await
                };
                match accept_result {
                    Ok((stream, peer)) => {
                        info!("Task manager socket: accepted new recorder connection");
                        let routes = routes.clone();
                        let prompt_subscribers = prompt_subscribers.clone();
                        let store = Arc::clone(&session_store);
                        let append_pool = append_pool.clone();
                        let spool_policy = RecorderSpoolPolicy {
                            marks: ah_local_db::SpoolMarks::default(),
                            required_recording: true,
                            counters: Arc::new(ah_local_db::SpoolCounters::default()),
                            pause_hook: Some(Arc::clone(&pause_hook)),
                        };
                        tokio::spawn(async move {
                            if let Err(e) = handle_recorder_connection(
                                stream,
                                peer,
                                routes,
                                prompt_subscribers,
                                store,
                                Some(append_pool),
                                Some(spool_policy),
                            )
                            .await
                            {
                                error!("Recorder connection handling failed: {}", e);
                            }
                        });
                    }
                    Err(e) => {
                        error!("Task manager socket accept error: {}", e);
                    }
                }
            }
        });

        Ok(())
    }

    /// Resolve the session socket path created for the given session, if any.
    pub async fn session_socket_path(&self, session_id: &str) -> Option<PathBuf> {
        self.session_socket_paths.lock().await.get(session_id).cloned()
    }

    /// Remove and unlink the session socket path when a task finishes.
    async fn cleanup_session_socket(&self, session_id: &str) {
        let path = {
            let mut guard = self.session_socket_paths.lock().await;
            guard.remove(session_id)
        };
        if let Some(_path) = path {
            #[cfg(unix)]
            let _ = std::fs::remove_file(&_path);
        }
        // A prompt too large for argv was written next to the session's child
        // sockets (`large_prompt_file`); it quotes whatever the prompt quoted
        // (a review's whole diff), so it does not outlive the session.
        let _ =
            std::fs::remove_file(rest_child_socket_dir(session_id).join(LARGE_PROMPT_FILE_NAME));
        // The session's Extension MCP configuration (`session_extension_mcp_config`)
        // names its Extensions' servers; it goes with the agent process, a park
        // included, and a relaunch rebuilds it from the stored request.
        let _ = std::fs::remove_file(
            rest_child_socket_dir(session_id).join(EXTENSION_MCP_CONFIG_FILE_NAME),
        );
    }

    /// Reserve one complete resume recipe before any filesystem allocation.
    /// The returned guard removes the reservation on normal return, failure,
    /// or future cancellation.
    pub async fn reserve_resumed_task(
        &self,
        session_id: &str,
    ) -> anyhow::Result<crate::dependencies::ResumeTaskReservation> {
        self.ensure_local_execution_allowed(session_id)?;
        {
            let mut resuming = self
                .resuming_tasks
                .lock()
                .map_err(|_| anyhow::anyhow!("resumed-task reservation state is poisoned"))?;
            if !resuming.insert(session_id.to_string()) {
                anyhow::bail!("refusing duplicate resume recipe for session {session_id}");
            }
        }

        let reservations = Arc::clone(&self.resuming_tasks);
        let reserved_session_id = session_id.to_string();
        let reservation = crate::dependencies::ResumeTaskReservation::new(move || {
            if let Ok(mut resuming) = reservations.lock() {
                resuming.remove(&reserved_session_id);
            }
        });
        // Before the recipe copies the session's workspace.
        if let Some(stored) = self.session_store.get_session(session_id).await? {
            self.refuse_session_leaving_repositories_out(&stored.session).await?;
        }
        // A launch that has finished stays listed until the once-a-second
        // sweep (`cleanup_completed_tasks`) joins and removes it, while the
        // session already reads its end. A follow-up's resume waits for that
        // removal instead of reading the launch as running (Note 764,
        // finding (2)); a launch that still runs refuses it.
        let deadline = tokio::time::Instant::now() + FINISHED_LAUNCH_SWEEP_WAIT;
        loop {
            let finished = match self.running_tasks.read().await.get(session_id) {
                None => break,
                Some(launch) => launch.is_finished(),
            };
            if !finished || tokio::time::Instant::now() >= deadline {
                anyhow::bail!("refusing resume recipe for already-running session {session_id}");
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        Ok(reservation)
    }

    async fn acquire_resumed_launch_slot(
        &self,
        session_id: &str,
    ) -> anyhow::Result<tokio::sync::RwLockWriteGuard<'_, HashMap<String, AgentProcessHandle>>>
    {
        let running_tasks = self.running_tasks.write().await;
        if running_tasks.contains_key(session_id) {
            anyhow::bail!("refusing duplicate resumed runtime for session {session_id}");
        }
        Ok(running_tasks)
    }

    async fn cleanup_provider_native_image_launch(&self, session_id: &str) -> Result<bool> {
        let Some(launcher) = self.provider_native_image_launcher.as_ref() else {
            return Ok(false);
        };

        let removed = launcher.cleanup_image_launch(session_id).await.with_context(|| {
            format!("cleanup provider-native image launch for session '{session_id}'")
        })?;
        if removed {
            info!(
                session_id = %session_id,
                "Cleaned up provider-native image launch"
            );
        } else {
            debug!(
                session_id = %session_id,
                "No provider-native image launch retained for cleanup"
            );
        }
        Ok(removed)
    }

    async fn try_mark_remote_rest_handoff_cleanup_pending(&self, session_id: &str) -> bool {
        self.remote_rest_handoff_cleanup_sessions
            .write()
            .await
            .insert(session_id.to_string())
    }

    async fn clear_remote_rest_handoff_cleanup_pending(&self, session_id: &str) {
        self.remote_rest_handoff_cleanup_sessions.write().await.remove(session_id);
    }

    #[cfg(test)]
    async fn has_remote_rest_handoff_cleanup_pending(&self, session_id: &str) -> bool {
        self.remote_rest_handoff_cleanup_sessions.read().await.contains(session_id)
    }

    async fn cleanup_provider_native_image_launch_unless_remote_handoff_pending(
        &self,
        session_id: &str,
    ) -> Result<bool> {
        if self.remote_rest_handoff_cleanup_sessions.read().await.contains(session_id) {
            debug!(
                session_id = %session_id,
                "Deferring provider-native image launch cleanup while remote REST handoff cleanup is pending"
            );
            return Ok(false);
        }

        self.cleanup_provider_native_image_launch(session_id).await
    }

    async fn cleanup_completed_remote_rest_handoff_launch(
        &self,
        source_session_id: &str,
        target_rest_url: &str,
        remote_task_id: &str,
        remote_session_ids: &[String],
    ) -> Result<bool> {
        let removed = self.cleanup_provider_native_image_launch(source_session_id).await?;
        if !removed {
            debug!(
                session_id = %source_session_id,
                target_rest_url = %target_rest_url,
                remote_task_id = %remote_task_id,
                remote_session_count = remote_session_ids.len(),
                "Provider-native launch cleanup did not remove a launch; retaining remote REST handoff cleanup monitor for retry"
            );
            return Ok(false);
        }

        self.record_remote_rest_handoff_cleanup_completed(
            source_session_id,
            target_rest_url,
            remote_task_id,
            remote_session_ids,
        )
        .await?;
        Ok(true)
    }

    async fn start_remote_rest_handoff_cleanup_monitor(
        &self,
        session_id: &str,
        target_rest_url: String,
        remote_task_id: String,
        remote_session_ids: Vec<String>,
        remote_status: SessionStatus,
    ) -> bool {
        let source_session_id = session_id.to_string();

        if remote_session_ids.is_empty() {
            if is_terminal_remote_rest_session_status(&remote_status) {
                if !self.try_mark_remote_rest_handoff_cleanup_pending(&source_session_id).await {
                    debug!(
                        session_id = %source_session_id,
                        target_rest_url = %target_rest_url,
                        remote_task_id = %remote_task_id,
                        "Remote REST handoff cleanup is already pending"
                    );
                    return false;
                }

                let executor = self.clone_for_background_task();
                let poll_interval = self.remote_rest_handoff_cleanup_poll_interval;
                tokio::spawn(async move {
                    Self::monitor_terminal_remote_rest_handoff_cleanup(
                        executor,
                        source_session_id,
                        target_rest_url,
                        remote_task_id,
                        remote_session_ids,
                        poll_interval,
                    )
                    .await;
                });
            } else {
                if !self.try_mark_remote_rest_handoff_cleanup_pending(&source_session_id).await {
                    debug!(
                        session_id = %source_session_id,
                        target_rest_url = %target_rest_url,
                        remote_task_id = %remote_task_id,
                        "Remote REST handoff cleanup is already pending"
                    );
                    return false;
                }
                warn!(
                    session_id = %source_session_id,
                    target_rest_url = %target_rest_url,
                    remote_task_id = %remote_task_id,
                    remote_status = %remote_status,
                    "Remote REST handoff returned no remote session IDs and is not terminal; retaining provider-native launch because cleanup cannot be monitored"
                );
            }
            return true;
        }

        if !self.try_mark_remote_rest_handoff_cleanup_pending(&source_session_id).await {
            debug!(
                session_id = %source_session_id,
                target_rest_url = %target_rest_url,
                remote_task_id = %remote_task_id,
                remote_session_count = remote_session_ids.len(),
                "Remote REST handoff cleanup monitor is already pending"
            );
            return false;
        }

        let executor = self.clone_for_background_task();
        let Some(dispatcher) = self.remote_rest_task_dispatcher.clone() else {
            warn!(
                session_id = %source_session_id,
                target_rest_url = %target_rest_url,
                remote_task_id = %remote_task_id,
                remote_session_count = remote_session_ids.len(),
                "Remote REST handoff cleanup monitor cannot start without a dispatcher; retaining provider-native launch"
            );
            return true;
        };

        let poll_interval = self.remote_rest_handoff_cleanup_poll_interval;
        tokio::spawn(async move {
            Self::monitor_remote_rest_handoff_cleanup(
                executor,
                dispatcher,
                source_session_id,
                target_rest_url,
                remote_task_id,
                remote_session_ids,
                poll_interval,
            )
            .await;
        });
        true
    }

    async fn monitor_terminal_remote_rest_handoff_cleanup(
        executor: Arc<Self>,
        source_session_id: String,
        target_rest_url: String,
        remote_task_id: String,
        remote_session_ids: Vec<String>,
        poll_interval: Duration,
    ) {
        loop {
            match executor
                .cleanup_completed_remote_rest_handoff_launch(
                    &source_session_id,
                    &target_rest_url,
                    &remote_task_id,
                    &remote_session_ids,
                )
                .await
            {
                Ok(true) => {
                    executor.clear_remote_rest_handoff_cleanup_pending(&source_session_id).await;
                    break;
                }
                Ok(false) => {
                    debug!(
                        session_id = %source_session_id,
                        target_rest_url = %target_rest_url,
                        remote_task_id = %remote_task_id,
                        remote_session_count = remote_session_ids.len(),
                        "Provider-native launch cleanup did not remove a launch; retaining terminal remote REST handoff cleanup monitor for retry"
                    );
                }
                Err(error) => {
                    warn!(
                        session_id = %source_session_id,
                        target_rest_url = %target_rest_url,
                        remote_task_id = %remote_task_id,
                        remote_session_count = remote_session_ids.len(),
                        error = %error,
                        "Failed to clean up provider-native launch after terminal remote REST sessions; retrying"
                    );
                }
            }

            sleep(poll_interval).await;
        }
    }

    async fn monitor_remote_rest_handoff_cleanup(
        executor: Arc<Self>,
        dispatcher: Arc<dyn RemoteRestTaskDispatcher>,
        source_session_id: String,
        target_rest_url: String,
        remote_task_id: String,
        remote_session_ids: Vec<String>,
        poll_interval: Duration,
    ) {
        let mut status_read_failure_warned = false;

        loop {
            // Relay first: a question the remote agent raised reaches the user
            // on every poll, whatever the remote sessions' status turns out to
            // be.
            executor
                .relay_handoff_feedback(
                    dispatcher.as_ref(),
                    &source_session_id,
                    &target_rest_url,
                    &remote_task_id,
                )
                .await;
            let mut all_terminal = true;
            let mut status_read_failed = false;

            for remote_session_id in &remote_session_ids {
                match dispatcher.get_session_status(&target_rest_url, remote_session_id).await {
                    Ok(status) if is_terminal_remote_rest_session_status(&status) => {
                        debug!(
                            session_id = %source_session_id,
                            target_rest_url = %target_rest_url,
                            remote_task_id = %remote_task_id,
                            remote_session_id = %remote_session_id,
                            remote_status = %status,
                            "Observed terminal remote REST session for retained launch cleanup monitor"
                        );
                    }
                    Ok(status) => {
                        all_terminal = false;
                        debug!(
                            session_id = %source_session_id,
                            target_rest_url = %target_rest_url,
                            remote_task_id = %remote_task_id,
                            remote_session_id = %remote_session_id,
                            remote_status = %status,
                            "Remote REST session is still non-terminal; retaining provider-native launch"
                        );
                    }
                    Err(error) => {
                        all_terminal = false;
                        status_read_failed = true;
                        if status_read_failure_warned {
                            debug!(
                                session_id = %source_session_id,
                                target_rest_url = %target_rest_url,
                                remote_task_id = %remote_task_id,
                                remote_session_id = %remote_session_id,
                                error = %error,
                                "Remote REST session status read is still failing; retaining provider-native launch and retrying"
                            );
                        } else {
                            warn!(
                                session_id = %source_session_id,
                                target_rest_url = %target_rest_url,
                                remote_task_id = %remote_task_id,
                                remote_session_id = %remote_session_id,
                                error = %error,
                                "Failed to read remote REST session status; retaining provider-native launch and retrying"
                            );
                            status_read_failure_warned = true;
                        }
                        break;
                    }
                }
            }

            if !status_read_failed {
                status_read_failure_warned = false;
            }

            if all_terminal && !status_read_failed {
                // A final pass after the sessions ended, so a request the agent
                // withdrew on its way out is retracted here too.
                executor
                    .relay_handoff_feedback(
                        dispatcher.as_ref(),
                        &source_session_id,
                        &target_rest_url,
                        &remote_task_id,
                    )
                    .await;
                match executor
                    .cleanup_completed_remote_rest_handoff_launch(
                        &source_session_id,
                        &target_rest_url,
                        &remote_task_id,
                        &remote_session_ids,
                    )
                    .await
                {
                    Ok(true) => {
                        executor
                            .clear_remote_rest_handoff_cleanup_pending(&source_session_id)
                            .await;
                        break;
                    }
                    Ok(false) => {}
                    Err(error) => {
                        warn!(
                            session_id = %source_session_id,
                            target_rest_url = %target_rest_url,
                            remote_task_id = %remote_task_id,
                            error = %error,
                            "Failed to clean up provider-native launch after terminal remote REST sessions; retrying"
                        );
                    }
                }
            }

            sleep(poll_interval).await;
        }
    }

    async fn record_remote_rest_handoff_cleanup_completed(
        &self,
        source_session_id: &str,
        target_rest_url: &str,
        remote_task_id: &str,
        remote_session_ids: &[String],
    ) -> Result<()> {
        let timestamp = chrono::Utc::now().timestamp_millis() as u64;
        let payload = serde_json::json!({
            "targetRestUrl": target_rest_url,
            "remoteTaskId": remote_task_id,
            "remoteSessionIds": remote_session_ids,
        });
        self.session_store
            .add_session_event(
                source_session_id,
                SessionEvent::delegation(
                    REMOTE_REST_HANDOFF_CLEANUP_COMPLETED_KIND.to_string(),
                    Some(
                        "Cleaned up provider-native launch after remote REST handoff completion"
                            .to_string(),
                    ),
                    0,
                    remote_session_ids.len() as u32,
                    Some(payload.to_string()),
                    timestamp,
                ),
            )
            .await?;
        debug!(
            session_id = %source_session_id,
            target_rest_url = %target_rest_url,
            remote_task_id = %remote_task_id,
            remote_session_count = remote_session_ids.len(),
            "Recorded remote REST handoff cleanup completion"
        );
        Ok(())
    }

    pub(crate) async fn reconcile_remote_rest_handoff_cleanup_monitors(&self) -> Result<usize> {
        let filter = ah_rest_api_contract::FilterQuery {
            status: Some(SessionStatus::Completed.to_string()),
            agent: None,
            project_id: None,
            org_id: None,
            task_id: None,
            ..Default::default()
        };
        let sessions = self.session_store.list_sessions(&filter).await?;
        let mut restarted = 0usize;

        for session in sessions {
            if self.remote_rest_handoff_cleanup_sessions.read().await.contains(&session.id) {
                continue;
            }

            let events = self.session_store.get_session_events(&session.id).await?;
            if remote_rest_handoff_cleanup_completed(&events) {
                continue;
            }
            let Some(record) = latest_remote_rest_handoff_cleanup_record(&session.id, &events)
            else {
                continue;
            };

            debug!(
                session_id = %record.source_session_id,
                target_rest_url = %record.target_rest_url,
                remote_task_id = %record.remote_task_id,
                remote_session_count = record.remote_session_ids.len(),
                "Reconciled pending remote REST handoff cleanup monitor from session events"
            );
            if self
                .start_remote_rest_handoff_cleanup_monitor(
                    &record.source_session_id,
                    record.target_rest_url,
                    record.remote_task_id,
                    record.remote_session_ids,
                    record.remote_status,
                )
                .await
            {
                restarted += 1;
            }
        }

        Ok(restarted)
    }

    // Only wired on Unix: the callers pass `libc::SIGCONT` / `libc::SIGTERM`
    // and are themselves gated to `#[cfg(unix)]`.
    #[cfg(unix)]
    async fn send_runtime_signal(&self, session_id: &str, signal: u32) -> anyhow::Result<bool> {
        let sender = {
            let guard = self.recorder_senders.lock().await;
            guard.get(session_id).cloned()
        };

        let Some(sender) = sender else {
            return Ok(false);
        };

        sender
            .send(TaskManagerMessage::Signal(signal))
            .map_err(|e| anyhow::anyhow!("failed to send signal {signal} to {session_id}: {e}"))?;
        Ok(true)
    }

    /// Ask `session_id`'s recorder to stop its agent
    /// (`TaskManagerMessage::Signal(SIGTERM)`), which it reads as a stop
    /// request whatever the number.
    ///
    /// A recorder whose control connection is not attached yet (a recorder
    /// that started the daemon itself is still connecting, with backoff, when
    /// its agent already runs) or has just closed (it is reconnecting) is
    /// still asked: the stop is kept and delivered when its connection
    /// attaches ([`Self::attach_recorder_control`]). Without that, the stop
    /// settled the row and nothing stopped the agent on a host where the
    /// daemon cannot signal the launch's process group itself
    /// (`specs/Session-Activity-States.md` § How an execution ends, decision
    /// 1: the stop reaches the recorder over its task-manager connection).
    #[cfg(unix)]
    async fn send_stop_to_recorder(&self, session_id: &str) {
        let senders = self.recorder_senders.lock().await;
        let delivered = senders.get(session_id).is_some_and(|sender| {
            sender.send(TaskManagerMessage::Signal(libc::SIGTERM as u32)).is_ok()
        });
        if !delivered {
            // Under the senders lock: an attach either registered its sender
            // before this (and was sent the stop above) or reads this entry
            // after registering.
            self.keep_undelivered_stop(session_id).await;
            debug!(
                %session_id,
                "no recorder control connection is attached; the stop is delivered when it attaches"
            );
        }
        drop(senders);
    }

    /// Deliver a stop [`Self::send_stop_to_recorder`] kept for `session_id`
    /// to the recorder control connection `sender` that just attached, if the
    /// stop is still the execution's that `sender` belongs to: the row still
    /// holds it (`stopping`, `stopped` or `cancelled`), and no resume has
    /// recorded its start since the stop was made ([`KeptRecorderStop`]). A
    /// row that reads anything else, or a resume recorded since, means the
    /// connection belongs to a new execution, which nobody asked to stop.
    #[cfg(unix)]
    async fn deliver_undelivered_stop(
        &self,
        session_id: &str,
        sender: &mpsc::UnboundedSender<TaskManagerMessage>,
    ) {
        let Some(kept) = self.undelivered_recorder_stops.lock().await.remove(session_id) else {
            return;
        };
        if kept.made_at.elapsed() > UNDELIVERED_RECORDER_STOP_TTL {
            debug!(%session_id, "a kept stop outlived its bound; it is dropped");
            return;
        }
        let status = match self.session_store.get_session(session_id).await {
            Ok(Some(session)) => session.session.status,
            Ok(None) => return,
            Err(error) => {
                warn!(%session_id, %error, "could not read the row of a stop kept for its recorder");
                return;
            }
        };
        if !matches!(
            status,
            SessionStatus::Stopping | SessionStatus::Stopped | SessionStatus::Cancelled
        ) {
            debug!(%session_id, ?status, "the session was resumed; its kept stop is dropped");
            return;
        }
        // The row is not enough: a resume whose recorder attaches before the
        // resume writes the row finds it still `stopped`. Its start is in the
        // log already (every resume records one before it runs).
        match self.session_store.get_session_events(session_id).await {
            Ok(events) => {
                if events
                    .iter()
                    .any(|event| records_a_resume(event) && event.timestamp() >= kept.made_at_ms)
                {
                    debug!(
                        %session_id,
                        "a resume was recorded after the stop; its kept stop is dropped"
                    );
                    return;
                }
            }
            Err(error) => {
                // Which execution the connection belongs to cannot be told,
                // so it is not stopped: a stop reaches only the execution it
                // was made for.
                warn!(
                    %session_id,
                    %error,
                    "could not read the log of a session with a stop kept for its recorder; the \
                     stop is dropped"
                );
                return;
            }
        }
        if sender.send(TaskManagerMessage::Signal(libc::SIGTERM as u32)).is_err() {
            // Closed again already: keep the stop, with its original time,
            // for its next attach.
            self.undelivered_recorder_stops
                .lock()
                .await
                .insert(session_id.to_string(), kept);
        }
    }

    /// Keep a stop [`Self::send_stop_to_recorder`] could not deliver, and
    /// drop every kept stop older than [`UNDELIVERED_RECORDER_STOP_TTL`], so
    /// the map holds at most the stops of one such interval however many
    /// recorders never attach.
    #[cfg(unix)]
    async fn keep_undelivered_stop(&self, session_id: &str) {
        let mut kept = self.undelivered_recorder_stops.lock().await;
        kept.retain(|_, stop| stop.made_at.elapsed() <= UNDELIVERED_RECORDER_STOP_TTL);
        kept.insert(session_id.to_string(), KeptRecorderStop::now());
    }

    async fn transition_session_status(
        &self,
        session_id: &str,
        status: SessionStatus,
        ended_at: Option<chrono::DateTime<chrono::Utc>>,
    ) -> anyhow::Result<()> {
        if let Some(mut session) = self.session_store.get_session(session_id).await? {
            session.session.status = status;
            if let Some(ended_at) = ended_at {
                session.session.ended_at = Some(ended_at);
            }
            self.session_store.update_session(session_id, &session).await?;
        }
        Ok(())
    }

    /// Park a session until its account's rate/usage limit resets (`RAR5`,
    /// [`crate::dependencies::TaskController::park_task`]): retire the agent
    /// process this executor owns — unlike [`Self::stop_task`], without
    /// releasing the provisioned workspace or the session's snapshots, which
    /// the resume continuation forks from — and leave the session `Paused`
    /// (`Dormant`). A session launched outside this executor (a CLI launch in
    /// the user's terminal) is not signalled: its agent already ended the
    /// parked turn and stays attached, and the wake-up delivers the
    /// continuation into that live process
    /// ([`Self::agent_process_ownership`]) rather than launching another.
    pub async fn park_task(&self, session_id: &str) -> anyhow::Result<bool> {
        let Some(session) = self.session_store.get_session(session_id).await? else {
            return Ok(false);
        };
        if session.session.status.is_terminal() {
            return Ok(false);
        }
        let daemon_owned = self.retire_owned_agent_process(session_id).await?;
        if !matches!(session.session.status, SessionStatus::Paused) {
            self.transition_session_status(session_id, SessionStatus::Paused, None).await?;
        }
        Ok(daemon_owned)
    }

    /// Retire the agent process of a session paused by budget
    /// ([`crate::dependencies::TaskController::retire_agent_process`]): as
    /// [`Self::park_task`] retires it, keeping the workspace, snapshots and
    /// history, but writing no status, so the session stays
    /// `paused_by_budget` and an approval resumes it through the dormant
    /// continuation. A process this executor did not launch is not signalled,
    /// and neither is the process of a session no longer paused by budget (an
    /// approval resumed it into that process).
    pub async fn retire_agent_process(&self, session_id: &str) -> anyhow::Result<bool> {
        let Some(session) = self.session_store.get_session(session_id).await? else {
            return Ok(false);
        };
        if session.session.status != SessionStatus::PausedByBudget {
            return Ok(false);
        }
        self.retire_owned_agent_process(session_id).await
    }

    /// Retire the agent process this executor runs for `session_id`, if it
    /// runs one, and report whether it did. As in `stop_task`, a retirement
    /// is deliberate, so the recorder is told over its task-manager
    /// connection before its process is retired, and does not read the
    /// retirement as a lost execution.
    async fn retire_owned_agent_process(&self, session_id: &str) -> anyhow::Result<bool> {
        let daemon_owned = self.running_tasks.read().await.contains_key(session_id);
        if daemon_owned {
            #[cfg(unix)]
            self.send_stop_to_recorder(session_id).await;
            retire_registered_agent_process(session_id, &self.running_tasks).await?;
            self.cleanup_session_socket(session_id).await;
        }
        Ok(daemon_owned)
    }

    /// Who runs `session_id`'s agent process
    /// ([`crate::dependencies::TaskController::agent_process_ownership`]): this
    /// executor when it holds the process, an external launcher (a CLI launch
    /// in the user's terminal) when one is attached through a registered
    /// structured-prompt subscriber or a live recorder control connection,
    /// and nobody otherwise.
    pub async fn agent_process_ownership(
        &self,
        session_id: &str,
    ) -> crate::dependencies::AgentProcessOwnership {
        use crate::dependencies::AgentProcessOwnership;
        if self.running_tasks.read().await.contains_key(session_id) {
            return AgentProcessOwnership::DaemonManaged;
        }
        if self.prompt_subscribers.is_ready(session_id).await {
            return AgentProcessOwnership::External;
        }
        let recorder_attached = self
            .recorder_senders
            .lock()
            .await
            .get(session_id)
            .is_some_and(|sender| !sender.is_closed());
        if recorder_attached {
            AgentProcessOwnership::External
        } else {
            AgentProcessOwnership::NotRunning
        }
    }

    /// How many sessions this executor launched whose agent process is still
    /// running. An owner that has finished (or panicked) stays registered
    /// until the completion sweep or an explicit stop claims it, so being
    /// registered is not enough; its task must not have finished.
    pub async fn running_session_count(&self) -> usize {
        self.running_tasks
            .read()
            .await
            .values()
            .filter(|handle| !handle.is_finished())
            .count()
    }

    /// Pause a running task through the runtime controller boundary.
    pub async fn pause_task(&self, session_id: &str) -> anyhow::Result<()> {
        pause_session_core(
            Arc::clone(&self.db),
            Arc::clone(&self.session_store) as Arc<dyn SessionStore>,
            Arc::clone(&self.recorder_senders),
            Arc::clone(&self.running_tasks),
            session_id,
        )
        .await
    }

    /// Resume a paused task through the runtime controller boundary.
    pub async fn resume_task(&self, session_id: &str) -> anyhow::Result<()> {
        let Some(session) = self.session_store.get_session(session_id).await? else {
            return Ok(());
        };

        // A terminal session is not resumable, and neither is one already
        // running. `Finished` counts as terminal here on purpose: its agent
        // has exited, and resuming it would relaunch an agent over a workspace
        // the run is still holding for teardown.
        if session.session.status.is_terminal()
            || matches!(session.session.status, SessionStatus::Running)
        {
            return Ok(());
        }

        // Before anything of the session runs again.
        self.refuse_session_leaving_repositories_out(&session.session).await?;

        // A supervised session this daemon launched or adopted resumes by
        // undoing the mechanism its pause used (thawing its session cgroup,
        // or `SIGCONT` to its process tree), and is `running` only once the
        // controller observed the tree running again (`session_freeze`). The
        // check comes first so a refusal leaves the session's state as it
        // was.
        if session_freeze::control_session_tree(
            &self.db,
            &session.session,
            session_freeze::SessionTreeControl::Resume,
        )
        .await?
        .is_some()
        {
            self.transition_session_status(session_id, SessionStatus::Running, None).await?;
            return Ok(());
        }

        // FHA-M8 (G1): the replica that relaunches a session owns it, as the
        // one that claims a queued session does. (A supervised session thawed
        // above is this daemon's own already.) Taken before the status
        // moves, so no replica starting meanwhile sees the session resuming
        // without an owner and adopts it.
        self.session_store.take_ownership(session_id).await?;
        self.transition_session_status(session_id, SessionStatus::Resuming, None)
            .await?;

        #[cfg(unix)]
        {
            let has_running_task = self.running_tasks.read().await.contains_key(session_id);
            let runtime_signalled =
                self.send_runtime_signal(session_id, libc::SIGCONT as u32).await?;
            if has_running_task && !runtime_signalled {
                anyhow::bail!(
                    "runtime controller is not connected for paused session {session_id}"
                );
            }
        }

        self.transition_session_status(session_id, SessionStatus::Running, None).await?;
        Ok(())
    }

    /// The session's own LLM provider (`llmProvider`), applied to a launch's
    /// environment and command line: its endpoint and credential in the
    /// agent's environment (`configure_llm_provider_env_vars`) and `--llm-api`
    /// so the launcher does not resolve stored credentials instead. Used by the
    /// first launch (`start_task_inner`) and by every relaunch
    /// (`resumed_launch_inputs`): before the relaunch used it too, a session
    /// woken from `Dormant` started its agent without the provider its task
    /// named, so an agent with no stored login of its own refused to start.
    fn apply_session_llm_provider(
        &self,
        session_id: &str,
        session: &Session,
        env_vars: &mut Vec<(String, String)>,
        extra_cli_args: &mut Vec<String>,
    ) -> anyhow::Result<()> {
        let request_capture_active = env_vars.iter().any(|(key, value)| {
            key == ah_agents::request_capture::REQUEST_CAPTURE_ENV
                && ah_agents::request_capture::RequestCaptureSetting::from_value(Some(value))
                    == ah_agents::request_capture::RequestCaptureSetting::Required
        });
        let skip_llm_api_base_url_override =
            request_capture_active && session.agent.agent.software == AgentSoftware::CursorCli;
        if let Some(ref llm_provider) = session.llm_provider {
            let released = configure_llm_provider_env_vars(
                &session.agent.agent.software,
                llm_provider,
                env_vars,
            )?;
            // A credential is now in the agent's environment.
            if released {
                self.side_effects.record(crate::side_effects::SideEffect::TokenRelease);
            }
            if skip_llm_api_base_url_override {
                info!(
                    session_id = %session_id,
                    "Cursor + transparent request capture: skipping --llm-api base-URL \
                     override (agent reaches the backend via connect-redirect MITM, not a \
                     base URL; --llm-api would set CURSOR_API_ENDPOINT to the mock and break \
                     cursor's native auth)"
                );
            } else {
                // Pass --llm-api so the launcher skips stored credential resolution
                // (see `should_skip_stored_credentials_for_custom_llm_api` in
                // crates/ah-cli/src/agent/start.rs). Without this, `ah <agent>` would
                // try to load the user's registry account (e.g. ~/Library/Application
                // Support/agent-harbor/credentials/keys/<account>/<agent>.json) and
                // fail when the user's environment is unrelated to the REST session.
                // Fallback families do not yet have a complete second-stage
                // environment contract. Preserve their configured key in argv
                // instead of silently replacing it with AgentStart's
                // custom-endpoint placeholder. Complete families keep it out
                // of argv. Diagnostics redact both supported CLI spellings;
                // the compatibility branch can disappear as each family gains
                // an explicit provider contract.
                append_rest_provider_cli_args(
                    &session.agent.agent.software,
                    llm_provider,
                    extra_cli_args,
                );
                info!(
                    session_id = %session_id,
                    base_url = %llm_provider.base_url,
                    "Configured LLM provider environment variables for agent"
                );
            }
        }

        Ok(())
    }

    /// The agent, environment and command line a dormant-session relaunch
    /// runs with.
    ///
    /// A relaunch is a launch: a session of a task that declared a launch
    /// envelope gets the envelope's flags for its slot and the credential
    /// scrub exactly as its first launch did (`task_launch_context` and
    /// `envelope_launch`, the functions `start_task_inner` uses), and is
    /// refused the same way — an unreadable envelope, or a slot the envelope
    /// does not declare, is an error, never a relaunch with the defaults. The
    /// envelope's launcher flags go before the `--` that hands the rest of the
    /// command line to the native agent.
    async fn resumed_launch_inputs(
        &self,
        session_id: &str,
        launch_config: &ah_core::AgentLaunchConfig,
    ) -> anyhow::Result<ResumedLaunchInputs> {
        let agent_type = resumed_agent_cli_name(&launch_config.agent_type)?.to_string();
        let mut session = self.session_store.get_session(session_id).await?.with_context(|| {
            format!("refusing to relaunch session {session_id}: it has no session record")
        })?;
        let launch_context = self
            .context_for_launch(
                &mut session.session,
                launch_config.resume_identifier.as_deref(),
            )
            .await
            .with_context(|| {
                format!("refusing to relaunch session {session_id} other than as its task declared")
            })?;

        let mut env_vars = self.agent_env_overrides.clone();
        apply_resume_launch_env(&mut env_vars, launch_config);
        // A relaunch resumes the session's trace (see `session_trace_env`)
        // and its telemetry (M4).
        env_vars
            .extend(self.session_trace_env(session_id, &session.session.parent_session_ids).await);
        // The relaunch resolves the configuration its task launched with, and
        // its launcher is handed the same inputs (CKS-M2).
        let task_config = self.launched_task_config(session_id, &session).await?;
        let launch_dir = rest_child_socket_dir(session_id);
        ensure_private_dir(&launch_dir).with_context(|| {
            format!("prepare the private launch directory for session {session_id}")
        })?;
        let task_config_file =
            crate::task_config::write_task_config_file(&launch_dir, &task_config)
                .with_context(|| format!("refusing to relaunch session {session_id}"))?;
        push_task_config_env(&mut env_vars, &task_config_file);
        let telemetry = self.session_telemetry_env(&session.session, &task_config).await;
        env_vars.extend(telemetry.set);
        env_vars.push(("AH_TASK_MANAGER_DIRECT_SOCKET".to_string(), "1".to_string()));

        let mut envelope =
            envelope_launch(launch_context.plan.as_ref(), &agent_type, &mut env_vars);
        envelope.env_remove.extend(telemetry.remove);
        envelope.env_remove.extend(inherited_permission_vars());
        // M7d: as on the first launch, the launcher brokers only the
        // connectors this server names below, never ones this process
        // inherited (`push_handed_off_connectors_env`).
        envelope
            .env_remove
            .push(ah_extensions::gateway_launch::HANDED_OFF_CONNECTORS_ENV.to_string());
        // The relaunch runs under the same sandbox and tool allow-list as the
        // first launch (`start_task_inner`); before the sandbox flags were
        // rendered here too, a relaunched direct-launcher session kept the
        // `--no-sandbox` baseline and ran on the host.
        let mut extra_cli_args = sandbox_extra_cli_args_for_session(&session.session)?;
        extra_cli_args.extend(envelope.args);
        extra_cli_args.extend(allowed_tools_cli_args(&session.session));
        extra_cli_args.extend(account_choice_cli_args(&session.session).with_context(|| {
            format!("refusing to relaunch session {session_id} other than as its task declared")
        })?);
        // A baseline conversation's session is never relaunched: this relaunch
        // is a plain native `--resume` with no `--manager-feed`, so the proxy
        // would run no feed stage and the journal's feed turns would reach the
        // model. The Manager host starts a new process of the conversation
        // through a new launch instead.
        if ah_domain_types::manager_feed_launch::ManagerFeedLaunch::from_settings(
            &session.session.agent.settings,
        )
        .with_context(|| format!("refusing to relaunch session {session_id}"))?
        .is_some()
        {
            anyhow::bail!(
                "refusing to relaunch session {session_id}: it carries settings.managerFeed, \
                 and a relaunch would run its baseline conversation without the feed stage"
            );
        }
        // The task's Extensions reach the relaunched agent as on its first
        // launch: their MCP configuration is rebuilt from the request stored with
        // the session (`stored_task_extensions_request`), because the file the first
        // launch wrote does not survive a park (`cleanup_session_socket`) or a
        // server restart. A request that cannot be read, or Extensions that can
        // no longer be resolved or materialized, refuse the relaunch.
        let plan = launch_context.plan.as_ref();
        let asked_about = self
            .refuse_third_party_extensions(
                session_id,
                &session,
                &task_config,
                plan,
                Some(LaunchFolder {
                    folder: &launch_config.workspace_path,
                    not_its_own: [
                        Some(session.session.workspace.mount_path.as_str()),
                        launch_context.task_workspace.as_deref(),
                    ],
                }),
            )
            .await?;
        let mut handed_off_connectors = Vec::new();
        if let Some(extensions_request) = stored_task_extensions_request(&session, session_id)? {
            let (mcp_config, handed_off) = self
                .consume_task_extras(
                    session_id,
                    &session,
                    Some(&launch_config.workspace_path),
                    &task_config,
                    &extensions_request,
                )
                .await
                .with_context(|| format!("refusing to relaunch session {session_id}"))?;
            if let Some(mcp_config) = mcp_config {
                extra_cli_args.push("--mcp-config".to_string());
                extra_cli_args.push(mcp_config.to_string_lossy().into_owned());
            }
            handed_off_connectors = handed_off;
        }
        // M7d and M7f: the relaunch hands the launcher the task's connectors
        // as the first launch did, and only those.
        push_handed_off_connectors_env(&mut env_vars, &handed_off_connectors)
            .with_context(|| format!("refusing to relaunch session {session_id}"))?;
        // The task's LLM provider, as on the first launch. Read back after a
        // server restart, the record holds its endpoint only: the configured
        // credential is the one kept at rest in the vault for this session
        // (`crate::session_credentials`). One the vault cannot give refuses the
        // relaunch with the reason; it never starts without it, and never
        // with any other credential.
        if let Some(provider) = session
            .session
            .llm_provider
            .as_mut()
            .filter(|provider| crate::models::llm_provider_credential_not_retained(provider))
        {
            match self.session_store.session_llm_credential(session_id).await {
                Ok(Some(secret)) => provider.api_key = secret.as_str().to_string(),
                Ok(None) => anyhow::bail!(
                    "refusing to relaunch session {session_id}: its task's LLM provider \
                     credential is not in memory after a server restart and this server keeps \
                     no vault to hold it"
                ),
                Err(reason) => anyhow::bail!(
                    "refusing to relaunch session {session_id}: its task's LLM provider \
                     credential could not be read from the vault: {reason}"
                ),
            }
        }
        self.apply_session_llm_provider(
            session_id,
            &session.session,
            &mut env_vars,
            &mut extra_cli_args,
        )?;
        let model = rest_launch_model(
            &session.session.agent.agent.software,
            &session.session.agent.model,
            session.session.llm_provider.as_ref(),
            session.session.agent.acp_stdio_launch_command.as_ref(),
        );
        push_origin_front_end_env(&mut env_vars, &session.session);
        // SDS5: a relaunched session gets a fresh capability token (SDS7: listing
        // its contract's `data-sources` grant).
        self.push_session_capability_env(
            &mut env_vars,
            session_id,
            launch_context.contract.as_ref(),
        )?;
        self.push_manager_credential_env(
            &mut env_vars,
            session_id,
            session.session.org_id.as_deref().unwrap_or(ah_local_db::DEFAULT_TENANT_ID),
            &launch_context,
        )
        .await;
        // The relaunch runs in the session's own output mode: a session first
        // launched `--non-interactive` takes the pending turn and exits, as its
        // first launch did. A relaunch with no turn to deliver has nothing to
        // run non-interactively (`codex exec resume`, `claude -p --resume` and
        // `opencode run --session` refuse to start without a prompt), so it
        // opens the session interactively and waits for input, which later
        // deliveries reach over its terminal.
        let mut prompt = launch_config.launch_prompt();
        if session.non_interactive() && prompt.is_some() {
            extra_cli_args.push("--non-interactive".to_string());
        }
        // A prompt too large to be one argv element travels as a file, as on a
        // first launch (`start_task_inner`).
        if let Some(prompt_file) = large_prompt_file(
            session.session.agent.agent.software.has_direct_launcher(),
            &rest_child_socket_dir(session_id),
            prompt.as_deref().unwrap_or_default(),
        )? {
            extra_cli_args.push("--prompt-file".to_string());
            extra_cli_args.push(prompt_file.to_string_lossy().into_owned());
            prompt = None;
        }
        // A resumed session reuses the prompt it was created with
        // (`specs/Enabled-Practices.md` § "Prompt assembly"): its recorded
        // snapshot, never a fresh assembly from today's configuration. Its
        // system text is re-applied on the agent's channel; the turns that
        // already carried the task fragments are in the restored session.
        let org_id = session
            .session
            .org_id
            .clone()
            .unwrap_or_else(|| ah_local_db::DEFAULT_TENANT_ID.to_string());
        if let Some(recorded) = ah_local_db::PromptSnapshotStore::for_database(&self.db)
            .get(&org_id, session_id)
            .await?
        {
            let snapshot = ah_prompt_assembly::PromptSnapshot::from_json(&recorded.snapshot)
                .with_context(|| {
                    format!("refusing to relaunch session {session_id}: its prompt snapshot")
                })?;
            self.refuse_third_party_prompt(
                session_id,
                &session,
                &task_config,
                plan,
                &snapshot,
                asked_about.as_ref(),
            )
            .await?;
            let path = crate::session_prompt::write_snapshot_file(
                &rest_child_socket_dir(session_id),
                &snapshot,
            )?;
            extra_cli_args.push("--prompt-snapshot".to_string());
            extra_cli_args.push(path.to_string_lossy().into_owned());
        }
        extra_cli_args.extend(resumed_agent_cli_args(launch_config).with_context(|| {
            format!("refusing to relaunch session {session_id}: its resume cannot be rendered")
        })?);
        settle_permission_vars(&mut env_vars, session.session.sandbox.as_ref())?;
        Ok(ResumedLaunchInputs {
            prompt: prompt.unwrap_or_default(),
            agent_type,
            model,
            env_vars,
            env_remove: envelope.env_remove,
            extra_cli_args,
        })
    }

    /// Launch the fresh process prepared by the dormant-session continuation
    /// machinery and retain its process task in the production executor. The
    /// workspace was already restored durably, so the inner launcher must run
    /// in-place and receive only the agent-native resume arguments.
    pub async fn launch_resumed_task(
        &self,
        session_id: &str,
        launch_config: &ah_core::AgentLaunchConfig,
    ) -> anyhow::Result<()> {
        self.ensure_local_execution_allowed(session_id)?;
        // Resolved before anything is allocated: a relaunch the session's task
        // would not allow (its envelope unreadable, its slot undeclared) costs
        // nothing.
        let ResumedLaunchInputs {
            agent_type,
            model,
            prompt,
            env_vars,
            env_remove,
            extra_cli_args,
        } = self.resumed_launch_inputs(session_id, launch_config).await?;
        self.ensure_task_manager_listener().await?;
        // Admission and handoff are one critical section. Without this lock two
        // concurrent resume requests can both pass the duplicate check, launch
        // separate runtimes, and let the later insertion orphan the first one.
        let mut running_tasks = self.acquire_resumed_launch_slot(session_id).await?;

        let session_socket_path = rest_session_socket_path(self.socket_dir.as_deref(), session_id);
        #[cfg(unix)]
        let _ = std::fs::remove_file(&session_socket_path);
        self.session_socket_paths
            .lock()
            .await
            .insert(session_id.to_string(), session_socket_path.clone());

        // A resumed agent continues its restored session and takes the pending
        // queued turn as its initial prompt (the earlier queued turns are in
        // the restored session). An agent that cannot resume is restored by
        // prompt replay (`ah_core::agent_restore_support`): it starts fresh
        // with the replayed turns as its initial prompt.
        let launch_secrets = self
            .launch_secrets_for(&agent_type, &launch_config.workspace_path, &env_vars)
            .await;
        let handle = match self
            .agent_executor
            .spawn_agent_process_observed(
                session_id,
                &agent_type,
                &model,
                &prompt,
                WorkingCopyMode::InPlace,
                Some(&launch_config.workspace_path),
                None,
                Some(self.task_manager_socket_path.clone()),
                Some(session_socket_path),
                env_vars,
                env_remove,
                extra_cli_args,
                true,
                None,
                launch_secrets,
            )
            .await
        {
            Ok(handle) => handle,
            Err(error) => {
                drop(running_tasks);
                self.cleanup_session_socket(session_id).await;
                return Err(error);
            }
        };
        tokio::task::yield_now().await;
        if handle.is_finished() {
            let outcome = handle.await;
            drop(running_tasks);
            self.cleanup_session_socket(session_id).await;
            let outcome = outcome.map_err(|error| {
                anyhow::anyhow!("resumed runtime task failed before handoff: {error}")
            })?;
            anyhow::ensure!(
                outcome.success,
                "resumed runtime failed before handoff: {}",
                outcome.error.unwrap_or_else(|| "unknown launch failure".to_string())
            );
            anyhow::bail!("resumed runtime exited before handoff");
        }
        running_tasks.insert(session_id.to_string(), handle);
        Ok(())
    }

    /// Inject terminal input into a connected recorder, ended with Enter as
    /// a terminal sends it: a carriage return (`\r`).
    ///
    /// A TUI agent reads its terminal in raw mode, where Enter is `\r` and a
    /// line feed is Ctrl+J: Claude Code's input inserts a line break for it
    /// and does not submit, so a message ended with `\n` was typed into its
    /// prompt and never sent (found by the Manager's full-loop end-to-end
    /// test: the Manager's decision reached the leaf's terminal and the leaf
    /// never ran its next turn). A program reading its terminal line by line
    /// (canonical mode) gets the `\r` translated to `\n` by the terminal
    /// (`ICRNL`, <https://man7.org/linux/man-pages/man3/termios.3.html>), so
    /// it reads one line, as before. Line feeds inside `message` are kept:
    /// a TUI shows them as line breaks within the one message.
    ///
    /// This is the fallback delivery route for a live session whose launcher
    /// registered no structured-prompt consumer (every one-turn
    /// `--non-interactive` REST launch). [`Self::send_prompt`] remains
    /// preferred because its consumer acknowledges a complete frame; this
    /// transport is byte-level and fire-and-forget, so a successful queue to
    /// the recorder means the bytes reached the terminal, not that the agent
    /// consumed them. A session with no recorder connection is an error, never
    /// a silent success.
    pub async fn inject_message(&self, session_id: &str, message: &str) -> anyhow::Result<()> {
        let mut payload = message.as_bytes().to_vec();
        payload.push(b'\r');
        self.deliver_terminal_control(session_id, TaskManagerMessage::InjectInput(payload))
            .await
    }

    /// Hand the Manager's answer to the question `session_id`'s recorder
    /// parked, as `DeliverManagerQuestionAnswer`: the recorder's question pipe
    /// drives it into the agent's question as it does a human's answer
    /// (`specs/Agent-Question-Automation.md` § Delivering to a held
    /// question). The same two routes as terminal input, and the same
    /// fire-and-forget contract: the recorder reports
    /// `SessionResumed { Manager }` once the answer lands.
    pub async fn deliver_manager_question_answer(
        &self,
        session_id: &str,
        answer: &str,
    ) -> anyhow::Result<()> {
        self.deliver_terminal_control(
            session_id,
            TaskManagerMessage::DeliverManagerQuestionAnswer(answer.as_bytes().to_vec()),
        )
        .await
    }

    /// Hand a person's decision on a request `session_id`'s launcher parked
    /// to the session's recorder, over its attested control connection only:
    /// never the follower session socket, which followers reach and a
    /// passthrough recorder ignores the frame on.
    pub async fn deliver_gate_decision(
        &self,
        session_id: &str,
        decision: ah_core::task_manager_wire::GateDecisionPayload,
    ) -> anyhow::Result<()> {
        let sender = self.recorder_senders.lock().await.get(session_id).cloned();
        let Some(sender) = sender else {
            anyhow::bail!("no recorder control connection for session {session_id}");
        };
        sender.send(TaskManagerMessage::GateDecision(decision)).map_err(|_| {
            anyhow::anyhow!("the recorder control connection for session {session_id} closed")
        })
    }

    /// Hand one terminal control frame (`InjectInput`, `PtyResize` or an
    /// answer for a parked question) to the recorder that owns `session_id`'s
    /// PTY.
    ///
    /// The recorder's control connection is tried first — registered by this
    /// executor's own task-manager socket, or by the per-user daemon's
    /// recording aggregator through [`Self::attach_recorder_control`] for a
    /// CLI-launched session. When there is none (or it has just closed), the
    /// recorder's follower session socket is the same PTY reached the way an
    /// attached `ah` terminal reaches it: a *passthrough* recorder never takes
    /// a recorder-control registration and serves input only there. A session
    /// with neither is an error, never a silent success — callers report it.
    async fn deliver_terminal_control(
        &self,
        session_id: &str,
        frame: TaskManagerMessage,
    ) -> anyhow::Result<()> {
        let sender = {
            let guard = self.recorder_senders.lock().await;
            guard.get(session_id).cloned()
        };
        let frame = match sender {
            Some(sender) => match sender.send(frame) {
                Ok(()) => return Ok(()),
                // The connection closed between lookup and send; its cleanup
                // has not run yet. Try the session socket instead.
                Err(mpsc::error::SendError(frame)) => frame,
            },
            None => frame,
        };

        let socket_path = self.session_socket_path(session_id).await.ok_or_else(|| {
            anyhow::anyhow!("no recorder connection available for session {session_id}")
        })?;
        let mut stream =
            ah_core::task_manager_ipc::connect(&socket_path).await.with_context(|| {
                format!(
                    "no terminal connection for session {session_id}: connecting its session \
                     socket {} failed",
                    socket_path.display()
                )
            })?;
        // Keep the connection until the recorder answers for the frame: one
        // that closes at once can be refused on macOS, where the recorder
        // attests a peer by a pid the kernel stops reporting once it has
        // closed (`ah_core::session_control`).
        let outcome = ah_core::session_control::send_acknowledged(
            &mut stream,
            std::slice::from_ref(&frame),
            ah_core::session_control::SESSION_CONTROL_ACK_TIMEOUT,
        )
        .await
        .with_context(|| format!("failed to write terminal input to session {session_id}"))?
        .into_result()
        .with_context(|| format!("terminal input to session {session_id} was dropped"))?;
        if let ah_core::session_control::SessionControlOutcome::Unconfirmed(reason) = outcome {
            // As before acknowledgements: the frame was written, and a
            // recorder that predates them confirms nothing.
            debug!(session = %session_id, %reason, "terminal input delivery unconfirmed");
        }
        Ok(())
    }

    /// Hand a person's answer to the question `session_id`'s recorder parked
    /// (AQA-AREQ1), as `DeliverQuestionAnswer`: the recorder's question pipe
    /// drives it into the agent's question, marks the session attended and
    /// resumes it as `Human`. The same two routes and fire-and-forget contract
    /// as [`Self::deliver_manager_question_answer`].
    pub async fn deliver_question_answer(
        &self,
        session_id: &str,
        answer: &str,
    ) -> anyhow::Result<()> {
        // An ACP session holds its permission requests and takes their
        // answers over its turn-control link; any other session's question is
        // its recorder's.
        let frame = TaskManagerMessage::DeliverQuestionAnswer(answer.as_bytes().to_vec());
        if self.turn_controls.send(session_id, frame.clone()).await {
            return Ok(());
        }
        self.deliver_terminal_control(session_id, frame).await
    }

    /// Interrupt `session_id`'s current turn and keep the session
    /// (`specs/REST-Service/API.md` § Interrupt the Current Turn).
    ///
    /// The session's ACP client takes it first, over its turn-control link,
    /// and sends the agent `session/cancel`. Without one, the session's
    /// recorder takes it over its control link and types the agent's
    /// interrupt keys; an agent with none
    /// ([`ah_domain_types::AgentSoftware::interrupt_keys`]) is not sent a
    /// guess.
    pub async fn interrupt_turn(&self, session_id: &str) -> crate::dependencies::TurnInterrupt {
        use crate::dependencies::TurnInterrupt;
        let frame =
            TaskManagerMessage::InterruptTurn(ah_core::task_manager_wire::INTERRUPT_TURN_CURRENT);
        if self.turn_controls.send(session_id, frame.clone()).await {
            return TurnInterrupt::Taken;
        }
        let recorder = self.recorder_senders.lock().await.get(session_id).cloned();
        let Some(recorder) = recorder else {
            return TurnInterrupt::NoRecorder;
        };
        let interruptible =
            self.session_store.get_session(session_id).await.ok().flatten().is_some_and(
                |session| session.session.agent.agent.software.interrupt_keys().is_some(),
            );
        if !interruptible {
            return TurnInterrupt::NotInterruptible;
        }
        if recorder.send(frame).is_ok() {
            TurnInterrupt::Taken
        } else {
            TurnInterrupt::NoRecorder
        }
    }

    /// Ask the runner of `session_id` to prepare an agent upgrade
    /// (`specs/Live-Upgrades.md` § Stop and resume, step 1) over its control
    /// connection. Only that connection: the request is not bytes for the
    /// agent's terminal, so the session socket fallback of
    /// [`Self::deliver_terminal_control`] (where the frame would be ignored as
    /// input noise) is not tried, and a session with no control connection is
    /// an error the caller retries.
    pub async fn prepare_upgrade(
        &self,
        session_id: &str,
        target_agent: &str,
        target_runner: &str,
    ) -> anyhow::Result<()> {
        let sender = {
            let guard = self.recorder_senders.lock().await;
            guard.get(session_id).cloned()
        };
        let frame = TaskManagerMessage::PrepareUpgrade(
            ah_core::task_manager_wire::PrepareUpgradePayload::new(target_agent, target_runner),
        );
        sender
            .ok_or_else(|| {
                anyhow::anyhow!("no recorder control connection available for session {session_id}")
            })?
            .send(frame)
            .map_err(|_| {
                anyhow::anyhow!("the recorder control connection of session {session_id} closed")
            })
    }

    /// Every route a recorder is registered under, sharing this executor's
    /// state.
    fn recorder_routes(&self) -> RecorderRoutes {
        RecorderRoutes {
            senders: Arc::clone(&self.recorder_senders),
            boundary_prompts: self.boundary_prompts.clone(),
            attachments: Arc::clone(&self.recorder_control_attachments),
            session_socket_paths: Arc::clone(&self.session_socket_paths),
            hub: Arc::clone(&self.task_socket_hub),
            turn_controls: self.turn_controls.clone(),
            runner_beats: Arc::clone(&self.runner_beats),
            turn_end_hook: Some(self.completion_turn_end_hook()),
            completion_gate: Arc::clone(&self.completion_gate),
        }
    }

    /// Adopt a PTY recorder's control connection that connected to a listener
    /// this executor does not own — the per-user daemon's recording
    /// aggregator, which read its `RegisterRecorderControl` opener and
    /// authorised it (`ah_core::recorder_control::authorize`) — so
    /// `inject_message` / `inject_bytes` / `inject_resize` / runtime signals
    /// reach it exactly as they reach a recorder on this executor's own socket.
    /// Both go through [`RecorderRoutes::attach`]; see it for the rules. On
    /// success the accepted verdict has been queued on `sender`, ahead of
    /// anything else.
    pub async fn attach_recorder_control(
        &self,
        claim: &ah_core::recorder_control::RecorderControlClaim,
        sender: mpsc::UnboundedSender<TaskManagerMessage>,
        session_socket: Option<PathBuf>,
    ) -> Result<(), ah_core::recorder_control::Refusal> {
        #[cfg(unix)]
        let stop_route = sender.clone();
        self.recorder_routes().attach(claim, sender, session_socket).await?;
        // After the verdict, which `attach` queued first.
        #[cfg(unix)]
        self.deliver_undelivered_stop(claim.session_id(), &stop_route).await;
        Ok(())
    }

    /// `session_id`'s recorder, adopted through the daemon's aggregator and
    /// writing to it on `sender`, offered to type delivered prompts at the
    /// agent's boundary (`crate::boundary_prompts`).
    pub fn recorder_offers_boundary_prompts(
        &self,
        session_id: &str,
        sender: &mpsc::UnboundedSender<TaskManagerMessage>,
    ) {
        self.boundary_prompts.offered(session_id, &sender.downgrade());
    }

    /// `session_id`'s recorder answered for a prompt it was handed.
    pub fn recorder_prompt_answer(
        &self,
        session_id: &str,
        ack: &ah_core::task_manager_wire::PromptDeliveryAckPayload,
    ) {
        self.boundary_prompts.answered(session_id, ack);
    }

    /// Hand `message` (operation `operation_id` of `org_id`) to the session's
    /// recorder to type at the agent's prompt boundary, and wait for its
    /// answer (`specs/Session-Lifecycle.md` § Unified Delivery).
    pub async fn deliver_prompt_at_boundary(
        &self,
        session_id: &str,
        org_id: &str,
        operation_id: &str,
        message: &str,
    ) -> Result<
        crate::boundary_prompts::BoundaryOutcome,
        crate::boundary_prompts::BoundaryUnavailable,
    > {
        self.boundary_prompts
            .deliver(
                session_id,
                org_id,
                operation_id,
                message,
                crate::boundary_prompts::RECORDER_PROMPT_HOLD
                    + crate::boundary_prompts::ANSWER_SLACK,
            )
            .await
    }

    /// Undo [`Self::attach_recorder_control`]; see [`RecorderRoutes::detach`].
    pub async fn detach_recorder_control(
        &self,
        session_id: &str,
        sender: &mpsc::UnboundedSender<TaskManagerMessage>,
    ) {
        self.recorder_routes().detach(session_id, sender).await;
    }

    /// Fan a recorder's terminal frame (`PtyData` / `PtyResize` / `PtyExit` /
    /// `CommandChunk`) out to terminal followers and the session's backlog —
    /// the `TaskSocketHub` `/pty` and `/terminal` read from.
    pub async fn publish_terminal_frame(&self, session_id: &str, frame: TaskManagerMessage) {
        self.task_socket_hub.record(session_id, frame).await;
    }

    /// Snapshot whether a launcher capable of consuming structured prompts is
    /// currently registered for `session_id`.
    pub async fn structured_prompt_ready(&self, session_id: &str) -> bool {
        self.prompt_subscribers.is_ready(session_id).await
    }

    /// Revoke the launcher's current structured-prompt readiness lease.
    pub async fn revoke_structured_prompt(&self, session_id: &str) -> bool {
        self.prompt_subscribers.revoke(session_id).await
    }

    /// Serve a structured-prompt subscriber that connected somewhere other than
    /// this executor's own task-manager socket, and whose
    /// `RegisterPromptSubscriber` opening frame the caller has already read.
    ///
    /// The per-user daemon's recording aggregator is that somewhere: it owns
    /// the `task_manager_sock` a CLI-launched session's ACP client connects to.
    /// Registering here puts the subscriber in the registry
    /// [`Self::send_prompt_operation`] delivers through, which is what lets
    /// `ah session prompt` reach such a session at all.
    pub async fn serve_prompt_subscriber(
        &self,
        stream: BoxedIpcStream,
        session_id: String,
    ) -> anyhow::Result<()> {
        serve_registered_prompt_subscriber(
            stream,
            session_id,
            self.prompt_subscribers.clone(),
            Arc::clone(&self.session_store) as Arc<dyn SessionStore>,
            Some(self.db.pool().clone()),
        )
        .await
    }

    /// Deliver a follow-up only through a dedicated structured-prompt socket.
    /// The registry waits for the complete frame write and propagates missing,
    /// closed, and failed endpoints.
    pub async fn send_prompt(
        &self,
        session_id: &str,
        message: &str,
    ) -> Result<(), StructuredPromptDeliveryError> {
        self.prompt_subscribers
            .send_prompt(session_id, message.as_bytes().to_vec())
            .await
    }

    /// Deliver one stable durable operation and wait for the interactive ACP
    /// consumer's acknowledgement, not merely a socket-frame write.
    pub async fn send_prompt_operation(
        &self,
        session_id: &str,
        operation_id: &str,
        message: &str,
    ) -> Result<(), StructuredPromptDeliveryError> {
        self.prompt_subscribers
            .send_prompt_operation(session_id, operation_id, message.as_bytes().to_vec())
            .await
    }

    /// Inject raw bytes into the session PTY (no newline).
    ///
    /// Same routes as [`Self::inject_message`]; an unreachable terminal is an
    /// error rather than a silently dropped keystroke.
    pub async fn inject_bytes(&self, session_id: &str, bytes: &[u8]) -> anyhow::Result<()> {
        self.deliver_terminal_control(session_id, TaskManagerMessage::InjectInput(bytes.to_vec()))
            .await
    }

    /// Forward an explicit PTY resize to the running agent by sending a
    /// `PtyResize` frame to its recorder, which applies it to the agent's PTY.
    /// Only the WebUI live-terminal "resize agent to fit" opt-in reaches here;
    /// the terminal WS never calls it automatically.
    pub async fn inject_resize(
        &self,
        session_id: &str,
        cols: u16,
        rows: u16,
    ) -> anyhow::Result<()> {
        self.deliver_terminal_control(session_id, TaskManagerMessage::PtyResize((cols, rows)))
            .await
    }

    /// Subscribe to PTY backlog + live stream for a session.
    pub async fn subscribe_pty(
        &self,
        session_id: &str,
    ) -> anyhow::Result<(
        Vec<TaskManagerMessage>,
        broadcast::Receiver<TaskManagerMessage>,
    )> {
        Ok(self.task_socket_hub.subscribe(session_id).await)
    }

    /// [`Self::subscribe_pty`] with the PTY byte offset its backlog starts at.
    pub async fn subscribe_pty_from_floor(
        &self,
        session_id: &str,
    ) -> crate::task_socket::TerminalSubscription {
        self.task_socket_hub.subscribe_from_floor(session_id).await
    }

    /// [`Self::subscribe_pty_from_floor`] with the hub's screen snapshot
    /// ([`crate::task_socket::TaskSocketHub::subscribe_screen`]).
    pub async fn subscribe_pty_screen(
        &self,
        session_id: &str,
    ) -> crate::task_socket::ScreenSubscription {
        self.task_socket_hub.subscribe_screen(session_id).await
    }

    /// Start the task executor
    ///
    /// This begins the background task processing loop.
    /// Returns an `AbortHandle` that can be used to stop the executor.
    pub fn start(&self) -> tokio::task::AbortHandle {
        let executor = self.clone_for_background_task();

        tokio::spawn(async move {
            executor.run().await;
        })
        .abort_handle()
    }

    /// Main execution loop
    async fn run(&self) {
        info!("Task executor started");

        if let Err(e) = self.reconcile_remote_rest_handoff_cleanup_monitors().await {
            error!(
                "Error reconciling remote REST handoff cleanup monitors on executor start: {}",
                e
            );
        }
        match self.reconcile_provisioned_workspaces().await {
            Ok(released) if released > 0 => info!(
                released,
                "Released the provisioned workspaces of sessions a restart left stopped or cancelled"
            ),
            Ok(_) => {}
            Err(e) => error!(
                "Error reconciling provisioned workspaces on executor start: {}",
                e
            ),
        }

        loop {
            // Check for queued tasks and start them
            if let Err(e) = self.process_queued_tasks().await {
                error!("Error processing queued tasks: {}", e);
            }

            // Clean up completed tasks
            if let Err(e) = self.cleanup_completed_tasks().await {
                error!("Error cleaning up completed tasks: {}", e);
            }

            // Sleep before next iteration
            sleep(Duration::from_secs(1)).await;
        }
    }

    /// The `queued` sessions this server's local executor may claim, at most
    /// `limit` of them.
    ///
    /// Only sessions this server runs itself are claimable, and in a hosted
    /// deployment that is none ([`Self::with_local_execution_allowed`]). A hosted BYO
    /// session is `queued` from its creation until its background dispatch
    /// marks it `running`; claiming it in that window ran the tenant's agent on
    /// the hosted server, as the hosted delivery worker, which then failed on
    /// `event_append_log` (Hosted-Tenant-Isolation O18). Such sessions are
    /// skipped by their placement ([`DatabaseSessionStore::is_placed_on_hosted_executor`]),
    /// not by timing. A failed placement lookup fails the poll, so nothing is
    /// claimed on a guess.
    async fn claimable_queued_sessions(&self, limit: usize) -> Result<Vec<Session>> {
        if !self.local_execution_allowed {
            // A hosted deployment: every session runs on its organization's
            // executor, so nothing is claimable here, placed or not.
            return Ok(Vec::new());
        }
        let filter = ah_rest_api_contract::FilterQuery {
            status: None,
            agent: None,
            project_id: None,
            org_id: None,
            task_id: None,
            ..Default::default()
        };
        let sessions = self.session_store.list_sessions(&filter).await?;
        let mut claimable = Vec::new();
        for session in sessions.into_iter().filter(|s| s.status == SessionStatus::Queued) {
            if claimable.len() >= limit {
                break;
            }
            if self.session_store.is_placed_on_hosted_executor(&session.id).await? {
                continue;
            }
            claimable.push(session);
        }
        Ok(claimable)
    }

    /// Process queued tasks by transitioning them to provisioning and starting execution
    pub(crate) async fn process_queued_tasks(&self) -> Result<()> {
        let running_count = self.running_tasks.read().await.len();

        if running_count >= self.max_concurrent_tasks {
            debug!(
                "Max concurrent tasks ({}) reached, skipping queued task processing",
                self.max_concurrent_tasks
            );
            return Ok(());
        }

        let queued_sessions = self
            .claimable_queued_sessions(self.max_concurrent_tasks - running_count)
            .await?;

        // Debug: trace which sessions this executor is picking up
        if !queued_sessions.is_empty() {
            let queued_ids: Vec<_> = queued_sessions.iter().map(|s| s.id.as_str()).collect();
            debug!(
                executor_socket = %self.task_manager_socket_path.display(),
                queued_sessions = ?queued_ids,
                "process_queued_tasks: executor found queued sessions"
            );
        }

        for session in queued_sessions {
            if let Err(e) = self.start_task(&session.id).await {
                error!("Failed to start task {}: {}", session.id, e);
                // Mark as failed and send status event to SSE stream
                if let Some(mut internal_session) =
                    self.session_store.get_session(&session.id).await?
                {
                    internal_session.session.status = SessionStatus::Failed;
                    let _ = self.session_store.update_session(&session.id, &internal_session).await;

                    // The person whose task it is reads why it never started,
                    // before the status that ends it.
                    if let Some(refusal) = &self.other_peoples_tasks_refusal {
                        let _ = self
                            .session_store
                            .add_session_event(
                                &session.id,
                                SessionEvent::log(
                                    SessionLogLevel::Error,
                                    refusal.clone(),
                                    None,
                                    chrono::Utc::now().timestamp_millis() as u64,
                                ),
                            )
                            .await;
                    }
                    // Send status event so clients know the task failed
                    let _ = self
                        .session_store
                        .add_session_event(
                            &session.id,
                            SessionEvent::status(
                                SessionStatus::Failed,
                                chrono::Utc::now().timestamp_millis() as u64,
                            ),
                        )
                        .await;
                }
            }
        }

        Ok(())
    }

    /// Start a specific queued task by transitioning it through the executor state machine.
    ///
    /// This is the same lifecycle entry point used by the background executor loop
    /// after it selects queued sessions. Embedding callers can use it to exercise
    /// a single pre-created session without starting the infinite polling loop;
    /// they remain responsible for session creation, concurrency limits, and
    /// deciding how to handle returned startup failures.
    pub async fn start_task(&self, session_id: &str) -> Result<()> {
        self.ensure_local_execution_allowed(session_id)?;
        let result = self.start_task_inner(session_id).await;
        #[cfg(feature = "test-support")]
        if let Some(probe) = &self.launch_probe {
            let agent_started = self.running_tasks.read().await.contains_key(session_id);
            probe.ended(session_id, agent_started).await;
        }
        if result.is_err() {
            self.cleanup_provisioned_workspace(session_id).await.with_context(|| {
                format!(
                    "cleanup locally provisioned workspace after failed task start for session '{session_id}'"
                )
            })?;
            self.cleanup_provider_native_image_launch(session_id).await.with_context(|| {
                format!(
                    "cleanup provider-native image launch after failed task start for \
                         session '{session_id}'"
                )
            })?;
        }
        result
    }

    /// What this launch needs handed to it, of what this server holds
    /// ([`ah_proc_contain::launch_secrets`]). `ah agent start` is asked, with the
    /// launch's own environment, because its effective Extension set is resolved
    /// from layers this server does not read. A failed answer hands over nothing:
    /// the launch then refuses with its own reason.
    async fn launch_secrets_for(
        &self,
        agent_type: &str,
        cwd: &std::path::Path,
        env_vars: &[(String, String)],
    ) -> ah_proc_contain::launch_secrets::LaunchSecrets {
        use ah_proc_contain::launch_secrets::{LaunchSecretNeeds, LaunchSecrets};
        if !LaunchSecrets::server_holds_any() {
            return LaunchSecrets::default();
        }
        let Ok(ah_path) = ah_core::agent_executor::ah_full_path() else {
            return LaunchSecrets::default();
        };
        let mut command = workspace_command(&ah_path, &self.agent_env_overrides);
        command
            .args([
                "agent",
                "start",
                "--print-launch-secret-needs",
                "--agent",
                agent_type,
            ])
            .arg("--cwd")
            .arg(cwd)
            .envs(env_vars.iter().map(|(name, value)| (name, value)))
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);
        let asked = tokio::time::timeout(Duration::from_secs(60), command.output()).await;
        let needs = match asked {
            Ok(Ok(output)) if output.status.success() => {
                serde_json::from_slice::<LaunchSecretNeeds>(&output.stdout).ok()
            }
            _ => None,
        };
        let Some(needs) = needs else {
            warn!(agent = %agent_type, "could not learn what the launch needs; handing over nothing");
            return LaunchSecrets::default();
        };
        LaunchSecrets::from_server_environment(needs)
    }

    /// `secrets` with `session`'s single-use registration token added, when
    /// this executor hands one out ([`Self::with_session_registration_url`]):
    /// minted here, in the session's organization, for this launch's launcher
    /// to register the session's connector record with before the agent starts
    /// (platform TPWI connector hosts rule 5, decision 21). The token reaches
    /// the launcher only over the launch-secrets descriptor; this server keeps
    /// only its hash ([`crate::session_connector_record::mint_registration_token`]).
    ///
    /// # Errors
    ///
    /// The session's organization is not a valid tenant id, or the token
    /// cannot be minted.
    async fn with_session_registration(
        &self,
        session: &Session,
        mut secrets: ah_proc_contain::launch_secrets::LaunchSecrets,
    ) -> Result<ah_proc_contain::launch_secrets::LaunchSecrets> {
        let Some(server_url) = self.session_registration_url.clone() else {
            return Ok(secrets);
        };
        let tenant = tenant_context_for_launch(session)?;
        let token = crate::session_connector_record::mint_registration_token(
            &self.db,
            tenant.org_id().as_str(),
            &session.id,
        )
        .await
        .context("minting the session's registration token")?;
        secrets.session_registration = Some(ah_proc_contain::launch_secrets::SessionRegistration {
            session_id: session.id.clone(),
            server_url,
            token,
        });
        Ok(secrets)
    }

    /// The configuration inputs of `internal_session`'s task, gathered now from
    /// its workspace path and its configuration scope
    /// ([`crate::task_config::gather_task_config_inputs`]): what every task key
    /// this executor reads for the task is resolved from, and what its launch
    /// is handed (`specs/Configuration.md` § "Per-task resolution"). The
    /// executor's own working directory is never one of them.
    async fn gather_task_config(
        &self,
        session_id: &str,
        internal_session: &crate::models::InternalSession,
    ) -> Result<crate::task_config::TaskConfigInputs> {
        let scope = self.extras_config_scope(session_id, internal_session).await;
        let root = crate::task_config::session_workspace_root(&internal_session.session);
        crate::task_config::gather_task_config_inputs(&self.db, &scope, root.as_deref())
            .await
            .with_context(|| {
                format!("refusing to launch session {session_id}: its configuration cannot be read")
            })
    }

    /// Say in the server's log and the session's that `[sudo]` of the task's
    /// configuration is not used, when it would allow commands.
    async fn say_unused_sudo(&self, session_id: &str, configuration: &serde_json::Value) {
        let armed = configuration
            .get("sudo")
            .and_then(|sudo| {
                serde_json::from_value::<ah_config_types::sudo::SudoConfig>(sudo.clone()).ok()
            })
            .is_some_and(|sudo| sudo.is_armed());
        if !armed {
            return;
        }
        let message = "`[sudo]` of the configuration is not used for a session that a server \
                       starts; set it in an execution profile of the organization's or team's \
                       settings and name that profile in the task";
        warn!(session_id = %session_id, "{message}");
        let now_ms = chrono::Utc::now().timestamp_millis() as u64;
        let event = SessionEvent::log(SessionLogLevel::Warn, message.to_string(), None, now_ms);
        if let Err(error) = self.session_store.add_session_event(session_id, event).await {
            warn!(session_id = %session_id, %error, "the session's log does not say it");
        }
    }

    /// The configuration inputs a relaunch of `internal_session` resolves:
    /// those its launch recorded, so a running task keeps the resolution it
    /// launched with, else gathered now
    /// ([`crate::task_config::session_task_config`]).
    async fn launched_task_config(
        &self,
        session_id: &str,
        internal_session: &crate::models::InternalSession,
    ) -> Result<crate::task_config::TaskConfigInputs> {
        let scope = self.extras_config_scope(session_id, internal_session).await;
        crate::task_config::session_task_config(
            &self.db,
            &internal_session.session,
            &scope,
            &rest_child_socket_dir(session_id),
        )
        .await
        .with_context(|| {
            format!("refusing to relaunch session {session_id}: its configuration cannot be read")
        })
    }

    /// The configuration scope a session's Extensions resolve in: its own
    /// configuration scopes (WA1), its team's and its workspace's DB layers on
    /// top of the organization's. An unreadable scope falls back to the
    /// organization alone, logged.
    async fn extras_config_scope(
        &self,
        session_id: &str,
        internal_session: &crate::models::InternalSession,
    ) -> ah_local_db::SessionConfigScope {
        let org_id = internal_session
            .session
            .org_id
            .clone()
            .unwrap_or_else(|| ah_local_db::DEFAULT_TENANT_ID.to_string());
        match crate::config::session_config_scope(&self.db, &org_id, session_id).await {
            Ok(Some(scope)) => scope,
            Ok(None) => ah_local_db::SessionConfigScope {
                org_id: org_id.clone(),
                team_id: None,
                workspace_uid: None,
                repo_key: None,
            },
            Err(error) => {
                warn!(
                    session_id = %session_id,
                    error = %error,
                    "could not read the session's configuration scope; resolving the \
                     organization's layer only"
                );
                ah_local_db::SessionConfigScope {
                    org_id: org_id.clone(),
                    team_id: None,
                    workspace_uid: None,
                    repo_key: None,
                }
            }
        }
    }

    /// The installed Extensions with the built-ins of the server's ah-lib
    /// (packaged or embedded) beneath them: built-ins are installed by default
    /// and contribute their default enablement (Enabled-Practices EP1).
    fn extras_store_with_builtins() -> ah_extensions::builtin::InstalledWithBuiltins {
        ah_extensions::builtin::InstalledWithBuiltins::with_default_ah_lib(
            ah_extensions::store::extensions_store_roots(),
        )
    }

    /// Department SaaS Connectors M7f (operator decision E) and decision F3:
    /// refuse, before its workspace is provisioned and before its launch is
    /// routed, a session whose task's Extension set has a connector declaring
    /// an unknown shield pattern; a connector declaring `shield_patterns` in a
    /// role's set, or in the task's set when the task may run in a delegated
    /// VM ([`Self::connector_check_route`]); or, under a third-party grant, a
    /// connector declaring a credential
    /// ([`crate::extensions_consume::refuse_unlaunchable_connector_set`]). A task
    /// this server launches itself hands its pattern-declaring connectors to
    /// the launcher, which runs their patterns in the session's LLM proxy (S1);
    /// a remote REST hand-off delivers the selection to a server that does
    /// the same (S2); a delegated VM's guest is delivered no selection yet
    /// ([`crate::extensions_consume::DELEGATED_VM_UNSHIELDED_WHY`]; S3); and no
    /// broker may hold a third-party session's connector credential until M8.
    ///
    /// Returns the route the check assumed, which provisioning holds the
    /// launch to ([`Self::provision_workspace_on_checked_route`]), or `None`
    /// when nothing was checked: a session whose task named no Extensions is
    /// not consumed, and an unreadable request is refused by consumption.
    async fn refuse_unlaunchable_connector_set(
        &self,
        session_id: &str,
        internal_session: &crate::models::InternalSession,
        from_named_view: bool,
        plan: Option<&crate::sub_session_workspace::SubSessionLaunchPlan>,
    ) -> Result<Option<crate::extensions_consume::ServerLaunchRoute>> {
        // Before provisioning: the configuration of the workspace the task
        // names, which provisioning copies or uses in place. Third-party
        // Extensions are asked about here for the routes that hand the session
        // off while it is provisioned; the launch asks again over the workspace
        // it got.
        let task = self.gather_task_config(session_id, internal_session).await?;
        self.refuse_third_party_extensions(session_id, internal_session, &task, plan, None)
            .await?;
        let Ok(Some(request)) = stored_task_extensions_request(internal_session, session_id) else {
            // No request, or an unreadable one (consumption refuses that).
            return Ok(None);
        };
        let route = self.connector_check_route(&internal_session.session, from_named_view).await;
        let scope = self.extras_config_scope(session_id, internal_session).await;
        crate::extensions_consume::refuse_unlaunchable_task_connector_set(
            &self.db,
            &scope,
            Some(&task),
            &request,
            &Self::extras_store_with_builtins(),
            &self.entitlement_source,
            // The grant marker of this process, as the gateway this path
            // wraps connector servers in is told (`translate_and_materialize`).
            ah_config_types::session_trust::third_party_grant_presence_from_env(),
            route,
        )
        .await
        .with_context(|| format!("refusing to launch session {session_id}"))?;
        Ok(Some(route))
    }

    /// Where `session`'s agent runs, for the connector checks that run before
    /// its workspace is provisioned (Department SaaS Connectors M7f).
    ///
    /// Only an image starting point can route a session off this server
    /// (`provision_workspace`: an image launch may return a remote REST access
    /// point or a delegated VM session), so a session that resolves to a
    /// repository branch or a filesystem snapshot, or that works in the view
    /// its contract prepared (`from_named_view`, which `provision_workspace`
    /// launches as a repository branch), runs here. The resolution is
    /// `provision_workspace`'s own; it is repeated here because the image
    /// launch it leads to runs inside provisioning, and a delegated VM runs
    /// the agent there.
    ///
    /// An image starting point (for a dirty source-only delta, the clean one
    /// that is launched) is told apart by the launcher it is routed to
    /// ([`ProviderNativeImageLauncher::may_run_in_delegated_vm`]): one that
    /// only returns a local workspace or a remote REST access point, which
    /// delivers the task's Extension selection, is
    /// [`MayHandOffOverRest`](crate::extensions_consume::ServerLaunchRoute::MayHandOffOverRest);
    /// one that may run the session in a cloud VM is
    /// [`MayRunInDelegatedVm`](crate::extensions_consume::ServerLaunchRoute::MayRunInDelegatedVm).
    /// With no launcher, or a resolution that fails, the route cannot be
    /// told and counts as a delegated VM, failing closed (provisioning reports
    /// the failure itself when the connectors declare no pattern).
    async fn connector_check_route(
        &self,
        session: &Session,
        from_named_view: bool,
    ) -> crate::extensions_consume::ServerLaunchRoute {
        use crate::extensions_consume::ServerLaunchRoute;
        if from_named_view {
            return ServerLaunchRoute::ThisServer;
        }
        let launched_image = match self.resolve_session_starting_point_launch(session).await {
            Ok(
                ResolvedStartingPointLaunch::RepositoryBranch { .. }
                | ResolvedStartingPointLaunch::FilesystemSnapshot { .. }
                | ResolvedStartingPointLaunch::UnsupportedDirtySourceOnlyDelta { .. }
                | ResolvedStartingPointLaunch::UnsupportedCrossEnvironmentDirtySourceOnlyDelta {
                    ..
                },
            ) => return ServerLaunchRoute::ThisServer,
            Ok(ResolvedStartingPointLaunch::ImageArtifact {
                artifact_kind,
                provider_ref,
                ..
            }) => (artifact_kind, provider_ref),
            Ok(ResolvedStartingPointLaunch::DirtySourceOnlyDelta {
                clean_artifact_kind,
                clean_provider_ref,
                ..
            }) => (clean_artifact_kind, clean_provider_ref),
            Err(_) => return ServerLaunchRoute::MayRunInDelegatedVm,
        };
        let (artifact_kind, provider_ref) = launched_image;
        if self.image_launch_may_run_in_delegated_vm(
            &session.runtime.runtime_type,
            artifact_kind,
            &provider_ref.provider,
        ) {
            ServerLaunchRoute::MayRunInDelegatedVm
        } else {
            ServerLaunchRoute::MayHandOffOverRest
        }
    }

    /// Whether the image launch of an artifact of this shape may run the
    /// session in a delegated VM: the answer of the launcher it is routed to,
    /// and `true` when this executor has none (fail closed; such a launch
    /// fails before anything runs).
    fn image_launch_may_run_in_delegated_vm(
        &self,
        runtime_type: &RuntimeType,
        artifact_kind: StartingPointArtifactKind,
        provider: &str,
    ) -> bool {
        self.provider_native_image_launcher.as_ref().is_none_or(|launcher| {
            launcher.may_run_in_delegated_vm(runtime_type, artifact_kind, provider)
        })
    }

    /// Refuse to launch a session whose task, or a session it comes from, has a
    /// third-party Extension ([`crate::third_party_extensions`]). Asked by a
    /// first launch and by a relaunch, before anything is materialized. Of a
    /// session that comes from another it returns the names of its requests, for
    /// [`Self::refuse_third_party_prompt`]. `starts_in` is `None` while the folder
    /// isn't made yet; it is asked again with the folder before a file is written.
    async fn refuse_third_party_extensions(
        &self,
        session_id: &str,
        internal_session: &crate::models::InternalSession,
        task: &crate::task_config::TaskConfigInputs,
        plan: Option<&crate::sub_session_workspace::SubSessionLaunchPlan>,
        starts_in: Option<LaunchFolder<'_>>,
    ) -> Result<Option<std::collections::BTreeSet<String>>> {
        use crate::third_party_extensions::{
            Configuration, network_is_off, origins, stored_requests,
        };

        let session = &internal_session.session;
        let refusing = || format!("refusing to launch session {session_id}");
        let tenant = tenant_context_for_launch(session)?;
        let record = DbSessionStore::for_database(self.db.as_ref(), &tenant).get(session_id).await;
        // As in `task_launch_context`: the cache knows the task before the row
        // is written.
        let task_id = match record.with_context(refusing)?.and_then(|record| record.task_id) {
            Some(task_id) => Some(task_id),
            None => self.session_store.cached_task_binding(session_id).await,
        };
        let origins = origins(session);
        let comes_from_another = !origins.is_empty();
        let requests = stored_requests(&self.db, &tenant, task_id, origins)
            .await
            .with_context(refusing)?;
        Configuration {
            db: &self.db,
            scope: &self.extras_config_scope(session_id, internal_session).await,
            task: Some(task),
            entitlement: &self.entitlement_source,
            network_is_off: network_is_off(session, plan)
                && starts_in.is_none_or(|folder| folder.is_a_git_worktree_of_its_own()),
        }
        .refuse_launch(internal_session.extensions_request.as_ref(), &requests)
        .await
        .with_context(refusing)
        .map(|asked_about| comes_from_another.then_some(asked_about))
    }

    /// Refuse to launch a session whose role adds a third-party Extension to its
    /// `prompt`. Those of the task's own set are the launcher's to limit.
    async fn refuse_third_party_prompt(
        &self,
        session_id: &str,
        internal_session: &crate::models::InternalSession,
        task: &crate::task_config::TaskConfigInputs,
        plan: Option<&crate::sub_session_workspace::SubSessionLaunchPlan>,
        prompt: &ah_prompt_assembly::PromptSnapshot,
        asked_about: Option<&std::collections::BTreeSet<String>>,
    ) -> Result<()> {
        crate::third_party_extensions::Configuration {
            db: &self.db,
            scope: &self.extras_config_scope(session_id, internal_session).await,
            task: Some(task),
            entitlement: &self.entitlement_source,
            network_is_off: crate::third_party_extensions::network_is_off(
                &internal_session.session,
                plan,
            ),
        }
        .refuse_prompt(prompt, false, asked_about)
        .await
        .with_context(|| format!("refusing to launch session {session_id}"))
    }

    /// EX13/EX14: consume a session's structured `ExtensionsRequest` into the
    /// provisioned workspace, reusing the shared server consumption seam
    /// ([`crate::extensions_consume::consume_task_extras`]).
    ///
    /// Fail-closed: an Extension set the final enablement-resolution step
    /// refuses (`specs/Extensions.md` §"Slots"; Enabled-Practices EP1), or one
    /// that cannot be resolved, loaded or materialized, refuses the session's
    /// launch with the explained failure. A task that names an Extension runs
    /// with it or not at all; it never runs as if the Extension had not been
    /// asked for.
    ///
    /// Returns the session's Extension MCP configuration file when the set's
    /// MCP servers reach the agent through its launch (Claude Code), for the
    /// caller to pass as `--mcp-config`
    /// ([`session_extension_mcp_config`]), and the directories of the set's
    /// connectors the launcher is handed (it brokers their credentials and
    /// runs their shield patterns in the session's LLM proxy,
    /// [`crate::extensions_consume::ConsumedExtensions::handed_off_connectors`]).
    async fn consume_task_extras(
        &self,
        session_id: &str,
        internal_session: &crate::models::InternalSession,
        provisioned_workspace: Option<&std::path::Path>,
        task: &crate::task_config::TaskConfigInputs,
        request: &ah_rest_api_contract::ExtensionsRequest,
    ) -> Result<(Option<PathBuf>, Vec<PathBuf>)> {
        let workspace_root: PathBuf = provisioned_workspace
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| PathBuf::from(&internal_session.session.workspace.mount_path));
        let scope = self.extras_config_scope(session_id, internal_session).await;
        let agent = internal_session.session.agent.agent.software;
        let version = agent.extra_translation_capability().verified_version.to_string();
        let store = Self::extras_store_with_builtins();
        // EX9: consult the INJECTED entitlement source. Production wires the real
        // platform HTTP client (`with_entitlement_source`); a paid Extra is
        // materialized only when the org positively holds the SKU and refused
        // fail-closed otherwise. Free Extras never consult it.
        //
        // Credentials: the server process holds no device vault, so no
        // `secret-ref` resolver is injected here — a `secret-ref` option's
        // reference is left in place (never a plaintext secret) and resolution is
        // deferred to launch-time credential injection on the executor host,
        // where the daemon-synced team vault lives. See `SecretRefResolver`.
        match crate::extensions_consume::consume_task_extras_for_task(
            &self.db,
            &scope,
            Some(task),
            request,
            &store,
            agent,
            &version,
            &workspace_root,
            &self.entitlement_source,
            None,
            Some(session_id),
        )
        .await
        {
            Ok(Some(consumed)) => {
                for exclusion in &consumed.disabled {
                    info!(
                        session_id = %session_id,
                        extra = %exclusion.name,
                        "Disabled Extra excluded from the task set (EX16 fail-safe); nothing materialized"
                    );
                }
                info!(
                    session_id = %session_id,
                    extras = ?consumed.session_extras,
                    roles = consumed.roles.len(),
                    artifacts = consumed.artifacts.len(),
                    launch_mcp_servers = consumed.launch_mcp_servers.len(),
                    "Consumed structured ExtensionsRequest into task workspace"
                );
                let mcp_config =
                    session_extension_mcp_config(session_id, &consumed.launch_mcp_servers)
                        .with_context(|| format!("refusing to launch session {session_id}"))?;
                Ok((mcp_config, consumed.handed_off_connectors))
            }
            Ok(None) => session_extension_mcp_config(session_id, &[])
                .with_context(|| format!("refusing to launch session {session_id}"))
                .map(|mcp_config| (mcp_config, Vec::new())),
            Err(err) => Err(err.context(format!(
                "refusing to launch session {session_id}: its Extensions could not be resolved \
                 or materialized"
            ))),
        }
    }

    /// The task `session` belongs to and the execution contract it launches
    /// under: its own (a sub-session's, an operation's) or its task's. A
    /// failed read is an error, never "no contract".
    async fn launch_contract(
        &self,
        session: &Session,
        tenant: &TenantContext,
    ) -> Result<(Option<String>, Option<crate::admission::AdmittedContract>)> {
        let record = DbSessionStore::for_database(self.db.as_ref(), tenant)
            .get(&session.id)
            .await
            .with_context(|| format!("read session {}'s task", session.id))?;
        // A stored session is launched, resumed or relaunched only with every
        // limit of its task (`crate::task_limits`).
        if let Some(record) = record.as_ref() {
            Box::pin(crate::task_limits::refuse_work_without_the_tasks_limits(
                self.admission_database(),
                self.db.as_ref(),
                tenant,
                record.task_id.as_deref(),
                crate::task_limits::Entry::Stored("this session", record),
            ))
            .await
            .map_err(anyhow::Error::new)?;
        }
        // The durable row is the authority once it exists. Until it does, the
        // store's cache binding is: a session is published to the cache — from
        // which `process_queued_tasks` claims it — BEFORE its row is written
        // (`DatabaseSessionStore::cached_task_binding`). Reading only the row
        // in that window found "no task", and so no launch envelope: a session
        // naming a slot was refused at random ("its task has no launch
        // envelope"), and one naming none would have launched with the
        // launcher defaults while its task declared otherwise.
        let task_id = match record.and_then(|record| record.task_id) {
            Some(task_id) => Some(task_id),
            None => self.session_store.cached_task_binding(&session.id).await,
        };
        let org_id = tenant.org_id().as_ref().to_string();
        let contract = crate::admission::contract_for_launch(
            self.admission_database(),
            &org_id,
            &session.id,
            task_id.as_deref(),
        )
        .await
        .map_err(anyhow::Error::msg)?;
        Ok((task_id, contract))
    }

    /// Refuse to let `session` run again when it lacks a limit
    /// (`crate::task_limits`) or leaves repositories of its starting point out
    /// ([`crate::admission::refuse_leaving_repositories_out`]). One without a
    /// task and without a contract is judged by the sessions it descends from.
    async fn refuse_session_leaving_repositories_out(&self, session: &Session) -> Result<()> {
        let tenant = tenant_context_for_launch(session)?;
        let refused = |reason: String| {
            anyhow::Error::new(SessionControlRefused {
                session_id: session.id.clone(),
                verb: "resumed",
                reason,
            })
        };
        // A limit refuses before anything was started: the caller hears it as a
        // refusal, and puts the session's status back.
        let (task_id, contract) =
            Box::pin(self.launch_contract(session, &tenant)).await.map_err(|error| {
                match error.downcast::<crate::error::ServerError>() {
                    Ok(crate::error::ServerError::BadRequest(reason)) => refused(reason),
                    Ok(error) => anyhow::Error::new(error),
                    Err(error) => error,
                }
            })?;
        if task_id.is_some() || contract.is_some() {
            return crate::admission::refuse_leaving_repositories_out(contract.as_ref())
                .map_err(|error| refused(error.to_string()));
        }
        Box::pin(crate::admission::refuse_source_leaving_repositories_out(
            self.admission_database(),
            &tenant,
            &session.id,
        ))
        .await
        .map_err(|error| match error {
            crate::error::ServerError::AdmissionRefused { .. } => refused(error.to_string()),
            error => anyhow::Error::new(error),
        })
    }

    /// Read what `session`'s task contributes to its launch: the plan its
    /// stored launch envelope renders (`tasks.sub_session_launch`, read on
    /// every launch so it survives a daemon restart) and the task workspace.
    ///
    /// Every failure is a refusal to launch, never "no envelope": a session
    /// that should run sandboxed must not start unsandboxed because a read
    /// failed.
    ///
    /// A launch asks through [`Self::context_for_launch`].
    async fn task_launch_context(&self, session: &Session) -> Result<TaskLaunchContext> {
        let tenant = tenant_context_for_launch(session)?;
        // The execution contract the session launches under — its own (a
        // sub-session's, an operation's) or its task's — and a re-check of
        // the grants it was admitted with against what holds NOW
        // (`specs/Execution-Profiles.md` § "Admission"). A grant revoked while
        // the session waited refuses the launch: the persisted contract is a
        // record of what was admitted, never a grant of its own. A session
        // admitted before contracts existed has none and launches as before.
        let org_id = tenant.org_id().as_ref().to_string();
        let (task_id, contract) = self.launch_contract(session, &tenant).await?;
        // Every launch of a session comes through here, its first one and
        // each relaunch.
        crate::admission::refuse_leaving_repositories_out(contract.as_ref())?;
        if let Some(contract) = &contract {
            let refusals =
                crate::admission::reauthorize(self.admission_database(), &org_id, contract).await;
            if !refusals.is_empty() {
                anyhow::bail!(
                    "execution contract {} no longer holds at dispatch: {}",
                    contract.id,
                    crate::admission::describe(&refusals)
                );
            }
        }
        // A session may carry sudo settings that its contract does not have,
        // or have no contract.
        let refusals = crate::sudo_authority::judge_dispatch(
            self.admission_database(),
            &org_id,
            session.sandbox.as_ref().and_then(|sandbox| sandbox.sudo.as_ref()),
            contract.as_ref(),
        )
        .await;
        if !refusals.is_empty() {
            anyhow::bail!(
                "refusing to launch session {}: {}",
                session.id,
                crate::admission::describe(&refusals)
            );
        }

        // Asked apart from the contract above, which a session added to the
        // Manager's task launches under without being a Manager session.
        let manager = Box::pin(crate::admission::manager_session_contract(
            self.admission_database(),
            self.deployment_mode(),
            &org_id,
            &session.id,
            task_id.as_deref(),
        ))
        .await
        .map_err(anyhow::Error::msg)?;
        // A session with its own contract (a sub-session's, an operation's)
        // is asked by its task's, which is the one that names the Manager.
        let task_contract_is_managers = match (&contract, task_id.as_deref()) {
            (Some(own), Some(task_id)) if own.stored.session_id.is_some() => Box::pin(
                crate::admission::contract_for_task(self.admission_database(), &org_id, task_id),
            )
            .await
            .with_context(|| format!("read the execution contract of task {task_id}"))?
            .is_some_and(|task| admitted_for_manager(&task)),
            (Some(task), _) => admitted_for_manager(task),
            (None, _) => false,
        };
        let joined_managers_task = manager.is_none() && task_contract_is_managers;

        let Some(task_id) = task_id else {
            return Ok(TaskLaunchContext {
                plan: crate::sub_session_workspace::launch_plan(None, &session.task.labels)
                    .map_err(anyhow::Error::msg)?,
                task_workspace: None,
                contract,
                manager,
                joined_managers_task,
            });
        };
        let task = TaskStore::for_database(self.db.as_ref(), &tenant)
            .get(&TaskId(task_id.clone()))
            .await
            .with_context(|| format!("read task {task_id}"))?;
        let stored = crate::sub_session_workspace::stored_launch_envelope(
            self.db.as_ref(),
            &tenant,
            &task_id,
        )
        .await
        .map_err(anyhow::Error::msg)?;
        // Under a contract the envelope is the contract's `sub-sessions`: the
        // task's stored copy contributes only the supervisor channel, which is
        // bound at launch and is not part of the contract.
        let envelope = match &contract {
            None => stored,
            Some(contract) => contract
                .contract
                .fields
                .sub_sessions
                .as_ref()
                .map(|object| {
                    serde_json::from_value::<ah_rest_api_contract::SubSessionLaunchEnvelope>(
                        serde_json::Value::Object(object.clone()),
                    )
                    .map(|mut envelope| {
                        envelope.supervisor = stored.and_then(|stored| stored.supervisor);
                        envelope
                    })
                    .map_err(|error| {
                        anyhow::anyhow!(
                            "execution contract {}'s sub-session envelope is unreadable: {error}",
                            contract.id
                        )
                    })
                })
                .transpose()?,
        };
        let plan =
            crate::sub_session_workspace::launch_plan(envelope.as_ref(), &session.task.labels)
                .map_err(anyhow::Error::msg)?;
        Ok(TaskLaunchContext {
            plan,
            task_workspace: task.and_then(|task| task.workspace_path),
            contract,
            manager,
            joined_managers_task,
        })
    }

    /// Materialize the dependency closure `contract` pins as `session`'s
    /// workspace, and point the session at it (WA3,
    /// [`crate::contract_preparation`]). `Ok(None)`: nothing to prepare — no
    /// contract, a contract without a closure (launched as before), or a
    /// sub-session ([`is_sub_session_for_preparation`]), which works where
    /// its spawner placed it (its parent's workspace, or one derived from it:
    /// `crate::sub_session_workspace`).
    ///
    /// `contract` is the one the session launches under, read by
    /// [`Self::task_launch_context`]; a lookup that failed refused the launch
    /// there, so a session never reaches this point without knowing whether
    /// it is a sub-session.
    async fn prepare_contract_workspace(
        &self,
        session: &mut Session,
        contract: Option<&crate::admission::AdmittedContract>,
    ) -> Result<Option<PathBuf>> {
        // NSP5: a session admitted from a named starting point is prepared
        // from its publication exactly as the contraction record of its
        // contract says (`crate::named_starting_point_sessions`).
        if let Some(admitted) = contract {
            if prepares_from_named_starting_point(admitted) {
                return self
                    .boxed_prepare_named_starting_point_session(session, admitted)
                    .await
                    .map(Some);
            }
        }
        let Some(contract) = contract.filter(|contract| contract.contract.closure.is_some()) else {
            return Ok(None);
        };
        if is_sub_session_for_preparation(session, contract) {
            return Ok(None);
        }
        let Some(preparer) = self.contract_preparer.as_ref() else {
            anyhow::bail!(
                "refusing to launch session {}: its execution contract {} pins a dependency \
                 closure, and this executor has no project materializer to prepare it with",
                session.id,
                contract.id
            );
        };
        let tenant = tenant_context_for_launch(session)?;
        let org_id = tenant.org_id().as_ref().to_string();
        let prepared =
            preparer
                .prepare(&org_id, &session.id, &contract.contract)
                .await
                .map_err(|error| {
                    anyhow::anyhow!(
                        "refusing to launch session {}: its workspace could not be prepared under \
                     execution contract {}: {error}",
                        session.id,
                        contract.id
                    )
                })?;
        session.workspace.mount_path = prepared.destination.to_string_lossy().into_owned();
        Ok(Some(prepared.destination))
    }

    /// [`Self::prepare_named_starting_point_session`]'s future, built on the
    /// heap in a frame of its own (`Box::pin` of an `async fn` call would
    /// first materialize it in the launch's already large frame).
    #[inline(never)]
    fn boxed_prepare_named_starting_point_session<'a>(
        &'a self,
        session: &'a mut Session,
        admitted: &'a crate::admission::AdmittedContract,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<PathBuf>> + Send + 'a>> {
        Box::pin(self.prepare_named_starting_point_session(session, admitted))
    }

    /// [`Self::release_named_starting_point_session`]'s future, built on the
    /// heap in a frame of its own.
    #[inline(never)]
    fn boxed_release_named_starting_point_session<'a>(
        &'a self,
        session_id: &'a str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + 'a>> {
        Box::pin(self.release_named_starting_point_session(session_id))
    }

    /// Prepare `session` from the named starting point its admitted contract
    /// records (NSP5): `Preparer::start_session` under the contract's
    /// contraction record; the session root of the prepared view becomes the
    /// session's workspace. Refused (the launch fails) when the server keeps
    /// no named starting points, or the starting point moved since admission.
    async fn prepare_named_starting_point_session(
        &self,
        session: &mut Session,
        admitted: &crate::admission::AdmittedContract,
    ) -> Result<PathBuf> {
        let (sessions, org_id, key, record) = self.named_session_of(session, admitted)?;
        let root = sessions.prepare_session(&org_id, &key, &record, &session.id).await.map_err(
            |error| {
                anyhow::anyhow!(
                    "refusing to launch session {}: it could not be prepared from starting point \
                     {} under execution contract {}: {error}",
                    session.id,
                    record.starting_point,
                    admitted.id
                )
            },
        )?;
        session.workspace.mount_path = root.to_string_lossy().into_owned();
        Ok(root)
    }

    /// The named starting-point context of a session admitted from one.
    fn named_session_of(
        &self,
        session: &Session,
        admitted: &crate::admission::AdmittedContract,
    ) -> Result<(
        crate::named_starting_point_sessions::NamedSessions,
        String,
        ah_named_starting_points::UpdaterKey,
        ah_rest_api_contract::ContractContraction,
    )> {
        let record =
            admitted.contract.contraction.as_deref().cloned().ok_or_else(|| {
                anyhow::anyhow!("contract {} records no contraction", admitted.id)
            })?;
        let workspace = admitted.contract.workspace.as_ref().ok_or_else(|| {
            anyhow::anyhow!(
                "contract {} records a contraction of {} but no workspace",
                admitted.id,
                record.starting_point
            )
        })?;
        let sessions = self.named_sessions.as_deref().cloned().ok_or_else(|| {
            anyhow::anyhow!(
                "contract {} starts session {} from starting point {}, and this executor keeps \
                 no named starting points",
                admitted.id,
                session.id,
                record.starting_point
            )
        })?;
        let key = sessions
            .key(&workspace.id, &record.starting_point)
            .map_err(anyhow::Error::msg)?;
        let org_id = tenant_context_for_launch(session)?.org_id().as_ref().to_string();
        Ok((sessions, org_id, key, record))
    }

    /// The task a session belongs to: its durable row's binding, or — in the
    /// window between a session being cached and its row being written — the
    /// store's cache binding (see [`Self::task_launch_context`]).
    async fn session_task_id(&self, session: &Session) -> Result<Option<String>> {
        let tenant = tenant_context_for_launch(session)?;
        let record = DbSessionStore::for_database(self.db.as_ref(), &tenant)
            .get(&session.id)
            .await
            .with_context(|| format!("read session {}'s task", session.id))?;
        Ok(match record.and_then(|record| record.task_id) {
            Some(task_id) => Some(task_id),
            None => self.session_store.cached_task_binding(&session.id).await,
        })
    }

    /// The script/workflow operation the database binds `session` to as its
    /// execution, if any. Label-independent: read from the operation's own
    /// `bound_session_id` column.
    ///
    /// A PostgreSQL database this executor cannot open a tenant transaction on
    /// is the real-hosted worker login, which holds no signed tenant authority.
    /// No session there is an execution session: the control plane does not
    /// offer `script`/`workflow` operations on real-hosted
    /// (`handlers::operations::executes_locally`), so nothing can be bound.
    async fn execution_binding(&self, session: &Session) -> Result<Option<String>> {
        if self.db.backend() == ah_local_db::DatabaseBackend::Postgres
            && !self.db.has_tenant_transaction_context()
        {
            return Ok(None);
        }
        let tenant = tenant_context_for_launch(session)?;
        let Some(row) = ah_local_db::TaskOperationStore::new(self.db.as_ref(), &tenant)
            .get_by_session(&session.id)
            .await
            .with_context(|| format!("read the operation bound to session {}", session.id))?
        else {
            return Ok(None);
        };
        let operation_id = row.operation_id.clone();
        let stored =
            crate::task_operations::StoredOperation::from_row(row).map_err(anyhow::Error::msg)?;
        Ok(crate::task_operations::is_execution_kind(stored.record.kind).then_some(operation_id))
    }

    /// Run a durable operation's EXECUTION session (`script`/`workflow`),
    /// which the caller has claimed exclusively: plan from the operation's durable record, run the
    /// pinned program contained — leasing the operation while it runs — and
    /// report its outcome on the operation. See `crate::operation_execution`.
    async fn start_execution_session(
        &self,
        session_id: &str,
        mut internal_session: InternalSession,
        fence: crate::launch_fence::LaunchFence,
    ) -> Result<()> {
        use crate::operation_execution::{
            ExecutionTarget, LeaseState, Planned, build_command, outcome_of, plan,
            prepare_run_files, record_report, renew_lease, sandbox_for,
        };
        use crate::task_operations::ExecutionOutcome;

        // The caller (`start_task_inner`) has claimed the queued session.
        internal_session.session.status = SessionStatus::Provisioning;
        self.session_store.update_session(session_id, &internal_session).await?;

        let task_id = self.session_task_id(&internal_session.session).await?;
        let target = match ExecutionTarget::from_session(&internal_session.session, task_id) {
            Some(Ok(target)) => target,
            Some(Err(reason)) => anyhow::bail!("refusing execution session {session_id}: {reason}"),
            None => anyhow::bail!("session {session_id} is not an execution session"),
        };
        let settings = self.execution_settings.clone();

        // A run nobody is waiting for any more (its operation settled, or
        // moved to another attempt) starts nothing.
        if renew_lease(self.db.as_ref(), &target, &settings, None).await? == LeaseState::Lost {
            info!(%session_id, operation_id = %target.operation_id, "execution session fenced out before it started");
            self.transition_session_status(
                session_id,
                SessionStatus::Cancelled,
                Some(chrono::Utc::now()),
            )
            .await?;
            return Ok(());
        }

        let refuse = |outcome: ExecutionOutcome| {
            let db = Arc::clone(&self.db);
            let target = target.clone();
            async move { record_report(db.as_ref(), &target, outcome).await }
        };
        let operation = match ah_local_db::TaskOperationStore::new(self.db.as_ref(), &target.tenant)
            .get(&target.task_id, &target.operation_id)
            .await?
        {
            Some(row) => crate::task_operations::StoredOperation::from_row(row)
                .map_err(anyhow::Error::msg)?,
            None => anyhow::bail!(
                "execution session {session_id} names operation {} which does not exist",
                target.operation_id
            ),
        };
        let planned = plan(&operation, &settings.operations).map_err(anyhow::Error::msg)?;
        let execution_plan = match planned {
            Planned::Run(execution_plan) => execution_plan,
            Planned::Refused(outcome) => {
                warn!(%session_id, ?outcome, "execution refused before it started");
                refuse(outcome).await?;
                self.transition_session_status(
                    session_id,
                    SessionStatus::Failed,
                    Some(chrono::Utc::now()),
                )
                .await?;
                return Ok(());
            }
        };
        let envelope = crate::sub_session_workspace::stored_launch_envelope(
            self.db.as_ref(),
            &target.tenant,
            &target.task_id,
        )
        .await
        .map_err(anyhow::Error::msg)?;
        let sandbox = match sandbox_for(&internal_session.session, envelope.as_ref()) {
            Ok(sandbox) => sandbox,
            Err(reason) => {
                warn!(%session_id, %reason, "execution refused: no sandbox for a sandboxed task");
                refuse(ExecutionOutcome::NotStarted { detail: reason }).await?;
                self.transition_session_status(
                    session_id,
                    SessionStatus::Failed,
                    Some(chrono::Utc::now()),
                )
                .await?;
                return Ok(());
            }
        };
        let cwd = PathBuf::from(&internal_session.session.workspace.mount_path);
        if !cwd.is_dir() {
            let detail = format!("the task workspace {} does not exist", cwd.display());
            refuse(ExecutionOutcome::NotStarted { detail }).await?;
            self.transition_session_status(
                session_id,
                SessionStatus::Failed,
                Some(chrono::Utc::now()),
            )
            .await?;
            return Ok(());
        }
        let run_root =
            std::env::temp_dir().join(format!("ah-operation-runs-{}", std::process::id()));
        ensure_private_dir(&run_root)?;
        let files = prepare_run_files(&run_root, &execution_plan).with_context(|| {
            format!("prepare the run directory of execution session {session_id}")
        })?;
        // A registered command's execution reaches the SDK with a token bound
        // to its own operation (Graph-Workflows GW4); a script gets none.
        let credentials = match settings.sdk.as_ref() {
            Some(sdk) => crate::operation_execution::execution_sdk_environment(
                &sdk.issuer,
                &sdk.base_url,
                &operation,
                internal_session.session.org_id.as_deref(),
            )
            .map_err(anyhow::Error::msg)?,
            None => Vec::new(),
        };
        let command = build_command(
            &execution_plan,
            &files,
            &target.identity(),
            Some(&cwd),
            sandbox.as_ref(),
            &credentials,
        );

        // Stopped or cancelled before its program started: the operation
        // learns it did not start, and nothing runs (`crate::launch_fence`).
        if let Some(withdrawal) = fence.withdrawn().await {
            return self
                .abandon_withdrawn_execution(session_id, &target, &files.root, withdrawal)
                .await;
        }

        internal_session.session.status = SessionStatus::Running;
        internal_session.session.started_at = Some(chrono::Utc::now());
        self.session_store.update_session(session_id, &internal_session).await?;
        // The lease records that the program is about to start: an
        // interruption from here on may have performed effects.
        let started_at = chrono::Utc::now().to_rfc3339();
        if renew_lease(self.db.as_ref(), &target, &settings, Some(&started_at)).await?
            == LeaseState::Lost
        {
            info!(%session_id, "execution session fenced out before its program started");
            let _ = std::fs::remove_dir_all(&files.root);
            self.transition_session_status(
                session_id,
                SessionStatus::Cancelled,
                Some(chrono::Utc::now()),
            )
            .await?;
            return Ok(());
        }
        let _ = self
            .session_store
            .add_session_event(
                session_id,
                SessionEvent::log(
                    SessionLogLevel::Info,
                    format!(
                        "running {} for operation {} (attempt {}); its output is recorded as log \
                         data only",
                        command.program, target.operation_id, target.attempt
                    ),
                    None,
                    chrono::Utc::now().timestamp_millis() as u64,
                ),
            )
            .await;

        // Held across the spawn and the registration, as in an agent launch
        // (`start_task_inner`): a stop or cancel either reaches the launch
        // here and the program never runs, or retires the registered process.
        let held = fence.hold().await;
        if let Some(withdrawal) = *held {
            drop(held);
            return self
                .abandon_withdrawn_execution(session_id, &target, &files.root, withdrawal)
                .await;
        }

        let finish_store = Arc::clone(&self.session_store);
        let finish_db = Arc::clone(&self.db);
        let finish_target = target.clone();
        let timeout = execution_plan.timeout;
        let finish_session = session_id.to_string();
        let handle = AgentProcessHandle::spawn_contained(command, move |contained| async move {
            let now_ms = || chrono::Utc::now().timestamp_millis() as u64;
            // What the program printed is DATA: recorded as log events, never
            // read as its result, never as an engine directive.
            for (level, label, tail) in [
                (
                    SessionLogLevel::Info,
                    "stdout",
                    contained.process.stdout_tail.as_deref(),
                ),
                (
                    SessionLogLevel::Warn,
                    "stderr",
                    contained.process.stderr_tail.as_deref(),
                ),
            ] {
                if let Some(tail) = tail {
                    let _ = finish_store
                        .add_session_event(
                            &finish_session,
                            SessionEvent::log(level, format!("{label}:\n{tail}"), None, now_ms()),
                        )
                        .await;
                }
            }
            let outcome = outcome_of(&contained, &files, timeout);
            let succeeded = matches!(outcome, Some(ExecutionOutcome::Exited { .. }));
            if let Some(outcome) = outcome.clone() {
                if let Err(error) =
                    record_report(finish_db.as_ref(), &finish_target, outcome.clone()).await
                {
                    error!(session_id = %finish_session, %error, "could not record the execution report");
                }
                // The session's own record mirrors the outcome for views of
                // the session; the operation's report is the authority.
                if let Ok(Some(mut session)) = finish_store.get_session(&finish_session).await {
                    let labels = &mut session.session.task.labels;
                    if let ExecutionOutcome::Exited {
                        result: Some(result),
                    } = &outcome
                    {
                        labels.insert(
                            crate::output_schema::RESULT_LABEL.to_string(),
                            result.to_string(),
                        );
                    }
                    if let Some(reason) = crate::operation_execution::failure_reason(&outcome) {
                        labels.insert(
                            crate::output_schema::FAILURE_REASON_LABEL.to_string(),
                            reason.to_string(),
                        );
                    }
                    let _ = finish_store.update_session(&finish_session, &session).await;
                }
            }
            let _ = std::fs::remove_dir_all(&files.root);
            if succeeded {
                ah_core::agent_executor::AgentProcessOutcome::success(contained.process.exit_code)
            } else {
                contained.process
            }
        });
        self.running_tasks.write().await.insert(session_id.to_string(), handle.clone());
        drop(held);
        drop(fence);

        // Renew the lease while the program runs; a lost lease fences the run
        // out — its operation settled or moved on — and stops it.
        let executor = self.clone_for_background_task();
        let heartbeat_session = session_id.to_string();
        let period = (settings.lease / 3).max(Duration::from_millis(200));
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(period);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            ticker.tick().await;
            loop {
                ticker.tick().await;
                if handle.is_finished() || handle.is_stop_requested() {
                    break;
                }
                match renew_lease(executor.db.as_ref(), &target, &settings, None).await {
                    Ok(LeaseState::Held | LeaseState::Unbound) => {}
                    Ok(LeaseState::Lost) => {
                        warn!(session_id = %heartbeat_session, "execution fenced out: its operation no longer binds this run; stopping it");
                        if let Err(error) = executor.cancel_task(&heartbeat_session).await {
                            error!(session_id = %heartbeat_session, %error, "could not stop a fenced-out execution");
                        }
                        break;
                    }
                    Err(error) => {
                        // A failed renewal is retried on the next tick; the
                        // lease period is three of them.
                        warn!(session_id = %heartbeat_session, %error, "execution lease renewal failed");
                    }
                }
            }
        });
        Ok(())
    }

    async fn start_task_inner(&self, session_id: &str) -> Result<()> {
        // RUNNABLE only once its launch parameters are durable. They carry the
        // prompt and the labels that decide HOW the session runs, and a replica
        // other than the one that created it learns them only from the
        // database. Until then the session stays queued for a later poll.
        let Some(launch_params) = self.session_store.durable_launch_params(session_id).await?
        else {
            debug!(%session_id, "queued session has no durable launch parameters yet; not runnable");
            return Ok(());
        };

        // EXCLUSIVE: of two executors over one database, exactly one claims
        // the queued session (a compare-and-swap of its durable status) and
        // starts it — whichever way it runs. A session stopped or cancelled
        // while queued is no longer `queued`, so it is never claimed.
        self.launch_reached(session_id, crate::launch_fence::LaunchStage::Queued).await;
        if !self.session_store.claim_queued_session(session_id).await? {
            debug!(%session_id, "queued session already claimed by another executor");
            return Ok(());
        }
        // From the claim until the agent process is registered, a stop or
        // cancel records itself on the launch's fence (`crate::launch_fence`).
        let fence = self.launch_fences.open(session_id);
        // This launch is a new execution: a stop kept for an earlier
        // execution's recorder that never attached is not for it.
        self.undelivered_recorder_stops.lock().await.remove(session_id);
        self.launch_reached(session_id, crate::launch_fence::LaunchStage::Claimed).await;

        let Some(mut internal_session) = self.session_store.get_session(session_id).await? else {
            return Ok(()); // Session not found
        };
        // A stop or cancel that landed between the claim and the fence moved
        // the session on (to `stopping` or a terminal status); the copy read
        // here is the last one this launch writes from without checking, so
        // the check is here.
        match &internal_session.session.status {
            SessionStatus::Queued | SessionStatus::Provisioning => {}
            status if status.is_terminal() => {
                let status = status.clone();
                return self.abandon_withdrawn_launch(session_id, Some(status)).await;
            }
            SessionStatus::Stopping => {
                let status = fence.withdrawn().await.map(|withdrawal| withdrawal.status());
                return self.abandon_withdrawn_launch(session_id, status).await;
            }
            _ => {}
        }
        if let Some(withdrawal) = fence.withdrawn().await {
            return self.abandon_withdrawn_launch(session_id, Some(withdrawal.status())).await;
        }
        // The durable launch labels are the authority on how the session runs.
        // A view of the session that lacks one (read before its parameters were
        // visible) takes it from them, so the decision below never rests on a
        // partial view.
        for (key, value) in crate::models::parse_task_labels(launch_params.labels.as_deref()) {
            internal_session.session.task.labels.entry(key).or_insert(value);
        }

        // A durable operation's EXECUTION session runs the operation's pinned
        // program, never an agent (`crate::operation_execution`).
        if internal_session
            .session
            .task
            .labels
            .contains_key(crate::task_operations::EXECUTION_LABEL)
        {
            return self.start_execution_session(session_id, internal_session, fence).await;
        }

        // Defence in depth: whatever its labels say, a session the database
        // binds as a script/workflow operation's execution never runs an
        // agent.
        if let Some(operation_id) = self.execution_binding(&internal_session.session).await? {
            anyhow::bail!(
                "refusing to launch session {session_id} as an agent: it is the execution \
                 session of operation {operation_id}, which runs a program, not an agent"
            );
        }

        // Transition to provisioning
        internal_session.session.status = SessionStatus::Provisioning;
        self.session_store.update_session(session_id, &internal_session).await?;

        // Debug: trace which executor is starting which task (helps diagnose cross-cell issues)
        debug!(
            session_id = %session_id,
            executor_socket = %self.task_manager_socket_path.display(),
            "start_task: executor beginning task provisioning"
        );
        info!("Starting task {}: provisioning", session_id);

        // Determine working copy mode for workspace event emission.
        // The snapshot_provider field stores the requested mode (e.g., "in_place", "git_worktree", "overlay").
        let working_copy_mode_str = internal_session.session.workspace.snapshot_provider.clone();
        let needs_async_provisioning = !working_copy_mode_str.is_empty()
            && working_copy_mode_str != "in_place"
            && working_copy_mode_str != "in-place";

        // What the session's TASK decides about its launch — above all the
        // launch envelope, applied to every session of a task that declared
        // one. Read before any workspace is provisioned, so a session that
        // cannot be launched as its task declared costs nothing.
        let launch_context =
            match self.context_for_launch(&mut internal_session.session, None).await {
                Ok(context) => context,
                Err(error) => {
                    let error = error.context(format!(
                        "refusing to launch session {session_id} other than as its task declared"
                    ));
                    error!("{error:#}");
                    // The reason reaches the session's own record, so a caller
                    // learns why its launch was refused (a revoked grant names
                    // the grant).
                    let _ = self
                        .session_store
                        .add_session_event(
                            session_id,
                            SessionEvent::error(
                                format!("{error:#}"),
                                chrono::Utc::now().timestamp_millis() as u64,
                            ),
                        )
                        .await;
                    self.fail_task_start_after_workspace_error(
                        session_id,
                        &mut internal_session,
                        &working_copy_mode_str,
                        false,
                        &error,
                    )
                    .await?;
                    return Err(error);
                }
            };

        // Department SaaS Connectors M7f (decision E) and decision F3: a task
        // whose connectors declare `shield_patterns` it cannot run shielded
        // on the route below (a role's set, or a delegated VM, which is not
        // delivered the selection), or a third-party task whose connectors
        // declare credentials, is refused before its workspace is provisioned,
        // and its own record says why. A task this server launches itself
        // hands its pattern-declaring connectors to the launcher; a remote
        // REST hand-off delivers the selection to a server that does.
        let from_named_view =
            launch_context.contract.as_ref().is_some_and(prepares_from_named_starting_point);
        let checked_route = match self
            .refuse_unlaunchable_connector_set(
                session_id,
                &internal_session,
                from_named_view,
                launch_context.plan.as_ref(),
            )
            .await
        {
            Ok(route) => route,
            Err(error) => {
                error!(session_id = %session_id, error = %format!("{error:#}"), "refusing to launch");
                let _ = self
                    .session_store
                    .add_session_event(
                        session_id,
                        SessionEvent::error(
                            format!("{error:#}"),
                            chrono::Utc::now().timestamp_millis() as u64,
                        ),
                    )
                    .await;
                self.fail_task_start_after_workspace_error(
                    session_id,
                    &mut internal_session,
                    &working_copy_mode_str,
                    false,
                    &error,
                )
                .await?;
                return Err(error);
            }
        };

        if let Some(contract) = &launch_context.contract {
            info!(
                session_id = %session_id,
                contract = %contract.id,
                digest = %contract.digest,
                "launching under its admitted execution contract"
            );
        }

        // WA3: a session whose contract pins a dependency closure works in
        // that closure, materialized through the confined preparer with the
        // credentials the contract releases (`crate::contract_preparation`).
        // It runs after the grants were re-checked above and before the
        // working copy is provisioned, which then starts from the prepared
        // workspace. A preparation that fails refuses the launch.
        // Boxed: the preparation's future (a plan and a materialize through
        // the project-materializer client) would otherwise be inlined into this
        // launch's already large future and overflow a worker thread's stack.
        match Box::pin(self.prepare_contract_workspace(
            &mut internal_session.session,
            launch_context.contract.as_ref(),
        ))
        .await
        {
            Ok(Some(prepared)) => {
                info!(
                    session_id = %session_id,
                    workspace = %prepared.display(),
                    "prepared the session's workspace under its execution contract"
                );
                self.session_store.update_session(session_id, &internal_session).await?;
            }
            Ok(None) => {}
            Err(error) => {
                error!("{error:#}");
                let _ = self
                    .session_store
                    .add_session_event(
                        session_id,
                        SessionEvent::error(
                            format!("{error:#}"),
                            chrono::Utc::now().timestamp_millis() as u64,
                        ),
                    )
                    .await;
                self.fail_task_start_after_workspace_error(
                    session_id,
                    &mut internal_session,
                    &working_copy_mode_str,
                    false,
                    &error,
                )
                .await?;
                return Err(error);
            }
        }

        // Emit workspace provisioning event for async provisioning modes.
        // This allows clients to track provisioning progress via SSE.
        if needs_async_provisioning {
            let _ = self
                .session_store
                .add_session_event(
                    session_id,
                    SessionEvent::workspace_provisioning(
                        &working_copy_mode_str,
                        None,
                        chrono::Utc::now().timestamp_millis() as u64,
                    ),
                )
                .await;
        }

        // Provision workspace. A session prepared from a named starting point
        // works in its prepared view: no other starting point is selected on
        // top of it (`provision_workspace`'s `from_named_view`).
        let from_named_view =
            launch_context.contract.as_ref().is_some_and(prepares_from_named_starting_point);
        let folder_before = internal_session.session.workspace.mount_path.clone();
        let (provisioned_workspace, provisioned_cleanup) = match self
            .provision_workspace_on_checked_route(
                &mut internal_session.session,
                from_named_view,
                checked_route,
            )
            .await
        {
            Ok(WorkspaceProvisioningOutcome::LocalExecution {
                provisioned_workspace,
                cleanup,
            }) => (provisioned_workspace, cleanup),
            Ok(WorkspaceProvisioningOutcome::RemoteRestExecution {
                target_rest_url,
                target_workspace_identity,
            }) => {
                self.dispatch_remote_rest_task(
                    session_id,
                    &mut internal_session,
                    &working_copy_mode_str,
                    needs_async_provisioning,
                    target_rest_url,
                    target_workspace_identity,
                    launch_context.plan.is_some(),
                )
                .await?;
                return Ok(());
            }
            Ok(WorkspaceProvisioningOutcome::DelegatedVmSession(outcome)) => {
                self.record_delegated_vm_session(session_id, &mut internal_session, &outcome)
                    .await?;
                return Ok(());
            }
            Err(e) => {
                error!(
                    "Workspace provisioning failed for task {}: {}",
                    session_id, e
                );
                // A sub-session that asked for a workspace of its own learns
                // why it did not get one from its own record.
                if internal_session
                    .session
                    .task
                    .labels
                    .contains_key(crate::sub_session_workspace::WORKSPACE_STATE_LABEL)
                {
                    internal_session.session.task.labels.extend(
                        crate::sub_session_workspace::failed_labels(&format!("{e:#}")),
                    );
                }
                // Without a provisioning event the session's record says why.
                if !needs_async_provisioning {
                    let _ = self
                        .session_store
                        .add_session_event(
                            session_id,
                            SessionEvent::error(
                                e.to_string(),
                                chrono::Utc::now().timestamp_millis() as u64,
                            ),
                        )
                        .await;
                }
                self.fail_task_start_after_workspace_error(
                    session_id,
                    &mut internal_session,
                    &working_copy_mode_str,
                    needs_async_provisioning,
                    &e,
                )
                .await?;
                return Err(e);
            }
        };

        // A workspace a SUB-SESSION asked for (`crate::sub_session_workspace`)
        // outlives the session: the loop that asked for it collects the work
        // committed there after the agent has stopped — including after it was
        // stopped or cancelled — and releases it with the cleanup token the
        // session record carries. Registering it here would let a stop or a
        // cancel destroy the only copy of that work before it was collected.
        let requested_by_spawner = internal_session
            .session
            .task
            .labels
            .contains_key(crate::sub_session_workspace::WORKSPACE_STATE_LABEL);
        let held = match provisioned_cleanup.filter(|_| !requested_by_spawner) {
            Some(cleanup) => {
                self.hold_provisioned_workspace(session_id, &mut internal_session, cleanup)
                    .await;
                true
            }
            None => false,
        };

        // If workspace was provisioned, update session's mount_path with the new path
        if let Some(ref workspace_path) = provisioned_workspace {
            internal_session.session.workspace.mount_path =
                workspace_path.to_string_lossy().to_string();
        }
        // The mount path and the cleanup handle reach the record in one write,
        // before the agent starts: from here on a stop or cancel releases the
        // workspace whichever server process receives it.
        if held || provisioned_workspace.is_some() {
            self.session_store.update_session(session_id, &internal_session).await?;
            if let Some(ref workspace_path) = provisioned_workspace {
                info!(
                    "Updated session {} mount_path to: {}",
                    session_id,
                    workspace_path.display()
                );
            }
        }

        // EX13/EX14: CONSUME the structured `ExtensionsRequest` the task-creation seam
        // stashed for this session — resolve the effective session-affecting set
        // via the SHARED EX12 resolver over the org's merged `extensions` fragment +
        // the request's `with`/`without`, thread the per-task `options` into
        // materialization, and materialize the per-role sets — into the provisioned
        // workspace. Best-effort: a resolution/materialization hiccup is logged, not
        // fatal (no credentials are injected on this path, so a failure only omits
        // skill/MCP artifacts), except a set the final enablement step refuses,
        // which refuses the launch. A disabled `affects_sessions = true` Extra is
        // excluded by the resolver (EX16 fail-safe).
        // The request is the one stored with the session
        // (`InternalSession::extensions_request`), so a relaunch reads the same one;
        // one stored but unreadable refuses the launch.
        //
        // Every task key this launch reads — the Extensions below, the prompt,
        // the session's telemetry — and its launcher resolve from one set of
        // inputs, gathered here once its workspace path is final
        // (`specs/Configuration.md` § "Per-task resolution", CKS-M2).
        let task_config = match self.gather_task_config(session_id, &internal_session).await {
            Ok(task_config) => task_config,
            Err(error) => {
                error!(session_id = %session_id, error = %format!("{error:#}"), "refusing to launch");
                let _ = self
                    .session_store
                    .add_session_event(
                        session_id,
                        SessionEvent::error(
                            format!("{error:#}"),
                            chrono::Utc::now().timestamp_millis() as u64,
                        ),
                    )
                    .await;
                self.fail_task_start_after_workspace_error(
                    session_id,
                    &mut internal_session,
                    &working_copy_mode_str,
                    false,
                    &error,
                )
                .await?;
                return Err(error);
            }
        };
        let stored_extras = stored_task_extensions_request(&internal_session, session_id);
        let task_extensions_request = stored_extras.as_ref().ok().cloned().flatten();
        let asked = self
            .refuse_third_party_extensions(
                session_id,
                &internal_session,
                &task_config,
                launch_context.plan.as_ref(),
                Some(LaunchFolder {
                    folder: Path::new(&internal_session.session.workspace.mount_path),
                    not_its_own: [
                        Some(folder_before.as_str()),
                        launch_context.task_workspace.as_deref(),
                    ],
                }),
            )
            .await;
        let (asked_about, refused) = match asked {
            Ok(asked_about) => (asked_about, None),
            Err(error) => (None, Some(error)),
        };
        let consumed = match (refused, &stored_extras, task_extensions_request.as_ref()) {
            (Some(refused), _, _) => Some(Err(refused)),
            (None, Err(error), _) => Some(Err(anyhow::anyhow!("{error:#}"))),
            (None, Ok(_), Some(extensions_request)) => Some(
                self.consume_task_extras(
                    session_id,
                    &internal_session,
                    provisioned_workspace.as_deref(),
                    &task_config,
                    extensions_request,
                )
                .await,
            ),
            (None, Ok(_), None) => None,
        };
        let mut extension_mcp_config: Option<PathBuf> = None;
        let mut handed_off_connectors: Vec<PathBuf> = Vec::new();
        if let Some(consumed) = consumed {
            match consumed {
                Ok((mcp_config, handed_off)) => {
                    extension_mcp_config = mcp_config;
                    handed_off_connectors = handed_off;
                }
                Err(error) => {
                    // The task's Extensions were refused, or could not be resolved or
                    // materialized: the agent does not start, and the session's own
                    // record says why.
                    // `start_task` releases the workspace provisioned above.
                    error!(session_id = %session_id, error = %format!("{error:#}"), "refusing to launch");
                    let _ = self
                        .session_store
                        .add_session_event(
                            session_id,
                            SessionEvent::error(
                                format!("{error:#}"),
                                chrono::Utc::now().timestamp_millis() as u64,
                            ),
                        )
                        .await;
                    self.fail_task_start_after_workspace_error(
                        session_id,
                        &mut internal_session,
                        &working_copy_mode_str,
                        false,
                        &error,
                    )
                    .await?;
                    return Err(error);
                }
            }
        }

        // Enabled-Practices EP2: the session's prompt, assembled once at
        // creation through the one assembly function the CLI shares
        // (`crate::session_prompt`), or reused from its recorded snapshot. An
        // assembly failure — a missing asset, a failing prompt program, an
        // unresolved option — refuses the launch like a refused Extension set:
        // a session whose instructions were silently dropped would look
        // configured and not be.
        let assembled = crate::session_prompt::session_prompt_snapshot(
            &self.db,
            session_id,
            &internal_session.session,
            Some(&task_config),
            task_extensions_request.as_ref(),
            &self.entitlement_source,
        )
        .await;
        let assembled = match assembled {
            Ok(Some(prompt)) => self
                .refuse_third_party_prompt(
                    session_id,
                    &internal_session,
                    &task_config,
                    launch_context.plan.as_ref(),
                    &prompt,
                    asked_about.as_ref(),
                )
                .await
                .map(|()| Some(prompt)),
            other => other,
        };
        let prompt_snapshot = match assembled {
            Ok(snapshot) => snapshot,
            Err(error) => {
                let error = error.context(format!(
                    "refusing to launch session {session_id}: its prompt could not be assembled"
                ));
                error!(session_id = %session_id, error = %format!("{error:#}"), "refusing to launch");
                let _ = self
                    .session_store
                    .add_session_event(
                        session_id,
                        SessionEvent::error(
                            format!("{error:#}"),
                            chrono::Utc::now().timestamp_millis() as u64,
                        ),
                    )
                    .await;
                self.fail_task_start_after_workspace_error(
                    session_id,
                    &mut internal_session,
                    &working_copy_mode_str,
                    false,
                    &error,
                )
                .await?;
                return Err(error);
            }
        };

        // Emit workspace ready event after successful provisioning.
        let mount_path = &internal_session.session.workspace.mount_path;
        if !mount_path.is_empty() && mount_path != "/tmp/workspace" {
            let provider = match working_copy_mode_str.as_str() {
                "overlay" => "agentharborfs".to_string(),
                "cow_overlay" | "cow-overlay" => cow_overlay_provider(
                    &working_copy_mode_str,
                    &internal_session.session.workspace.snapshot_preference,
                ),
                "snapshot" => internal_session
                    .session
                    .workspace
                    .snapshot_preference
                    .first()
                    .cloned()
                    .unwrap_or_else(|| "auto".to_string()),
                "git_worktree" | "worktree" => "git".to_string(),
                _ => "none".to_string(),
            };
            let _ = self
                .session_store
                .add_session_event(
                    session_id,
                    SessionEvent::workspace_ready(
                        mount_path,
                        &working_copy_mode_str,
                        &provider,
                        chrono::Utc::now().timestamp_millis() as u64,
                    ),
                )
                .await;
        }

        // A session spawned into a named worktree (`{ path }`) is checked again
        // now, right before its agent starts: the directory may have been
        // removed — or replaced by something else — since the spawn was
        // accepted.
        if let Err(reason) = crate::sub_session_workspace::revalidate_requested_path(
            &internal_session.session.task.labels,
            &internal_session.session.workspace.mount_path,
            launch_context.task_workspace.as_deref(),
        ) {
            let error = anyhow::anyhow!("refusing to launch session {session_id}: {reason}");
            self.fail_task_start_after_workspace_error(
                session_id,
                &mut internal_session,
                &working_copy_mode_str,
                false,
                &error,
            )
            .await?;
            return Err(error);
        }

        // A session branch's child resumes the native session its branch
        // seeded in its workspace (`crate::branch_resume`). A record that
        // cannot be honoured fails the launch: launching the child fresh would
        // silently drop the history it was branched to continue.
        let branch_resume = match crate::branch_resume::resume_launch_for(&internal_session.session)
        {
            Ok(resume) => resume,
            Err(reason) => {
                let error = anyhow::anyhow!("refusing to launch session {session_id}: {reason}");
                self.fail_task_start_after_workspace_error(
                    session_id,
                    &mut internal_session,
                    &working_copy_mode_str,
                    false,
                    &error,
                )
                .await?;
                return Err(error);
            }
        };

        // Stopped or cancelled while it was provisioning: the workspace is
        // released (its cleanup is registered above) and nothing starts.
        self.launch_reached(session_id, crate::launch_fence::LaunchStage::Provisioned)
            .await;
        if let Some(withdrawal) = fence.withdrawn().await {
            return self.abandon_withdrawn_launch(session_id, Some(withdrawal.status())).await;
        }

        // Transition to running and start the process
        internal_session.session.status = SessionStatus::Running;
        internal_session.session.started_at = Some(chrono::Utc::now());
        self.session_store.update_session(session_id, &internal_session).await?;

        info!("Starting task {}: running", session_id);

        // Ensure the task manager socket is available for recorder interaction
        self.ensure_task_manager_listener().await?;
        let tm_socket = self.task_manager_socket_path.clone();

        // Allocate a follower session socket path for this task. Keep the name short
        // to satisfy platform sockaddr length limits.
        let session_socket_path = {
            let path = rest_session_socket_path(self.socket_dir.as_deref(), session_id);
            #[cfg(unix)]
            let _ = std::fs::remove_file(&path);
            {
                let mut guard = self.session_socket_paths.lock().await;
                guard.insert(session_id.to_string(), path.clone());
            }
            path
        };

        // Build sandbox CLI arguments from session's sandbox config.
        // These will be appended to the agent command line.
        //
        // `get_agent_command` selects no sandbox profile, so the launcher's
        // resolver picks its default (`local`) for a task with no `sandbox`;
        // a task naming `sandbox.profile = "disabled"` gets `--no-sandbox`
        // (`sandbox_extra_cli_args_for_session`).
        let mut extra_cli_args = sandbox_extra_cli_args_for_session(&internal_session.session)?;
        extra_cli_args.extend(allowed_tools_cli_args(&internal_session.session));
        extra_cli_args.extend(account_choice_cli_args(&internal_session.session)?);
        // The Extension MCP servers the agent takes through its launch
        // (`session_extension_mcp_config`): the launcher merges them into the
        // session's own `--mcp-config`, never into a file in the workspace.
        if let Some(mcp_config) = &extension_mcp_config {
            extra_cli_args.push("--mcp-config".to_string());
            extra_cli_args.push(mcp_config.to_string_lossy().into_owned());
        }
        let mut env_vars = self.agent_env_overrides.clone();
        // A Manager launched from the command line: the variables of its
        // launch configuration (`manager_feed_launch_env`), before every
        // variable this launch sets itself, which therefore wins.
        // Only a Manager session has them.
        if launch_context.manager.is_some() {
            env_vars.extend(
                manager_feed_launch_env(&internal_session.session)
                    .with_context(|| format!("refusing to launch session {session_id}"))?,
            );
        }
        // Department SaaS Connectors M7d: the task's credentialed connectors,
        // handed to the launcher, which starts the session's egress broker for
        // them and gives their servers (in the `--mcp-config` above) its proxy
        // and CA; their credentials reach the session only as placeholders.
        // M7f: and the task's pattern-declaring connectors, whose
        // `shield_patterns` the launcher hands to the session's LLM proxy, or
        // refuses the launch.
        push_handed_off_connectors_env(&mut env_vars, &handed_off_connectors)
            .with_context(|| format!("refusing to launch session {session_id}"))?;
        // The task's launch envelope, rendered from the copy stored on the task
        // row (`crate::sub_session_workspace`): its launcher flags, its
        // supervisor channel, and the credential scrub (`envelope_launch`).
        let envelope = envelope_launch(
            launch_context.plan.as_ref(),
            internal_session.session.agent.agent.software.cli_arg(),
            &mut env_vars,
        );
        extra_cli_args.extend(envelope.args.iter().cloned());
        push_origin_front_end_env(&mut env_vars, &internal_session.session);
        // SDS5: the session's capability token, after the envelope so no
        // plan or override can replace it. SDS7: it lists the contract's
        // `data-sources` grant.
        self.push_session_capability_env(
            &mut env_vars,
            session_id,
            launch_context.contract.as_ref(),
        )?;
        self.push_manager_credential_env(
            &mut env_vars,
            session_id,
            internal_session
                .session
                .org_id
                .as_deref()
                .unwrap_or(ah_local_db::DEFAULT_TENANT_ID),
            &launch_context,
        )
        .await;
        // Reporting is a resolved launch fact, even when this SDK session's
        // ledger lives on a different host from its launcher. Scope the
        // snapshot to this id so a nested launch cannot inherit it as its own.
        // OpenTelemetry (M1): the session's trace context, handed to the
        // recorder and, through it, to the proxy.
        env_vars.extend(
            self.session_trace_env(session_id, &internal_session.session.parent_session_ids)
                .await,
        );
        // OpenTelemetry (M4): the session's telemetry table and the session
        // attributes its recorder exports with; the daemon's own are withheld
        // (`telemetry_remove`, applied with the envelope's removals below).
        let telemetry = self.session_telemetry_env(&internal_session.session, &task_config).await;
        env_vars.extend(telemetry.set);
        let telemetry_remove = telemetry.remove;
        env_vars.push((
            "AH_LAUNCH_REPORTING_CONTEXT".into(),
            serde_json::json!({
                "session_id": session_id,
                "parent_session_ids": internal_session.session.parent_session_ids,
                "reuse_prompt": internal_session.session.forked_from.is_some()
                    || internal_session.session.continues_from.is_some(),
            })
            .to_string(),
        ));

        // Tell the launcher's task-event forwarder to stream structured
        // `SessionEvent`s directly to our `task_manager_socket_path` instead of
        // routing them through `DaemonSessionClient` (which would auto-spawn
        // the unified daemon and write events to a separate `events.ahr` we
        // never read). Without this, ToolUse / ToolResult / Thought / Log
        // events emitted by the inner ACP launcher (`acp_client.rs`) reach the
        // daemon but never the REST server's `session_store`, so SSE
        // subscribers see only the status/workspace events that the executor
        // emits directly. Mirrors the LocalTaskHarness flow which sets the
        // same env var. See `spawn_task_event_forwarder` in
        // `crates/ah-tui/src/acp_client.rs` for the runtime branch.
        env_vars.push(("AH_TASK_MANAGER_DIRECT_SOCKET".to_string(), "1".to_string()));

        // The spawned `ah agent ...` process may create nested terminal
        // session sockets for ACP `terminal/create` calls. Do not inherit a
        // deeply nested runner `AH_SOCKET_DIR`: Unix-domain socket paths have a
        // small SUN_LEN budget, and appending `sessions/<uuid>.sock` can exceed
        // it before the terminal command starts. Give the child a short,
        // per-session base; the explicit task-manager/session sockets above
        // remain the REST server integration points.
        //
        // The directory's name is predictable, so it must be one this daemon
        // created (or owns, owner-only): a directory another user planted there
        // would receive the session's sockets — and its prompt file.
        let child_socket_dir = rest_child_socket_dir(session_id);
        ensure_private_dir(&child_socket_dir).with_context(|| {
            format!("prepare the private child socket directory for session {session_id}")
        })?;
        env_vars.push((
            "AH_SOCKET_DIR".to_string(),
            child_socket_dir.to_string_lossy().to_string(),
        ));
        // The launcher resolves every configuration of the task from the
        // inputs this launch resolved from, named in `AH_TASK_CONFIG` (CKS-M2).
        let task_config_file =
            crate::task_config::write_task_config_file(&child_socket_dir, &task_config)
                .with_context(|| format!("refusing to launch session {session_id}"))?;
        push_task_config_env(&mut env_vars, &task_config_file);

        // M10: the session's `ah agent record` runs its live Anti-Halting
        // Monitor (on the bridge the shim in the agent's commands reports to;
        // see `CommandTraceBridgeConfig::anti_halting`) and publishes each
        // concluded stall to this session's notification queue. It resolves
        // that queue the way `ah agent notifications` does — the daemon database
        // `AH_DAEMON_DB_PATH` names, in the organization `AH_TENANT_ID`
        // names — so it is told this server's database and the session's
        // organization. The evidence directory follows `--repo` (the
        // session's workspace) and `[anti_halting]` comes with `--config`.
        let session_org = internal_session
            .session
            .org_id
            .clone()
            .unwrap_or_else(|| ah_local_db::DEFAULT_TENANT_ID.to_string());
        apply_anti_halting_recorder_env(
            &mut env_vars,
            self.session_database_path.as_deref(),
            &session_org,
        );

        // Add ACP launch command if specified in the agent configuration.
        // This allows REST API clients to specify a custom ACP agent command like:
        //   --acp-agent-cmd "mock-agent --scenario /path/to/scenario.yaml"
        if let Some(ref acp_cmd) = internal_session.session.agent.acp_stdio_launch_command {
            let acp_cmd_string = acp_cmd.to_command_string();
            extra_cli_args.push("--acp-agent-cmd".to_string());
            extra_cli_args.push(acp_cmd_string.clone());
            env_vars.push(("AH_ACP_AGENT_CMD".to_string(), acp_cmd_string.clone()));
            debug!(
                session_id = %session_id,
                acp_cmd = %acp_cmd_string,
                "Using ACP stdio launch command from agent config"
            );
        }

        // Direct sessions retain their requested/default output mode. Legacy
        // and task sessions without this durable option remain single-turn.
        if internal_session.non_interactive() {
            extra_cli_args.push("--non-interactive".to_string());
        }

        // Set up command tracing if enabled.
        // The CommandTraceBridge listens on a Unix socket for command execution events
        // from the shim (LD_PRELOAD/DYLD_INSERT_LIBRARIES) and forwards them as
        // SessionEvents to SSE clients.
        if self.enable_command_tracing {
            match self
                .start_command_trace_bridge(session_id, &env_vars, launch_context.plan.as_ref())
                .await
            {
                Ok(socket_path) => {
                    info!(
                        session_id = %session_id,
                        socket_path = %socket_path.display(),
                        "Command trace bridge started"
                    );
                    // Pass the socket path to the agent via environment variable
                    env_vars.push((
                        "AH_CMDTRACE_SOCKET".to_string(),
                        socket_path.to_string_lossy().to_string(),
                    ));
                }
                Err(e) => {
                    // Log the error but don't fail the task - command tracing is optional
                    warn!(
                        session_id = %session_id,
                        error = %e,
                        "Failed to start command trace bridge, continuing without command tracing"
                    );
                }
            }
        }

        // Configure LLM provider environment variables if specified in the session.
        // This allows agents to connect to the LLM backend configured via REST API.
        // Transparent request-capture agents whose native wire IGNORES base-URL
        // overrides must NOT receive a `--llm-api` override: under
        // `AH_REQUEST_CAPTURE` they reach the backend through the connect-redirect
        // MITM (which rewrites the connect to their REAL provider host), so a
        // `--llm-api=<mock>` would instead point the agent DIRECTLY at the mock
        // origin (not in the connect-redirect host set), bypassing the MITM.
        // Cursor is such an agent: `--llm-api` sets `CURSOR_API_ENDPOINT` to the
        // mock and cursor-agent fails its native auth / hosted validation (exit 1)
        // — see specs/3rd-Party-Agents/Cursor-Recording-Notes.md and
        // crates/ah-cli/tests/remote_agent_matrix.rs.
        // Only a task that *requires* capture keeps cursor off the override:
        // by default a launch with its own endpoint is not wrapped
        // (specs/LLM-Request-Capture.md § "When capture runs").
        self.apply_session_llm_provider(
            session_id,
            &internal_session.session,
            &mut env_vars,
            &mut extra_cli_args,
        )?;

        // Determine the agent type to use for spawning.
        // If an ACP launch command is specified, use the ACP agent type to enable
        // the ACP bridge for communication with the external agent.
        let agent_type = if internal_session.session.agent.acp_stdio_launch_command.is_some() {
            "acp".to_string()
        } else {
            internal_session.session.agent.agent.software.cli_arg().to_string()
        };
        let launch_model = rest_launch_model(
            &internal_session.session.agent.agent.software,
            &internal_session.session.agent.model,
            internal_session.session.llm_provider.as_ref(),
            internal_session.session.agent.acp_stdio_launch_command.as_ref(),
        );

        // The assembled prompt travels to the launcher as a file, delivered
        // verbatim (`--prompt-snapshot`). Every launcher takes it, `ah acp
        // client` included: an external ACP agent has no system-prompt
        // channel, so the launcher puts the system text in front of the first
        // user turn (the `assembly` delivery the snapshot records for it).
        if let Some(snapshot) = prompt_snapshot.as_ref() {
            let path = crate::session_prompt::write_snapshot_file(&child_socket_dir, snapshot)?;
            extra_cli_args.push("--prompt-snapshot".to_string());
            extra_cli_args.push(path.to_string_lossy().into_owned());
        }

        // Determine the working copy mode for the agent process.
        //
        // If the executor already provisioned the workspace (provisioned_workspace is Some),
        // the agent should use in-place mode to avoid double provisioning. The executor has
        // already created the worktree/overlay/snapshot, and the agent should just run in
        // the provisioned directory.
        //
        // If no provisioning was needed (in_place mode), use the original mode from config.
        let working_copy_mode = if provisioned_workspace.is_some() {
            debug!(
                session_id = %session_id,
                requested_mode = %internal_session.session.workspace.snapshot_provider,
                "Workspace already provisioned by executor, using in-place mode for agent"
            );
            WorkingCopyMode::InPlace
        } else {
            let mode =
                parse_working_copy_mode(&internal_session.session.workspace.snapshot_provider);
            debug!(
                session_id = %session_id,
                requested_mode = %internal_session.session.workspace.snapshot_provider,
                resolved_mode = ?mode,
                "Using working copy mode from session configuration"
            );
            mode
        };

        // When overlay mode is delegated to the agent (not provisioned by executor),
        // explicitly select the AgentHarborFS snapshot provider. Without this, auto-detection
        // would pick ZFS (score 90) over AgentHarborFS (score 80), even though the source
        // resides inside the AgentHarborFS FUSE mount.
        //
        // Transport-specific modes (overlay_fskit, overlay_interpose) use their
        // respective --fs-snapshots variant so the agent fails hard if that specific
        // transport is unavailable, rather than silently falling back.
        if matches!(working_copy_mode, WorkingCopyMode::CowOverlay)
            && provisioned_workspace.is_none()
        {
            let original_mode = &internal_session.session.workspace.snapshot_provider;
            let fs_snapshots_arg = cow_overlay_provider(
                original_mode,
                &internal_session.session.workspace.snapshot_preference,
            );

            // FSKit-selecting modes ("agentharborfs-fskit", or "agentharborfs" which resolves
            // to FSKit on macOS) delegate `ah branch create` to the agent. Pin the
            // shared, daemon-provisioned FSKit mount so the agent REUSES it (a
            // handoff-able `owns_mount == false` branch) instead of creating a
            // throwaway *owned* mount it cannot hand off across the launcher/agent
            // process boundary — see `AgentHarborFsProvider::release_cleanup_ownership`
            // and `resolve_shared_fskit_mount`. Harmless for interpose (which
            // ignores this env var), so we skip only the explicit interpose case.
            if fs_snapshots_arg != "agentharborfs-interpose" {
                match resolve_shared_fskit_mount() {
                    Some(mount) => {
                        env_vars.retain(|(k, _)| k != "AGENTHARBORFS_FSKIT_MOUNT_POINT");
                        env_vars.push((
                            "AGENTHARBORFS_FSKIT_MOUNT_POINT".to_string(),
                            mount.to_string_lossy().into_owned(),
                        ));
                        info!(
                            session_id = %session_id,
                            mount = %mount.display(),
                            fs_snapshots = fs_snapshots_arg,
                            "Pinned shared FSKit mount for delegated overlay agent"
                        );
                    }
                    None => {
                        warn!(
                            session_id = %session_id,
                            fs_snapshots = fs_snapshots_arg,
                            "FSKit overlay requested but no shared FSKit mount found \
                             (provision via `just create-test-filesystems` or the \
                             ah-fs-snapshots daemon); the agent will attempt an owned \
                             mount and fail to hand off cleanup ownership"
                        );
                    }
                }
            }

            extra_cli_args.push("--fs-snapshots".to_string());
            extra_cli_args.push(fs_snapshots_arg.clone());
            // The provider is named only to prepare the overlay. Naming one
            // would otherwise opt the agent into continuous per-tool-call hook
            // snapshots; a REST session's continuous snapshots are the
            // server's own, taken only on the session's explicit opt-in
            // (`auto_snapshot::session_snapshot_provider`).
            extra_cli_args.push("--continuous-snapshots".to_string());
            extra_cli_args.push("off".to_string());
            debug!(
                session_id = %session_id,
                fs_snapshots = fs_snapshots_arg,
                original_mode = %original_mode,
                "Added --fs-snapshots for cow-overlay mode delegated to agent"
            );
        }

        // Disable filesystem snapshots for agents unless a launch decision above
        // selected a specific provider. Auto-snapshot attempts can slow down
        // execution significantly, but clap rejects duplicate --fs-snapshots flags.
        ensure_fs_snapshots_arg(&mut extra_cli_args, "disable");

        if let Some(max_turns) = apply_grok_max_turns_env(&internal_session.session, &mut env_vars)
        {
            info!(
                session_id = %session_id,
                max_turns,
                "Configured Grok max turns from agent settings"
            );
        }

        // Start the agent process with sandbox and ACP configuration.
        // REST API execution is always headless since there's no terminal attached.
        // Note: snapshot_id is None because workspace provisioning is done via `ah agent workspace prepare`
        // and the workspace path is already available in session.workspace.mount_path.
        // Organizational-Context.md §"The Org Context Document Set": prepend the
        // roster people-prose so the agent knows who it collaborates with. CFG4:
        // the prose is each person's inline `[[org.people]].about` in the merged
        // **org configuration** (org/team fragment + in-tree `[org]` sections),
        // not the former `.ah/org/people/<id>.md` files. No-op for solo/default
        // (no `[org]` sections) and for orgs without any inline prose; fails open
        // on a broken configuration so it never blocks an agent launch.
        let task_prompt = {
            let base = internal_session.session.task.prompt.clone();
            // The task's own configuration (CKS-M2): its organization's and
            // team's database layers, its workspace file and its repository's
            // files, as the launcher resolves them.
            let resolved = crate::task_config::resolve_task_configuration_blocking(
                task_config.clone(),
                Vec::new(),
            )
            .await;
            if let Ok(resolved) = &resolved {
                self.say_unused_sudo(session_id, &resolved.json).await;
            }
            match resolved
                .and_then(|resolved| crate::config::org_context_from_configuration(&resolved.json))
            {
                Ok(Some(ctx)) => match ctx.people_prose_preamble_from_config() {
                    Some(preamble) => format!("{preamble}\n\n{base}"),
                    None => base,
                },
                _ => base,
            }
        };
        if internal_session.session.agent.acp_stdio_launch_command.is_some() {
            self.session_store
                .add_session_event(session_id, task_prompt_to_user_input_event(&task_prompt))
                .await?;
        }

        // A prompt too large to be one argv element travels as a file. Linux
        // refuses any single argument over `MAX_ARG_STRLEN` (128 KiB) with
        // `E2BIG`, and a review of a large diff is exactly such a prompt — `ah
        // review` always handed its reviewers a `--prompt-file` for that reason,
        // and now that the daemon launches them the daemon does the same.
        let direct_launcher = internal_session.session.agent.acp_stdio_launch_command.is_none()
            && internal_session.session.agent.agent.software.has_direct_launcher();
        let launch_prompt =
            match large_prompt_file(direct_launcher, &child_socket_dir, &task_prompt)? {
                Some(prompt_file) => {
                    extra_cli_args.push("--prompt-file".to_string());
                    extra_cli_args.push(prompt_file.to_string_lossy().into_owned());
                    String::new()
                }
                None => task_prompt.clone(),
            };

        // The resumed branch child runs exactly as a resumed dormant session
        // does (`resumed_launch_inputs`): in its own agent home, into which
        // the launcher carries the session the forker wrote in its workspace
        // (`--resume-session-file`), with the agent-native resume arguments
        // after the `--` that ends the launcher's options. Its task prompt — the injected message
        // — is the turn it takes after resuming.
        if let Some(resume) = branch_resume.as_ref() {
            append_branch_resume_launch(&mut env_vars, &mut extra_cli_args, resume).with_context(
                || format!("refusing to launch session branch child {session_id} in resume mode"),
            )?;
            info!(
                session_id = %session_id,
                session_file = %resume.session_file_path.as_deref().unwrap_or(Path::new("")).display(),
                "Launching session branch child in resume mode over its seeded native session"
            );
        }

        // The Manager's baseline conversation (`manager_feed_cli_args`):
        // after every other launcher argument, since it ends them with `--`.
        let (manager_env, manager_args) = manager_launch_options(
            &internal_session.session,
            &launch_context,
            branch_resume.is_some(),
        )
        .with_context(|| format!("refusing to launch session {session_id}"))?;
        env_vars.extend(manager_env);
        extra_cli_args.extend(manager_args);
        settle_permission_vars(&mut env_vars, internal_session.session.sandbox.as_ref())?;

        // A session launched under its task's launch envelope gets its OWN
        // agent's credentials and no others (`envelope_launch`); no session
        // inherits the daemon's own telemetry variables (`session_telemetry_env`).
        let mut env_remove = envelope.env_remove;
        env_remove.extend(telemetry_remove);
        env_remove.extend(inherited_permission_vars());
        // M7d: the launcher brokers only the connectors this server named
        // (`push_handed_off_connectors_env`), never ones this process inherited.
        env_remove.push(ah_extensions::gateway_launch::HANDED_OFF_CONNECTORS_ENV.to_string());

        // The last check, held across the spawn and the registration: a stop
        // or cancel either reached the launch before this point, and the agent
        // is never started, or waits here until the process is registered in
        // `running_tasks`, where it retires it. Any status this launch wrote
        // above from its own copy of the session (`running`) is replaced by
        // the withdrawal's.
        self.launch_reached(session_id, crate::launch_fence::LaunchStage::Starting)
            .await;
        let held = fence.hold().await;
        if let Some(withdrawal) = *held {
            drop(held);
            return self.abandon_withdrawn_launch(session_id, Some(withdrawal.status())).await;
        }

        let launch_secrets = self
            .launch_secrets_for(
                &agent_type,
                std::path::Path::new(&internal_session.session.workspace.mount_path),
                &env_vars,
            )
            .await;
        let launch_secrets = self
            .with_session_registration(&internal_session.session, launch_secrets)
            .await
            .with_context(|| format!("refusing to launch session {session_id}"))?;
        self.side_effects.record(crate::side_effects::SideEffect::ScriptExecution);
        // The only start of the agent launcher: the redacted launch capsule is
        // committed and the one-shot launch fence consumed before the process
        // exists (`managed_launch`, Agent Session Supervision SS-1).
        let task_id = self.session_task_id(&internal_session.session).await.ok().flatten();
        // The vault entry of the task's one-off provider key, which the
        // capsule names instead of the value (Agent Session Supervision §3.1
        // rule 3).
        let credential_references = self
            .session_store
            .session_llm_credential_reference(&internal_session.session.id)
            .await
            .into_iter()
            .collect();
        let managed = managed_launch::ManagedSpawn {
            session: internal_session.session.clone(),
            task_id,
            agent_type: agent_type.clone(),
            model: launch_model.clone(), // The model from agent config, normalized for OpenCode REST providers
            prompt: launch_prompt.clone(),
            working_copy_mode, // Use configured working copy mode
            workspace: std::path::PathBuf::from(&internal_session.session.workspace.mount_path),
            task_manager_socket: tm_socket,
            session_socket: session_socket_path,
            env_vars,
            env_remove,
            extra_cli_args, // Pass sandbox and ACP configuration as CLI args
            headless: true, // REST API execution has no terminal
            secrets: launch_secrets,
            credential_references,
        };
        // From the spawn until the process is registered in `running_tasks` the
        // launch is not cancellable: it runs in a task of its own, which
        // owns the fence guard. A launch future that is dropped in that interval
        // (a shutdown, a timeout, an aborted request task) would otherwise drop
        // the only handle to a process that is already running: the handle's
        // drop requests its retirement, but nothing registered would give a
        // later stop or cancel a joined-retirement barrier, and the workspace
        // could be released while the process tree still runs in it. The task
        // registers the process whatever happens to this future, and a stop or
        // cancel waits on the guard it holds until then.
        let launched = {
            let executor = self.clone_for_background_task();
            let launched_session_id = session_id.to_string();
            tokio::spawn(async move {
                match executor.spawn_managed_agent(managed).await {
                    Ok(handle) => {
                        executor.running_tasks.write().await.insert(launched_session_id, handle);
                        drop(held);
                        Ok(())
                    }
                    Err(error) => {
                        drop(held);
                        Err(error)
                    }
                }
            })
            .await
        };
        match launched {
            Ok(Ok(())) => {}
            Ok(Err(managed_launch::ManagedSpawnError::Refused(error))) => {
                // Nothing was started: the session fails with the reason on its
                // own record, as every other refused launch does.
                let error = error.context(format!(
                    "refusing to launch session {session_id}: its supervision obligation \
                     could not be committed"
                ));
                error!("{error:#}");
                let _ = self
                    .session_store
                    .add_session_event(
                        session_id,
                        SessionEvent::error(
                            format!("{error:#}"),
                            chrono::Utc::now().timestamp_millis() as u64,
                        ),
                    )
                    .await;
                self.fail_task_start_after_workspace_error(
                    session_id,
                    &mut internal_session,
                    &working_copy_mode_str,
                    false,
                    &error,
                )
                .await?;
                return Err(error);
            }
            // Whether a process exists is ambiguous until reconciled; the
            // consumed fence stays outstanding and nothing launches again.
            Ok(Err(managed_launch::ManagedSpawnError::Ambiguous(error))) => return Err(error),
            Err(join_error) => {
                return Err(anyhow::anyhow!(
                    "the launch task of session {session_id} failed: {join_error}"
                ));
            }
        }
        drop(fence);

        // Native discovery is owned exclusively by the recorder process. It
        // forwards the same ownership-proven event to AHR fusion and this
        // server's task-manager stream; the REST server must not scan native
        // agent homes independently.

        // Proxy -> AHR tool-event bridge (Agent-Test-Matrix-Completion M4).
        // Connect to the LLM proxy's notification socket NOW — before the agent
        // boots and issues its first LLM request — so the client is subscribed
        // when the proxy broadcasts its expected tool-use events (the broadcast
        // channel does not replay events sent before a subscriber exists).
        if self.enable_proxy_ahr_tool_bridge && self.expected_events_socket_path.is_some() {
            if let Err(e) = self.start_proxy_tool_event_client(session_id).await {
                warn!(
                    session_id = %session_id,
                    error = %e,
                    "Failed to start proxy tool-event client, continuing without it"
                );
            }
        }

        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn dispatch_remote_rest_task(
        &self,
        session_id: &str,
        internal_session: &mut InternalSession,
        working_copy_mode_str: &str,
        needs_async_provisioning: bool,
        target_rest_url: String,
        target_workspace_identity: String,
        under_launch_envelope: bool,
    ) -> Result<()> {
        let origin = match self.source_task_origin(session_id).await {
            Ok(origin) => origin,
            Err(error) => {
                // Without the origin the remote task would record a channel
                // the user never used; refuse the hand-off rather than guess.
                let error = error.context(format!(
                    "read the channel origin of the task handed off by session {session_id}"
                ));
                self.fail_task_start_after_workspace_error(
                    session_id,
                    internal_session,
                    working_copy_mode_str,
                    needs_async_provisioning,
                    &error,
                )
                .await?;
                self.record_remote_rest_dispatch_error(session_id, &error).await?;
                return Err(error);
            }
        };
        // Decision 18 (platform TPWI rule 11; DSC M8 decision D2): a session
        // under a third-party grant is not handed off to a remote REST
        // target, which could not authenticate the grant and would treat the
        // session as trusted. Read from this process's grant marker, the input
        // of every other launch-time refusal of a third-party session here
        // (`refuse_unlaunchable_connector_set`), and checked before the
        // request is built or anything is sent. The session's stored
        // Extension selection is read next: one that cannot be read refuses
        // the hand-off rather than sending the task without it.
        let target_request =
            ah_extensions::handoff::refuse_remote_rest_handoff_under_third_party_grant(
                ah_config_types::session_trust::third_party_grant_presence_from_env(),
                &target_rest_url,
            )
            .map_err(anyhow::Error::from)
            .and_then(|()| stored_task_extensions_request(internal_session, session_id))
            .and_then(|extensions| {
                remote_rest_create_task_request_for_session(
                    &internal_session.session,
                    &target_workspace_identity,
                    origin,
                    under_launch_envelope,
                    extensions.as_ref(),
                )
            });
        let target_request = match target_request {
            Ok(request) => request,
            Err(error) => {
                self.fail_task_start_after_workspace_error(
                    session_id,
                    internal_session,
                    working_copy_mode_str,
                    needs_async_provisioning,
                    &error,
                )
                .await?;
                self.record_remote_rest_dispatch_error(session_id, &error).await?;
                return Err(error);
            }
        };

        let Some(dispatcher) = self.remote_rest_task_dispatcher.as_ref() else {
            let error = anyhow::anyhow!(
                "remote provider-native launch succeeded at target REST access point '{}' \
                 with workspace identity '{}', but no remote REST task dispatcher is configured; \
                 refusing to spawn a host-local agent process",
                target_rest_url,
                target_workspace_identity
            );
            error!(
                "Workspace routing failed for task {}: {}",
                session_id, error
            );
            self.fail_task_start_after_workspace_error(
                session_id,
                internal_session,
                working_copy_mode_str,
                needs_async_provisioning,
                &error,
            )
            .await?;
            self.record_remote_rest_dispatch_error(session_id, &error).await?;
            return Err(error);
        };

        let response = match dispatcher.dispatch_create_task(&target_rest_url, target_request).await
        {
            Ok(response) => response,
            Err(source) => {
                let error = anyhow::anyhow!(
                    "remote REST task dispatch to '{}' for workspace identity '{}' failed: {}",
                    target_rest_url,
                    target_workspace_identity,
                    source
                );
                error!(
                    "Remote REST task dispatch failed for task {}: {}",
                    session_id, error
                );
                self.fail_task_start_after_workspace_error(
                    session_id,
                    internal_session,
                    working_copy_mode_str,
                    needs_async_provisioning,
                    &error,
                )
                .await?;
                self.record_remote_rest_dispatch_error(session_id, &error).await?;
                return Err(error);
            }
        };

        let completed_at = chrono::Utc::now();
        let completed_ts = completed_at.timestamp_millis() as u64;
        internal_session.session.status = SessionStatus::Completed;
        internal_session.session.ended_at = Some(completed_at);
        self.session_store.update_session(session_id, internal_session).await?;

        let remote_task_id = response.task_id;
        let remote_session_ids = response.session_ids;
        let remote_status = response.status;
        let remote_session_count = remote_session_ids.len() as u32;
        let monitor_target_rest_url = target_rest_url.clone();
        let monitor_remote_task_id = remote_task_id.clone();
        let monitor_remote_session_ids = remote_session_ids.clone();
        let monitor_remote_status = remote_status.clone();
        let payload = serde_json::json!({
            "targetRestUrl": target_rest_url,
            "targetWorkspaceIdentity": target_workspace_identity,
            "remoteTaskId": remote_task_id,
            "remoteSessionIds": remote_session_ids,
            "remoteStatus": remote_status,
        });
        self.session_store
            .add_session_event(
                session_id,
                SessionEvent::status(SessionStatus::Completed, completed_ts),
            )
            .await?;
        self.session_store
            .add_session_event(
                session_id,
                SessionEvent::delegation(
                    "completed".to_string(),
                    Some("Delegated task execution to remote REST executor".to_string()),
                    0,
                    remote_session_count,
                    Some(payload.to_string()),
                    completed_ts,
                ),
            )
            .await?;
        self.session_store
            .add_session_event(
                session_id,
                SessionEvent::log(
                    SessionLogLevel::Info,
                    format!(
                        "Delegated task to remote REST executor {}; remote task {}; remote sessions {:?}",
                        payload["targetRestUrl"],
                        payload["remoteTaskId"],
                        payload["remoteSessionIds"]
                    ),
                    None,
                    completed_ts,
                ),
            )
            .await?;
        info!(
            session_id = %session_id,
            target_rest_url = %payload["targetRestUrl"],
            remote_task_id = %payload["remoteTaskId"],
            "Delegated task execution to remote REST executor"
        );
        self.start_remote_rest_handoff_cleanup_monitor(
            session_id,
            monitor_target_rest_url,
            monitor_remote_task_id,
            monitor_remote_session_ids,
            monitor_remote_status,
        )
        .await;

        Ok(())
    }

    /// Forward an answer given on a relayed feedback request to the hand-off
    /// target, through the dispatcher (and credentials) the task was created
    /// there with.
    pub async fn respond_to_relayed_feedback(
        &self,
        relayed: &RelayedFeedback,
        request: &ah_rest_api_contract::RespondToFeedbackRequest,
    ) -> std::result::Result<ah_rest_api_contract::RespondToFeedbackResponse, RemoteFeedbackError>
    {
        self.relay_dispatcher()?.respond_to_feedback(relayed, request).await
    }

    /// Read a content file of a relayed feedback request from the hand-off
    /// target. `Ok(None)` when the target has no such file.
    pub async fn read_relayed_feedback_content(
        &self,
        relayed: &RelayedFeedback,
        path: &str,
    ) -> std::result::Result<Option<Vec<u8>>, RemoteFeedbackError> {
        self.relay_dispatcher()?.read_feedback_content(relayed, path).await
    }

    fn relay_dispatcher(
        &self,
    ) -> std::result::Result<&Arc<dyn RemoteRestTaskDispatcher>, RemoteFeedbackError> {
        self.remote_rest_task_dispatcher.as_ref().ok_or_else(|| {
            RemoteFeedbackError::Unavailable(
                "this executor has no remote REST task dispatcher".to_string(),
            )
        })
    }

    /// The tenant and task a session belongs to, or `None` when the session
    /// row (or its task link) is absent.
    async fn session_task_identity(
        &self,
        session_id: &str,
    ) -> Result<Option<(TenantContext, String)>> {
        let org_id = DbSessionStore::tenant_id_for_session(self.db.pool(), session_id).await?;
        let tenant = match org_id.as_deref() {
            Some(org_id) => TenantContext::new(
                TenantId::new(org_id)
                    .map_err(|err| anyhow::anyhow!("invalid session tenant id: {err}"))?,
            ),
            None => TenantContext::default(),
        };
        let Some(record) = DbSessionStore::new(self.db.pool(), &tenant).get(session_id).await?
        else {
            return Ok(None);
        };
        Ok(record.task_id.map(|task_id| (tenant, task_id)))
    }

    /// The channel origin recorded on the task `session_id` belongs to.
    ///
    /// `Ok(None)` for a session with no task, or a task created before
    /// origins were recorded; an unreadable recorded origin is an error rather
    /// than silently dropped.
    async fn source_task_origin(
        &self,
        session_id: &str,
    ) -> Result<Option<ah_rest_api_contract::ChannelOrigin>> {
        let Some((tenant, task_id)) = self.session_task_identity(session_id).await? else {
            return Ok(None);
        };
        let Some(recorded) =
            TaskStore::new(self.db.pool(), &tenant).origin(&TaskId(task_id.clone())).await?
        else {
            return Ok(None);
        };
        serde_json::from_value(recorded)
            .map(Some)
            .with_context(|| format!("task '{task_id}' has an unreadable channel origin"))
    }

    /// One feedback relay pass for the hand-off made by `source_session_id`.
    ///
    /// Failures are logged and retried on the next poll: the relay must never
    /// stop the cleanup monitor that drives it.
    async fn relay_handoff_feedback(
        &self,
        dispatcher: &dyn RemoteRestTaskDispatcher,
        source_session_id: &str,
        target_rest_url: &str,
        remote_task_id: &str,
    ) {
        let Some(relay) = self.handoff_feedback_relay.as_ref() else {
            return;
        };
        let identity = match self.session_task_identity(source_session_id).await {
            Ok(Some(identity)) => identity,
            Ok(None) => {
                debug!(
                    session_id = %source_session_id,
                    "Handed-off session has no task; nothing to relay feedback onto"
                );
                return;
            }
            Err(error) => {
                warn!(
                    session_id = %source_session_id,
                    error = %error,
                    "Failed to resolve the task of a handed-off session for feedback relay; retrying"
                );
                return;
            }
        };
        let (tenant, task_id) = identity;
        match relay
            .sync(
                dispatcher,
                &tenant,
                &task_id,
                source_session_id,
                target_rest_url,
                remote_task_id,
            )
            .await
        {
            Ok(report) if report.mirrored > 0 || report.settled > 0 => info!(
                session_id = %source_session_id,
                task_id = %task_id,
                remote_task_id = %remote_task_id,
                mirrored = report.mirrored,
                settled = report.settled,
                "Relayed feedback requests from the remote REST hand-off"
            ),
            Ok(_) => {}
            Err(error) => warn!(
                session_id = %source_session_id,
                task_id = %task_id,
                target_rest_url = %target_rest_url,
                remote_task_id = %remote_task_id,
                error = %error,
                "Feedback relay pass for the remote REST hand-off failed; retrying"
            ),
        }
    }

    async fn record_remote_rest_dispatch_error(
        &self,
        session_id: &str,
        error: &anyhow::Error,
    ) -> Result<()> {
        self.session_store
            .add_session_event(
                session_id,
                SessionEvent::error(
                    error.to_string(),
                    chrono::Utc::now().timestamp_millis() as u64,
                ),
            )
            .await
    }

    /// Finish a session that ran as a child VM session in a cloud VM launched
    /// from its image: the session completes when the child's agent exited
    /// with 0 and fails otherwise, and records the child it handed off to in
    /// a delegation event (the child's own record holds the run).
    async fn record_delegated_vm_session(
        &self,
        session_id: &str,
        internal_session: &mut InternalSession,
        outcome: &DelegatedVmSessionOutcome,
    ) -> Result<()> {
        let status = if outcome.succeeded() {
            SessionStatus::Completed
        } else {
            SessionStatus::Failed
        };
        let ended_at = chrono::Utc::now();
        let ts = ended_at.timestamp_millis() as u64;
        internal_session.session.status = status.clone();
        internal_session.session.ended_at = Some(ended_at);
        self.session_store.update_session(session_id, internal_session).await?;
        let payload = serde_json::json!({
            "childSessionId": outcome.child_session_id,
            "executorId": outcome.executor_id,
            "status": outcome.status,
            "exitCode": outcome.exit_code,
            "detail": outcome.detail,
        });
        self.session_store
            .add_session_event(session_id, SessionEvent::status(status.clone(), ts))
            .await?;
        self.session_store
            .add_session_event(
                session_id,
                SessionEvent::delegation(
                    if outcome.succeeded() {
                        "completed"
                    } else {
                        "failed"
                    }
                    .to_string(),
                    Some("Ran the session in a cloud VM launched from its image".to_string()),
                    0,
                    1,
                    Some(payload.to_string()),
                    ts,
                ),
            )
            .await?;
        self.session_store
            .add_session_event(
                session_id,
                SessionEvent::log(
                    if outcome.succeeded() {
                        SessionLogLevel::Info
                    } else {
                        SessionLogLevel::Error
                    },
                    format!(
                        "Ran in cloud VM executor {} as session {}: {} (exit code {:?}){}",
                        outcome.executor_id,
                        outcome.child_session_id,
                        outcome.status,
                        outcome.exit_code,
                        if outcome.detail.is_empty() {
                            String::new()
                        } else {
                            format!(": {}", outcome.detail)
                        }
                    ),
                    None,
                    ts,
                ),
            )
            .await?;
        info!(
            session_id = %session_id,
            child_session_id = %outcome.child_session_id,
            executor_id = %outcome.executor_id,
            status = %outcome.status,
            exit_code = ?outcome.exit_code,
            "Session ran as a child VM session in a cloud VM launched from its image"
        );
        Ok(())
    }

    async fn fail_task_start_after_workspace_error(
        &self,
        session_id: &str,
        internal_session: &mut InternalSession,
        working_copy_mode_str: &str,
        needs_async_provisioning: bool,
        error: &anyhow::Error,
    ) -> Result<()> {
        internal_session.session.status = SessionStatus::Failed;
        self.session_store.update_session(session_id, internal_session).await?;

        // Emit workspace error event if provisioning was attempted.
        if needs_async_provisioning {
            let _ = self
                .session_store
                .add_session_event(
                    session_id,
                    SessionEvent::workspace_error(
                        working_copy_mode_str,
                        None,
                        &error.to_string(),
                        chrono::Utc::now().timestamp_millis() as u64,
                    ),
                )
                .await;
        }

        // Send status event so clients know the task failed.
        let _ = self
            .session_store
            .add_session_event(
                session_id,
                SessionEvent::status(
                    SessionStatus::Failed,
                    chrono::Utc::now().timestamp_millis() as u64,
                ),
            )
            .await;

        Ok(())
    }

    /// Start the command trace bridge for a session.
    ///
    /// Creates a Unix socket and starts a CommandTraceBridge that listens for
    /// command execution events from the shim. Events are:
    ///
    /// 1. Converted to SessionEvents and forwarded to the session store (for SSE)
    /// 2. Passed through ShimEventAdapter to create ObservedEvents (for session forking)
    ///
    /// Returns the socket path that should be passed to the agent via the
    /// `AH_CMDTRACE_SOCKET` environment variable.
    ///
    /// `child_env` is the environment the launch hands the agent's process on
    /// top of this server's, and `plan` the launch envelope it runs under: the
    /// recording's agent version is probed only when neither moves the agent
    /// binary away from the one this server resolves (see
    /// [`recorded_agent_version`]).
    async fn start_command_trace_bridge(
        &self,
        session_id: &str,
        child_env: &[(String, String)],
        plan: Option<&crate::sub_session_workspace::SubSessionLaunchPlan>,
    ) -> Result<PathBuf> {
        // Create a unique socket path for this session's command trace.
        // Keep the path short to satisfy Unix socket path length limits (108 bytes on Linux).
        let short = session_id.chars().take(12).collect::<String>();
        let socket_path = self.socket_dir().join(format!("ct-{short}.sock"));

        // Remove any stale socket file
        let _ = std::fs::remove_file(&socket_path);

        // Get the workspace path and the agent from the session for the
        // ShimEventAdapter
        let session = self.session_store.get_session(session_id).await?;
        let workspace_path = match session.as_ref() {
            Some(internal_session) => PathBuf::from(&internal_session.session.workspace.mount_path),
            None => PathBuf::from("/tmp/workspace"), // Fallback if session not found
        };
        let agent = session.map(|internal_session| internal_session.session.agent);

        // Keep a copy of the workspace root for the M4 link resolver (the
        // adapter consumes `workspace_path` below).
        let workspace_root_for_links = workspace_path.clone();

        // Create a ShimEventAdapter for converting events to ObservedEventTimeline
        // The adapter accumulates events for session forking support
        let session_metadata = SessionMetadata::new(session_id.to_string(), workspace_path.clone());
        // The recording is labelled with the agent the session runs, and its
        // version is that of the binary this launch runs (see
        // `recorded_agent_version`), so a fork of it can be stamped with that
        // version without the agent installed (`specs/Native-Session-Migration.md` R5).
        let agent_type = agent
            .as_ref()
            .map(recorded_agent_type)
            .unwrap_or_else(|| AgentType::Unknown("unknown".to_string()));
        let mut adapter = ShimEventAdapter::new(agent_type, session_metadata);
        adapter.set_workspace_root(workspace_path);

        // Store the adapter - it will be accessed by the event forwarding task
        {
            let mut adapters = self.shim_event_adapters.lock().await;
            adapters.insert(session_id.to_string(), adapter);
        }
        if let Some(agent) = agent {
            let adapters = Arc::clone(&self.shim_event_adapters);
            let session_store = Arc::clone(&self.session_store);
            let probe_session_id = session_id.to_string();
            let launch = RecordedAgentLaunch {
                child_env: child_env.to_vec(),
                runs_on_this_host: plan.is_none_or(|plan| plan.agent_runs_on_this_host),
            };
            let probe = tokio::spawn(async move {
                let Some(version) = recorded_agent_version(&agent, &launch).await else {
                    return;
                };
                let mut adapters = adapters.lock().await;
                let Some(adapter) = adapters.get_mut(&probe_session_id) else {
                    return;
                };
                adapter.set_agent_version(version);
                // What the event forwarder already persisted lacks the
                // version; persisting again (under the adapters lock, as the
                // forwarder does) keeps a recording the server never got to
                // finalise — it crashed, say — branchable.
                if !adapter.get_timeline().is_empty() {
                    let timeline = adapter.get_timeline().clone();
                    if let Err(e) =
                        session_store.set_observed_timeline(&probe_session_id, timeline).await
                    {
                        debug!(
                            session_id = %probe_session_id,
                            error = %e,
                            "Failed to persist the observed timeline with the agent version"
                        );
                    }
                }
            });
            if let Some(stale) =
                self.recording_version_probes.lock().await.insert(session_id.to_string(), probe)
            {
                stale.abort();
            }
        }

        // Create a FilteredSnapshotPolicy if enabled
        // This policy will decide which observed events should trigger snapshots
        if self.enable_filtered_snapshot_policy {
            let policy = FilteredSnapshotPolicy::new(MatchingConfig::default());
            {
                let mut policies = self.filtered_snapshot_policies.lock().await;
                policies.insert(session_id.to_string(), policy);
            }
            debug!(
                session_id = %session_id,
                "Created FilteredSnapshotPolicy for session"
            );

            // Start the expected events client to receive events from LLM proxy
            if let Err(e) = self.start_expected_events_client(session_id).await {
                warn!(
                    session_id = %session_id,
                    error = %e,
                    "Failed to start expected events client"
                );
            }
        }

        // M4: build the executor-side eager file-link resolver from the
        // session's workspace. The index (basename -> paths, honoring ignore
        // rules) is built once here (co-located with the workspace) and reused
        // to linkify activity text as it is produced. The `ah serve` broker
        // never resolves — this runs on the workspace-owning executor.
        let link_resolver: Option<ah_recorder::link_resolver::LinkResolver> =
            if workspace_root_for_links.is_dir() {
                match ah_recorder::link_resolver::WorkspaceIndex::build(&workspace_root_for_links) {
                    Ok(index) => Some(ah_recorder::link_resolver::LinkResolver::new(
                        index,
                        None,
                        std::collections::HashSet::new(),
                    )),
                    Err(e) => {
                        warn!(error = %e, "Failed to build workspace index for link resolver");
                        None
                    }
                }
            } else {
                None
            };

        // Create a broadcast sender that forwards events to the session store.
        // We create a channel and spawn a task to forward received events.
        let (event_tx, mut event_rx) =
            broadcast::channel::<ah_core::task_manager::SessionEvent>(128);

        // Spawn a task to forward events from the bridge to the session store
        // AND feed them through the ShimEventAdapter for ObservedEvent generation
        // AND check the FilteredSnapshotPolicy for FileModification events
        let session_store = Arc::clone(&self.session_store) as Arc<dyn SessionStore>;
        let shim_adapters = Arc::clone(&self.shim_event_adapters);
        let filtered_policies = Arc::clone(&self.filtered_snapshot_policies);
        let enable_filtered_policy = self.enable_filtered_snapshot_policy;
        let session_id_clone = session_id.to_string();
        tokio::spawn(async move {
            loop {
                match event_rx.recv().await {
                    Ok(core_event) => {
                        // Path 1: Convert to API event and forward to session store (for SSE)
                        if let Some(api_event) = convert_core_event_to_api_event(&core_event) {
                            if let Err(e) =
                                session_store.add_session_event(&session_id_clone, api_event).await
                            {
                                debug!(
                                    session_id = %session_id_clone,
                                    error = %e,
                                    "Failed to forward command trace event to session store"
                                );
                            }
                        }

                        // Path 1b (M4): eagerly scan the produced activity text
                        // for path tokens and forward a link-span source-map
                        // event on the same stream (persisted to events.ahr and
                        // broadcast for SSE catch-up). Executor-side only.
                        if let Some(resolver) = link_resolver.as_ref() {
                            if let Some(text) = core_event_activity_text(&core_event) {
                                let spans = resolver.resolve_activity_text(&text);
                                if !spans.is_empty() {
                                    let ts = ah_rest_api_contract::SessionEvent::LinkSpans(
                                        ah_rest_api_contract::SessionLinkSpansEvent {
                                            source: ah_rest_api_contract::SPAN_ACTIVITY,
                                            spans,
                                            timestamp: chrono::Utc::now().timestamp_millis() as u64,
                                        },
                                    );
                                    if let Err(e) =
                                        session_store.add_session_event(&session_id_clone, ts).await
                                    {
                                        debug!(
                                            session_id = %session_id_clone,
                                            error = %e,
                                            "Failed to forward link-span event to session store"
                                        );
                                    }
                                }
                            }
                        }

                        // Path 2: Feed through ShimEventAdapter for ObservedEvent generation
                        // This builds the ObservedEventTimeline for session forking
                        // Also check FilteredSnapshotPolicy for FileModification events
                        {
                            let mut adapters = shim_adapters.lock().await;
                            if let Some(adapter) = adapters.get_mut(&session_id_clone) {
                                // For FileWrite events, we want to capture the ObservedEvent
                                // before feeding to adapter so we can check the policy
                                let maybe_file_observed = if matches!(
                                    &core_event,
                                    ah_core::task_manager::SessionEvent::FileWrite { .. }
                                ) {
                                    // Feed the event and get the resulting ObservedEvent
                                    if let ah_core::task_manager::SessionEvent::FileWrite {
                                        file_path,
                                        bytes_written,
                                        is_create,
                                        ts,
                                        ..
                                    } = &core_event
                                    {
                                        let proto_file_write = ProtoFileWrite {
                                            command_id: 0,
                                            path: file_path.as_bytes().to_vec(),
                                            bytes_written: *bytes_written,
                                            is_create: *is_create,
                                            timestamp_ns: ts.timestamp_nanos_opt().unwrap_or(0)
                                                as u64,
                                        };
                                        let observed = adapter.on_file_write(proto_file_write);
                                        Some(observed.clone())
                                    } else {
                                        feed_event_to_adapter(adapter, &core_event);
                                        None
                                    }
                                } else {
                                    feed_event_to_adapter(adapter, &core_event);
                                    None
                                };

                                // Path 3: Check FilteredSnapshotPolicy for FileModification events
                                if enable_filtered_policy {
                                    if let Some(observed) = maybe_file_observed {
                                        let policies = filtered_policies.lock().await;
                                        if let Some(policy) = policies.get(&session_id_clone) {
                                            let decision = policy.should_snapshot(&observed);
                                            match &decision {
                                                SnapshotDecision::Create {
                                                    expected_index,
                                                    priority,
                                                } => {
                                                    debug!(
                                                        session_id = %session_id_clone,
                                                        expected_index = ?expected_index,
                                                        priority = %priority,
                                                        "FilteredSnapshotPolicy approved snapshot for FileModification"
                                                    );
                                                    // Trigger the snapshot asynchronously
                                                    // Get workspace path from session store
                                                    if let Ok(Some(internal_session)) =
                                                        session_store
                                                            .get_session(&session_id_clone)
                                                            .await
                                                    {
                                                        let workspace_path = PathBuf::from(
                                                            &internal_session
                                                                .session
                                                                .workspace
                                                                .mount_path,
                                                        );
                                                        if !workspace_path.as_os_str().is_empty() {
                                                            let label = format!(
                                                                "filtered-filemod-{}-{:?}",
                                                                session_id_clone, priority
                                                            );
                                                            let mut request =
                                                                SnapshotRequest::from_workspace(
                                                                    &workspace_path,
                                                                );
                                                            request.label = Some(label.clone());
                                                            match crate::auto_snapshot::take_session_snapshot(
                                                                &session_id_clone,
                                                                request,
                                                            )
                                                            .await
                                                            {
                                                                Ok(Some(_)) => {
                                                                    info!(
                                                                        session_id = %session_id_clone,
                                                                        label = %label,
                                                                        "Created filtered snapshot for FileModification"
                                                                    );
                                                                }
                                                                Ok(None) => {}
                                                                Err(e) => {
                                                                    warn!(
                                                                        session_id = %session_id_clone,
                                                                        error = %e,
                                                                        "Failed to create filtered snapshot"
                                                                    );
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                                SnapshotDecision::Skip { reason } => {
                                                    debug!(
                                                        session_id = %session_id_clone,
                                                        reason = %reason,
                                                        "FilteredSnapshotPolicy skipped FileModification"
                                                    );
                                                }
                                            }
                                        }
                                    }
                                }

                                // Update the timeline in the session store after certain events
                                // (CommandEnd and FileWrite are particularly important as they
                                // represent completed operations that might be fork points)
                                if should_update_timeline(&core_event) {
                                    let timeline = adapter.get_timeline().clone();
                                    if let Err(e) = session_store
                                        .set_observed_timeline(&session_id_clone, timeline)
                                        .await
                                    {
                                        debug!(
                                            session_id = %session_id_clone,
                                            error = %e,
                                            "Failed to update observed timeline in session store"
                                        );
                                    }
                                }
                            }
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => {
                        // Before exiting, persist the final timeline
                        {
                            let adapters = shim_adapters.lock().await;
                            if let Some(adapter) = adapters.get(&session_id_clone) {
                                let timeline = adapter.get_timeline().clone();
                                if let Err(e) = session_store
                                    .set_observed_timeline(&session_id_clone, timeline)
                                    .await
                                {
                                    debug!(
                                        session_id = %session_id_clone,
                                        error = %e,
                                        "Failed to persist final observed timeline"
                                    );
                                }
                            }
                        }
                        debug!(
                            session_id = %session_id_clone,
                            "Command trace event channel closed"
                        );
                        break;
                    }
                    Err(broadcast::error::RecvError::Lagged(n)) => {
                        warn!(
                            session_id = %session_id_clone,
                            skipped = n,
                            "Command trace event receiver lagged, some events may be lost"
                        );
                    }
                }
            }
        });

        // Create and start the bridge
        // No Anti-Halting Monitor here: the executor launches every session
        // through `ah agent record`, whose recorder runs the session's live
        // monitor on the bridge its shim reports to (this bridge only sees
        // commands when the recorder does not inject the shim itself).
        let config = CommandTraceBridgeConfig::new(socket_path.clone());
        let bridge = CommandTraceBridge::start(config, event_tx).await?;

        // Store the bridge so it stays alive and can be cleaned up later
        {
            let mut bridges = self.command_trace_bridges.lock().await;
            bridges.insert(session_id.to_string(), bridge);
        }

        Ok(socket_path)
    }

    /// Provision workspace for the task
    ///
    /// This implements workspace provisioning for different working copy modes:
    /// - `in_place`: Use source directory directly (no provisioning needed)
    /// - `git_worktree`: Create git worktree via `ah agent workspace prepare`
    /// - `overlay`: Delegated to the agent process (see below)
    /// - `snapshot`: Create filesystem snapshot via `ah agent workspace prepare`
    ///
    /// **Overlay mode** is intentionally NOT provisioned by the executor because AgentHarborFS
    /// cow-overlay isolation operates at the FUSE/mount-namespace level, not via a
    /// separate directory path. The `exec_path` returned by `ah agent workspace prepare`
    /// for AgentHarborFS is the *same* as the source path — actual isolation requires the
    /// agent's sandbox to bind the process to the FUSE branch. Provisioning here would
    /// create the branch but the agent would then run in-place without binding, causing
    /// writes to leak to the source.
    ///
    /// `from_named_view`: the session was prepared from a named starting point
    /// (NSP5), and its workspace is the session root of that view. No other
    /// starting point is then selected for it, neither an explicit one nor the
    /// automatic selection by the session's repository: either would start
    /// the session from that starting point instead (an image-backed record's
    /// workspace, or a filesystem snapshot branched over the view), which can
    /// hold the repositories the contraction removed
    /// (`specs/Named-Starting-Points.md` NSP-AREQ12). Admission refuses a
    /// launch from a named starting point that selects another one
    /// (`named-starting-point-conflicts-with-starting-point`); a session that
    /// still carries one here is refused too.
    ///
    /// Returns where the task should execute after workspace provisioning.
    ///
    /// The launch itself calls [`Self::provision_workspace_on_checked_route`];
    /// this unchecked form is the tests'.
    #[cfg(test)]
    async fn provision_workspace(
        &self,
        session: &mut Session,
        from_named_view: bool,
    ) -> Result<WorkspaceProvisioningOutcome> {
        self.provision_workspace_on_checked_route(session, from_named_view, None).await
    }

    /// [`Self::provision_workspace`], held to the route the connector check
    /// before provisioning assumed (`checked_route`, from
    /// [`Self::refuse_unlaunchable_connector_set`]; `None` when nothing was
    /// checked).
    ///
    /// Department SaaS Connectors M7f S2: an image launch that may run the
    /// session in a delegated VM, whose guest is delivered no Extension
    /// selection, is refused right before the launcher is called unless the
    /// check assumed that route (and so already refused every connector
    /// declaring `shield_patterns`). The starting point is resolved again
    /// here, so a selection that changed after the check (a starting point
    /// recorded meanwhile) cannot start a pattern-declaring connector's
    /// session in a VM that cannot shield it.
    async fn provision_workspace_on_checked_route(
        &self,
        session: &mut Session,
        from_named_view: bool,
        checked_route: Option<crate::extensions_consume::ServerLaunchRoute>,
    ) -> Result<WorkspaceProvisioningOutcome> {
        let delegated_vm_checked = checked_route.is_none_or(|route| {
            route == crate::extensions_consume::ServerLaunchRoute::MayRunInDelegatedVm
        });
        let working_copy_mode = session.workspace.snapshot_provider.clone();
        let source_path = session.workspace.mount_path.clone();
        let launch_starting_point = if from_named_view {
            if let Some(selector) = session_starting_point_selector(session) {
                anyhow::bail!(
                    "refusing to launch session {}: it was prepared from a named starting point \
                     and also selects the starting point {selector:?}; it works in its prepared \
                     view only",
                    session.id
                );
            }
            ResolvedStartingPointLaunch::RepositoryBranch {
                fallback_reason: None,
            }
        } else {
            self.resolve_session_starting_point_launch(session).await?
        };
        session.starting_point_fallback_reason =
            launch_starting_point.fallback_reason().map(str::to_string);
        session.starting_point_selection = None;
        let selected_filesystem_selector = match &launch_starting_point {
            ResolvedStartingPointLaunch::RepositoryBranch { fallback_reason } => {
                if let Some(reason) = fallback_reason {
                    info!(
                        fallback_reason = %reason,
                        "Starting-point launch falling back to repository branch"
                    );
                }
                None
            }
            ResolvedStartingPointLaunch::FilesystemSnapshot {
                selector,
                selected_starting_point_id,
                selected_artifact_id,
                fallback_reason,
            } => {
                if let Some(id) = selected_starting_point_id.as_deref() {
                    session.base_snapshot = Some(starting_point_filesystem_snapshot_reference(
                        id,
                        selected_artifact_id.as_deref(),
                    ));
                    session.starting_point_selection = Some(StartingPointSelection::filesystem(
                        id.to_string(),
                        selected_artifact_id.clone(),
                        fallback_reason.clone(),
                    ));
                }
                info!(
                    selector = %selector,
                    selected_starting_point_id = ?selected_starting_point_id,
                    selected_artifact_id = ?selected_artifact_id,
                    fallback_reason = ?fallback_reason,
                    "Resolved filesystem starting-point launch"
                );
                Some(selector.clone())
            }
            ResolvedStartingPointLaunch::ImageArtifact {
                selected_starting_point_id,
                selected_artifact_id,
                artifact_kind,
                provider_ref,
                fallback_reason,
            } => {
                session.base_snapshot = Some(starting_point_image_snapshot_reference(
                    selected_starting_point_id,
                    selected_artifact_id,
                ));
                session.starting_point_selection = Some(StartingPointSelection::image_backed(
                    selected_starting_point_id.clone(),
                    selected_artifact_id.clone(),
                    fallback_reason.clone(),
                ));
                info!(
                    selected_starting_point_id = %selected_starting_point_id,
                    selected_artifact_id = %selected_artifact_id,
                    artifact_kind = ?artifact_kind,
                    provider = %provider_ref.provider,
                    provider_reference = %provider_ref.reference,
                    fallback_reason = ?fallback_reason,
                    "Resolved image-backed starting-point launch"
                );
                let tenant = tenant_context_for_launch(session)?;
                let store = StartingPointStore::new(self.db.pool(), &tenant);
                store.record_usage(selected_starting_point_id).await.with_context(|| {
                    format!("record starting point usage for {selected_starting_point_id}")
                })?;
                if let Some(launcher) = self.provider_native_image_launcher.as_ref() {
                    refuse_unchecked_delegated_vm_launch(
                        launcher.as_ref(),
                        delegated_vm_checked,
                        session,
                        *artifact_kind,
                        &provider_ref.provider,
                        selected_starting_point_id,
                    )?;
                    let request = ProviderNativeImageLaunchRequest {
                        session_id: Some(session.id.trim().to_string()).filter(|id| !id.is_empty()),
                        tenant,
                        project_id: session.project_id.clone(),
                        runtime_type: session.runtime.runtime_type.clone(),
                        source_workspace_path: PathBuf::from(&source_path),
                        working_copy_mode: parse_working_copy_mode(&working_copy_mode),
                        selected_starting_point_id: selected_starting_point_id.clone(),
                        selected_artifact_id: selected_artifact_id.clone(),
                        artifact_kind: *artifact_kind,
                        provider_ref: provider_ref.clone(),
                    };
                    let outcome =
                        launcher.launch_image_starting_point(request).await.with_context(|| {
                            format!(
                                "launch image-backed starting point '{selected_starting_point_id}' \
                                 artifact '{selected_artifact_id}' for runtime {:?}",
                                session.runtime.runtime_type
                            )
                        })?;
                    let workspace_path = match outcome.handoff {
                        ProviderNativeImageLaunchHandoff::LocalWorkspace { workspace_path } => {
                            workspace_path
                        }
                        ProviderNativeImageLaunchHandoff::RemoteRestAccessPoint {
                            target_rest_url,
                            target_workspace_identity,
                        } => {
                            return WorkspaceProvisioningOutcome::remote_rest(
                                target_rest_url,
                                target_workspace_identity,
                            )
                            .with_context(|| {
                                format!(
                                    "validate remote provider-native handoff for image-backed \
                                     starting point '{selected_starting_point_id}' selected \
                                     artifact '{selected_artifact_id}'"
                                )
                            });
                        }
                        ProviderNativeImageLaunchHandoff::DelegatedVmSession {
                            child_session_id,
                            executor_id,
                            status,
                            exit_code,
                            detail,
                        } => {
                            return Ok(WorkspaceProvisioningOutcome::DelegatedVmSession(
                                DelegatedVmSessionOutcome {
                                    child_session_id,
                                    executor_id,
                                    status,
                                    exit_code,
                                    detail,
                                },
                            ));
                        }
                    };
                    if workspace_path.as_os_str().is_empty() {
                        anyhow::bail!(
                            "provider-native image launcher returned an empty workspace path for \
                             image-backed starting point '{}' selected artifact '{}'",
                            selected_starting_point_id,
                            selected_artifact_id
                        );
                    }
                    info!(
                        selected_starting_point_id = %selected_starting_point_id,
                        selected_artifact_id = %selected_artifact_id,
                        workspace_path = %workspace_path.display(),
                        "Provider-native image launcher materialized starting-point workspace"
                    );
                    return Ok(WorkspaceProvisioningOutcome::local(Some(workspace_path)));
                }
                anyhow::bail!(
                    "image-backed starting point '{}' selected artifact '{}' ({}:{}), but this \
                     REST executor has no provider-native image launcher wired for runtime {:?}",
                    selected_starting_point_id,
                    selected_artifact_id,
                    provider_ref.provider,
                    provider_ref.reference,
                    session.runtime.runtime_type
                );
            }
            ResolvedStartingPointLaunch::DirtySourceOnlyDelta {
                selected_dirty_starting_point_id,
                selected_dirty_artifact_id,
                dirty_artifact_kind,
                dirty_provider_ref,
                selected_clean_starting_point_id,
                selected_clean_artifact_id,
                clean_artifact_kind,
                clean_provider_ref,
                ancestor_commit,
                fallback_reason,
            } => {
                session.base_snapshot = Some(starting_point_image_snapshot_reference(
                    selected_dirty_starting_point_id,
                    selected_dirty_artifact_id,
                ));
                session.starting_point_selection = Some(StartingPointSelection::image_backed(
                    selected_dirty_starting_point_id.clone(),
                    selected_dirty_artifact_id.clone(),
                    fallback_reason.clone(),
                ));
                info!(
                    selected_dirty_starting_point_id = %selected_dirty_starting_point_id,
                    selected_dirty_artifact_id = %selected_dirty_artifact_id,
                    dirty_artifact_kind = ?dirty_artifact_kind,
                    dirty_provider = %dirty_provider_ref.provider,
                    dirty_provider_reference = %dirty_provider_ref.reference,
                    selected_clean_starting_point_id = %selected_clean_starting_point_id,
                    selected_clean_artifact_id = %selected_clean_artifact_id,
                    clean_artifact_kind = ?clean_artifact_kind,
                    clean_provider = %clean_provider_ref.provider,
                    clean_provider_reference = %clean_provider_ref.reference,
                    ancestor_commit = %ancestor_commit,
                    fallback_reason = ?fallback_reason,
                    "Resolved cross-environment dirty starting point via source-only delta"
                );

                let Some(launcher) = self.provider_native_image_launcher.as_ref() else {
                    anyhow::bail!(
                        "cross-environment dirty starting point '{}' selected artifact '{}' \
                         requires source-only delta launch from compatible clean starting point \
                         '{}' selected artifact '{}', but this REST executor has no \
                         provider-native image launcher wired for runtime {:?}",
                        selected_dirty_starting_point_id,
                        selected_dirty_artifact_id,
                        selected_clean_starting_point_id,
                        selected_clean_artifact_id,
                        session.runtime.runtime_type
                    );
                };
                let Some(delta_applier) = self.source_only_delta_applier.as_ref() else {
                    anyhow::bail!(
                        "cross-environment dirty starting point '{}' selected artifact '{}' \
                         requires source-only delta application after launching clean starting \
                         point '{}' selected artifact '{}', but this REST executor has no \
                         source-only delta applier wired for runtime {:?}",
                        selected_dirty_starting_point_id,
                        selected_dirty_artifact_id,
                        selected_clean_starting_point_id,
                        selected_clean_artifact_id,
                        session.runtime.runtime_type
                    );
                };

                let tenant = tenant_context_for_launch(session)?;
                let store = StartingPointStore::new(self.db.pool(), &tenant);
                store.record_usage(selected_dirty_starting_point_id).await.with_context(|| {
                    format!(
                        "record dirty starting point usage for {selected_dirty_starting_point_id}"
                    )
                })?;
                store.record_usage(selected_clean_starting_point_id).await.with_context(|| {
                    format!(
                        "record clean starting point usage for {selected_clean_starting_point_id}"
                    )
                })?;

                let source_workspace_path = PathBuf::from(&source_path);
                let ancestor_commit = ancestor_commit.clone();
                let delta = compute_source_only_workspace_delta(
                    source_workspace_path.clone(),
                    ancestor_commit.clone(),
                )
                .await
                .with_context(|| {
                    format!(
                        "compute source-only workspace delta from '{}' against ancestor commit '{}'",
                        source_workspace_path.display(),
                        ancestor_commit
                    )
                })?;

                refuse_unchecked_delegated_vm_launch(
                    launcher.as_ref(),
                    delegated_vm_checked,
                    session,
                    *clean_artifact_kind,
                    &clean_provider_ref.provider,
                    selected_clean_starting_point_id,
                )?;
                let request = ProviderNativeImageLaunchRequest {
                    session_id: Some(session.id.trim().to_string()).filter(|id| !id.is_empty()),
                    tenant: tenant.clone(),
                    project_id: session.project_id.clone(),
                    runtime_type: session.runtime.runtime_type.clone(),
                    source_workspace_path: source_workspace_path.clone(),
                    working_copy_mode: parse_working_copy_mode(&working_copy_mode),
                    selected_starting_point_id: selected_clean_starting_point_id.clone(),
                    selected_artifact_id: selected_clean_artifact_id.clone(),
                    artifact_kind: *clean_artifact_kind,
                    provider_ref: clean_provider_ref.clone(),
                };
                let ProviderNativeImageLaunchOutcome {
                    handoff,
                    delta_apply_rest_url,
                } = launcher
                    .launch_image_starting_point(request)
                    .await
                    .with_context(|| {
                        format!(
                            "launch clean image-backed starting point '{selected_clean_starting_point_id}' \
                             artifact '{selected_clean_artifact_id}' for cross-environment dirty source-only delta"
                        )
                    })?;
                let (
                    target_workspace_path,
                    delta_apply_rest_url,
                    remote_target_rest_url,
                    remote_target_workspace_identity,
                ) = match handoff {
                    ProviderNativeImageLaunchHandoff::LocalWorkspace { workspace_path } => {
                        (workspace_path, delta_apply_rest_url, None, None)
                    }
                    ProviderNativeImageLaunchHandoff::DelegatedVmSession {
                        child_session_id,
                        ..
                    } => {
                        anyhow::bail!(
                            "the provider-native launch of clean starting point '{}' selected \
                             artifact '{}' ran the session in a cloud VM (child session '{}'), \
                             which cannot apply a dirty source-only delta first",
                            selected_clean_starting_point_id,
                            selected_clean_artifact_id,
                            child_session_id
                        );
                    }
                    ProviderNativeImageLaunchHandoff::RemoteRestAccessPoint {
                        target_rest_url,
                        target_workspace_identity,
                    } => {
                        let target_rest_url = target_rest_url.trim().to_string();
                        let target_workspace_identity =
                            target_workspace_identity.trim().to_string();
                        if target_rest_url.is_empty() {
                            anyhow::bail!(
                                "remote provider-native launch succeeded for clean starting point \
                                 '{}' selected artifact '{}' used by dirty source-only delta launch, \
                                 but it did not return a usable target REST URL for remote delta \
                                 application",
                                selected_clean_starting_point_id,
                                selected_clean_artifact_id
                            );
                        }
                        if target_workspace_identity.is_empty() {
                            anyhow::bail!(
                                "remote provider-native launch succeeded for clean starting point \
                                 '{}' selected artifact '{}' used by dirty source-only delta launch, \
                                 but it did not return a target workspace identity",
                                selected_clean_starting_point_id,
                                selected_clean_artifact_id
                            );
                        }
                        let delta_apply_rest_url = delta_apply_rest_url
                            .map(|url| url.trim().to_string())
                            .filter(|url| !url.is_empty())
                            .or_else(|| Some(target_rest_url.clone()));
                        (
                            PathBuf::from(target_workspace_identity.clone()),
                            delta_apply_rest_url,
                            Some(target_rest_url),
                            Some(target_workspace_identity),
                        )
                    }
                };
                if target_workspace_path.as_os_str().is_empty() {
                    anyhow::bail!(
                        "provider-native image launcher returned an empty workspace path for \
                         clean starting point '{}' selected artifact '{}' used by dirty \
                         source-only delta launch",
                        selected_clean_starting_point_id,
                        selected_clean_artifact_id
                    );
                }

                let outcome = delta_applier
                    .apply_source_only_delta(SourceOnlyDeltaApplyRequest {
                        session_id: Some(session.id.trim().to_string())
                            .filter(|id| !id.is_empty()),
                        tenant,
                        project_id: session.project_id.clone(),
                        runtime_type: session.runtime.runtime_type.clone(),
                        source_workspace_path,
                        target_workspace_path: target_workspace_path.clone(),
                        delta_apply_rest_url,
                        selected_dirty_starting_point_id: selected_dirty_starting_point_id.clone(),
                        selected_dirty_artifact_id: selected_dirty_artifact_id.clone(),
                        selected_clean_starting_point_id: selected_clean_starting_point_id.clone(),
                        selected_clean_artifact_id: selected_clean_artifact_id.clone(),
                        delta,
                    })
                    .await
                    .with_context(|| {
                        format!(
                            "apply source-only delta for dirty starting point '{selected_dirty_starting_point_id}' \
                             to clean starting point '{selected_clean_starting_point_id}' workspace '{}'",
                            target_workspace_path.display()
                        )
                    })?;
                info!(
                    selected_dirty_starting_point_id = %selected_dirty_starting_point_id,
                    selected_clean_starting_point_id = %selected_clean_starting_point_id,
                    workspace_path = %target_workspace_path.display(),
                    layers_applied = outcome.layers_applied,
                    untracked_files_written = outcome.untracked_files_written,
                    binary_files_written = outcome.binary_files_written,
                    "Applied source-only delta to cross-environment dirty starting-point workspace"
                );
                if let (Some(target_rest_url), Some(target_workspace_identity)) =
                    (remote_target_rest_url, remote_target_workspace_identity)
                {
                    return WorkspaceProvisioningOutcome::remote_rest(
                        target_rest_url,
                        target_workspace_identity,
                    )
                    .with_context(|| {
                        format!(
                            "validate remote provider-native handoff for dirty starting point \
                             '{selected_dirty_starting_point_id}' selected artifact \
                             '{selected_dirty_artifact_id}' after applying source-only delta to \
                             clean starting point '{selected_clean_starting_point_id}' selected \
                             artifact '{selected_clean_artifact_id}'"
                        )
                    });
                }
                return Ok(WorkspaceProvisioningOutcome::local(Some(
                    target_workspace_path,
                )));
            }
            ResolvedStartingPointLaunch::UnsupportedDirtySourceOnlyDelta {
                selected_starting_point_id,
                selected_artifact_id,
                artifact_kind,
                provider_ref,
                reason,
            } => {
                session.base_snapshot = Some(starting_point_image_snapshot_reference(
                    selected_starting_point_id,
                    selected_artifact_id,
                ));
                session.starting_point_selection = Some(StartingPointSelection::image_backed(
                    selected_starting_point_id.clone(),
                    selected_artifact_id.clone(),
                    None,
                ));
                error!(
                    selected_starting_point_id = %selected_starting_point_id,
                    selected_artifact_id = %selected_artifact_id,
                    artifact_kind = ?artifact_kind,
                    provider = %provider_ref.provider,
                    provider_reference = %provider_ref.reference,
                    reason = %reason,
                    "Dirty image-backed starting point requires source-only delta launch support"
                );
                anyhow::bail!("{reason}");
            }
            ResolvedStartingPointLaunch::UnsupportedCrossEnvironmentDirtySourceOnlyDelta {
                reason,
            } => {
                error!(
                    reason = %reason,
                    "Cross-environment dirty starting point requires source-only delta launch support"
                );
                anyhow::bail!("{reason}");
            }
        };

        // For in_place mode, no provisioning is needed: use the source directory
        // directly. All isolated modes are provisioned by `ah branch create`,
        // which returns a separate exec_path and transfers cleanup ownership to
        // this executor:
        //   - git_worktree: creates a git worktree directory
        //   - overlay: creates an AgentHarborFS branch
        //   - cow-overlay: creates an AgentHarborFS branch or a native ZFS/Btrfs clone
        //   - snapshot: ZFS/Btrfs snapshot
        if working_copy_mode.is_empty()
            || working_copy_mode == "in_place"
            || working_copy_mode == "in-place"
        {
            info!(
                "Using {} mode, no executor-level workspace provisioning needed",
                if working_copy_mode.is_empty() {
                    "in_place"
                } else {
                    &working_copy_mode
                }
            );
            return Ok(WorkspaceProvisioningOutcome::local(None));
        }

        // For other modes, call `ah branch create` to provision an isolated
        // workspace and retain its cleanup token until explicit stop/cancel.
        if source_path.is_empty() {
            return Err(anyhow::anyhow!(
                "Source path (workspace.mount_path) is required for {} mode",
                working_copy_mode
            ));
        }

        let source = PathBuf::from(&source_path);
        if !source.exists() {
            return Err(anyhow::anyhow!(
                "Source path {} does not exist",
                source_path
            ));
        }

        info!(
            "Provisioning workspace: mode={}, source={}",
            working_copy_mode,
            source.display()
        );

        // Map working copy mode names from API format to CLI format.
        // The CLI documents these canonical working copy modes:
        //   isolated, cow-overlay, worktree, in-place
        //
        // The REST API may use slightly different names (snake_case vs kebab-case):
        //   "git_worktree" → CLI "worktree"
        //   "snapshot"     → CLI "isolated"
        //   "overlay"      → CLI "cow-overlay"
        //
        // Unknown values are passed through to the CLI which will validate them.
        let cli_mode = cli_working_copy_mode(&working_copy_mode);
        let workspace_cache_home = antigravity_workspace_cache_home(
            &session.agent.agent.software,
            &self.agent_env_overrides,
        )?;

        // Select the appropriate filesystem snapshot provider for the working copy mode.
        // Without an explicit provider, auto-detection picks the highest-scoring provider
        // (e.g., ZFS=90) which may not support the requested mode (ZFS rejects worktree mode)
        // or the source filesystem (ZFS can't operate on tmpfs).
        //
        // Mode-to-provider mapping:
        //   git_worktree → git (Git provider handles worktrees on any filesystem)
        //   overlay      → agentharborfs (platform-default AgentHarborFS branch model)
        //   overlay_*    → the explicitly requested AgentHarborFS transport
        //   snapshot     → auto (let ZFS/Btrfs auto-detection work)
        //   cow-overlay  → explicit native preference, otherwise AgentHarborFS
        let fs_snapshots = match working_copy_mode.as_str() {
            "git_worktree" => Some("git".to_string()),
            "overlay" | "overlay_fskit" | "overlay-fskit" | "overlay_interpose"
            | "overlay-interpose" | "cow-overlay" | "cow_overlay" => Some(cow_overlay_provider(
                &working_copy_mode,
                &session.workspace.snapshot_preference,
            )),
            _ => None, // Use auto-detection for snapshot and other modes
        };

        // Find the ah binary
        let ah_path = ah_core::agent_executor::ah_full_path().map_err(|e| {
            anyhow::anyhow!(
                "Failed to find 'ah' binary for workspace provisioning: {}",
                e
            )
        })?;

        // SS-1 write-ahead: the workspace is an allocation, so the obligation
        // that will own it is committed, naming the branch the workspace is
        // created as, before `ah branch create` runs. A crash from here on
        // leaves an obligation a reconciler can match to the branch; the id is
        // derived from the session, so a retry names the same branch.
        let branch_id = ah_session_supervision::workspace_branch_id(&session.id);
        self.commit_workspace_intent(session, &source, &branch_id, Path::new(&ah_path))
            .await
            .with_context(|| {
                format!(
                    "refusing to provision a workspace for session {}: its supervision \
                     obligation could not be committed first",
                    session.id
                )
            })?;
        self.launch_reached(
            &session.id,
            crate::launch_fence::LaunchStage::WorkspaceIntentCommitted,
        )
        .await;

        // Build the branch-create command (M17: supersedes `agent workspace prepare`)
        let mut cmd = workspace_command(&ah_path, &self.agent_env_overrides);
        cmd.env("AH_BRANCH_EPHEMERAL_OWNER", "1");
        // The obligation above went to THIS server's ledger, which is the
        // daemon's default database only when this is the daemon's own server.
        // Tell the allocator's `--branch-id` guard which file to read (after
        // the operator overrides, which must not redirect it). A ledger that is
        // not a SQLite file (PostgreSQL, in memory) cannot be named to another
        // process, so the allocator falls back to the daemon's database and
        // refuses a branch that database does not name: such a server cannot
        // provision a workspace through `ah branch create` until the hosted
        // ledger path lands (specs/Agent-Session-Supervision.md section 3.1,
        // rule 7).
        match self.db.sqlite_file_path().await {
            Ok(Some(ledger)) => {
                cmd.env(ah_local_db::WORKSPACE_RESERVATION_LEDGER_ENV, ledger);
            }
            Ok(None) => {
                cmd.env_remove(ah_local_db::WORKSPACE_RESERVATION_LEDGER_ENV);
            }
            Err(error) => {
                return Err(anyhow::anyhow!(
                    "cannot tell the workspace allocator which ledger holds session {}'s \
                     obligation: {error}",
                    session.id
                ));
            }
        }
        if let Some(cache_home) = workspace_cache_home.as_ref() {
            cmd.env("AH_CACHE_HOME", cache_home);
            info!(
                cache_home = %cache_home.display(),
                "Using a visible workspace cache for AntiGravity provisioning"
            );
        }
        // A sub-session that named the branch its checkout starts on
        // (`crate::sub_session_workspace`); validated when it was spawned.
        let task_branch =
            crate::sub_session_workspace::requested_branch_from_labels(&session.task.labels)
                .map_err(anyhow::Error::msg)?;
        let create = executor_branch_create(
            &branch_id,
            cli_mode,
            &source,
            fs_snapshots.as_deref(),
            selected_filesystem_selector.as_deref(),
            task_branch.map(str::to_string),
        );
        cmd.args(create.args());
        // For a sandboxed session it refuses a workspace whose copy would show
        // a place that the sandbox hides, before it makes the copy.
        cmd.args(ah_core::branch_ops::sandbox_arg(
            !session_requests_no_sandbox(session),
        ));
        cmd.arg(ah_core::branch_ops::FOR_LAUNCH_OPTION);

        debug!("Executing workspace prepare: {:?}", cmd);
        // `ah branch create` clones the source into the isolated workspace.
        self.side_effects.record(crate::side_effects::SideEffect::Clone);

        // Execute and capture output
        let output = cmd
            .output()
            .await
            .map_err(|e| anyhow::anyhow!("Failed to execute workspace prepare command: {}", e))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(anyhow::anyhow!(
                "Workspace prepare failed: {}",
                stderr.trim()
            ));
        }
        for notice in ah_core::branch_ops::launch_notices(&output.stderr) {
            warn!(session_id = %session.id, "{notice}");
        }

        // Parse JSON output using the shared WorkspacePrepareOutput type
        let stdout = String::from_utf8(output.stdout)
            .map_err(|e| anyhow::anyhow!("Invalid UTF-8 in workspace prepare output: {}", e))?;

        // The obligation names `branch_id`; the parser refuses a workspace
        // allocated under any other id, which no obligation names.
        let workspace_output: ah_domain_types::WorkspacePrepareOutput = create
            .parse_output(stdout.as_bytes())
            .map_err(|e| anyhow::anyhow!("workspace prepare for session {}: {e}", session.id))?;

        info!(
            "Provisioned workspace at: {} (mode: {}, provider: {})",
            workspace_output.exec_path.display(),
            workspace_output.working_copy,
            workspace_output.provider
        );
        for skipped in &workspace_output.skipped_hooks {
            warn!(session_id = %session.id, "{skipped}");
            // Best effort: the note is for whoever reads the session.
            let _ = self
                .session_store
                .add_session_event(
                    &session.id,
                    SessionEvent::log(
                        SessionLogLevel::Warn,
                        skipped.clone(),
                        None,
                        chrono::Utc::now().timestamp_millis() as u64,
                    ),
                )
                .await;
        }

        // A sub-session that asked for a workspace of its own reads where it is
        // — and how to release it — off its own record, before the agent starts.
        if session
            .task
            .labels
            .contains_key(crate::sub_session_workspace::WORKSPACE_STATE_LABEL)
        {
            session.task.labels.extend(crate::sub_session_workspace::provisioned_labels(
                &workspace_output,
            ));
        }

        let mut cleanup = ProvisionedWorkspaceCleanup::from_output(&workspace_output);
        if let Some(cleanup) = cleanup.as_mut() {
            cleanup.workspace_cache_home = workspace_cache_home;
        }
        Ok(WorkspaceProvisioningOutcome::local_with_cleanup(
            Some(workspace_output.exec_path),
            cleanup,
        ))
    }

    /// Checkout repository and prepare workspace for agent execution
    #[allow(dead_code)]
    async fn checkout_and_prepare_workspace(&self, repo_url: &str, commit: &str) -> Result<()> {
        // Use the test filesystem instead of cloning real repositories
        // The test filesystem is mounted at /Volumes/AH_test_zfs/test_dataset
        let test_fs_path = PathBuf::from("/Volumes/AH_test_zfs/test_dataset");

        if !test_fs_path.exists() {
            return Err(anyhow::anyhow!(
                "Test filesystem not available at {:?}",
                test_fs_path
            ));
        }

        // Create a workspace directory within the test filesystem
        let workspace_id = format!("workspace-{}", uuid::Uuid::new_v4().simple());
        let workspace_path = test_fs_path.join("workspaces").join(workspace_id);

        std::fs::create_dir_all(&workspace_path)?;

        info!(
            "Using test filesystem workspace at {:?} for {}@{}",
            workspace_path, repo_url, commit
        );

        // Instead of cloning a real repository, create a minimal test repository structure
        self.create_test_repository_structure(&workspace_path)?;

        // Set up basic files that an agent might expect
        std::fs::write(
            workspace_path.join("README.md"),
            "# Test Repository\n\nThis is a test repository for agent execution.\n",
        )?;
        std::fs::write(
            workspace_path.join("package.json"),
            r#"{"name": "test-repo", "version": "1.0.0"}"#,
        )?;

        info!("Test workspace prepared at {:?}", workspace_path);

        // Store workspace path in session (would need to be added to session model)
        // For now, this is just preparation - the agent will handle the actual snapshot creation

        Ok(())
    }

    /// Create a minimal test repository structure
    #[allow(dead_code)]
    fn create_test_repository_structure(&self, workspace_path: &Path) -> Result<()> {
        // Create basic directory structure
        std::fs::create_dir_all(workspace_path.join("src"))?;
        std::fs::create_dir_all(workspace_path.join("tests"))?;
        std::fs::create_dir_all(workspace_path.join("docs"))?;

        // Create some basic files
        std::fs::write(
            workspace_path.join("src").join("main.rs"),
            "fn main() { println!(\"Hello, world!\"); }",
        )?;
        std::fs::write(
            workspace_path.join("tests").join("test.rs"),
            "#[test] fn test_example() { assert!(true); }",
        )?;

        Ok(())
    }

    /// Clean up completed tasks
    async fn cleanup_completed_tasks(&self) -> Result<()> {
        let completed_tasks: Vec<_> = {
            let running_tasks = self.running_tasks.read().await;
            let completed_sessions: Vec<String> = running_tasks
                .iter()
                .filter_map(|(session_id, handle)| {
                    // A stop/cancel waiter publishes its intent on the owner
                    // while the owner is still registered. This collector must
                    // leave that owner to its caller (or that caller's retry)
                    // even once the process itself has exited.
                    //
                    // The stop-requested half of this predicate is an early
                    // filter, NOT the guarantee: the write-locked recheck below
                    // is the authoritative retention decision and strictly
                    // subsumes this one (`CancellationToken` never un-cancels
                    // and every clone of one owner shares it, so an owner that
                    // is stop-requested here is still stop-requested there).
                    // It is kept to skip the pointless join and the misleading
                    // "Cleaning up completed task" record for an owner this
                    // sweep is never allowed to claim. Mutating it away alone
                    // is therefore not expected to fail any test; mutating the
                    // recheck away is (see the `*_after_completion_snapshot_*`
                    // tests).
                    if handle.is_finished() && !handle.is_stop_requested() {
                        Some(session_id.clone())
                    } else {
                        None
                    }
                })
                .collect();

            completed_sessions
                .into_iter()
                .filter_map(|session_id| {
                    running_tasks.get(&session_id).cloned().map(|handle| (session_id, handle))
                })
                .collect()
        };

        #[cfg(test)]
        if let Some(probe) = &self.completion_sweep_test_probe {
            probe.entered.notify_one();
            probe.release.notified().await;
        }

        for (session_id, handle) in completed_tasks {
            info!("Cleaning up completed task {}", session_id);

            let outcome = match handle.clone().await {
                Ok(outcome) => outcome,
                Err(err) => {
                    // A panicked owner is a join failure, never retirement
                    // proof. Keep it registered so an explicit stop/cancel can
                    // observe the unconfirmed retirement instead of this sweep
                    // authorizing provider teardown on its behalf.
                    warn!(
                        %session_id,
                        %err,
                        "Retaining agent process with unconfirmed retirement after owner failure"
                    );
                    continue;
                }
            };
            {
                let mut tasks = self.running_tasks.write().await;
                // A stop may arrive after the snapshot above. Preserve its
                // registered receipt until that caller (or retry) joins it and
                // chooses Stopped/Cancelled, even if the process already exited.
                if tasks.get(&session_id).is_some_and(|current| {
                    current.same_owner(&handle) && !current.is_stop_requested()
                }) {
                    tasks.remove(&session_id);
                } else {
                    continue;
                }
            }
            // Proxy -> AHR tool-event bridge (Agent-Test-Matrix-Completion M4):
            // The recorder has exited and drained its ownership-proven native
            // events. Mirror proxy-observed calls only when no authoritative
            // source already wrote tool events (no double-emit).
            self.flush_proxy_tool_events_to_ahr(&session_id).await;

            self.cleanup_session_socket(&session_id).await;

            // Clean up command trace bridge if it exists
            self.cleanup_command_trace_bridge(&session_id, TraceBridgeTeardown::Finished)
                .await;

            let settled = self.session_store.get_session(&session_id).await?;
            let found = settled.is_some();
            if let Some(mut internal_session) = settled {
                let already_terminal = internal_session.session.status.is_terminal();
                // A session whose task declared completion criteria has them
                // evaluated at an exit with status 0, before the status the
                // exit publishes is decided (Task-Completion-Criteria.md
                // TCC-AREQ3). The evaluation runs the task's validator, which
                // may take minutes, so it runs in the background rather than
                // holding up this sweep for every other session; it finishes
                // the settlement itself.
                if !already_terminal && outcome.success {
                    if let Some(criteria) = internal_session.completion_criteria.take() {
                        let executor = self.clone_for_background_task();
                        tokio::spawn(async move {
                            Arc::clone(&executor)
                                .settle_exit_by_criteria(&session_id, criteria)
                                .await;
                            if let Err(error) =
                                executor.finish_session_settlement(&session_id, true).await
                            {
                                warn!(
                                    %session_id,
                                    error = %format!("{error:#}"),
                                    "could not finish settling a session after its completion check"
                                );
                            }
                        });
                        continue;
                    }
                }
                // A supervised session's launcher that exits 0 without a
                // completion proof leaves the session waiting for the manager,
                // `interrupted`, never `completed` (Agent Session Supervision
                // SS-15). Read only when that is what is being settled.
                let waits_for_manager = !already_terminal
                    && outcome.success
                    && self.settles_as_supervised(&internal_session.session).await;
                let final_status = if already_terminal {
                    internal_session.session.status.clone()
                } else if waits_for_manager {
                    SessionStatus::Interrupted
                } else if outcome.success {
                    SessionStatus::Completed
                } else {
                    SessionStatus::Failed
                };
                if !already_terminal {
                    if waits_for_manager {
                        // SS-15: the wait, with the reason as the session's
                        // error, is published before the session becomes
                        // `interrupted` (the row update below publishes that
                        // status), so the wait is open when the execution ends
                        // and stays open under it, as the recorder and the ACP
                        // bridge publish it.
                        let now = chrono::Utc::now().timestamp_millis() as u64;
                        for event in SessionEvent::zero_exit_without_proof_wait(now) {
                            if let Err(error) =
                                self.session_store.add_session_event(&session_id, event).await
                            {
                                warn!(
                                    %session_id,
                                    %error,
                                    "Failed to record the wait of an exit 0 without a completion proof"
                                );
                            }
                        }
                    }
                    internal_session.session.status = final_status.clone();
                    internal_session.session.ended_at = Some(chrono::Utc::now());
                    let _ = self.session_store.update_session(&session_id, &internal_session).await;

                    if !outcome.success {
                        let _ = self
                            .session_store
                            .add_session_event(
                                &session_id,
                                SessionEvent::log(
                                    SessionLogLevel::Error,
                                    format!("Agent process failed: {}", outcome.description()),
                                    None,
                                    chrono::Utc::now().timestamp_millis() as u64,
                                ),
                            )
                            .await;
                        if let Some(output_tail) = outcome.output_tail_summary() {
                            let _ = self
                                .session_store
                                .add_session_event(
                                    &session_id,
                                    SessionEvent::log(
                                        SessionLogLevel::Error,
                                        format!("Agent process output:\n{output_tail}"),
                                        None,
                                        chrono::Utc::now().timestamp_millis() as u64,
                                    ),
                                )
                                .await;
                        }
                    }

                    // Send status event to SSE stream so clients know the task reached a terminal state.
                    let _ = self
                        .session_store
                        .add_session_event(
                            &session_id,
                            SessionEvent::status(
                                final_status,
                                chrono::Utc::now().timestamp_millis() as u64,
                            ),
                        )
                        .await;
                }
            }

            self.finish_session_settlement(&session_id, found).await?;

            // TODO: Clean up workspace, logs, etc.
        }

        Ok(())
    }

    /// What follows the settlement of a launcher's exit, once the session's
    /// status is published: the parent task's status and the campaign span
    /// (when the session was found), then the provider image the launch
    /// used. Shared by the completion sweep and the settlement that follows a
    /// completion check (`completion_gate`).
    async fn finish_session_settlement(&self, session_id: &str, found: bool) -> Result<()> {
        if found {
            if let Err(err) = self.reconcile_parent_task_after_session_terminal(session_id).await {
                warn!(
                    session_id = %session_id,
                    error = %err,
                    "Failed to reconcile parent task status after session completion"
                );
            }
            // OpenTelemetry (M5): a campaign root that ended ends its
            // campaign span.
            self.emit_campaign_span_if_root(session_id).await;
        }
        self.cleanup_provider_native_image_launch_unless_remote_handoff_pending(session_id)
            .await?;
        Ok(())
    }

    async fn reconcile_parent_task_after_session_terminal(&self, session_id: &str) -> Result<()> {
        reconcile_parent_task_after_session_terminal(&self.db, session_id).await
    }

    /// Whether `session` is supervised (Agent Session Supervision §1): it has
    /// an open managed obligation in its organization's ledger
    /// (`SessionObligationStore::supervises`). A session with none, or with a
    /// `legacy_unmanaged` or terminal one, is not.
    ///
    /// A ledger that cannot be read leaves the answer unknown. The
    /// specification does not say what a settlement then publishes (milestone
    /// M3, Outstanding Tasks, M3 P5); until it does, the session is settled as
    /// it was before SS-15, as the daemon's recorder treats an unreadable
    /// obligation, and the failure is logged.
    async fn settles_as_supervised(&self, session: &Session) -> bool {
        let answer = match tenant_context_for_launch(session) {
            Ok(tenant) => {
                ah_local_db::SessionObligationStore::for_database(self.db.as_ref(), &tenant)
                    .supervises(&session.id)
                    .await
                    .map_err(anyhow::Error::from)
            }
            Err(error) => Err(error),
        };
        answer.unwrap_or_else(|error| {
            warn!(
                session_id = %session.id,
                error = %format!("{error:#}"),
                "could not read the session's supervision obligation; settling it as unsupervised"
            );
            false
        })
    }

    /// Hold `cleanup` for `session_id` until a stop or cancel releases the
    /// workspace: in this executor's memory, the fast path, and on `session`,
    /// the record the caller persists next, which is what lets the executor
    /// of a later server process release the workspace.
    async fn hold_provisioned_workspace(
        &self,
        session_id: &str,
        session: &mut InternalSession,
        cleanup: ProvisionedWorkspaceCleanup,
    ) {
        session.provisioned_workspace_cleanup = Some(cleanup.clone());
        self.provisioned_workspace_cleanups
            .lock()
            .await
            .insert(session_id.to_string(), cleanup);
    }

    /// The cleanup handle this executor holds in memory for `session_id`.
    pub async fn held_provisioned_workspace(
        &self,
        session_id: &str,
    ) -> Option<ProvisionedWorkspaceCleanup> {
        self.provisioned_workspace_cleanups.lock().await.get(session_id).cloned()
    }

    /// The cleanup handle `session_id`'s record holds.
    async fn recorded_provisioned_workspace(
        &self,
        session_id: &str,
    ) -> Result<Option<ProvisionedWorkspaceCleanup>> {
        Ok(self
            .session_store
            .get_session(session_id)
            .await?
            .and_then(|session| session.provisioned_workspace_cleanup))
    }

    /// Put `cleanup` on `session_id`'s record, or take the handle off it with
    /// `None`. A session without a record (a continuation not yet created)
    /// has nothing to write to; its row is created holding the handle
    /// ([`crate::dependencies::TaskController::held_workspace_cleanup`]).
    async fn record_provisioned_workspace(
        &self,
        session_id: &str,
        cleanup: Option<ProvisionedWorkspaceCleanup>,
    ) -> Result<()> {
        let Some(mut session) = self.session_store.get_session(session_id).await? else {
            return Ok(());
        };
        if session.provisioned_workspace_cleanup == cleanup {
            return Ok(());
        }
        session.provisioned_workspace_cleanup = cleanup;
        self.session_store.update_session(session_id, &session).await
    }

    /// Re-establish, from the session records, the cleanup handles a previous
    /// server process held (`specs/REST-Service/API.md`, "Stop / Cancel"):
    /// a session already `stopped` or `cancelled` whose record still holds one
    /// had its release interrupted by the restart and is released here; every
    /// other session's handle is remembered in memory again, as the executor
    /// that provisioned the workspace remembered it. Idempotent: a handle
    /// leaves the record only with a successful cleanup, and a failed one is
    /// logged and left for the next stop, cancel or start. Returns how many
    /// workspaces were released.
    ///
    /// A deployment that runs no session on this server provisions none and
    /// has nothing to reconcile.
    pub(crate) async fn reconcile_provisioned_workspaces(&self) -> Result<usize> {
        if !self.local_execution_allowed {
            return Ok(0);
        }
        let sessions = self
            .session_store
            .list_sessions(&ah_rest_api_contract::FilterQuery::default())
            .await?;
        let mut released = 0usize;
        for session in sessions {
            let Some(internal) = self.session_store.get_session(&session.id).await? else {
                continue;
            };
            let Some(cleanup) = internal.provisioned_workspace_cleanup else {
                continue;
            };
            let session_id = session.id.as_str();
            match internal.session.status {
                // The states a successful release leaves a session in: the
                // release itself was interrupted.
                SessionStatus::Stopped | SessionStatus::Interrupted | SessionStatus::Cancelled => {
                    info!(
                        session_id,
                        status = %internal.session.status,
                        workspace = %cleanup.exec_path.display(),
                        "A restart interrupted the release of the session's provisioned workspace; finishing it"
                    );
                    self.provisioned_workspace_cleanups
                        .lock()
                        .await
                        .insert(session_id.to_string(), cleanup);
                    match self.cleanup_provisioned_workspace(session_id).await {
                        Ok(true) => released += 1,
                        Ok(false) => {}
                        Err(error) => error!(
                            session_id,
                            error = %format!("{error:#}"),
                            "Failed to release the provisioned workspace a restart left held; \
                             the handle stays on the session record for the next attempt"
                        ),
                    }
                }
                // Running, completed, failed, parked: the workspace is kept
                // until a stop or cancel, as it was before the restart.
                _ => {
                    self.provisioned_workspace_cleanups
                        .lock()
                        .await
                        .entry(session_id.to_string())
                        .or_insert(cleanup);
                }
            }
        }
        Ok(released)
    }

    /// Release a locally provisioned workspace after the task owner explicitly
    /// stops or cancels the session.
    ///
    /// Completed sessions retain their workspace until that lifecycle action so
    /// clients can inspect results. The cleanup token remains executor-owned and
    /// is removed only after the provider confirms successful cleanup; failures
    /// are reinserted for a later retry. A handle this executor never held in
    /// memory — recorded by the executor of a previous server process — is read
    /// off the session record, so a stop or cancel after a restart releases
    /// the workspace too; `Ok(false)` only when neither holds one.
    ///
    /// The directory a WA3 contract preparation materialized for the session
    /// is released with it, after the provisioned workspace (which may have
    /// been derived from it): [`Self::release_prepared_workspace`].
    async fn cleanup_provisioned_workspace(&self, session_id: &str) -> Result<bool> {
        // Boxed: this runs inside every stop, cancel and failed launch, whose
        // futures are already large; inlining both releases into them grew
        // the futures that worker threads poll on their stacks.
        let released = Box::pin(self.release_provisioned_handle(session_id)).await?;
        Box::pin(self.release_prepared_workspace(session_id)).await?;
        Ok(released)
    }

    /// Reclaim the directory a contract preparation materialized for
    /// `session_id` (`crate::contract_preparation`;
    /// `specs/Workspace-Repositories.md` § "Server-side preparation under the
    /// admitted contract", "Reclaiming a prepared directory"): the session's
    /// own, and — for a continuation that inherited one — the directory it
    /// works in. A directory is kept while any OTHER session that has not
    /// ended works inside it; that session's own release reclaims it later.
    /// Only the exact `<materializer-dir>/sessions/<org>/<session>/` path is
    /// removed, never the materializer's cache, state or credential store.
    async fn release_prepared_workspace(&self, session_id: &str) -> Result<()> {
        // NSP5: a session prepared from a named starting point ends its view.
        self.boxed_release_named_starting_point_session(session_id).await?;
        let Some(preparer) = self.contract_preparer.as_ref() else {
            return Ok(());
        };
        let Some(session) = self.session_store.get_session(session_id).await? else {
            return Ok(());
        };
        let org_id = tenant_context_for_launch(&session.session)?.org_id().as_ref().to_string();
        let mut owners = vec![session_id.to_string()];
        if let Some(owner) =
            preparer.owner_of(&org_id, Path::new(&session.session.workspace.mount_path))
        {
            if owner != session_id {
                owners.push(owner);
            }
        }
        for owner in owners {
            let dir = preparer.destination(&org_id, &owner).map_err(anyhow::Error::msg)?;
            if std::fs::symlink_metadata(&dir).is_err() {
                continue;
            }
            if let Some(user) = self.active_session_in(&org_id, &dir, session_id).await? {
                info!(
                    session_id = %session_id,
                    workspace = %dir.display(),
                    working_in_it = %user,
                    "kept the prepared workspace: another session still works in it"
                );
                continue;
            }
            if preparer.reclaim(&org_id, &owner).map_err(anyhow::Error::msg)? {
                info!(
                    session_id = %session_id,
                    workspace = %dir.display(),
                    "reclaimed the workspace prepared under the session's execution contract"
                );
            }
        }
        Ok(())
    }

    /// End the session-view instance of a session prepared from a named
    /// starting point (NSP5), with the contracted baseline no other session
    /// uses. Nothing to do for any other session.
    async fn release_named_starting_point_session(&self, session_id: &str) -> Result<()> {
        if self.named_sessions.is_none() {
            return Ok(());
        }
        let Some(session) = self.session_store.get_session(session_id).await? else {
            return Ok(());
        };
        let org_id = tenant_context_for_launch(&session.session)?.org_id().as_ref().to_string();
        let task_id = self.session_task_id(&session.session).await?;
        let Some(admitted) = crate::admission::contract_for_launch(
            self.admission_database(),
            &org_id,
            session_id,
            task_id.as_deref(),
        )
        .await
        .map_err(anyhow::Error::msg)?
        else {
            return Ok(());
        };
        if !prepares_from_named_starting_point(&admitted) {
            return Ok(());
        }
        let (sessions, org_id, key, record) = self.named_session_of(&session.session, &admitted)?;
        if sessions
            .end_session(&org_id, &key, &record, session_id)
            .await
            .map_err(anyhow::Error::msg)?
        {
            info!(
                session_id = %session_id,
                starting_point = %record.starting_point,
                "ended the session's view of its named starting point"
            );
        }
        Ok(())
    }

    /// A session of `org_id` other than `releasing` that has not ended and
    /// works inside `dir`, if any. Read through the organization's own scope
    /// (its persisted rows, not only this server's cache): an unscoped
    /// listing reads the default organization's rows only, so a continuation
    /// of another organization that this server has not cached (another
    /// replica's, or one from before a restart) would be missed and its
    /// workspace removed under it. Sessions without an organization are
    /// included, which can only keep a directory longer.
    async fn active_session_in(
        &self,
        org_id: &str,
        dir: &Path,
        releasing: &str,
    ) -> Result<Option<String>> {
        let filters = ah_rest_api_contract::FilterQuery::default();
        let sessions = self.session_store.list_sessions_for_tenant(&filters, org_id, true).await?;
        Ok(sessions
            .into_iter()
            .filter(|session| session.id != releasing && !session.status.is_terminal())
            .find(|session| Path::new(&session.workspace.mount_path).starts_with(dir))
            .map(|session| session.id))
    }

    /// The provisioned-workspace half of [`Self::cleanup_provisioned_workspace`].
    async fn release_provisioned_handle(&self, session_id: &str) -> Result<bool> {
        let remembered = self.provisioned_workspace_cleanups.lock().await.remove(session_id);
        let cleanup = match remembered {
            Some(cleanup) => cleanup,
            None => match self.recorded_provisioned_workspace(session_id).await? {
                Some(cleanup) => {
                    info!(
                        session_id,
                        workspace = %cleanup.exec_path.display(),
                        "Releasing a provisioned workspace recorded by a previous server process"
                    );
                    cleanup
                }
                None => return Ok(false),
            },
        };

        let cleanup_result = async {
            let ah_path = ah_core::agent_executor::ah_full_path().map_err(|error| {
                anyhow::anyhow!("find 'ah' binary for workspace cleanup: {error}")
            })?;
            let mut command = workspace_command(&ah_path, &self.agent_env_overrides);
            if let Some(cache_home) = cleanup.workspace_cache_home.as_ref() {
                command.env("AH_CACHE_HOME", cache_home);
            }
            let output = command
                .arg("agent")
                .arg("workspace")
                .arg("cleanup")
                .arg("--cleanup-token")
                .arg(&cleanup.cleanup_token)
                .arg("--exec-path")
                .arg(&cleanup.exec_path)
                .output()
                .await
                .context("execute workspace cleanup command")?;

            if !output.status.success() {
                anyhow::bail!(
                    "workspace cleanup failed for provider '{}' and path '{}': status {}; stdout: {}; stderr: {}",
                    cleanup.provider,
                    cleanup.exec_path.display(),
                    output.status,
                    String::from_utf8_lossy(&output.stdout).trim(),
                    String::from_utf8_lossy(&output.stderr).trim()
                );
            }

            Ok(())
        }
        .await;

        if let Err(error) = cleanup_result {
            self.provisioned_workspace_cleanups
                .lock()
                .await
                .insert(session_id.to_string(), cleanup);
            return Err(error);
        }

        // The workspace is gone: the record no longer holds it. A record that
        // cannot be updated is logged; the cleanup is idempotent, so a later
        // release or reconciliation re-running it is harmless.
        if let Err(error) = self.record_provisioned_workspace(session_id, None).await {
            warn!(
                session_id = %session_id,
                error = %format!("{error:#}"),
                "Released the provisioned workspace but could not clear its handle off the session record"
            );
        }

        info!(
            session_id = %session_id,
            provider = %cleanup.provider,
            workspace = %cleanup.exec_path.display(),
            "Released provisioned task workspace"
        );
        Ok(true)
    }

    /// Move the release of the workspace `from` holds to `to`.
    ///
    /// The workspace itself does not move: `to` was created to run in it
    /// (`workingCopy: "inherit"`). Only the cleanup token changes hands, so the
    /// workspace is released by the lifecycle of the session working in it.
    ///
    /// `Ok(false)` when `from` holds no provisioned workspace and never handed
    /// one over (a session in the task's shared workspace). Refused with
    /// [`crate::dependencies::WorkspaceTransferRefused`] when `from` already
    /// handed its workspace to another continuation, which is working in it,
    /// or when `to` already holds one, which would otherwise be leaked. Handing
    /// a workspace back to the session it came from (undoing a hand-over whose
    /// continuation was never created) is allowed.
    ///
    /// The record follows the hand-over: `from`'s loses the handle and `to`'s
    /// gains it — when `to` has a record yet; a continuation handed the
    /// workspace before its row is created is created holding it
    /// ([`crate::dependencies::TaskController::held_workspace_cleanup`]).
    /// After a restart `from` holds the handle on its record alone, and the
    /// hand-over reads it from there.
    pub async fn transfer_provisioned_workspace(&self, from: &str, to: &str) -> Result<bool> {
        let mut cleanups = self.provisioned_workspace_cleanups.lock().await;
        let mut handed_over = self.handed_over_workspaces.lock().await;
        if cleanups.contains_key(to) || self.recorded_provisioned_workspace(to).await?.is_some() {
            return Err(crate::dependencies::WorkspaceTransferRefused(format!(
                "session '{to}' already holds a provisioned workspace; it cannot also inherit \
                 session '{from}''s"
            ))
            .into());
        }
        if handed_over.contains(from) {
            return Err(crate::dependencies::WorkspaceTransferRefused(format!(
                "session '{from}' already handed its workspace over to a continuation, which is \
                 working in it; continue that session instead"
            ))
            .into());
        }
        let cleanup = match cleanups.get(from).cloned() {
            Some(cleanup) => cleanup,
            None => match self.recorded_provisioned_workspace(from).await? {
                Some(cleanup) => cleanup,
                None => return Ok(false),
            },
        };
        // `to`'s record takes the handle before `from`'s lets it go, and this
        // executor's memory follows the records: a record write that fails
        // leaves the handle held by at least one session, never by none.
        self.record_provisioned_workspace(to, Some(cleanup.clone())).await?;
        self.record_provisioned_workspace(from, None).await?;
        cleanups.remove(from);
        info!(
            from_session = %from,
            to_session = %to,
            workspace = %cleanup.exec_path.display(),
            "Handed a provisioned workspace over to the session continuing in it"
        );
        cleanups.insert(to.to_string(), cleanup);
        handed_over.insert(from.to_string());
        handed_over.remove(to);
        Ok(true)
    }

    async fn cleanup_session_snapshots(&self, session: &Session) -> Result<()> {
        let workspace = Path::new(&session.workspace.mount_path);
        let deleted = crate::auto_snapshot::cleanup_session_snapshots(&session.id, workspace)
            .await
            .with_context(|| {
                format!(
                    "clean filesystem snapshots for session '{}' before workspace teardown",
                    session.id
                )
            })?;
        if deleted > 0 {
            info!(
                session_id = %session.id,
                deleted,
                "Released session filesystem snapshots"
            );
        }
        Ok(())
    }

    /// Stop a running task
    pub async fn stop_task(&self, session_id: &str) -> Result<()> {
        let Some(session) = self.session_store.get_session(session_id).await? else {
            return Ok(());
        };

        let terminal = session.session.status.is_terminal();

        if !terminal {
            self.transition_session_status(session_id, SessionStatus::Stopping, None)
                .await?;
        }
        // A launch still in progress has no process to retire yet: it learns
        // of the stop from its fence and never starts the agent
        // (`crate::launch_fence`). Waits while the launch is spawning, after
        // which the process is registered and retired below.
        self.launch_fences
            .withdraw(session_id, crate::launch_fence::Withdrawal::Stopped)
            .await;
        // The session's recorder learns of the stop over its task-manager
        // connection before anything signals its process: it reads that as a
        // stop request (`stopped`), while a `SIGTERM` to its process reads as
        // a reboot's or a logout's (`interrupted`;
        // `specs/Session-Activity-States.md` § How an execution ends,
        // decision 1). A launch with no recorder is kept `stopped` by the
        // `stopping` written above.
        #[cfg(unix)]
        if !terminal {
            self.send_stop_to_recorder(session_id).await;
        }

        let daemon_owned = self.running_tasks.read().await.contains_key(session_id);
        retire_registered_agent_process(session_id, &self.running_tasks).await?;
        if !terminal && !daemon_owned {
            self.signal_detached_session_owner(&session, DetachedOwnerStop::Graceful).await;
        }

        if terminal {
            self.cleanup_session_socket(session_id).await;
            self.cleanup_command_trace_bridge(session_id, TraceBridgeTeardown::Interrupted)
                .await;
            self.cleanup_session_snapshots(&session.session).await?;
            self.cleanup_provisioned_workspace(session_id).await?;
            self.cleanup_provider_native_image_launch_unless_remote_handoff_pending(session_id)
                .await?;
            return Ok(());
        }

        self.transition_session_status(
            session_id,
            SessionStatus::Stopped,
            Some(chrono::Utc::now()),
        )
        .await?;
        // OpenTelemetry (M5): a stopped campaign root ends its campaign span.
        self.emit_campaign_span_if_root(session_id).await;

        self.cleanup_session_socket(session_id).await;

        // Clean up command trace bridge if it exists
        self.cleanup_command_trace_bridge(session_id, TraceBridgeTeardown::Interrupted)
            .await;
        self.cleanup_session_snapshots(&session.session).await?;
        self.cleanup_provisioned_workspace(session_id).await?;
        self.cleanup_provider_native_image_launch(session_id).await?;

        Ok(())
    }

    /// Stop the process tree of a session this executor did **not** launch.
    ///
    /// A session started from the CLI (`ah session new … --detach`, `ah claude
    /// --detach`) is owned by the detached child its launcher spawned, not by
    /// this executor: it is absent from `running_tasks`, and the per-user
    /// daemon's recording aggregator — where its recorder connects — keeps no
    /// control channel back to it. So `stop` and `cancel` marked the row and
    /// left every process running
    /// (issue `2026-10-07-session-stop-leaves-a-cli-launched-sessions-processes-running`, fixed in `2466217bd8`).
    ///
    /// The launcher records that child's pid as the session's `pid_agent`, and
    /// the child is a `setsid` session leader, so its process **group** is the
    /// launch's tree: recorder, agent launcher, sandbox, ACP client. Signalling
    /// the group reaches all of it; the PTY the recorder owns hangs up on the
    /// rest when the recorder goes.
    ///
    /// A pid alone is not proof — it may have been recycled — so the group is
    /// signalled only when the leader's own environment names this session
    /// (`AH_DETACHED_SESSION_ID`, which the launcher sets on exactly that child).
    /// Escalation to `SIGKILL` needs no second proof: a pid is not reused while a
    /// process group with that id still exists, so a group that is still alive
    /// after the grace is the one that was signalled.
    ///
    /// Linux only, because the proof reads `/proc`. Elsewhere this is a no-op and
    /// the behaviour is what it was.
    async fn signal_detached_session_owner(
        &self,
        session: &InternalSession,
        stop: DetachedOwnerStop,
    ) {
        #[cfg(target_os = "linux")]
        {
            let session_id = session.session.id.as_str();
            let Ok(tenant) = tenant_context_for_launch(&session.session) else {
                return;
            };
            let record = match DbSessionStore::new(self.db.pool(), &tenant).get(session_id).await {
                Ok(Some(record)) => record,
                Ok(None) => return,
                Err(error) => {
                    warn!(%session_id, %error, "could not read the session's owner to stop it");
                    return;
                }
            };
            let Some(leader) = record
                .pid_agent
                .and_then(|pid| libc::pid_t::try_from(pid).ok())
                .filter(|pid| *pid > 1)
            else {
                return;
            };
            if !detached_process_belongs_to_session(leader, session_id) {
                debug!(
                    %session_id,
                    leader,
                    "the recorded owner pid is not this session's detached launch; not signalling it"
                );
                return;
            }
            let (signal, grace) = match stop {
                DetachedOwnerStop::Graceful => (libc::SIGTERM, Duration::from_secs(10)),
                DetachedOwnerStop::Forced => (libc::SIGTERM, Duration::from_secs(1)),
            };
            // SAFETY: a signal to a process group whose leader was just proven
            // to be this session's detached launch.
            if unsafe { libc::kill(-leader, signal) } != 0 {
                debug!(%session_id, leader, "the session's process group was already gone");
                return;
            }
            info!(%session_id, leader, ?stop, "signalled the detached launch that owns the session");
            let session_id = session_id.to_string();
            tokio::spawn(async move {
                tokio::time::sleep(grace).await;
                // SAFETY: signal 0 only probes; see the doc comment for why a
                // live group here is the same group.
                if unsafe { libc::kill(-leader, 0) } == 0 {
                    warn!(
                        %session_id,
                        leader,
                        "the session's process group outlived its stop grace; killing it"
                    );
                    // SAFETY: as above.
                    unsafe {
                        libc::kill(-leader, libc::SIGKILL);
                    }
                }
            });
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (session, stop);
        }
    }

    /// Force-cancel a running task.
    pub async fn cancel_task(&self, session_id: &str) -> Result<()> {
        let Some(session) = self.session_store.get_session(session_id).await? else {
            return Ok(());
        };

        let terminal = session.session.status.is_terminal();

        if !terminal {
            self.transition_session_status(session_id, SessionStatus::Stopping, None)
                .await?;
        }
        // As in `stop_task`: a launch in progress learns of the cancel from
        // its fence and never starts the agent.
        self.launch_fences
            .withdraw(session_id, crate::launch_fence::Withdrawal::Cancelled)
            .await;

        // As in `stop_task`: the recorder is asked over its task-manager
        // connection, now or when that connection attaches.
        #[cfg(unix)]
        if !terminal {
            self.send_stop_to_recorder(session_id).await;
        }

        let daemon_owned = self.running_tasks.read().await.contains_key(session_id);
        retire_registered_agent_process(session_id, &self.running_tasks).await?;
        if !terminal && !daemon_owned {
            self.signal_detached_session_owner(&session, DetachedOwnerStop::Forced).await;
        }

        if terminal {
            self.cleanup_session_socket(session_id).await;
            self.cleanup_command_trace_bridge(session_id, TraceBridgeTeardown::Interrupted)
                .await;
            self.cleanup_session_snapshots(&session.session).await?;
            self.cleanup_provisioned_workspace(session_id).await?;
            self.cleanup_provider_native_image_launch_unless_remote_handoff_pending(session_id)
                .await?;
            return Ok(());
        }

        self.transition_session_status(
            session_id,
            SessionStatus::Cancelled,
            Some(chrono::Utc::now()),
        )
        .await?;
        // OpenTelemetry (M5): a cancelled campaign root ends its campaign
        // span, as a stopped one does.
        self.emit_campaign_span_if_root(session_id).await;

        self.cleanup_session_socket(session_id).await;
        self.cleanup_command_trace_bridge(session_id, TraceBridgeTeardown::Interrupted)
            .await;
        self.cleanup_session_snapshots(&session.session).await?;
        self.cleanup_provisioned_workspace(session_id).await?;
        self.cleanup_provider_native_image_launch(session_id).await?;

        Ok(())
    }

    /// Clean up the command trace bridge and shim event adapter for a session.
    ///
    /// This gracefully shuts down the bridge, removes the socket file, and cleans
    /// up the ShimEventAdapter. The final ObservedEventTimeline is persisted to
    /// the session store before cleanup.
    ///
    /// The final timeline carries the agent version, so the probe that records
    /// it is settled first — how, `teardown` decides
    /// ([`settle_recording_version_probe`]).
    async fn cleanup_command_trace_bridge(&self, session_id: &str, teardown: TraceBridgeTeardown) {
        let version_probe = self.recording_version_probes.lock().await.remove(session_id);
        if let Some(version_probe) = version_probe {
            settle_recording_version_probe(session_id, version_probe, teardown).await;
        }

        // Clean up the ShimEventAdapter and persist final timeline
        {
            let mut adapters = self.shim_event_adapters.lock().await;
            if let Some(adapter) = adapters.remove(session_id) {
                // Persist the final timeline before removing the adapter
                let timeline = adapter.into_timeline();
                if let Err(e) = self.session_store.set_observed_timeline(session_id, timeline).await
                {
                    debug!(
                        session_id = %session_id,
                        error = %e,
                        "Failed to persist final observed timeline during cleanup"
                    );
                }
            }
        }

        // Clean up the FilteredSnapshotPolicy
        {
            let mut policies = self.filtered_snapshot_policies.lock().await;
            if policies.remove(session_id).is_some() {
                debug!(
                    session_id = %session_id,
                    "Cleaned up FilteredSnapshotPolicy"
                );
            }
        }

        // Clean up the CommandTraceBridge
        let bridge = {
            let mut bridges = self.command_trace_bridges.lock().await;
            bridges.remove(session_id)
        };

        if let Some(bridge) = bridge {
            debug!(
                session_id = %session_id,
                "Shutting down command trace bridge"
            );
            bridge.shutdown().await;
        }
    }

    /// Check if command tracing is enabled.
    pub fn is_command_tracing_enabled(&self) -> bool {
        self.enable_command_tracing
    }

    /// Check if filtered snapshot policy is enabled.
    pub fn is_filtered_snapshot_policy_enabled(&self) -> bool {
        self.enable_filtered_snapshot_policy
    }

    /// Get the filtered snapshot policy for a session.
    ///
    /// Returns None if the session doesn't have a policy (e.g., if filtered
    /// snapshot policy is disabled or session hasn't started yet).
    pub async fn get_filtered_snapshot_policy(
        &self,
        session_id: &str,
    ) -> Option<FilteredSnapshotPolicy> {
        let policies = self.filtered_snapshot_policies.lock().await;
        policies.get(session_id).cloned()
    }

    /// Add an expected event to a session's filtered snapshot policy.
    ///
    /// This is called when expected events are received from the LLM proxy.
    /// The event is added to the policy's expected timeline for later matching
    /// against observed events.
    ///
    /// Returns Ok(true) if the event was added, Ok(false) if the session has no
    /// policy, or an error if something went wrong.
    pub async fn add_expected_event_to_policy(
        &self,
        session_id: &str,
        event: ExpectedEvent,
    ) -> Result<bool> {
        let policies = self.filtered_snapshot_policies.lock().await;
        if let Some(policy) = policies.get(session_id) {
            policy.add_expected_event(event);
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Start the expected events client for a session.
    ///
    /// This connects to the LLM proxy notification socket and starts a background
    /// task that receives expected events and feeds them to the session's
    /// filtered snapshot policy.
    ///
    /// # Arguments
    ///
    /// * `session_id` - The session ID to associate with expected events
    ///
    /// # Returns
    ///
    /// Ok(()) if the client was started successfully, or an error if connection failed.
    pub async fn start_expected_events_client(&self, session_id: &str) -> Result<()> {
        let socket_path = match &self.expected_events_socket_path {
            Some(path) => path.clone(),
            None => {
                debug!(
                    session_id = %session_id,
                    "Expected events socket path not configured, skipping client"
                );
                return Ok(());
            }
        };

        // Check if the socket exists before trying to connect
        if !socket_path.exists() {
            debug!(
                session_id = %session_id,
                socket_path = %socket_path.display(),
                "Expected events socket does not exist yet, skipping client"
            );
            return Ok(());
        }

        let session_id_clone = session_id.to_string();
        let policies = Arc::clone(&self.filtered_snapshot_policies);

        // Spawn a task to connect and receive expected events
        tokio::spawn(async move {
            match ExpectedEventsClient::connect(&socket_path).await {
                Ok(mut client) => {
                    info!(
                        session_id = %session_id_clone,
                        "Connected to expected events socket"
                    );

                    loop {
                        match client.recv_request().await {
                            Ok(ExpectedEventRequest::Event(event_data)) => {
                                // Convert ClientExpectedEventData to ExpectedEvent
                                let tool_name = match event_data.tool_name_str() {
                                    Ok(s) => s.to_string(),
                                    Err(e) => {
                                        warn!(
                                            session_id = %session_id_clone,
                                            error = %e,
                                            "Invalid tool name in expected event"
                                        );
                                        continue;
                                    }
                                };

                                // Parse signature into args JSON
                                let args = match event_data.signature_value_str() {
                                    Ok(sig) => serde_json::json!({"signature": sig}),
                                    Err(_) => serde_json::json!({}),
                                };

                                let source_format = match event_data.source_format {
                                    0 => ApiFormat::OpenAi,
                                    2 => ApiFormat::Gemini,
                                    _ => ApiFormat::Anthropic,
                                };

                                let event_id = match event_data.tool_use_id_str() {
                                    Ok(s) => s.to_string(),
                                    Err(_) => format!("expected-{}", event_data.event_index),
                                };

                                let expected_event = ExpectedEvent::new(
                                    event_id,
                                    event_data.event_index as usize,
                                    tool_name,
                                    args,
                                    source_format,
                                );

                                // Add to the session's policy
                                {
                                    let policies = policies.lock().await;
                                    if let Some(policy) = policies.get(&session_id_clone) {
                                        policy.add_expected_event(expected_event);
                                        debug!(
                                            session_id = %session_id_clone,
                                            event_index = event_data.event_index,
                                            "Added expected event to policy"
                                        );
                                    }
                                }

                                // Acknowledge the event
                                if let Err(e) = client.send_ack(event_data.event_index).await {
                                    warn!(
                                        session_id = %session_id_clone,
                                        error = %e,
                                        "Failed to acknowledge expected event"
                                    );
                                }
                            }
                            Ok(ExpectedEventRequest::SessionEnd(_)) => {
                                debug!(
                                    session_id = %session_id_clone,
                                    "Received session end notification"
                                );
                                break;
                            }
                            Ok(ExpectedEventRequest::SubAgentBoundary(_))
                            | Ok(ExpectedEventRequest::LlmApiCall(_))
                            | Ok(ExpectedEventRequest::ToolResult(_))
                            | Ok(ExpectedEventRequest::QuestionAsked(_))
                            | Ok(ExpectedEventRequest::RateLimitAbsorbed(_))
                            | Ok(ExpectedEventRequest::LlmTraffic(_))
                            | Ok(ExpectedEventRequest::ProxySilence(_))
                            | Ok(ExpectedEventRequest::TrafficSourceRecords(_))
                            | Ok(ExpectedEventRequest::LlmUsageTiming(_))
                            | Ok(ExpectedEventRequest::SpendSignal(_))
                            | Ok(ExpectedEventRequest::OverloadHold(_))
                            // Never returned: `recv_request` hands a probe's
                            // answer to the probe that asked.
                            | Ok(ExpectedEventRequest::OverloadProbeResult(_))
                            // Applied to the session's activity by the
                            // recorder (NI-AREQ3).
                            | Ok(ExpectedEventRequest::LoginRejected(_))
                            // Folded into the episode it precedes by the
                            // client; never returned (Session-Analytics M7 D2).
                            | Ok(ExpectedEventRequest::RateLimitAbsorbedReason(_))
                            | Ok(ExpectedEventRequest::Shielding(_)) => {
                                // Sub-agent boundary, LLM API call, tool-result,
                                // agent-question, and secret-shielding notifications are
                                // handled by recorder-side flows, or currently unused by
                                // this expected-event policy.
                            }
                            Err(e) => {
                                debug!(
                                    session_id = %session_id_clone,
                                    error = %e,
                                    "Error receiving expected event, stopping client"
                                );
                                break;
                            }
                        }
                    }
                }
                Err(e) => {
                    warn!(
                        session_id = %session_id_clone,
                        error = %e,
                        socket_path = %socket_path.display(),
                        "Failed to connect to expected events socket"
                    );
                }
            }
        });

        Ok(())
    }

    /// Connect to the LLM proxy's notification socket and buffer the
    /// proxy-observed tool calls for the proxy -> AHR tool-event bridge
    /// (Agent-Test-Matrix-Completion M4).
    ///
    /// Unlike [`Self::start_expected_events_client`] (which feeds the filtered
    /// snapshot policy), this client's sole job is to accumulate the ordered
    /// tool-use notifications into [`Self::proxy_tool_event_buffers`] so that
    /// [`Self::flush_proxy_tool_events_to_ahr`] can, at session end, mirror
    /// them into the AHR for a non-ACP agent with no native session-file
    /// watcher (gemini/qwen/copilot). The buffer is populated eagerly as
    /// events arrive; the no-double-emit decision is made later at flush time.
    async fn start_proxy_tool_event_client(&self, session_id: &str) -> Result<()> {
        let socket_path = match &self.expected_events_socket_path {
            Some(path) => path.clone(),
            None => return Ok(()),
        };

        if !socket_path.exists() {
            debug!(
                session_id = %session_id,
                socket_path = %socket_path.display(),
                "Proxy notification socket does not exist yet, skipping tool-event client"
            );
            return Ok(());
        }

        // Pre-create the buffer so a session with zero proxy tool calls is still
        // recognized as "bridge was active" at flush time.
        {
            let mut buffers = self.proxy_tool_event_buffers.lock().await;
            buffers.entry(session_id.to_string()).or_default();
        }

        let session_id_clone = session_id.to_string();
        let buffers = Arc::clone(&self.proxy_tool_event_buffers);

        tokio::spawn(async move {
            match ExpectedEventsClient::connect(&socket_path).await {
                Ok(mut client) => {
                    info!(
                        session_id = %session_id_clone,
                        "Connected to proxy notification socket for AHR tool-event bridge"
                    );
                    loop {
                        match client.recv_request().await {
                            Ok(ExpectedEventRequest::Event(event_data)) => {
                                let tool_name = match event_data.tool_name_str() {
                                    Ok(s) => s.to_string(),
                                    Err(_) => continue,
                                };
                                let tool_use_id = match event_data.tool_use_id_str() {
                                    Ok(s) if !s.is_empty() => s.to_string(),
                                    _ => format!("proxy-tool-{}", event_data.event_index),
                                };
                                {
                                    let mut buffers = buffers.lock().await;
                                    let buf = buffers.entry(session_id_clone.clone()).or_default();
                                    buf.push(ProxyObservedTool {
                                        event_index: event_data.event_index,
                                        tool_name,
                                        tool_use_id,
                                    });
                                }
                                let _ = client.send_ack(event_data.event_index).await;
                            }
                            Ok(ExpectedEventRequest::SessionEnd(_)) => break,
                            Ok(_) => {
                                // Non-tool notifications (LLM API calls, sub-agent
                                // boundaries, tool results, questions, shielding) are
                                // irrelevant to the tool-event bridge.
                            }
                            Err(e) => {
                                debug!(
                                    session_id = %session_id_clone,
                                    error = %e,
                                    "Proxy tool-event client stopped"
                                );
                                break;
                            }
                        }
                    }
                }
                Err(e) => {
                    warn!(
                        session_id = %session_id_clone,
                        error = %e,
                        socket_path = %socket_path.display(),
                        "Failed to connect to proxy notification socket for AHR tool-event bridge"
                    );
                }
            }
        });

        Ok(())
    }

    /// Mirror proxy-observed tool calls into the AHR at session end, subject to
    /// the no-double-emit guard (Agent-Test-Matrix-Completion M4).
    ///
    /// The LLM proxy is the only tool-boundary observer for a non-ACP agent
    /// that has no recorder-supported native source (gemini/qwen/copilot). For those
    /// agents the AHR would otherwise carry only lifecycle events. This method
    /// writes one `ToolUse` `SessionEvent` per proxy-observed tool call, in the
    /// proxy's observed order, so the AHR reproduces the agent's tool sequence.
    ///
    /// No-double-emit guard: if the AHR already carries ANY `ToolUse` event, an
    /// authoritative source (the ACP bridge or recorder-owned native ingestion)
    /// has already recorded the agent's tool activity, so the bridge stays
    /// silent. This keeps ACP agents (claude/codex/opencode/goose) and
    /// agents with native recordings (grok) untouched. Matching by `tool_use_id` is not
    /// reliable across the proxy and a native session file (their ids differ),
    /// so presence-of-any-authoritative-tool-event is the correct, safe guard
    /// for the REST path.
    async fn flush_proxy_tool_events_to_ahr(&self, session_id: &str) {
        if !self.enable_proxy_ahr_tool_bridge {
            return;
        }

        // Give the per-session client task a brief grace to drain any in-flight
        // notifications before we read (and remove) the buffer once.
        tokio::time::sleep(Duration::from_millis(500)).await;

        let observed = {
            let mut buffers = self.proxy_tool_event_buffers.lock().await;
            // The buffer is pre-created when the client starts, so its absence
            // means the bridge never activated for this session.
            match buffers.remove(session_id) {
                Some(observed) => observed,
                None => return,
            }
        };

        // Read the AHR-backed session events once to drive both no-double-emit
        // guards below.
        let events = match self.session_store.get_session_events(session_id).await {
            Ok(events) => events,
            Err(e) => {
                warn!(
                    session_id = %session_id,
                    error = %e,
                    "Failed to read session events for proxy tool-event guard; skipping bridge"
                );
                return;
            }
        };
        let has_tool_use = events.iter().any(|event| matches!(event, SessionEvent::ToolUse(_)));
        let has_user_input = events.iter().any(|event| matches!(event, SessionEvent::UserInput(_)));

        // No-double-emit guard: an AHR that already carries tool events was fed
        // by an authoritative source (the ACP bridge or recorder-owned native
        // ingestion). Such an agent (claude/codex/opencode/goose/grok) already
        // records its own tools AND user turns, so the bridge stays silent for
        // BOTH — leaving those agents completely untouched. Matching by
        // tool_use_id is unreliable across the proxy and a native session file
        // (their ids differ), so presence-of-any-authoritative-tool-event is the
        // correct, safe guard for the REST path.
        if has_tool_use {
            debug!(
                session_id = %session_id,
                "AHR already carries tool events from an authoritative source; \
                 proxy tool-event bridge staying silent (no double-emit)"
            );
            return;
        }

        // Reaching here means NO authoritative source wrote any tool event — a
        // non-ACP agent with no recorder-supported native source (gemini/qwen/
        // copilot). Mirror the initial task prompt as a UserInput event (only
        // ACP agents add it directly, and only a watcher forwards native user
        // messages), so the AHR carries the user turn the ScenarioExpectation
        // agreement asserts. Guarded by `!has_user_input` for idempotency.
        if !has_user_input {
            if let Ok(Some(internal_session)) = self.session_store.get_session(session_id).await {
                let prompt = internal_session.session.task.prompt.clone();
                if !prompt.is_empty() {
                    let event = task_prompt_to_user_input_event(&prompt);
                    if let Err(e) = self.session_store.add_session_event(session_id, event).await {
                        warn!(
                            session_id = %session_id,
                            error = %e,
                            "Failed to write proxy-bridge user-input event to AHR"
                        );
                    }
                }
            }
        }

        // Emit in the proxy's observed order, de-duplicating repeated
        // notifications for the same tool_use_id (keeping first occurrence).
        let mut ordered = observed;
        ordered.sort_by_key(|tool| tool.event_index);
        let mut seen = HashSet::new();
        let mut emitted = 0usize;
        for tool in ordered {
            if !seen.insert(tool.tool_use_id.clone()) {
                continue;
            }
            let timestamp = chrono::Utc::now().timestamp_millis() as u64;
            let event = SessionEvent::tool_use(
                tool.tool_name.clone(),
                "{}".to_string(),
                tool.tool_use_id.clone(),
                SessionToolStatus::Started,
                timestamp,
            );
            if let Err(e) = self.session_store.add_session_event(session_id, event).await {
                warn!(
                    session_id = %session_id,
                    error = %e,
                    tool = %tool.tool_name,
                    "Failed to write proxy-observed tool event to AHR"
                );
            } else {
                emitted += 1;
            }
        }

        info!(
            session_id = %session_id,
            emitted,
            "Proxy -> AHR tool-event bridge wrote proxy-observed tool events"
        );
    }

    /// Check if an observed event should trigger a snapshot using the filtered policy.
    ///
    /// This consults the session's FilteredSnapshotPolicy to determine if the
    /// observed event matches an expected event from the LLM and should trigger
    /// a filesystem snapshot.
    ///
    /// # Arguments
    ///
    /// * `session_id` - The session ID
    /// * `observed` - The observed event to check
    ///
    /// # Returns
    ///
    /// The snapshot decision from the policy, or Skip if no policy exists.
    pub async fn check_filtered_snapshot(
        &self,
        session_id: &str,
        observed: &ObservedEvent,
    ) -> SnapshotDecision {
        let policies = self.filtered_snapshot_policies.lock().await;
        if let Some(policy) = policies.get(session_id) {
            policy.should_snapshot(observed)
        } else {
            // No policy means skip (filtered policy not enabled for this session)
            SnapshotDecision::Skip {
                reason: ah_core::filtered_snapshot_policy::SkipReason::NoMatchingExpected,
            }
        }
    }

    /// Trigger a snapshot for a session based on a filtered snapshot decision.
    ///
    /// This is called when an observed event matches an expected event and the
    /// filtered snapshot policy approves taking a snapshot.
    ///
    /// # Arguments
    ///
    /// * `session_id` - The session ID
    /// * `observed` - The observed event that triggered the snapshot
    /// * `decision` - The snapshot decision from the policy
    ///
    /// # Returns
    ///
    /// Ok(()) if the snapshot was taken successfully, or an error if it failed.
    pub async fn trigger_filtered_snapshot(
        &self,
        session_id: &str,
        observed: &ObservedEvent,
        decision: &SnapshotDecision,
    ) -> Result<()> {
        // Only proceed if the decision is to create a snapshot
        let (expected_index, priority) = match decision {
            SnapshotDecision::Create {
                expected_index,
                priority,
            } => (*expected_index, *priority),
            SnapshotDecision::Skip { reason } => {
                debug!(
                    session_id = %session_id,
                    reason = %reason,
                    "Skipping snapshot due to policy decision"
                );
                return Ok(());
            }
        };

        // Get the session to find the workspace path
        let workspace_path =
            if let Some(internal_session) = self.session_store.get_session(session_id).await? {
                PathBuf::from(&internal_session.session.workspace.mount_path)
            } else {
                warn!(
                    session_id = %session_id,
                    "Cannot trigger snapshot: session not found"
                );
                return Ok(());
            };

        if workspace_path.as_os_str().is_empty() {
            warn!(
                session_id = %session_id,
                "Cannot trigger snapshot: workspace path is empty"
            );
            return Ok(());
        }

        // Build a descriptive label for the snapshot
        let label = match &observed.kind {
            ObservedEventKind::FileModification { path, .. } => {
                format!(
                    "filtered-filemod-{}-{}-{:?}",
                    session_id,
                    path.display(),
                    priority
                )
            }
            ObservedEventKind::ToolExecution { tool_name, .. } => {
                format!("filtered-tool-{}-{}-{:?}", session_id, tool_name, priority)
            }
            _ => format!("filtered-{}-{:?}", session_id, priority),
        };

        // Create the snapshot request
        let mut request = SnapshotRequest::from_workspace(&workspace_path);
        request.label = Some(label.clone());

        // Take the snapshot
        match crate::auto_snapshot::take_session_snapshot(session_id, request).await {
            Ok(Some(result)) => {
                info!(
                    session_id = %session_id,
                    snapshot_id = %result.snapshot.id,
                    label = %label,
                    expected_index = ?expected_index,
                    priority = %priority,
                    "Created filtered snapshot"
                );
            }
            Ok(None) => {}
            Err(e) => {
                warn!(
                    session_id = %session_id,
                    error = %e,
                    "Failed to create filtered snapshot"
                );
                return Err(e);
            }
        }

        Ok(())
    }
}

fn is_terminal_remote_rest_session_status(status: &SessionStatus) -> bool {
    status.is_terminal()
}

fn remote_rest_handoff_cleanup_completed(events: &[SessionEvent]) -> bool {
    events.iter().any(|event| {
        let SessionEvent::Delegation(delegation) = event else {
            return false;
        };
        std::str::from_utf8(&delegation.kind)
            .map(|kind| kind == REMOTE_REST_HANDOFF_CLEANUP_COMPLETED_KIND)
            .unwrap_or(false)
    })
}

fn latest_remote_rest_handoff_cleanup_record(
    source_session_id: &str,
    events: &[SessionEvent],
) -> Option<RemoteRestHandoffCleanupRecord> {
    events
        .iter()
        .rev()
        .find_map(|event| remote_rest_handoff_cleanup_record_from_event(source_session_id, event))
}

fn remote_rest_handoff_cleanup_record_from_event(
    source_session_id: &str,
    event: &SessionEvent,
) -> Option<RemoteRestHandoffCleanupRecord> {
    let SessionEvent::Delegation(delegation) = event else {
        return None;
    };
    let kind = std::str::from_utf8(&delegation.kind).ok()?;
    if kind != "completed" {
        return None;
    }

    let payload = delegation.payload.as_ref()?;
    let payload = std::str::from_utf8(payload).ok()?;
    let payload: serde_json::Value = serde_json::from_str(payload).ok()?;
    let target_rest_url = non_empty_json_string(&payload, "targetRestUrl")?;
    let remote_task_id = non_empty_json_string(&payload, "remoteTaskId")?;
    let remote_session_values = payload.get("remoteSessionIds")?.as_array()?;
    let mut remote_session_ids = Vec::with_capacity(remote_session_values.len());
    for value in remote_session_values {
        let session_id = value.as_str()?.trim();
        if session_id.is_empty() {
            return None;
        }
        remote_session_ids.push(session_id.to_string());
    }
    let remote_status = payload
        .get("remoteStatus")
        .cloned()
        .and_then(|value| serde_json::from_value::<SessionStatus>(value).ok())
        .unwrap_or(SessionStatus::Running);
    if remote_session_ids.is_empty() && !is_terminal_remote_rest_session_status(&remote_status) {
        return None;
    }

    Some(RemoteRestHandoffCleanupRecord {
        source_session_id: source_session_id.to_string(),
        target_rest_url,
        remote_task_id,
        remote_session_ids,
        remote_status,
    })
}

fn non_empty_json_string(payload: &serde_json::Value, key: &str) -> Option<String> {
    let value = payload.get(key)?.as_str()?.trim();
    (!value.is_empty()).then(|| value.to_string())
}

/// Pause a session through the runtime controller boundary — the shared core of
/// [`TaskExecutor::pause_task`] and the M8c recorder pause hook. A supervised
/// session this daemon launched or adopted is paused by its containment
/// controller (its session cgroup frozen, or its process tree stopped with
/// signals), or refused ([`session_freeze`]); any other session is transitioned
/// to Pausing, its runtime SIGSTOPped (when connected), and then marked
/// Paused. Factored out so both the REST `/pause` path and the spool-pressure
/// pause use the exact same mechanism (DRY).
async fn pause_session_core(
    db: Arc<Database>,
    session_store: Arc<dyn SessionStore>,
    recorder_senders: Arc<Mutex<HashMap<String, mpsc::UnboundedSender<TaskManagerMessage>>>>,
    running_tasks: Arc<RwLock<HashMap<String, AgentProcessHandle>>>,
    session_id: &str,
) -> anyhow::Result<()> {
    let transition = |status: SessionStatus| {
        let session_store = Arc::clone(&session_store);
        let session_id = session_id.to_string();
        async move {
            if let Some(mut session) = session_store.get_session(&session_id).await? {
                session.session.status = status;
                session_store.update_session(&session_id, &session).await?;
            }
            anyhow::Ok(())
        }
    };

    let Some(session) = session_store.get_session(session_id).await? else {
        return Ok(());
    };
    if session.session.status.is_terminal()
        || matches!(session.session.status, SessionStatus::Paused)
    {
        return Ok(());
    }

    // A supervised session this daemon launched or adopted is paused by its
    // containment controller, and is `paused` only once the controller
    // observed its whole tree stopped and the mechanism is recorded; one no
    // mechanism can pause is refused with its state unchanged (Agent Session
    // Supervision §4, "Pausing and resuming a daemon-launched session";
    // `session_freeze`).
    if session_freeze::control_session_tree(
        &db,
        &session.session,
        session_freeze::SessionTreeControl::Pause,
    )
    .await?
    .is_some()
    {
        transition(SessionStatus::Paused).await?;
        return Ok(());
    }

    let has_running_task = running_tasks.read().await.contains_key(session_id);
    // Only consumed by the `#[cfg(unix)]` SIGSTOP branch below (non-unix
    // has no runtime signal path yet — see `#[cfg(not(unix))]` no-op).
    #[cfg_attr(not(unix), allow(unused_variables))]
    let requires_runtime_signal = has_running_task
        || matches!(
            session.session.status,
            SessionStatus::Running | SessionStatus::Resuming
        );

    transition(SessionStatus::Pausing).await?;

    #[cfg(unix)]
    {
        let runtime_signalled = {
            let sender = {
                let guard = recorder_senders.lock().await;
                guard.get(session_id).cloned()
            };
            match sender {
                Some(sender) => {
                    sender.send(TaskManagerMessage::Signal(libc::SIGSTOP as u32)).map_err(|e| {
                        anyhow::anyhow!("failed to send SIGSTOP to {session_id}: {e}")
                    })?;
                    true
                }
                None => false,
            }
        };
        if requires_runtime_signal && !runtime_signalled {
            anyhow::bail!("runtime controller is not connected for running session {session_id}");
        }
    }
    #[cfg(not(unix))]
    let _ = &recorder_senders;

    transition(SessionStatus::Paused).await?;
    Ok(())
}

/// A pause hook the recorder loop invokes when the M8c gateway ingest gate
/// returns [`ah_local_db::AdmitOutcome::PauseSession`] — i.e. a
/// required-recording frame arrived at the hard spool mark on a session whose
/// recording is mandatory. Implemented by [`ExecutorPauseHook`] (which delegates
/// to the same `pause_session_core` as [`TaskExecutor::pause_task`]) in
/// production; the §4 contract is "pause or safely stop the session rather than
/// silently dropping required data".
#[async_trait::async_trait]
pub trait RecorderPauseHook: Send + Sync {
    async fn pause_for_spool_pressure(&self, session_id: &str) -> anyhow::Result<()>;
}

/// The production [`RecorderPauseHook`]: pauses the session through the same
/// runtime-controller boundary as the REST `/pause` path, reusing
/// [`pause_session_core`].
pub struct ExecutorPauseHook {
    pub db: Arc<Database>,
    pub session_store: Arc<dyn SessionStore>,
    pub recorder_senders: Arc<Mutex<HashMap<String, mpsc::UnboundedSender<TaskManagerMessage>>>>,
    pub running_tasks: Arc<RwLock<HashMap<String, AgentProcessHandle>>>,
}

#[async_trait::async_trait]
impl RecorderPauseHook for ExecutorPauseHook {
    async fn pause_for_spool_pressure(&self, session_id: &str) -> anyhow::Result<()> {
        pause_session_core(
            Arc::clone(&self.db),
            Arc::clone(&self.session_store),
            Arc::clone(&self.recorder_senders),
            Arc::clone(&self.running_tasks),
            session_id,
        )
        .await
    }
}

/// Per-connection M8c drop-policy configuration for the recorder loop: the spool
/// marks the gateway ingest gate enforces, whether the session mandates AHR/PTY
/// recording, and the optional pause hook. `None` (the default) leaves the gate
/// disabled (append every frame), preserving prior behavior for callers that do
/// not opt in.
pub struct RecorderSpoolPolicy {
    pub marks: ah_local_db::SpoolMarks,
    pub required_recording: bool,
    pub counters: Arc<ah_local_db::SpoolCounters>,
    pub pause_hook: Option<Arc<dyn RecorderPauseHook>>,
}

fn task_manager_message_debug_name(msg: &TaskManagerMessage) -> &'static str {
    match msg {
        TaskManagerMessage::SessionEvent(_) => "SessionEvent",
        TaskManagerMessage::InjectInput(_) => "InjectInput",
        TaskManagerMessage::PtyData(_) => "PtyData",
        TaskManagerMessage::PtyResize(_) => "PtyResize",
        TaskManagerMessage::CommandChunk(_) => "CommandChunk",
        TaskManagerMessage::PtyExit(_) => "PtyExit",
        TaskManagerMessage::Signal(_) => "Signal",
        TaskManagerMessage::ExitStatus(_) => "ExitStatus",
        TaskManagerMessage::SessionFileEvent(_) => "SessionFileEvent",
        TaskManagerMessage::RegisterSession(_) => "RegisterSession",
        TaskManagerMessage::SessionEventSeq(_) => "SessionEventSeq",
        TaskManagerMessage::SendPrompt(_) => "SendPrompt",
        TaskManagerMessage::PassthroughPing(_) => "PassthroughPing",
        TaskManagerMessage::PassthroughPong(_) => "PassthroughPong",
        TaskManagerMessage::RegisterRunner(_) => "RegisterRunner",
        TaskManagerMessage::DeliverQuestionAnswer(_) => "DeliverQuestionAnswer",
        TaskManagerMessage::DeliverManagerQuestionAnswer(_) => "DeliverManagerQuestionAnswer",
        TaskManagerMessage::BacklogFloor(_) => "BacklogFloor",
        TaskManagerMessage::RegisterPromptSubscriber(_) => "RegisterPromptSubscriber",
        TaskManagerMessage::SendPromptOperation(_) => "SendPromptOperation",
        TaskManagerMessage::PromptDeliveryAck(_) => "PromptDeliveryAck",
        TaskManagerMessage::PromptSubscriberReady(_) => "PromptSubscriberReady",
        TaskManagerMessage::TerminalStatusPublished(_) => "TerminalStatusPublished",
        TaskManagerMessage::ProducerDrained(_) => "ProducerDrained",
        TaskManagerMessage::ScreenBacklogRequest(_) => "ScreenBacklogRequest",
        TaskManagerMessage::PrepareUpgrade(_) => "PrepareUpgrade",
        TaskManagerMessage::RunnerReplacing(_) => "RunnerReplacing",
        TaskManagerMessage::UpgradePrepared(_) => "UpgradePrepared",
        TaskManagerMessage::RunnerReplacingAborted(_) => "RunnerReplacingAborted",
        TaskManagerMessage::PtyExitSignal(_) => "PtyExitSignal",
        TaskManagerMessage::SessionControlAckRequest(_) => "SessionControlAckRequest",
        TaskManagerMessage::SessionControlAck(_) => "SessionControlAck",
        TaskManagerMessage::RegisterNativeWatchSubscriber(_) => "RegisterNativeWatchSubscriber",
        TaskManagerMessage::NativeWatchVerdict(_) => "NativeWatchVerdict",
        TaskManagerMessage::NativeFilesChanged(_) => "NativeFilesChanged",
        TaskManagerMessage::EventsAcknowledged(_) => "EventsAcknowledged",
        TaskManagerMessage::InterruptTurn(_) => "InterruptTurn",
        TaskManagerMessage::RegisterTurnControl(_) => "RegisterTurnControl",
        TaskManagerMessage::GateDecision(_) => "GateDecision",
        TaskManagerMessage::RegisterRecorderControl(_) => "RegisterRecorderControl",
        TaskManagerMessage::RecorderControlVerdict(_) => "RecorderControlVerdict",
    }
}

/// One [`TaskExecutor::attach_recorder_control`] registration.
struct RecorderControlAttachment {
    /// Digest of the registered recorder's capability: its identity.
    owner_digest: String,
    /// The registered sender, to recognise this registration on detach.
    sender: mpsc::WeakUnboundedSender<TaskManagerMessage>,
    /// The session socket this registration put into `session_socket_paths`.
    session_socket: Option<PathBuf>,
}

/// Answer a `RegisterRecorderControl` with a refusal and close the connection.
pub async fn refuse_recorder_control<S>(stream: &mut S)
where
    S: tokio::io::AsyncWrite + Unpin,
{
    let _ = TaskManagerMessage::RecorderControlVerdict(
        ah_core::task_manager_wire::RECORDER_CONTROL_REFUSED,
    )
    .write_to(stream)
    .await;
    let _ = tokio::io::AsyncWriteExt::shutdown(stream).await;
}

/// One session's turn-control link: its number (a link that closes removes
/// itself only while no newer link of the session has replaced it) and the
/// sender of its frames.
type TurnControlLink = (u64, mpsc::UnboundedSender<TaskManagerMessage>);

/// Each session's ACP client turn-control link
/// (`TaskManagerMessage::RegisterTurnControl`): the route an interrupt of the
/// session's turn takes first ([`TaskExecutor::interrupt_turn`]).
#[derive(Clone, Default)]
struct TurnControls {
    links: Arc<Mutex<HashMap<String, TurnControlLink>>>,
    next_link: Arc<std::sync::atomic::AtomicU64>,
}

impl TurnControls {
    /// Send `frame` on `session_id`'s link; `false` when it has none.
    async fn send(&self, session_id: &str, frame: TaskManagerMessage) -> bool {
        self.links
            .lock()
            .await
            .get(session_id)
            .is_some_and(|(_, sender)| sender.send(frame).is_ok())
    }

    /// Serve `stream` as `session_id`'s link until it closes. A newer link of
    /// the session replaces it; a link that closes removes only itself.
    async fn serve(&self, stream: BoxedIpcStream, session_id: String) {
        let id = self.next_link.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let (sender, mut frames) = mpsc::unbounded_channel();
        self.links.lock().await.insert(session_id.clone(), (id, sender));
        let (mut reader, mut writer) = tokio::io::split(stream);
        // The echo of the registration tells the client this task manager
        // serves the link (`ah_agents::turn_control::connect`): only then does
        // it hold the agent's permission requests for answers sent here.
        let echo = TaskManagerMessage::RegisterTurnControl(session_id.as_bytes().to_vec());
        if echo.write_to(&mut writer).await.is_ok() {
            loop {
                tokio::select! {
                    frame = frames.recv() => match frame {
                        Some(frame) => {
                            if frame.write_to(&mut writer).await.is_err() {
                                break;
                            }
                        }
                        None => break,
                    },
                    // The client sends nothing after its opener: a read that ends
                    // is the link closing.
                    read = TaskManagerMessage::read_from(&mut reader) => {
                        if read.is_err() {
                            break;
                        }
                    }
                }
            }
        }
        let mut links = self.links.lock().await;
        if links.get(&session_id).is_some_and(|(link, _)| *link == id) {
            links.remove(&session_id);
        }
        debug!(%session_id, "turn-control link closed");
    }
}

/// How many times, and how far apart, a processed prompt's mark is retried
/// while its delivery's evidence is not recorded yet (about 5 s in all).
const PROCESSED_MARK_RETRIES: usize = 25;
const PROCESSED_MARK_RETRY_PAUSE: Duration = Duration::from_millis(200);

/// Boundary-prompt routes that record a processed prompt on its durable
/// delivery row, through `session_store`'s tenant-scoped journal
/// (`SessionDeliveryStore::mark_processed`).
fn boundary_prompts_recording_to(
    session_store: Arc<DatabaseSessionStore>,
) -> crate::boundary_prompts::BoundaryPrompts {
    crate::boundary_prompts::BoundaryPrompts::with_processed_sink(Arc::new(move |processed| {
        let session_store = Arc::clone(&session_store);
        // The answer arrives on a recorder connection's reader; the write
        // must not hold it.
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        runtime.spawn(async move {
            use crate::models::SessionStore as _;
            let Some(store) = session_store.session_delivery_store(&processed.org_id) else {
                return;
            };
            // The recorder sends "processed" right behind "delivered", often
            // before the delivering request has recorded the boundary as the
            // operation's evidence, which the mark requires: look again for a
            // few seconds before giving up.
            let mut marked =
                store.mark_processed(&processed.session_id, &processed.operation_id).await;
            for _ in 0..PROCESSED_MARK_RETRIES {
                if !matches!(marked, Ok(false)) {
                    break;
                }
                tokio::time::sleep(PROCESSED_MARK_RETRY_PAUSE).await;
                marked = store.mark_processed(&processed.session_id, &processed.operation_id).await;
            }
            match marked {
                Ok(true) => {
                    info!(
                        session_id = %processed.session_id,
                        operation_id = %processed.operation_id,
                        "the agent started the turn a delivered prompt submitted"
                    );
                    session_store.notify_prompt_status(crate::models::PromptStatusChange {
                        org_id: processed.org_id.clone(),
                        session_id: processed.session_id.clone(),
                        operation_id: processed.operation_id.clone(),
                        prompt_status: ah_local_db::PromptStatus::Processed,
                    });
                }
                Ok(false) => debug!(
                    session_id = %processed.session_id,
                    operation_id = %processed.operation_id,
                    "a processed answer matched no boundary delivery to record"
                ),
                Err(error) => warn!(
                    session_id = %processed.session_id,
                    operation_id = %processed.operation_id,
                    %error,
                    "could not record that a delivered prompt was processed"
                ),
            }
        });
    }))
}

/// The recorder routes of one executor, and the only code that registers a
/// recorder in them: this executor's own task-manager socket
/// ([`handle_recorder_connection`]) and the daemon's aggregator
/// ([`TaskExecutor::attach_recorder_control`]) both call [`Self::attach`].
#[derive(Clone)]
struct RecorderRoutes {
    /// The route `inject_*` and runtime signals use, per session.
    senders: Arc<Mutex<HashMap<String, mpsc::UnboundedSender<TaskManagerMessage>>>>,
    /// The recorders that offered to type delivered prompts at the boundary.
    boundary_prompts: crate::boundary_prompts::BoundaryPrompts,
    /// Who registered each sender, and what it added.
    attachments: Arc<Mutex<HashMap<String, RecorderControlAttachment>>>,
    session_socket_paths: Arc<Mutex<HashMap<String, PathBuf>>>,
    hub: Arc<crate::task_socket::TaskSocketHub>,
    /// Each session's ACP client turn-control link.
    turn_controls: TurnControls,
    /// The daemon's ledger of the runners' heartbeats (RA-M12): a runner's
    /// report is stored through it, as on the aggregator's socket.
    runner_beats: Arc<ah_session_supervision::runner_beats::RunnerBeatLedger>,
    /// Called with the session id for each turn end the recorder reports
    /// (`specs/Task-Completion-Criteria.md` TCC-AREQ3); `None` evaluates
    /// nothing.
    turn_end_hook: Option<completion_gate::TurnEndHook>,
    /// Whether a recorder status must not be published because a met
    /// verdict is completing the session (TCC-AREQ6).
    completion_gate: Arc<completion_gate::CompletionGate>,
}

/// What a recorder's event means for the session's completion criteria
/// (`specs/Task-Completion-Criteria.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CompletionRelevance {
    /// Nothing.
    None,
    /// A turn end: once stored, the criteria are evaluated (TCC-AREQ3).
    TurnEnd,
    /// Not published: a status reported for the stop that fenced a session a
    /// met verdict is completing (TCC-AREQ6 step 1), or the recorder's own
    /// settlement of an exit with status 0 of a session that declared
    /// criteria, which the executor settles by evaluating them instead
    /// (TCC-AREQ3 trigger 2).
    Suppressed,
}

/// What one recorder connection has learned about its session's completion
/// criteria (see [`RecorderRoutes::completion_relevance`]).
#[derive(Debug, Default)]
struct CompletionFilter {
    /// Whether the session declared criteria; read once, when first needed.
    has_criteria: Option<bool>,
    /// Whether the recorder's SS-15 wait for an exit with status 0 was
    /// withheld, so the `interrupted` that follows it is withheld too.
    exit_wait_withheld: bool,
}

impl CompletionFilter {
    async fn has_criteria(
        &mut self,
        session_store: &Arc<dyn SessionStore>,
        session_id: &str,
    ) -> bool {
        if let Some(known) = self.has_criteria {
            return known;
        }
        // A session that cannot be read is treated as having none: the
        // recorder's settlement is then published as it always was.
        let known = session_store
            .get_session(session_id)
            .await
            .ok()
            .flatten()
            .is_some_and(|session| session.completion_criteria.is_some());
        self.has_criteria = Some(known);
        known
    }
}

impl RecorderRoutes {
    /// What `event` from `session_id`'s recorder means for its completion
    /// criteria.
    ///
    /// Every REST session's recorder settles the end of its agent itself and
    /// sends that settlement before its launcher exits: `completed` for an
    /// exit with status 0, or, for a supervised session, SS-15's wait (the
    /// reason as an error, the awaiting-input pair) and `interrupted`. For a
    /// session that declared criteria that settlement is withheld, so the
    /// session is still running when the executor reaps the launcher and
    /// settles the exit by evaluating the criteria (TCC-AREQ3 trigger 2). Any
    /// other end (a non-zero exit, a signal, a stop) passes through.
    async fn completion_relevance(
        &self,
        session_store: &Arc<dyn SessionStore>,
        session_id: &str,
        event: &SessionEvent,
        filter: &mut CompletionFilter,
    ) -> CompletionRelevance {
        use ah_domain_types::session_supervision::{
            ZERO_EXIT_WITHOUT_PROOF_REASON, ZERO_EXIT_WITHOUT_PROOF_WAIT_REQUEST,
        };
        let zero_exit_request = ZERO_EXIT_WITHOUT_PROOF_WAIT_REQUEST.as_bytes();
        if matches!(event, SessionEvent::Status(_))
            && self.completion_gate.suppresses_recorder_status(session_id)
        {
            return CompletionRelevance::Suppressed;
        }
        let zero_exit_settlement = match event {
            SessionEvent::Error(error) => {
                error.message.as_slice() == ZERO_EXIT_WITHOUT_PROOF_REASON.as_bytes()
            }
            SessionEvent::SessionAwaitingInput(park) => {
                park.request.as_slice() == zero_exit_request
            }
            SessionEvent::SessionAwaitingInputKind(kind) => {
                kind.request.as_slice() == zero_exit_request
            }
            SessionEvent::Status(status) => {
                status.status == SessionStatus::Completed
                    || (status.status == SessionStatus::Interrupted && filter.exit_wait_withheld)
            }
            _ => false,
        };
        if zero_exit_settlement && filter.has_criteria(session_store, session_id).await {
            if !matches!(event, SessionEvent::Status(_)) {
                filter.exit_wait_withheld = true;
            }
            return CompletionRelevance::Suppressed;
        }
        match event {
            SessionEvent::SessionAwaitingInputKind(kind)
                if kind.kind == ah_rest_api_contract::AwaitingInputKind::TurnEnded
                    && kind.request.as_slice() != zero_exit_request =>
            {
                CompletionRelevance::TurnEnd
            }
            _ => CompletionRelevance::None,
        }
    }

    /// Run what a stored event of `relevance` asks for.
    fn after_stored(&self, session_id: &str, relevance: CompletionRelevance) {
        if relevance == CompletionRelevance::TurnEnd {
            if let Some(hook) = &self.turn_end_hook {
                hook(session_id.to_string());
            }
        }
    }

    /// Register `sender` as `claim`'s session's recorder route.
    ///
    /// A claim is only ever made by `ah_core::recorder_control::authorize`, so
    /// nothing reaches this map from a sandboxed process. A live registration
    /// is replaced only by the same owner (the claim's capability digest)
    /// reconnecting; a live recorder of any other identity keeps the session
    /// and this is a refusal. The accepted verdict is queued on `sender`
    /// before the sender becomes reachable, so no input can precede it.
    /// `session_socket`, when announced, becomes the fallback route unless
    /// the executor allocated the session's socket itself; [`Self::detach`]
    /// withdraws it again.
    async fn attach(
        &self,
        claim: &ah_core::recorder_control::RecorderControlClaim,
        sender: mpsc::UnboundedSender<TaskManagerMessage>,
        session_socket: Option<PathBuf>,
    ) -> Result<(), ah_core::recorder_control::Refusal> {
        let session_id = claim.session_id();
        let mut senders = self.senders.lock().await;
        let mut attachments = self.attachments.lock().await;
        let live_owner = senders.get(session_id).filter(|live| !live.is_closed()).map(|_| {
            attachments
                .get(session_id)
                .map(|attachment| attachment.owner_digest.as_str())
                .unwrap_or_default()
        });
        if !claim.may_replace(live_owner) {
            return Err(ah_core::recorder_control::Refusal::new(format!(
                "session {session_id} already has a live recorder of another identity"
            )));
        }
        sender
            .send(TaskManagerMessage::RecorderControlVerdict(
                ah_core::task_manager_wire::RECORDER_CONTROL_ACCEPTED,
            ))
            .map_err(|_| {
                ah_core::recorder_control::Refusal::new("the recorder's connection already closed")
            })?;
        senders.insert(session_id.to_string(), sender.clone());

        let mut announced_socket = None;
        if let Some(path) = session_socket {
            let mut paths = self.session_socket_paths.lock().await;
            let previous_announcement =
                attachments.get(session_id).and_then(|a| a.session_socket.as_ref());
            let allocated_here = paths
                .get(session_id)
                .is_some_and(|current| Some(current) != previous_announcement);
            if !allocated_here {
                paths.insert(session_id.to_string(), path.clone());
                announced_socket = Some(path);
            }
        }
        attachments.insert(
            session_id.to_string(),
            RecorderControlAttachment {
                owner_digest: claim.owner_digest().to_string(),
                sender: sender.downgrade(),
                session_socket: announced_socket,
            },
        );
        drop(attachments);
        drop(senders);
        self.hub.recorder_attached(session_id).await;
        Ok(())
    }

    /// Undo [`Self::attach`] — but only if `sender` is still the registered
    /// one, so a recorder that already reconnected is not unregistered by its
    /// predecessor's late cleanup. The session socket the recorder announced
    /// goes with it: a path left behind would be the fallback route for a
    /// socket some later process may own.
    async fn detach(&self, session_id: &str, sender: &mpsc::UnboundedSender<TaskManagerMessage>) {
        let mut senders = self.senders.lock().await;
        let mut attachments = self.attachments.lock().await;
        if senders.get(session_id).is_some_and(|current| current.same_channel(sender)) {
            senders.remove(session_id);
        }
        let ours = attachments.get(session_id).is_some_and(|attachment| {
            attachment
                .sender
                .upgrade()
                .is_some_and(|registered| registered.same_channel(sender))
        });
        if !ours {
            return;
        }
        let attachment = attachments.remove(session_id);
        if let Some(path) = attachment.and_then(|attachment| attachment.session_socket) {
            let mut paths = self.session_socket_paths.lock().await;
            if paths.get(session_id) == Some(&path) {
                paths.remove(session_id);
            }
        }
        drop(attachments);
        drop(senders);
        self.hub.recorder_detached(session_id).await;
    }

    /// Routes over `senders` and `hub` with nothing else registered.
    #[cfg(test)]
    fn for_tests(
        senders: Arc<Mutex<HashMap<String, mpsc::UnboundedSender<TaskManagerMessage>>>>,
        hub: Arc<crate::task_socket::TaskSocketHub>,
    ) -> Self {
        Self {
            senders,
            boundary_prompts: crate::boundary_prompts::BoundaryPrompts::default(),
            attachments: Arc::new(Mutex::new(HashMap::new())),
            session_socket_paths: Arc::new(Mutex::new(HashMap::new())),
            hub,
            turn_controls: TurnControls::default(),
            runner_beats: Arc::new(ah_session_supervision::runner_beats::RunnerBeatLedger::new(
                std::time::Instant::now(),
            )),
            turn_end_hook: None,
            completion_gate: Arc::default(),
        }
    }
}

async fn publish_terminal_recorder_status(
    session_store: &Arc<dyn SessionStore>,
    session_id: &str,
    status: SessionStatus,
) -> anyhow::Result<()> {
    let Some(session) = session_store.get_session(session_id).await? else {
        anyhow::bail!("terminal status references unknown session {session_id}");
    };
    if session.session.status.is_terminal() {
        if session.session.status != status {
            warn!(
                %session_id,
                persisted_status = ?session.session.status,
                recorder_status = ?status,
                "Ignoring conflicting terminal recorder status"
            );
        }
        return Ok(());
    }

    session_store
        .publish_recorder_terminal_status(session_id, status.clone())
        .await?;

    let refreshed = session_store
        .get_session(session_id)
        .await?
        .ok_or_else(|| anyhow::anyhow!("terminal session {session_id} disappeared after update"))?;
    anyhow::ensure!(
        refreshed.session.status.is_terminal(),
        "terminal session {session_id} remained {:?} after publishing {status:?}",
        refreshed.session.status
    );
    Ok(())
}

/// FM3: extract agent-*thought* text from a forwarded contract [`SessionEvent`]
/// for executor-side link resolution.
///
/// Only [`SessionEvent::Thought`] carries agent reasoning text that the WebUI
/// renders on a *linkable* `thought` card (see
/// `webui/shared/src/hooks/useActivityTimeline.ts` — `ACTIVITY_TEXT_CARD_TYPES`
/// is `{thought, ran}`). Assistant *message* text arrives as
/// [`SessionEvent::Log`] (the "assistant: …" taxonomy wrinkle), which the WebUI
/// renders on a non-linkable `orchestration` card; resolving it here would emit
/// spans that mis-attach to the *previous* thought/ran card, so we deliberately
/// do not. The thought text is delivered verbatim to the client as the thought
/// card's text, so char offsets from [`LinkResolver::resolve_activity_text`]
/// correlate exactly with what the WebUI renders.
fn session_event_thought_text(event: &SessionEvent) -> Option<String> {
    match event {
        SessionEvent::Thought(ev) => Some(String::from_utf8_lossy(&ev.thought).into_owned()),
        _ => None,
    }
}

/// FM3: run the executor-side link resolver over a forwarded thought event and,
/// if any path token resolves, build the [`SessionEvent::LinkSpans`] source-map
/// event to emit immediately AFTER the thought event.
///
/// This reuses the SAME `LinkResolver`/`WorkspaceIndex` machinery that
/// linkifies command output in `start_command_trace_bridge` — no second path
/// detector — and produces a `SPAN_ACTIVITY` batch whose char offsets correlate
/// to the thought text the WebUI renders. Returns `None` when the event is not
/// a thought or no token resolves (zero-target spans are never emitted).
fn thought_link_spans_event(
    resolver: &ah_recorder::link_resolver::LinkResolver,
    event: &SessionEvent,
) -> Option<SessionEvent> {
    let text = session_event_thought_text(event)?;
    let spans = resolver.resolve_activity_text(&text);
    if spans.is_empty() {
        return None;
    }
    Some(SessionEvent::LinkSpans(
        ah_rest_api_contract::SessionLinkSpansEvent {
            source: ah_rest_api_contract::SPAN_ACTIVITY,
            spans,
            timestamp: chrono::Utc::now().timestamp_millis() as u64,
        },
    ))
}

/// FM3: build the executor-side eager file-link resolver for a session's
/// workspace, mirroring `start_command_trace_bridge`'s M4 resolver.
///
/// Executor-side-only constraint: the resolver is built ONLY when the session's
/// workspace `mount_path` is a real directory on this host. A broker (which does
/// not own the workspace) sees no local dir and builds no resolver, so it never
/// resolves and never emits spans — resolution happens exclusively on the
/// executor that owns the workspace, exactly like command-output linkification.
async fn build_session_link_resolver(
    session_store: &Arc<dyn SessionStore>,
    session_id: &str,
) -> Option<ah_recorder::link_resolver::LinkResolver> {
    let session = session_store.get_session(session_id).await.ok().flatten()?;
    let workspace_root = PathBuf::from(&session.session.workspace.mount_path);
    if !workspace_root.is_dir() {
        return None;
    }
    match ah_recorder::link_resolver::WorkspaceIndex::build(&workspace_root) {
        Ok(index) => Some(ah_recorder::link_resolver::LinkResolver::new(
            index,
            None,
            std::collections::HashSet::new(),
        )),
        Err(e) => {
            warn!(
                session_id = %session_id,
                error = %e,
                "FM3: failed to build workspace index for thought link resolver"
            );
            None
        }
    }
}

/// Serve one structured-prompt subscriber whose `RegisterPromptSubscriber`
/// opening frame has already been read: register it, acknowledge readiness,
/// recover the session's undelivered operations, then exchange prompts until
/// the subscriber goes away.
///
/// Split out of [`handle_recorder_connection`] so the per-user daemon's
/// recording aggregator, whose `task_manager_sock` is where a CLI-launched
/// session's ACP client connects, can hand such a connection to the **same**
/// registry the executor delivers prompts through
/// ([`TaskExecutor::serve_prompt_subscriber`]). Before, that socket refused the
/// frame ("expected RegisterSession"), so no session launched from the CLI
/// could ever be driven by `ah session prompt`
/// (issue `2026-10-07-a-detached-empty-start-hands-back-an-id-no-agent-listens-on`, fixed in `842444bfe7`).
async fn serve_registered_prompt_subscriber(
    mut stream: BoxedIpcStream,
    session_id: String,
    prompt_subscribers: PromptSubscriberRegistry,
    session_store: Arc<dyn SessionStore>,
    append_pool: Option<sqlx::AnyPool>,
) -> anyhow::Result<()> {
    anyhow::ensure!(
        !session_id.is_empty(),
        "prompt subscriber session id is empty"
    );
    // For an already-Running session, recover only operations that existed
    // before this first usable registration. Newer operations belong to
    // their live HTTP/ACP caller and must not be stolen by this recovery
    // task. Provisioning/Resuming deliberately remain open-ended: their
    // registered launcher is the active materializer for turns appended
    // during startup.
    let recovery_watermark = if append_pool.is_some() {
        let running = session_store
            .get_session(&session_id)
            .await?
            .is_some_and(|session| session.session.status == SessionStatus::Running);
        if running {
            Some(
                session_store
                    .session_delivery_worker_store()
                    .ok_or_else(|| {
                        anyhow::anyhow!(
                            "prompt registration recovery requires a background-worker delivery store"
                        )
                    })?
                    .delivery_sequence_watermark(&session_id)
                    .await?,
            )
        } else {
            None
        }
    } else {
        None
    };
    let (subscriber_id, mut requests) = prompt_subscribers.register(session_id.clone()).await;
    let ready_result = tokio::time::timeout(
        Duration::from_secs(5),
        TaskManagerMessage::PromptSubscriberReady(1).write_to(&mut stream),
    )
    .await
    .map_err(|_| anyhow::anyhow!("prompt-subscriber readiness ack timed out"))
    .and_then(|result| result.map_err(anyhow::Error::from));
    if let Err(error) = ready_result {
        prompt_subscribers.unregister(&session_id, subscriber_id).await;
        return Err(error);
    }
    if append_pool.is_some() {
        let drain_store = session_store.clone();
        let drain_subscribers = prompt_subscribers.clone();
        let drain_session_id = session_id.clone();
        tokio::spawn(async move {
            if let Err(error) = crate::session_delivery::drain_registered_session_inbox(
                drain_store,
                drain_subscribers,
                drain_session_id.clone(),
                recovery_watermark,
            )
            .await
            {
                warn!(
                    session_id = %drain_session_id,
                    %error,
                    "durable session inbox drain stopped"
                );
            }
        });
    }
    let mut heartbeat = tokio::time::interval(Duration::from_secs(10));
    heartbeat.tick().await;
    loop {
        tokio::select! {
            request = requests.recv() => {
                let Some(request) = request else {
                    break;
                };
                if !exchange_prompt_request(&mut stream, request).await {
                    debug!(%session_id, "Structured-prompt subscriber exchange failed");
                    break;
                }
            },
            idle_read = stream.read_u8() => {
                // A prompt subscriber is server-driven: outside an
                // outstanding exchange it has no valid frames to send.
                // Keep an idle read armed so EOF (or unsolicited bytes)
                // removes the capability immediately instead of leaving a
                // dead subscriber advertised until the next heartbeat.
                debug!(
                    %session_id,
                    result = ?idle_read,
                    "Structured-prompt subscriber closed or sent an unsolicited byte"
                );
                break;
            },
            _ = heartbeat.tick() => {
                if !matches!(
                    tokio::time::timeout(
                        Duration::from_secs(5),
                        TaskManagerMessage::PromptSubscriberReady(1).write_to(&mut stream),
                    ).await,
                    Ok(Ok(()))
                ) {
                    debug!(%session_id, "Structured-prompt subscriber heartbeat failed");
                    break;
                }
            }
        }
    }
    prompt_subscribers.unregister(&session_id, subscriber_id).await;
    debug!(session_id = %session_id, "Structured-prompt subscriber disconnected");
    Ok(())
}

/// Store a runner report carried on an attested recorder control connection
/// of `session_id` (Agent Session Supervision §3.3), logging what became of
/// it: never an error of the connection.
async fn store_runner_report(
    runner_beats: &ah_session_supervision::runner_beats::RunnerBeatLedger,
    pool: &sqlx::AnyPool,
    session_id: &str,
    report_json: &[u8],
) {
    use ah_session_supervision::runner_reports::CarriedReport;
    match runner_beats.store_carried(pool, session_id, report_json).await {
        Ok(CarriedReport::Recorded(outcome)) => {
            debug!(session = %session_id, ?outcome, "runner report");
        }
        Ok(CarriedReport::Malformed(error)) => {
            warn!(session = %session_id, %error, "dropping a malformed runner report");
        }
        Ok(CarriedReport::OtherSession(reported)) => {
            warn!(session = %session_id, %reported, "dropping a runner report that names another session");
        }
        Ok(CarriedReport::NoSessionRow) => {
            debug!(session = %session_id, "no session row; the runner report is not stored");
        }
        Ok(CarriedReport::Held) => {}
        Err(error) => warn!(session = %session_id, %error, "could not store the runner report"),
    }
}

/// Handle a single recorder connection for the task manager socket.
// (consumer side — see M7's RecordingAggregator for the symmetric
// implementation in `crates/ah-daemon/src/recorder.rs`.) This function is
// the REST executor's recorder accept loop: it READS frames from the wire
// and routes them into `session_store` (SessionEvent) and
// `TaskSocketHub` (PtyData/PtyResize/CommandChunk/PtyExit). The M13b
// DaemonSessionClient migration applies to PRODUCERS that write into a
// task_manager_sock, not to consumers like this one.
/// Serve one connection to this executor's task-manager socket. `peer` is the
/// kernel's account of the connecting process: only one attested to run
/// outside every sandbox may register as a session's recorder
/// (`ah_core::recorder_control`), and only through [`RecorderRoutes::attach`].
async fn handle_recorder_connection(
    stream: BoxedIpcStream,
    peer: ah_ipc::PeerProcess,
    routes: RecorderRoutes,
    prompt_subscribers: PromptSubscriberRegistry,
    session_store: Arc<dyn SessionStore>,
    append_pool: Option<sqlx::AnyPool>,
    spool_policy: Option<RecorderSpoolPolicy>,
) -> anyhow::Result<()> {
    let mut stream = stream;
    let hub = Arc::clone(&routes.hub);
    // Read the opening registration frame. Older in-process task managers used
    // a raw length-prefixed UTF-8 session id; daemon-mediated recorders now use
    // a length-prefixed `TaskManagerMessage::{RegisterSession, RegisterRunner}`.
    let open_buf = tokio::time::timeout(TASK_MANAGER_REGISTRATION_TIMEOUT, async {
        let mut len_buf = [0u8; 4];
        stream.read_exact(&mut len_buf).await?;
        let len = u32::from_le_bytes(len_buf) as usize;
        anyhow::ensure!(
            len <= MAX_TASK_MANAGER_REGISTRATION_BYTES,
            "task manager socket registration is too large: {len} bytes"
        );
        let mut open_buf = vec![0u8; len];
        stream.read_exact(&mut open_buf).await?;
        anyhow::Ok(open_buf)
    })
    .await
    .map_err(|_| {
        anyhow::anyhow!(
            "task manager socket registration timed out after {} seconds",
            TASK_MANAGER_REGISTRATION_TIMEOUT.as_secs()
        )
    })??;
    // An ACP client's turn-control link: it takes `InterruptTurn` and nothing
    // else, so it is served apart from every recorder route.
    if let Ok(TaskManagerMessage::RegisterTurnControl(session_id)) =
        <TaskManagerMessage as ssz::Decode>::from_ssz_bytes(&open_buf)
    {
        let session_id = String::from_utf8(session_id)?;
        anyhow::ensure!(!session_id.is_empty(), "turn-control session id is empty");
        routes.turn_controls.serve(stream, session_id).await;
        return Ok(());
    }
    let (session_id, is_prompt_subscriber, recorder_registration, advertise_terminal_publication) =
        match <TaskManagerMessage as ssz::Decode>::from_ssz_bytes(&open_buf) {
            Ok(TaskManagerMessage::RegisterSession(payload)) => {
                (String::from_utf8(payload.session_id)?, false, None, false)
            }
            Ok(TaskManagerMessage::RegisterRunner(payload)) => {
                (String::from_utf8(payload.session_id)?, false, None, true)
            }
            Ok(TaskManagerMessage::RegisterPromptSubscriber(session_id)) => {
                (String::from_utf8(session_id)?, true, None, false)
            }
            // The PTY recorder's control opener. It is authorised exactly as
            // on the daemon's socket: this socket is handed to agents too.
            Ok(TaskManagerMessage::RegisterRecorderControl(payload)) => {
                let session_socket = payload.session_socket_path();
                let session_id = String::from_utf8(payload.session_id)?;
                match ah_core::recorder_control::authorize(&peer, &session_id, &payload.capability)
                {
                    Ok(claim) => (session_id, false, Some((claim, session_socket)), false),
                    Err(refusal) => {
                        warn!(
                            %session_id,
                            reason = %refusal,
                            "Task manager socket: refusing a recorder-control registration"
                        );
                        refuse_recorder_control(&mut stream).await;
                        anyhow::bail!(
                            "RegisterRecorderControl for session {session_id} refused: {refusal}"
                        );
                    }
                }
            }
            Ok(other) => anyhow::bail!(
                "task manager socket opening frame must register a session, got {}",
                task_manager_message_debug_name(&other)
            ),
            // The legacy raw session id: an event producer. It names a session
            // and proves nothing, so it never becomes a recorder route.
            Err(_) => (String::from_utf8(open_buf)?, false, None, false),
        };
    let accepts_recorder_control = recorder_registration.is_some();

    // ACP launchers use a dedicated typed registration whose reader turns
    // `SendPrompt` into `session.send_prompt`. It must never replace the
    // primary recorder sender: recorders explicitly ignore `SendPrompt`, and
    // treating their queue as delivery created false accepts.
    if is_prompt_subscriber {
        return serve_registered_prompt_subscriber(
            stream,
            session_id,
            prompt_subscribers,
            session_store,
            append_pool,
        )
        .await;
    }

    // FM3: build the executor-side link resolver for this session's workspace
    // once per recorder connection, so agent-thought text can be linkified on
    // the SAME forwarding path M6 uses for command output. `None` on a broker
    // (no local workspace dir) — resolution stays executor-side.
    let link_resolver = build_session_link_resolver(&session_store, &session_id).await;

    // FM4: a per-connection terminal link scanner (the M8 deferral). It reuses
    // the SAME `LinkResolver`/`WorkspaceIndex` machinery FM3 uses for thought
    // text — no second path detector — but scans the live PTY byte stream a
    // WebUI-viewed session relays. At each line boundary (`\n`) or overwrite
    // (`\r`) it emits a `source=terminal` `SessionEvent::LinkSpans` (with
    // `anchor_byte` + line index + column range) over the SAME `/events` stream
    // the WebUI already consumes — no new PTY frame kind, no sidecar. Present
    // only when the workspace resolver was built above, so a broker (no local
    // workspace dir) never scans: resolution stays executor-side, exactly like
    // command-output and thought-text linkification. This mirrors the recorder's
    // `RecordingSession::scan_link_spans` (`crates/ah-recorder/src/pty.rs`) which
    // does the same at the AHR-write seam for `ah agent record`.
    let mut terminal_link_scanner = link_resolver
        .as_ref()
        .map(|r| ah_recorder::link_resolver::TerminalLinkScanner::new(r.clone()));

    // M8c: this recorder connection is one session-runner generation. Open at
    // `max_producer_epoch + 1` so a recreated runner never reuses a prior
    // generation's sequence space (the durable append store is unique on the
    // full `(session, stream, epoch, seq)` tuple). `next_seq` is the per-stream
    // monotonic sequence the gateway assigns + durably appends before acking.
    let mut next_seq: i64 = 0;
    let producer_epoch: i64 = if let Some(pool) = append_pool.as_ref() {
        match ah_local_db::EventAppendStore::new(pool)
            .max_producer_epoch(&session_id, crate::gateway_event_ingest::EVENT_STREAM_ID)
            .await
        {
            Ok(max) => max + 1,
            Err(e) => {
                warn!(session = %session_id, error = %e, "M8c: epoch alloc failed; durable append disabled for this connection");
                0
            }
        }
    } else {
        0
    };

    // M8c: the gateway-side drop-policy gate. When a spool policy is configured,
    // every structured event frame passes through the gate BEFORE the durable
    // append: a required-recording frame at the hard mark pauses the session
    // (never a silent drop), a droppable class over the bound is dropped with a
    // counter, and never-dropped classes are always appended. The append-ack
    // invariant is preserved — the gate only ever gates whether the durable
    // append happens; the ack still advances solely after a durable append.
    let mut ingest_gate = spool_policy.as_ref().map(|p| {
        crate::gateway_event_ingest::GatewayIngestGate::new(
            p.marks,
            p.required_recording,
            p.counters.clone(),
        )
    });
    let pause_hook = spool_policy.as_ref().and_then(|p| p.pause_hook.clone());

    let (mut reader, mut writer) = tokio::io::split(stream);

    // Only the raw PTY recorder is a recorder-control endpoint. Typed event
    // producers still receive lifecycle publication acknowledgements on their
    // own connection, but must not replace a live recorder's input/resize
    // sender merely because they publish events for the same session.
    let (tx, mut rx) = mpsc::unbounded_channel::<TaskManagerMessage>();
    let terminal_status_sender = tx.clone();
    let recorder_sender_identity = match recorder_registration {
        Some((claim, session_socket)) => {
            if let Err(refusal) = routes.attach(&claim, tx.clone(), session_socket).await {
                warn!(
                    %session_id,
                    reason = %refusal,
                    "Task manager socket: refusing a recorder-control registration"
                );
                let mut stream = reader.unsplit(writer);
                refuse_recorder_control(&mut stream).await;
                anyhow::bail!(
                    "RegisterRecorderControl for session {session_id} refused: {refusal}"
                );
            }
            Some(tx.downgrade())
        }
        None => None,
    };
    drop(tx);

    let cleanup_routes = routes.clone();
    let cleanup_id = session_id.clone();
    let cleanup_identity = recorder_sender_identity.clone();
    let writer_task = tokio::spawn(async move {
        while let Some(msg) = rx.recv().await {
            if msg.write_to(&mut writer).await.is_err() {
                break;
            }
        }
        if let Some(sender) = cleanup_identity.as_ref().and_then(|identity| identity.upgrade()) {
            cleanup_routes.detach(&cleanup_id, &sender).await;
        }
    });
    if advertise_terminal_publication {
        let _ = terminal_status_sender.send(TaskManagerMessage::TerminalStatusPublished(0));
    }

    // A terminal-looking event can describe a failed ACP turn while the agent
    // process remains available for a later prompt. Only the final status at a
    // clean producer drain is authoritative process-lifecycle publication. A
    // producer signals that drain either with an explicit
    // `TaskManagerMessage::ProducerDrained` frame (portable) or by half-closing
    // its write side (Unix-only; a Windows named pipe cannot half-close). Both
    // set `producer_drained`, and whichever arrives first stops the read loop,
    // so the terminal status is published exactly once.
    let mut last_reported_status = None;
    let mut completion_filter = CompletionFilter::default();
    let mut event_persistence_failed = false;
    let mut producer_drained = false;
    // The runner's usage-timing carriers (`SessionEventSeq` frames numbered
    // `USAGE_TIMING_CARRIER_SEQ`), folded into the records they precede and
    // never stored or numbered (`ah_rest_api_contract::UsageTimingFold`;
    // `specs/LLM-Request-Capture.md` LRC-AREQ2 "Spending rate").
    let mut usage_timing = ah_rest_api_contract::UsageTimingFold::default();

    loop {
        let mut len_buf = [0u8; 4];
        match reader.read(&mut len_buf[..1]).await {
            Ok(0) => {
                producer_drained = true;
                break;
            }
            Ok(1) => {}
            Ok(_) => unreachable!("one-byte read returned more than one byte"),
            Err(error) => {
                warn!(
                    %session_id,
                    %error,
                    "Task manager socket: failed to read recorder frame"
                );
                break;
            }
        }
        if let Err(error) = reader.read_exact(&mut len_buf[1..]).await {
            warn!(
                %session_id,
                %error,
                "Task manager socket: truncated recorder frame length"
            );
            break;
        }
        let len = u32::from_le_bytes(len_buf) as usize;
        if len > MAX_TASK_MANAGER_FRAME_BYTES {
            warn!(
                session_id = %session_id,
                len,
                max = MAX_TASK_MANAGER_FRAME_BYTES,
                "Recorder frame exceeds the global task-manager limit"
            );
            break;
        }
        let mut buf = vec![0u8; len];
        if let Err(error) = reader.read_exact(&mut buf).await {
            warn!(
                %session_id,
                %error,
                "Task manager socket: truncated recorder frame payload"
            );
            break;
        }

        // Decode either the new envelope or legacy session event for logging
        match <TaskManagerMessage as ssz::Decode>::from_ssz_bytes(&buf) {
            Ok(TaskManagerMessage::SessionEvent(event)) => {
                // A usage record takes the time of the carrier that came
                // before it (a `SessionEventSeq` frame numbered
                // `USAGE_TIMING_CARRIER_SEQ`, below).
                let Some(event) = usage_timing.fold(event) else {
                    continue;
                };
                let completion = routes
                    .completion_relevance(
                        &session_store,
                        &session_id,
                        &event,
                        &mut completion_filter,
                    )
                    .await;
                if completion == CompletionRelevance::Suppressed {
                    continue;
                }
                let reported_status = match &event {
                    SessionEvent::Status(status) => Some(status.status.clone()),
                    _ => None,
                };
                match &event {
                    SessionEvent::Status(status) => {
                        debug!(
                            session_id = %session_id,
                            status = ?status.status,
                            "Task manager socket: received SessionEvent"
                        );
                    }
                    other => {
                        debug!(
                            session_id = %session_id,
                            event_kind = session_event_kind(other),
                            "Task manager socket: received SessionEvent"
                        );
                    }
                }
                // M8c: durably append the frame to the event-append store and
                // advance the cumulative ack BEFORE the in-memory store — the
                // gateway's durability point. Gateway memory is never the sole
                // durable copy of an acked event. The drop-policy gate (when
                // configured) decides admit/pause/drop first; a paused or dropped
                // frame is never appended/acked (the ack invariant holds).
                if let Some(pool) = append_pool.as_ref() {
                    next_seq += 1;
                    let admitted = ingest_event_frame(
                        pool,
                        ingest_gate.as_mut(),
                        pause_hook.as_ref(),
                        &session_id,
                        producer_epoch,
                        next_seq,
                        &event,
                    )
                    .await;
                    // A dropped/paused frame must NOT consume a transmitted
                    // sequence number: the cumulative ack space stays gap-free
                    // over the frames that ARE durably delivered (mirroring the
                    // executor spool's `offer`, which does not advance next_seq on
                    // a drop/pause). Roll back the locally-assigned sequence.
                    if !admitted {
                        next_seq -= 1;
                    }
                }
                // FM3: resolve agent-thought text BEFORE the event is moved into
                // the store so we can emit its link-span source map immediately
                // AFTER the thought event — the WebUI attaches an activity
                // `link_spans` batch to the most-recent thought/ran card, so the
                // ordering (thought, then its spans) is what correlates the spans
                // to the correct card.
                let link_event =
                    link_resolver.as_ref().and_then(|r| thought_link_spans_event(r, &event));
                match session_store.add_session_event(&session_id, event).await {
                    Ok(()) => {
                        if let Some(status) = reported_status {
                            last_reported_status = Some(status);
                        }
                        routes.after_stored(&session_id, completion);
                    }
                    Err(error) => {
                        event_persistence_failed = true;
                        warn!(
                            %session_id,
                            %error,
                            "Task manager socket: failed to persist SessionEvent"
                        );
                    }
                }
                if let Some(link_event) = link_event {
                    if let Err(error) =
                        session_store.add_session_event(&session_id, link_event).await
                    {
                        event_persistence_failed = true;
                        warn!(
                            %session_id,
                            %error,
                            "Task manager socket: failed to persist thought link event"
                        );
                    }
                }
            }
            Ok(TaskManagerMessage::InjectInput(_)) => {
                debug!(
                    "Recorder {} sent unexpected InjectInput (ignored)",
                    session_id
                );
            }
            Ok(TaskManagerMessage::PtyData(bytes)) => {
                // FM4: scan the relayed terminal bytes for path tokens and emit
                // any resolved `source=terminal` link spans over the existing
                // `/events` stream BEFORE fanning the bytes out to terminal
                // followers, so the WebUI xterm.js overlay can map them onto the
                // grid by `anchor_byte`. Executor-side only (scanner is `None` on
                // a broker); the raw PTY fan-out is unchanged.
                if let Some(scanner) = terminal_link_scanner.as_mut() {
                    for line in scanner.push(&bytes) {
                        let ts = chrono::Utc::now().timestamp_millis() as u64;
                        let ev = SessionEvent::link_spans(
                            ah_rest_api_contract::SPAN_TERMINAL,
                            line.spans,
                            ts,
                        );
                        if let Err(error) = session_store.add_session_event(&session_id, ev).await {
                            event_persistence_failed = true;
                            warn!(
                                %session_id,
                                %error,
                                "Task manager socket: failed to persist terminal link event"
                            );
                        }
                    }
                }
                hub.record(&session_id, TaskManagerMessage::PtyData(bytes)).await;
            }
            Ok(TaskManagerMessage::PtyResize(resize)) => {
                hub.record(&session_id, TaskManagerMessage::PtyResize(resize)).await;
            }
            Ok(TaskManagerMessage::CommandChunk(chunk)) => {
                // Fanout to terminal followers/backlog
                hub.record(&session_id, TaskManagerMessage::CommandChunk(chunk.clone())).await;

                // Also emit a log event so REST/ACP subscribers see piped output immediately.
                let level = if chunk.stream == 1 {
                    ah_rest_api_contract::SessionLogLevel::Error
                } else {
                    ah_rest_api_contract::SessionLogLevel::Info
                };
                let message = String::from_utf8_lossy(&chunk.data).to_string();
                let tool_execution_id = String::from_utf8_lossy(&chunk.execution_id).to_string();
                let ts = chrono::Utc::now().timestamp_millis() as u64;
                let log_evt = SessionEvent::log(level, message, Some(tool_execution_id), ts);
                if let Err(error) = session_store.add_session_event(&session_id, log_evt).await {
                    event_persistence_failed = true;
                    warn!(
                        %session_id,
                        %error,
                        "Task manager socket: failed to persist command output event"
                    );
                }
            }
            Ok(TaskManagerMessage::PtyExit(code)) => {
                // Fanout exit notification to terminal followers
                hub.record(&session_id, TaskManagerMessage::PtyExit(code)).await;
            }
            Ok(TaskManagerMessage::Signal(sig)) => {
                debug!(session = %session_id, sig, "Recorder sent signal frame (ignored by executor)");
            }
            Ok(TaskManagerMessage::ExitStatus(code)) => {
                // The PTY recorder reports its child's exit as `ExitStatus`;
                // to a terminal follower that is the end of the stream.
                if accepts_recorder_control {
                    hub.record(&session_id, TaskManagerMessage::PtyExit(code)).await;
                }
                debug!(session = %session_id, code, "Recorder sent exit status frame");
            }
            Ok(TaskManagerMessage::SessionFileEvent(event)) => {
                debug!(session = %session_id, "Received legacy session file event: {:?}", event);
            }
            Ok(TaskManagerMessage::RegisterSession(_)) => {
                // The REST server's recorder hub uses a leading length-prefixed
                // session ID handshake, not the M7 RegisterSession variant. A
                // RegisterSession frame here means a producer migrated for the
                // M7 daemon-mediated aggregator dialed into this socket by
                // mistake; ignore it rather than corrupting the stream.
                debug!(session = %session_id, "Received unexpected RegisterSession on REST executor socket; ignoring");
            }
            Ok(TaskManagerMessage::RegisterRunner(_)) => {
                // RegisterRunner is the M6 versioned daemon-mediated
                // aggregator handshake. This socket is the REST executor
                // recorder hub, so ignore it for the same reason as the
                // legacy RegisterSession frame.
                debug!(session = %session_id, "Received unexpected RegisterRunner on REST executor socket; ignoring");
            }
            // The recorder types delivered prompts at the agent's boundary
            // (`crate::boundary_prompts`); only the attested recorder's own
            // control connection can say so.
            Ok(TaskManagerMessage::SessionEventSeq(payload))
                if payload.is_boundary_prompts_offer() =>
            {
                if let Some(sender) = recorder_sender_identity.as_ref() {
                    routes.boundary_prompts.offered(&session_id, sender);
                }
            }
            Ok(TaskManagerMessage::PromptDeliveryAck(ack)) if accepts_recorder_control => {
                routes.boundary_prompts.answered(&session_id, &ack);
            }
            Ok(TaskManagerMessage::SessionEventSeq(payload))
                if payload.is_usage_timing_carrier() =>
            {
                match payload.decode_event() {
                    Ok(carrier @ SessionEvent::LlmUsageTiming(_)) => {
                        let _ = usage_timing.fold(carrier);
                    }
                    // A runner's report (Agent Session Supervision §3.3):
                    // stored from the attested recorder control connection
                    // only, as the daemon's aggregator stores it; the runner
                    // this executor launched reports here until its daemon
                    // goes, and to the daemon's stable socket after.
                    Ok(SessionEvent::RunnerReport(report)) if accepts_recorder_control => {
                        if let Some(pool) = append_pool.as_ref() {
                            store_runner_report(
                                &routes.runner_beats,
                                pool,
                                &session_id,
                                &report.report_json,
                            )
                            .await;
                        }
                    }
                    _ => {}
                }
            }
            Ok(TaskManagerMessage::SessionEventSeq(payload)) => {
                // M9 sequence-numbered events arrive on the daemon's
                // task_manager_sock, not this REST executor socket. If one
                // shows up here, fall back to persisting the inner event
                // without de-dup so we don't drop data.
                if let Some(event) =
                    payload.decode_event().ok().and_then(|event| usage_timing.fold(event))
                {
                    let completion = routes
                        .completion_relevance(
                            &session_store,
                            &session_id,
                            &event,
                            &mut completion_filter,
                        )
                        .await;
                    if completion == CompletionRelevance::Suppressed {
                        continue;
                    }
                    // M8c: durably append + cumulative-ack before the in-memory
                    // store, reusing the hot-upgrade sequenced-frame number as
                    // the append-store sequence so a replayed SessionEventSeq is
                    // deduped on the full tuple rather than persisted twice. The
                    // drop-policy gate gates admit/pause/drop first.
                    if let Some(pool) = append_pool.as_ref() {
                        let seq = payload.seq as i64;
                        if seq > next_seq {
                            next_seq = seq;
                        }
                        ingest_event_frame(
                            pool,
                            ingest_gate.as_mut(),
                            pause_hook.as_ref(),
                            &session_id,
                            producer_epoch,
                            seq,
                            &event,
                        )
                        .await;
                    }
                    // FM3: same thought-text linkification as the plain
                    // SessionEvent arm (see above), for sequence-numbered frames.
                    let reported_status = match &event {
                        SessionEvent::Status(status) => Some(status.status.clone()),
                        _ => None,
                    };
                    let link_event =
                        link_resolver.as_ref().and_then(|r| thought_link_spans_event(r, &event));
                    match session_store.add_session_event(&session_id, event).await {
                        Ok(()) => {
                            if let Some(status) = reported_status {
                                last_reported_status = Some(status);
                            }
                            routes.after_stored(&session_id, completion);
                        }
                        Err(error) => {
                            event_persistence_failed = true;
                            warn!(
                                %session_id,
                                %error,
                                "Task manager socket: failed to persist sequenced SessionEvent"
                            );
                        }
                    }
                    if let Some(link_event) = link_event {
                        if let Err(error) =
                            session_store.add_session_event(&session_id, link_event).await
                        {
                            event_persistence_failed = true;
                            warn!(
                                %session_id,
                                %error,
                                "Task manager socket: failed to persist sequenced thought link event"
                            );
                        }
                    }
                } else {
                    debug!(session = %session_id, "Received SessionEventSeq with undecodable inner event");
                }
            }
            Ok(TaskManagerMessage::SendPrompt(_))
            | Ok(TaskManagerMessage::DeliverQuestionAnswer(_))
            | Ok(TaskManagerMessage::DeliverManagerQuestionAnswer(_)) => {
                // SendPrompt / DeliverQuestionAnswer are task-manager → recorder
                // controls. The REST executor's read half receives recorder→server
                // frames, so we should never see these here. Drop them.
                debug!(session = %session_id, "Received unexpected task-manager→recorder control on REST executor socket; ignoring");
            }
            Ok(TaskManagerMessage::PassthroughPing(_))
            | Ok(TaskManagerMessage::PassthroughPong(_)) => {
                // Session-socket follower latency probes are handled by the
                // recorder follower channel, not the REST executor socket.
                debug!(session = %session_id, "Received passthrough latency probe on REST executor socket; ignoring");
            }
            Ok(TaskManagerMessage::BacklogFloor(offset)) => {
                // A recorder-control connection announces the PTY byte offset
                // of its next `PtyData` (wire docs of `RegisterRecorderControl`);
                // the hub keeps followers stitched to `recording.ahr` with it.
                if accepts_recorder_control {
                    hub.record(&session_id, TaskManagerMessage::BacklogFloor(offset)).await;
                } else {
                    debug!(session = %session_id, "Received BacklogFloor from an event producer; ignoring");
                }
            }
            Ok(TaskManagerMessage::RegisterPromptSubscriber(_)) => {
                debug!(session = %session_id, "Received repeated prompt-subscriber registration on REST executor socket; ignoring");
            }
            Ok(TaskManagerMessage::RegisterRecorderControl(_)) => {
                debug!(session = %session_id, "Received repeated recorder-control registration on REST executor socket; ignoring");
            }
            Ok(TaskManagerMessage::RecorderControlVerdict(_)) => {
                debug!(session = %session_id, "Received a recorder-control verdict on REST executor socket; ignoring");
            }
            Ok(TaskManagerMessage::PtyExitSignal(_)) => {
                // Only the remote-session daemon's command-exec channel
                // carries it, to the recorder that reads that channel.
                debug!(session = %session_id, "Received a PtyExitSignal frame on REST executor socket; ignoring");
            }
            Ok(
                TaskManagerMessage::SessionControlAckRequest(_)
                | TaskManagerMessage::SessionControlAck(_)
                | TaskManagerMessage::RegisterNativeWatchSubscriber(_)
                | TaskManagerMessage::NativeWatchVerdict(_)
                | TaskManagerMessage::NativeFilesChanged(_)
                | TaskManagerMessage::EventsAcknowledged(_)
                | TaskManagerMessage::InterruptTurn(_)
                | TaskManagerMessage::RegisterTurnControl(_)
                | TaskManagerMessage::GateDecision(_),
            ) => {
                // Acknowledgements of session-socket commands travel between a
                // recorder and its followers only.
                debug!(session = %session_id, "Received a session-socket acknowledgement frame on REST executor socket; ignoring");
            }
            Ok(
                TaskManagerMessage::PrepareUpgrade(_)
                | TaskManagerMessage::RunnerReplacing(_)
                | TaskManagerMessage::UpgradePrepared(_)
                | TaskManagerMessage::RunnerReplacingAborted(_),
            ) => {
                // Upgrade frames belong to the per-user daemon's recording
                // aggregator; this executor drives no agent upgrades.
                debug!(session = %session_id, "Received an upgrade frame on REST executor socket; ignoring");
            }
            Ok(TaskManagerMessage::ScreenBacklogRequest(_)) => {
                // A viewer's request, read by the recorder's session socket. The
                // executor socket never serves followers.
                debug!(session = %session_id, "Received a screen-backlog request on REST executor socket; ignoring");
            }
            Ok(TaskManagerMessage::ProducerDrained(version)) => {
                // The portable publication barrier. Treat it exactly like the
                // clean EOF below: stop reading so the status that arrived
                // before it is the authoritative process-exit status. An
                // unknown version is still a drain announcement — the frame has
                // no payload beyond the version byte, so there is nothing left
                // to misinterpret — but record it so a protocol skew is
                // diagnosable instead of silent.
                if version != ah_core::task_manager_wire::PRODUCER_DRAINED_VERSION_CURRENT {
                    debug!(
                        session = %session_id,
                        version,
                        "Producer announced its drain with an unrecognized version; honoring the barrier"
                    );
                }
                producer_drained = true;
                break;
            }
            Ok(TaskManagerMessage::SendPromptOperation(_))
            | Ok(TaskManagerMessage::PromptDeliveryAck(_))
            | Ok(TaskManagerMessage::PromptSubscriberReady(_))
            | Ok(TaskManagerMessage::TerminalStatusPublished(_)) => {
                debug!(session = %session_id, "Received structured-prompt protocol frame on recorder connection; ignoring");
            }
            Err(_) => {
                if let Ok(event) = <SessionEvent as ssz::Decode>::from_ssz_bytes(&buf) {
                    let completion = routes
                        .completion_relevance(
                            &session_store,
                            &session_id,
                            &event,
                            &mut completion_filter,
                        )
                        .await;
                    if completion == CompletionRelevance::Suppressed {
                        continue;
                    }
                    let reported_status = match &event {
                        SessionEvent::Status(status) => Some(status.status.clone()),
                        _ => None,
                    };
                    match session_store.add_session_event(&session_id, event).await {
                        Ok(()) => {
                            if let Some(status) = reported_status {
                                last_reported_status = Some(status);
                            }
                            routes.after_stored(&session_id, completion);
                        }
                        Err(error) => {
                            event_persistence_failed = true;
                            warn!(
                                %session_id,
                                %error,
                                "Task manager socket: failed to persist legacy SessionEvent"
                            );
                        }
                    }
                } else {
                    debug!(
                        "Recorder {} sent undecodable payload ({} bytes)",
                        session_id,
                        buf.len()
                    );
                }
            }
        }
    }

    // FM4: flush the scanner's final unterminated line before acknowledging
    // terminal publication. A launcher may tear down its prompt subscriber as
    // soon as it receives the acknowledgement, so every event derived from the
    // drained producer stream must reach durable storage first.
    if let Some(scanner) = terminal_link_scanner.as_mut() {
        if let Some(line) = scanner.flush() {
            let ts = chrono::Utc::now().timestamp_millis() as u64;
            let ev = SessionEvent::link_spans(ah_rest_api_contract::SPAN_TERMINAL, line.spans, ts);
            if let Err(error) = session_store.add_session_event(&session_id, ev).await {
                event_persistence_failed = true;
                warn!(
                    %session_id,
                    %error,
                    "Task manager socket: failed to persist final terminal link event"
                );
            }
        }
    }

    let terminal_status = producer_drained
        .then_some(last_reported_status)
        .flatten()
        .filter(|_| !event_persistence_failed)
        .filter(|status| status.is_terminal());
    if let Some(status) = terminal_status {
        match publish_terminal_recorder_status(&session_store, &session_id, status).await {
            Ok(()) if advertise_terminal_publication => {
                if terminal_status_sender
                    .send(TaskManagerMessage::TerminalStatusPublished(1))
                    .is_err()
                {
                    warn!(
                        %session_id,
                        "Task manager socket: terminal status published but acknowledgement channel closed"
                    );
                }
            }
            Ok(()) => {}
            Err(error) => {
                warn!(
                    %session_id,
                    %error,
                    "Task manager socket: failed to publish terminal session status"
                );
            }
        }
    }

    if recorder_sender_identity.is_some() {
        routes.detach(&session_id, &terminal_status_sender).await;
    }

    drop(terminal_status_sender);
    let _ = writer_task.await;
    Ok(())
}

/// Durably ingest one structured event frame on the recorder path, honoring the
/// M8c gateway drop-policy gate when one is configured.
///
/// - No gate: append + cumulative-ack every frame ([`ingest_durably`]),
///   preserving the original behavior.
/// - Gate configured: consult the data-class drop policy first
///   ([`ingest_durably_gated`]). On admission the frame is durably appended +
///   acked and the gate's fill advances; on [`AdmitOutcome::PauseSession`] the
///   pause hook pauses the session (the required-recording frame is held back,
///   never silently dropped); on a drop the counter already advanced and nothing
///   is appended/acked.
///
/// In all cases the append-ack invariant holds: the cumulative ack advances ONLY
/// after a durable append (inside `ingest_durably`), and a paused/dropped frame
/// neither appends nor acks.
///
/// Returns `true` when the frame was admitted (durably appended), `false` when it
/// was paused or dropped — so the caller can decline to consume a transmitted
/// sequence number for a non-delivered frame (keeping the cumulative-ack space
/// gap-free, as the executor spool's `offer` does).
#[allow(clippy::too_many_arguments)]
async fn ingest_event_frame(
    pool: &sqlx::AnyPool,
    gate: Option<&mut crate::gateway_event_ingest::GatewayIngestGate>,
    pause_hook: Option<&Arc<dyn RecorderPauseHook>>,
    session_id: &str,
    producer_epoch: i64,
    seq: i64,
    event: &SessionEvent,
) -> bool {
    use ah_local_db::AdmitOutcome;
    // A derived publication (PHM-AREQ1's prevented-halts level) is not source
    // data and must never become a durable row, so it is refused here, before
    // either branch: returning `false` makes the caller release the sequence
    // number it had assigned, exactly as it does for a dropped frame, so the
    // cumulative-ack space stays gap-free over the frames that ARE delivered
    // and the NEXT frame simply takes that number. The ingest helpers refuse
    // it again on their own (`gateway_event_ingest::is_derived_publication`),
    // which is what protects every other caller of theirs; this early return
    // exists so the refusal also gets the sequence bookkeeping right on the
    // ungated path, whose branch below cannot distinguish an append error from
    // a refusal.
    if crate::gateway_event_ingest::is_derived_publication(event) {
        warn!(
            session = %session_id,
            seq,
            event_kind = session_event_kind(event),
            "recorder ingest: derived publication not appended (computed state, never durable)"
        );
        return false;
    }
    match gate {
        None => {
            if let Err(e) = crate::gateway_event_ingest::ingest_durably(
                pool,
                session_id,
                producer_epoch,
                seq,
                event,
            )
            .await
            {
                warn!(session = %session_id, seq, error = %e, "M8c durable event append failed");
            }
            // Without a gate every frame is appended (admitted).
            true
        }
        Some(gate) => {
            match crate::gateway_event_ingest::ingest_durably_gated(
                gate,
                pool,
                session_id,
                producer_epoch,
                seq,
                event,
            )
            .await
            {
                Ok(res) => match res.admit {
                    AdmitOutcome::PauseSession => {
                        warn!(
                            session = %session_id,
                            seq,
                            "M8c hard spool mark on a required-recording session: pausing instead of dropping"
                        );
                        if let Some(hook) = pause_hook {
                            if let Err(e) = hook.pause_for_spool_pressure(session_id).await {
                                warn!(session = %session_id, error = %e, "M8c spool-pressure pause failed");
                            }
                        }
                        false
                    }
                    AdmitOutcome::Dropped(class) => {
                        warn!(
                            session = %session_id,
                            seq,
                            data_class = class.as_str(),
                            "M8c hard spool mark: dropped droppable-class frame (counted)"
                        );
                        false
                    }
                    AdmitOutcome::Spooled => true,
                },
                Err(e) => {
                    warn!(session = %session_id, seq, error = %e, "M8c durable event append failed");
                    // A transient append error is not a drop; treat as admitted so
                    // the sequence is retained (the executor will replay it and the
                    // append store dedups on the tuple).
                    true
                }
            }
        }
    }
}

/// Apply the server's configured child environment to workspace provisioning.
///
/// Provisioning is performed by a nested `ah branch create` process before the
/// agent itself is launched. Both processes must see the same overrides: state
/// roots, explicit daemon sockets, and other execution-scoped settings are part
/// of one task environment rather than process-global server configuration.
/// An `ah` command that provisions or releases a workspace. A branch's hooks are
/// the repository's code and run under it, so it inherits none of the server's
/// secrets ([`ah_core::server_secrets`]).
fn workspace_command(
    ah_path: impl AsRef<std::ffi::OsStr>,
    agent_env_overrides: &[(String, String)],
) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(ah_path);
    ah_core::server_secrets::scrub_tokio(&mut command);
    apply_agent_env_overrides(&mut command, agent_env_overrides);
    command
}

fn apply_agent_env_overrides(
    command: &mut tokio::process::Command,
    agent_env_overrides: &[(String, String)],
) {
    command.envs(agent_env_overrides.iter().map(|(name, value)| (name, value)));
}

const ANTIGRAVITY_WORKSPACE_CACHE_HOME_ENV: &str = "AH_ANTIGRAVITY_WORKSPACE_CACHE_HOME";

/// Resolve a persistent workspace cache whose application-owned path
/// AntiGravity accepts.
///
/// AntiGravity rejects project resources with any dot-prefixed path component.
/// Linux's normal `~/.cache/ah/git-worktrees` location therefore produces a
/// project with no active workspace, and a headless command tool waits forever.
/// Keep provider semantics unchanged by overriding `AH_CACHE_HOME` only for the
/// provisioning and cleanup subprocesses that belong to this agent. The
/// resolved home is an isolation boundary supplied by Agent Harbor, so only the
/// cache suffix below it is application-owned and subject to this validation.
/// An explicit override is user-selected and is therefore validated in full.
fn antigravity_workspace_cache_home(
    software: &AgentSoftware,
    agent_env_overrides: &[(String, String)],
) -> Result<Option<PathBuf>> {
    if !matches!(
        software,
        AgentSoftware::AntiGravity | AgentSoftware::Antigravity
    ) {
        return Ok(None);
    }

    let configured = agent_env_overrides
        .iter()
        .rev()
        .find(|(name, _)| name == ANTIGRAVITY_WORKSPACE_CACHE_HOME_ENV)
        .map(|(_, value)| value.clone())
        .or_else(|| std::env::var(ANTIGRAVITY_WORKSPACE_CACHE_HOME_ENV).ok());
    let (cache_home, trusted_home) = match configured {
        Some(value) if value.trim().is_empty() => {
            anyhow::bail!("{ANTIGRAVITY_WORKSPACE_CACHE_HOME_ENV} must not be empty")
        }
        Some(value) => (PathBuf::from(value), None),
        // The redirectable home: this directory is created and written by Agent
        // Harbor (it holds materialized workspaces for AntiGravity sessions), so
        // an isolated caller must be able to move it — which is also why the
        // env override above exists. `dirs::home_dir()` cannot be redirected on
        // Windows (`SHGetKnownFolderPath(FOLDERID_Profile)` ignores
        // `HOME`/`USERPROFILE`), and AntiGravity is a Windows-supported agent, so
        // this was a live path to the developer's real profile.
        None => {
            let home = ah_core::resolve_effective_user_home()
                .context("resolve home directory for AntiGravity's visible workspace cache")?;
            (home.join("AgentHarborWorkspaces"), Some(home))
        }
    };

    validate_antigravity_workspace_cache_home(&cache_home, trusted_home.as_deref())?;

    Ok(Some(cache_home))
}

/// Validate the path components owned by the AntiGravity workspace cache.
///
/// `trusted_home` is the AH-selected isolation root for the default cache. Its
/// ancestors are outside this function's control and may legitimately be
/// hidden (for example, a test harness rooted below `.aht-*`). Explicit
/// overrides have no trusted prefix and must therefore be visible end to end.
fn validate_antigravity_workspace_cache_home(
    cache_home: &Path,
    trusted_home: Option<&Path>,
) -> Result<()> {
    if !cache_home.is_absolute() {
        anyhow::bail!(
            "{ANTIGRAVITY_WORKSPACE_CACHE_HOME_ENV} must be an absolute path, got {}",
            cache_home.display()
        );
    }
    let application_owned_path = match trusted_home {
        Some(home) => cache_home.strip_prefix(home).with_context(|| {
            format!(
                "AntiGravity's managed workspace cache {} must remain inside the isolated home {}",
                cache_home.display(),
                home.display()
            )
        })?,
        None => cache_home,
    };
    if application_owned_path.components().any(|component| match component {
        std::path::Component::Normal(name) => name.to_string_lossy().starts_with('.'),
        // `strip_prefix` is lexical: `trusted/../escape` retains its prefix but
        // resolves outside it. Treat parent traversal as a dot-prefixed
        // component both here and for explicit overrides.
        std::path::Component::ParentDir => true,
        _ => false,
    }) {
        anyhow::bail!(
            "{ANTIGRAVITY_WORKSPACE_CACHE_HOME_ENV} must not contain dot-prefixed path components; \
             AntiGravity rejects hidden workspace roots: {}",
            cache_home.display()
        );
    }

    Ok(())
}

/// Convert an ah_core::task_manager::SessionEvent to an ah_rest_api_contract::SessionEvent.
///
/// This conversion is needed because the CommandTraceBridge emits events using the
/// core task manager types, but the REST server session store uses the API contract types.
/// Command trace events (CommandStart, CommandChunk, CommandEnd) are converted to
/// Log events for SSE streaming to clients.
fn convert_core_event_to_api_event(
    core_event: &ah_core::task_manager::SessionEvent,
) -> Option<SessionEvent> {
    use ah_core::task_manager::SessionEvent as CoreEvent;

    match core_event {
        CoreEvent::CommandStart {
            execution_id,
            executable,
            args,
            pid,
            cwd,
            ts,
            ..
        } => {
            // Format the command start as a log message
            let cmd_line = if args.is_empty() {
                executable.clone()
            } else {
                format!("{} {}", executable, args.join(" "))
            };
            let cwd_info = cwd.as_ref().map(|c| format!(" in {}", c)).unwrap_or_default();
            let message = format!("[cmd:start] {} (pid={}{})", cmd_line, pid, cwd_info);

            Some(SessionEvent::log(
                ah_rest_api_contract::SessionLogLevel::Info,
                message,
                Some(execution_id.clone()),
                ts.timestamp_millis() as u64,
            ))
        }
        CoreEvent::CommandChunk {
            execution_id,
            data,
            is_stderr,
            ts,
        } => {
            // Convert command output to a log event
            let level = if *is_stderr {
                ah_rest_api_contract::SessionLogLevel::Error
            } else {
                ah_rest_api_contract::SessionLogLevel::Info
            };

            // Convert bytes to string, handling non-UTF8 gracefully
            let message = String::from_utf8_lossy(data).to_string();

            // Skip empty chunks
            if message.trim().is_empty() {
                return None;
            }

            Some(SessionEvent::log(
                level,
                message,
                Some(execution_id.clone()),
                ts.timestamp_millis() as u64,
            ))
        }
        CoreEvent::CommandEnd {
            execution_id,
            exit_code,
            signal,
            ts,
        } => {
            // Format the command end as a log message
            let status = match (exit_code, signal) {
                (Some(code), _) => format!("exit_code={}", code),
                (None, Some(sig)) => format!("signal={}", sig),
                (None, None) => "unknown".to_string(),
            };
            let message = format!("[cmd:end] {}", status);

            Some(SessionEvent::log(
                ah_rest_api_contract::SessionLogLevel::Info,
                message,
                Some(execution_id.clone()),
                ts.timestamp_millis() as u64,
            ))
        }
        // Convert UserInput events to REST SessionUserInputEvent.
        // The core event has author and content; we map author to user_name
        // and default input_type to "text" since core doesn't distinguish audio.
        CoreEvent::UserInput {
            author,
            content,
            ts,
        } => Some(SessionEvent::user_input(
            content.clone(),
            "text",
            None, // user_id not available in core event
            Some(author.clone()),
            ts.timestamp_millis() as u64,
        )),
        // Convert FileRead events to REST SessionFileReadEvent.
        // The core event only has file_path; line ranges are not available.
        CoreEvent::FileRead { file_path, ts } => Some(SessionEvent::file_read(
            file_path.clone(),
            ts.timestamp_millis() as u64,
        )),
        // Convert TurnComplete events to REST SessionTurnCompleteEvent.
        // This preserves the stop_reason and token usage metrics from the LLM.
        CoreEvent::TurnComplete {
            stop_reason,
            input_tokens,
            output_tokens,
            ts,
        } => Some(SessionEvent::turn_complete(
            stop_reason,
            *input_tokens,
            *output_tokens,
            ts.timestamp_millis() as u64,
        )),
        // Convert Plan events to REST SessionPlanEvent.
        // Maps each PlanEntry to the corresponding REST type.
        // Core uses PlanEntryStatus enum and optional numeric priority,
        // while REST uses string-based Vec<u8> fields.
        CoreEvent::Plan {
            entries,
            is_update,
            ts,
        } => {
            use ah_core::task_manager::PlanEntryStatus;
            let api_entries: Vec<ah_rest_api_contract::SessionPlanEntry> = entries
                .iter()
                .map(|e| {
                    // Convert numeric priority to string ("high", "medium", "low")
                    let priority_str = match e.priority {
                        Some(1) => "high",
                        Some(2) => "medium",
                        Some(3) | None => "low",
                        Some(n) if n <= 2 => "high",
                        _ => "low",
                    };
                    // Convert PlanEntryStatus enum to string
                    let status_str = match e.status {
                        PlanEntryStatus::Pending => "pending",
                        PlanEntryStatus::InProgress => "in_progress",
                        PlanEntryStatus::Completed => "completed",
                    };
                    ah_rest_api_contract::SessionPlanEntry {
                        content: e.content.as_bytes().to_vec(),
                        priority: priority_str.as_bytes().to_vec(),
                        status: status_str.as_bytes().to_vec(),
                    }
                })
                .collect();
            Some(SessionEvent::plan(
                api_entries,
                *is_update,
                ts.timestamp_millis() as u64,
            ))
        }
        // Convert ToolUse events from AcpAgentSession to REST API format.
        // These events indicate tool invocations by the agent.
        CoreEvent::ToolUse {
            tool_name,
            tool_args,
            tool_execution_id,
            status,
            ts,
        } => {
            use ah_rest_api_contract::SessionToolStatus;
            let api_status = match status {
                ah_core::ToolStatus::Started => SessionToolStatus::Started,
                ah_core::ToolStatus::Completed => SessionToolStatus::Completed,
                ah_core::ToolStatus::Failed => SessionToolStatus::Failed,
            };
            Some(SessionEvent::tool_use(
                tool_name.clone(),
                tool_args.to_string(),
                tool_execution_id.clone(),
                api_status,
                ts.timestamp_millis() as u64,
            ))
        }
        // Convert ToolResult events from AcpAgentSession to REST API format.
        // These events contain the output/result of tool executions.
        CoreEvent::ToolResult {
            tool_name,
            tool_output,
            tool_execution_id,
            status,
            ts,
        } => {
            use ah_rest_api_contract::SessionToolStatus;
            let api_status = match status {
                ah_core::ToolStatus::Started => SessionToolStatus::Started,
                ah_core::ToolStatus::Completed => SessionToolStatus::Completed,
                ah_core::ToolStatus::Failed => SessionToolStatus::Failed,
            };
            Some(SessionEvent::tool_result(
                tool_name.clone(),
                tool_output.clone(),
                tool_execution_id.clone(),
                api_status,
                ts.timestamp_millis() as u64,
            ))
        }
        // Convert Thought events from AcpAgentSession to REST API format.
        // These events contain the agent's internal reasoning.
        CoreEvent::Thought {
            thought,
            reasoning,
            ts,
        } => Some(SessionEvent::thought(
            thought.clone(),
            reasoning.clone(),
            ts.timestamp_millis() as u64,
        )),
        // Convert Log events from AcpAgentSession to REST API format.
        CoreEvent::Log {
            level,
            message,
            tool_execution_id,
            ts,
        } => {
            let log_level = match level {
                ah_core::LogLevel::Trace | ah_core::LogLevel::Debug => {
                    ah_rest_api_contract::SessionLogLevel::Debug
                }
                ah_core::LogLevel::Info => ah_rest_api_contract::SessionLogLevel::Info,
                ah_core::LogLevel::Warn => ah_rest_api_contract::SessionLogLevel::Warn,
                ah_core::LogLevel::Error => ah_rest_api_contract::SessionLogLevel::Error,
            };
            Some(SessionEvent::log(
                log_level,
                message.clone(),
                tool_execution_id.clone(),
                ts.timestamp_millis() as u64,
            ))
        }
        // Convert SubAgent events to REST API format.
        // Serialize the inner Box<SessionEvent> to JSON for the wire type.
        CoreEvent::SubAgent {
            sub_agent_id,
            parent_session_id,
            event,
            ts,
        } => {
            let inner_json = serde_json::to_string(event.as_ref()).unwrap_or_default();
            Some(SessionEvent::sub_agent(
                sub_agent_id.clone(),
                parent_session_id.clone(),
                inner_json,
                ts.timestamp_millis() as u64,
            ))
        }
        // Convert Delegation events to REST API format.
        CoreEvent::Delegation {
            kind,
            description,
            active_sub_agents,
            total_sub_agents,
            payload,
            ts,
        } => Some(SessionEvent::delegation(
            kind.to_string(),
            description.clone(),
            *active_sub_agents,
            *total_sub_agents,
            payload.as_ref().map(|v| v.to_string()),
            ts.timestamp_millis() as u64,
        )),
        // Convert Orchestration events to REST API format.
        CoreEvent::Orchestration {
            kind,
            target_session_id,
            description,
            payload,
            ts,
        } => Some(SessionEvent::orchestration(
            kind.to_string(),
            target_session_id.clone(),
            description.clone(),
            payload.as_ref().map(|v| v.to_string()),
            ts.timestamp_millis() as u64,
        )),
        // Convert ContextFiles events to REST API format.
        CoreEvent::ContextFiles {
            kind,
            files_json,
            total_count,
            ts,
        } => Some(SessionEvent::context_files(
            kind.clone(),
            files_json.clone(),
            *total_count,
            ts.timestamp_millis() as u64,
        )),
        // Other core events are not relevant for command tracing or don't have
        // a direct REST API counterpart (e.g., SandboxCommandStarted/Completed
        // are handled through ToolUse/ToolResult events).
        _ => None,
    }
}

fn task_prompt_to_user_input_event(prompt: &str) -> SessionEvent {
    SessionEvent::user_input(
        prompt.to_string(),
        "text",
        None,
        Some("user".to_string()),
        chrono::Utc::now().timestamp_millis() as u64,
    )
}

/// How long the executor waits for an agent's `--version` while recording
/// its session — the bound `ah agent start` gives its own probe of the same
/// binary. Past it the recording records no version.
const RECORDED_AGENT_VERSION_PROBE_TIMEOUT: Duration = Duration::from_secs(15);

/// How much longer a session whose agent exited on its own waits for a version
/// probe still running. A `--version` answers in well under a second; one
/// that has not answered by the time the agent is done and this has passed is
/// not going to, and every other finished session's cleanup is queued behind
/// this one.
const RECORDED_AGENT_VERSION_COMPLETION_WAIT: Duration = Duration::from_secs(5);

/// Why a session's command trace bridge is being torn down, which decides how
/// long its recording waits for the agent's version
/// ([`settle_recording_version_probe`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TraceBridgeTeardown {
    /// The agent exited on its own. The version is still worth a short wait.
    Finished,
    /// A stop, a cancel, or a launch withdrawn before its agent started. The
    /// caller is waiting for the session to be torn down, and bookkeeping for
    /// its recording must not hold that up.
    Interrupted,
}

/// Settle `session_id`'s recording version probe before its final timeline is
/// persisted.
///
/// A [`TraceBridgeTeardown::Finished`] session waits for it, at most
/// [`RECORDED_AGENT_VERSION_COMPLETION_WAIT`]; an
/// [`TraceBridgeTeardown::Interrupted`] one does not wait. A probe still
/// running then is aborted, and the recording records no version. Every
/// adapter a recording probes (the forkable agents, see
/// [`recorded_agent_version`]) spawns its `--version` with `kill_on_drop`, so
/// aborting the probe kills the agent binary it is waiting on; the aborted task is awaited so
/// that has happened by the time this returns.
async fn settle_recording_version_probe(
    session_id: &str,
    mut probe: tokio::task::JoinHandle<()>,
    teardown: TraceBridgeTeardown,
) {
    let wait = match teardown {
        TraceBridgeTeardown::Finished => RECORDED_AGENT_VERSION_COMPLETION_WAIT,
        TraceBridgeTeardown::Interrupted => Duration::ZERO,
    };
    if !wait.is_zero() && tokio::time::timeout(wait, &mut probe).await.is_ok() {
        // Joined: it answered (or gave up) in time.
        return;
    }
    if !probe.is_finished() {
        debug!(
            session_id = %session_id,
            ?teardown,
            "the agent's --version probe had not answered; its recording records no version"
        );
        probe.abort();
    }
    let _ = probe.await;
}

/// Where a recorded launch runs its agent's binary, as far as the executor
/// knows it when the launch starts ([`recorded_agent_version`]).
#[derive(Clone, Debug)]
struct RecordedAgentLaunch {
    /// What the launch adds to this server's environment for the agent's
    /// process.
    child_env: Vec<(String, String)>,
    /// Whether the agent runs on this host at all, from the launch plan
    /// ([`crate::sub_session_workspace::SubSessionLaunchPlan::agent_runs_on_this_host`]);
    /// `true` for a launch without one.
    runs_on_this_host: bool,
}

/// The agent type an executor recording of a session running `agent` is
/// labelled with: the session's own agent's canonical type
/// (`AgentType::from_software`). Muse and Cursor recordings keep the label
/// they had before the canonical conversion, their CLI name as an unknown
/// agent, because no executor recording of them is read as their native
/// session format yet.
fn recorded_agent_type(agent: &ah_domain_types::AgentChoice) -> AgentType {
    let software = agent.agent.software;
    AgentType::from_software(software)
        .filter(|agent_type| !matches!(agent_type, AgentType::Muse | AgentType::Cursor))
        .unwrap_or_else(|| AgentType::Unknown(software.cli_arg().to_string()))
}

/// The version an executor recording of a session running `agent` records:
/// the version the agent binary this launch runs reports.
///
/// The executor launches the agent through `ah agent start`, which resolves
/// the binary with the agent's own adapter (`AH_<AGENT>_BINARY`, a user-local
/// install, then `PATH`); the same adapter is asked here, as `ah agent start`
/// asks it for its own version probe. The recording is then branchable on a
/// server that no longer has the agent, since a fork stamps the version its
/// source recorded (`specs/Native-Session-Migration.md` R5).
///
/// `None` — never a placeholder — when the agent is launched through an ACP
/// command (the binary that runs is that command, not the agent's), when the
/// launch runs the agent somewhere other than this host (a container or VM
/// sandbox, a cloud variant: `launch.runs_on_this_host`), when the launch's
/// environment (`launch.child_env`) redirects the agent binary, so the binary
/// resolved here would not be the one that runs, when no branch can fork into
/// the agent (its version is never stamped, and some such adapters report a
/// fallback rather than a probed version), or when the agent does not report
/// a version in time.
async fn recorded_agent_version(
    agent: &ah_domain_types::AgentChoice,
    launch: &RecordedAgentLaunch,
) -> Option<String> {
    if agent.acp_stdio_launch_command.is_some() {
        return None;
    }
    crate::handlers::sessions::native_fork_agent_type(agent)?;
    if !launch.runs_on_this_host {
        debug!("the launch runs its agent off this host; its recording records no version");
        return None;
    }
    if let Some((name, _)) = child_env_redirecting_agent_binary(&launch.child_env) {
        debug!(
            variable = %name,
            "the agent's environment redirects its binary; its recording records no version"
        );
        return None;
    }
    let adapter = ah_agents::agent_by_name(agent.agent.software.cli_arg())?;
    match tokio::time::timeout(
        RECORDED_AGENT_VERSION_PROBE_TIMEOUT,
        adapter.detect_version(),
    )
    .await
    {
        Ok(Ok(version)) => Some(version.version),
        Ok(Err(error)) => {
            warn!(
                agent = adapter.name(),
                error = %error,
                "could not detect the agent's version; its recording records none"
            );
            None
        }
        Err(_) => {
            warn!(
                agent = adapter.name(),
                timeout_secs = RECORDED_AGENT_VERSION_PROBE_TIMEOUT.as_secs_f64(),
                "the agent's --version probe did not answer in time; its recording records none"
            );
            None
        }
    }
}

/// The first variable of `child_env` that changes how the agent's binary is
/// resolved (`AH_<AGENT>_BINARY`, or `PATH`) from what this server's own
/// environment says.
fn child_env_redirecting_agent_binary(child_env: &[(String, String)]) -> Option<&(String, String)> {
    child_env.iter().find(|(name, value)| {
        let resolves_binary =
            name == "PATH" || (name.starts_with("AH_") && name.ends_with("_BINARY"));
        resolves_binary && std::env::var_os(name).as_deref() != Some(std::ffi::OsStr::new(value))
    })
}

/// Feed a core SessionEvent to the ShimEventAdapter.
///
/// This converts the ah_core::task_manager::SessionEvent variants to the
/// corresponding protocol message types that the ShimEventAdapter expects.
/// The adapter then converts these to ObservedEvents for the timeline.
fn feed_event_to_adapter(
    adapter: &mut ShimEventAdapter,
    core_event: &ah_core::task_manager::SessionEvent,
) {
    use ah_core::task_manager::SessionEvent as CoreEvent;

    match core_event {
        CoreEvent::CommandStart {
            execution_id,
            executable,
            args,
            pid,
            parent_pid,
            cwd,
            ts,
        } => {
            // Convert to protocol CommandStart message
            let command_id = execution_id.parse::<u64>().unwrap_or(0);
            let proto_start = ProtoCommandStart {
                command_id,
                pid: *pid,
                ppid: parent_pid.unwrap_or(0),
                cwd: cwd.as_ref().map(|s| s.as_bytes().to_vec()).unwrap_or_default(),
                executable: executable.as_bytes().to_vec(),
                args: args.iter().map(|a| a.as_bytes().to_vec()).collect(),
                env: vec![], // Environment not captured in SessionEvent
                start_time_ns: ts.timestamp_nanos_opt().unwrap_or(0) as u64,
            };
            adapter.on_command_start(proto_start);
        }
        CoreEvent::CommandChunk {
            execution_id,
            data,
            is_stderr,
            ts,
        } => {
            // Convert to protocol CommandChunk message
            let command_id = execution_id.parse::<u64>().unwrap_or(0);
            let proto_chunk = ProtoCommandChunk {
                command_id,
                stream_type: if *is_stderr { 1 } else { 0 },
                sequence_no: 0, // Sequence not tracked in SessionEvent
                data: data.clone(),
                pty_offset: None,
                timestamp_ns: ts.timestamp_nanos_opt().unwrap_or(0) as u64,
            };
            adapter.on_command_chunk(proto_chunk);
        }
        CoreEvent::CommandEnd {
            execution_id,
            exit_code,
            signal,
            ts,
        } => {
            // Convert to protocol CommandEnd message
            let command_id = execution_id.parse::<u64>().unwrap_or(0);
            let proto_end = ProtoCommandEnd {
                command_id,
                exit_code: exit_code.map(|c| c as u32).unwrap_or(0),
                signal: signal.map(|s| s as u32).unwrap_or(0),
                end_time_ns: ts.timestamp_nanos_opt().unwrap_or(0) as u64,
            };
            adapter.on_command_end(proto_end);
        }
        CoreEvent::FileWrite {
            execution_id,
            file_path,
            bytes_written,
            is_create,
            ts,
        } => {
            // Convert to protocol FileWrite message
            let command_id = execution_id.parse::<u64>().unwrap_or(0);
            let proto_file_write = ProtoFileWrite {
                command_id,
                path: file_path.as_bytes().to_vec(),
                bytes_written: *bytes_written,
                is_create: *is_create,
                timestamp_ns: ts.timestamp_nanos_opt().unwrap_or(0) as u64,
            };
            adapter.on_file_write(proto_file_write);
        }
        // Other event types don't map to shim events
        _ => {}
    }
}

/// Determine if the timeline should be updated after a given event.
///
/// We update the timeline after events that represent completed operations,
/// as these are potential fork points for session forking:
///
/// - CommandEnd: A command has completed execution
/// - FileWrite: A file modification has occurred
///
/// CommandStart and CommandChunk events don't trigger updates since they
/// represent in-progress operations.
fn should_update_timeline(core_event: &ah_core::task_manager::SessionEvent) -> bool {
    use ah_core::task_manager::SessionEvent as CoreEvent;

    matches!(
        core_event,
        CoreEvent::CommandEnd { .. } | CoreEvent::FileWrite { .. }
    )
}

fn session_starting_point_selector(session: &Session) -> Option<&str> {
    session
        .base_snapshot
        .as_ref()
        .filter(|snapshot| snapshot.kind == "starting-point")
        .map(|snapshot| snapshot.id.as_str())
}

fn normalize_starting_point_selector(selector: &str) -> &str {
    selector
        .split_once(':')
        .filter(|(mode, _)| matches!(*mode, "auto" | "clean" | "dirty"))
        .map(|(mode, _)| mode)
        .unwrap_or(selector)
}

fn repo_from_selector(selector: Option<&str>) -> Option<&str> {
    selector
        .and_then(|selector| selector.split_once(':'))
        .filter(|(mode, repo)| matches!(*mode, "auto" | "clean" | "dirty") && !repo.is_empty())
        .map(|(_, repo)| repo)
}

fn image_backed_miss_reason(mode: &str) -> String {
    match mode {
        "auto" => "no matching image-backed starting point artifact found".to_string(),
        other => format!("no matching image-backed {other} starting point artifact found"),
    }
}

fn launch_layer4_build_key(session: &Session, repo_url: &str) -> Option<BranchMaintenanceKey> {
    let ref_name = launch_layer4_ref_name(session)?;
    let (environment, artifact_kind) = launch_layer4_environment(session)?;
    // Only ask the command-backed Layer-4 build bridge for combinations it
    // actually supports (`branch_maintenance_command_builder.rs::
    // backend_for_request`).  For local (`LocalHost`) runtimes there is no
    // image to build — the launcher falls back to a filesystem-snapshot
    // selector, which is the correct semantic anyway.  Without this guard,
    // every M66-style local session's `startingPointFallbackReason`
    // surfaced a noisy "unsupported Layer-4 build target: environment kind
    // LocalHost" error even though the fallback path was intentional; the
    // reason string then leaked into the CLI's session-list output and
    // masked the fact that the session was live.  Environment selection
    // (`session_runtime_selector`, `dirty_mode_requires_source_only_delta`)
    // is unaffected — this is scoped strictly to the build-on-miss key.
    if environment.kind == StartingPointExecutionEnvironmentKind::LocalHost {
        return None;
    }
    Some(BranchMaintenanceKey {
        project: launch_layer4_project(session, repo_url),
        repo_url: repo_url.to_string(),
        ref_name,
        environment,
        architecture: StartingPointArchitecture::current(),
        artifact_kind,
    })
}

fn launch_layer4_environment_kind(
    session: &Session,
) -> Option<(
    StartingPointExecutionEnvironmentKind,
    StartingPointArtifactKind,
)> {
    match session.runtime.runtime_type {
        RuntimeType::Local => Some((
            StartingPointExecutionEnvironmentKind::LocalHost,
            StartingPointArtifactKind::OciImage,
        )),
        RuntimeType::Devcontainer => Some((
            StartingPointExecutionEnvironmentKind::Devcontainer,
            StartingPointArtifactKind::OciImage,
        )),
        RuntimeType::Disabled => None,
    }
}

fn launch_layer4_project(session: &Session, repo_url: &str) -> String {
    session
        .project_id
        .as_deref()
        .map(str::trim)
        .filter(|project| !project.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| repo_url.to_string())
}

fn launch_layer4_ref_name(session: &Session) -> Option<String> {
    if let Some(branch) =
        session.vcs.branch.as_deref().map(str::trim).filter(|branch| !branch.is_empty())
    {
        return Some(if branch.starts_with("refs/") {
            branch.to_string()
        } else {
            format!("refs/heads/{branch}")
        });
    }

    session
        .vcs
        .commit
        .as_deref()
        .map(str::trim)
        .filter(|commit| !commit.is_empty())
        .map(str::to_string)
}

fn launch_layer4_environment(
    session: &Session,
) -> Option<(StartingPointExecutionEnvironment, StartingPointArtifactKind)> {
    let (kind, artifact_kind) = launch_layer4_environment_kind(session)?;
    let name = match kind {
        StartingPointExecutionEnvironmentKind::LocalHost => "host",
        StartingPointExecutionEnvironmentKind::Devcontainer => "devcontainer",
        _ => return None,
    };
    Some((
        StartingPointExecutionEnvironment {
            kind,
            name: name.to_string(),
        },
        artifact_kind,
    ))
}

/// How hard [`TaskExecutor::signal_detached_session_owner`] stops a launch: a
/// stop gives the tree time to wind down, a cancel does not.
#[derive(Debug, Clone, Copy)]
enum DetachedOwnerStop {
    Graceful,
    Forced,
}

/// Whether `pid` is the detached launch of `session_id`: its environment carries
/// the `AH_DETACHED_SESSION_ID` its launcher pinned on it. Readable for a
/// process of the same user, which is the only kind a per-user daemon may
/// signal anyway.
#[cfg(target_os = "linux")]
fn detached_process_belongs_to_session(pid: libc::pid_t, session_id: &str) -> bool {
    let Ok(environment) = std::fs::read(format!("/proc/{pid}/environ")) else {
        return false;
    };
    let wanted = format!("AH_DETACHED_SESSION_ID={session_id}");
    environment.split(|byte| *byte == 0).any(|entry| entry == wanted.as_bytes())
}

/// What a session's TASK contributes to its launch
/// (`crate::sub_session_workspace`).
#[derive(Debug, Default)]
struct TaskLaunchContext {
    /// The launch the task's stored launch envelope renders for this session;
    /// `None` when the task declared no envelope.
    plan: Option<crate::sub_session_workspace::SubSessionLaunchPlan>,
    /// The task's workspace, for the launch-time `{ path }` re-check.
    task_workspace: Option<String>,
    /// The execution contract the session launches under, re-authorized at
    /// this dispatch; `None` for a session admitted before contracts existed.
    contract: Option<crate::admission::AdmittedContract>,
    /// The record that makes the session a Manager session; `None` for every
    /// other session, one launching under the Manager's task's contract
    /// included.
    manager: Option<crate::admission::AdmittedContract>,
    /// Whether the session belongs to the Manager's task without being a
    /// Manager session: it joined the task later, or its launch kept no
    /// record. The Manager's own settings are not for it
    /// ([`ignore_manager_settings`]).
    joined_managers_task: bool,
}

/// SDS7: the data sources a session's execution contract grants
/// (`data-sources`). A session without a contract, or a contract without the
/// grant, is granted none (`specs/Sensitive-Data-Sources.md` § "Session
/// availability": "An unset grant grants nothing").
fn contract_data_source_grant(
    contract: Option<&crate::admission::AdmittedContract>,
) -> Vec<String> {
    contract
        .and_then(|contract| contract.contract.grants.data_sources.clone())
        .unwrap_or_default()
}

/// Whether a session launched under `contract` is prepared from the named
/// starting point its contraction record names (NSP5): every contract that
/// records a contraction and is not a child contract narrowed from a parent's.
///
/// Unlike [`is_sub_session_for_preparation`], a session the server records
/// under a parent (a task's `parentSessionId`) is still prepared from its own
/// record: it was admitted on its own starting point, with the parent's
/// history (`specs/Named-Starting-Points.md` NSP-AREQ12), and working in its
/// parent's workspace instead would ignore the view its admission decided
/// (the parent's may hold repositories this session's contraction removed).
fn prepares_from_named_starting_point(contract: &crate::admission::AdmittedContract) -> bool {
    contract.contract.contraction.is_some() && !contract.is_narrowed_from_parent()
}

/// WA3: whether `session`, launching under `contract`, is a sub-session for
/// the server-side preparation (`specs/Workspace-Repositories.md` §
/// "Server-side preparation under the admitted contract"), so it works where
/// its spawner placed it and is never prepared into a closure directory of its
/// own.
///
/// It is one when its contract was narrowed from a parent contract
/// ([`crate::admission::AdmittedContract::is_narrowed_from_parent`]: an SDK or
/// task-graph sub-session, a GW1 operation's session — whether or not the
/// spawn named parent sessions), or when it names parent sessions. A session
/// launching under its task's own contract with no parent is the task's
/// top-level session and is prepared.
fn is_sub_session_for_preparation(
    session: &Session,
    contract: &crate::admission::AdmittedContract,
) -> bool {
    contract.is_narrowed_from_parent() || !session.parent_session_ids.is_empty()
}

pub(crate) fn tenant_context_for_launch(session: &Session) -> Result<TenantContext> {
    match session.org_id.as_deref() {
        Some(org_id) => Ok(TenantContext::new(
            TenantId::new(org_id)
                .map_err(|err| anyhow::anyhow!("invalid session tenant id: {err}"))?,
        )),
        None => Ok(TenantContext::default()),
    }
}

async fn compute_source_only_workspace_delta(
    source_workspace_path: PathBuf,
    ancestor_commit: String,
) -> Result<WorkspaceDelta> {
    tokio::task::spawn_blocking(move || {
        let repo = VcsRepo::new(&source_workspace_path).with_context(|| {
            format!(
                "open source workspace '{}' as VCS repository",
                source_workspace_path.display()
            )
        })?;
        let config = DeltaConfig {
            include_untracked: false,
            max_file_size: None,
        };
        compute_workspace_delta(&repo, &ancestor_commit, &config).map_err(anyhow::Error::from)
    })
    .await
    .context("source-only delta computation task panicked")?
}

async fn resolve_specific_starting_point(
    store: &StartingPointStore,
    selector: &str,
    session: &Session,
) -> Result<ResolvedStartingPointLaunch> {
    let Some(record) = store
        .get(selector)
        .await
        .with_context(|| format!("query starting point '{selector}'"))?
    else {
        return Ok(ResolvedStartingPointLaunch::FilesystemSnapshot {
            selector: selector.to_string(),
            selected_starting_point_id: None,
            selected_artifact_id: None,
            fallback_reason: Some(
                "specific starting point ID was not found in artifact store; using legacy filesystem snapshot selector"
                    .to_string(),
            ),
        });
    };

    launch_from_record(&record, session)
}

fn launch_from_record(
    record: &StartingPointRecord,
    session: &Session,
) -> Result<ResolvedStartingPointLaunch> {
    if let Some(artifact) = starting_point_record_artifact(record)? {
        if artifact.kind != StartingPointArtifactKind::FilesystemSnapshot {
            let provider_ref = validate_exact_launch_image_record(record, session)?;
            return Ok(ResolvedStartingPointLaunch::ImageArtifact {
                selected_starting_point_id: record.id.clone(),
                selected_artifact_id: artifact.id.as_str().to_string(),
                artifact_kind: artifact.kind,
                provider_ref,
                fallback_reason: None,
            });
        }
        return Ok(ResolvedStartingPointLaunch::FilesystemSnapshot {
            selector: record.id.clone(),
            selected_starting_point_id: Some(record.id.clone()),
            selected_artifact_id: Some(artifact.id.as_str().to_string()),
            fallback_reason: None,
        });
    }

    Ok(ResolvedStartingPointLaunch::FilesystemSnapshot {
        selector: record.id.clone(),
        selected_starting_point_id: Some(record.id.clone()),
        selected_artifact_id: record.artifact_identity.clone(),
        fallback_reason: None,
    })
}

fn validate_exact_launch_image_record(
    record: &StartingPointRecord,
    session: &Session,
) -> Result<ProviderNativeArtifactRef> {
    let runtime_selectors = exact_launch_runtime_selectors(session);
    let mut runtime_mismatch = None;

    for runtime in &runtime_selectors {
        match validate_exact_image_backed_layer4_record(Some(record), &record.id, runtime) {
            Ok(provider_ref) => return Ok(provider_ref),
            Err(error @ ExactStartingPointImageSelectionError::RuntimeMismatch { .. }) => {
                runtime_mismatch = Some(error);
            }
            Err(error) => return Err(anyhow::Error::new(error)),
        }
    }

    if let Some(error) = runtime_mismatch {
        return Err(anyhow::Error::new(error));
    }

    anyhow::bail!(
        "runtime {:?} does not support image-backed exact starting point '{}'",
        session.runtime.runtime_type,
        record.id
    );
}

/// The artifact shapes a session may name exactly (`from_snapshot` = a
/// starting-point id). A local-runtime session may name a local VM image, and
/// (NSP10) a cloud VM image, which the `cloud-vm-image` route launches in the
/// cloud (`specs/Cloud-VM-Adapters.md` § "Cloud VM image starting points").
/// Only an exact selection reaches a cloud image: automatic selection never
/// picks one (CVA-AREQ1, `specs/Cloud-VM-Adapters.md`; a cloud launch costs
/// money), which `resolve_session_starting_point_launch` enforces.
fn exact_launch_runtime_selectors(session: &Session) -> Vec<StartingPointRuntimeSelector> {
    let mut selectors = session_runtime_selector(session).into_iter().collect::<Vec<_>>();
    if session.runtime.runtime_type == RuntimeType::Local {
        selectors.push(StartingPointRuntimeSelector::new(
            StartingPointArtifactKind::LocalVmImage,
            StartingPointExecutionEnvironmentKind::LocalVm,
        ));
        selectors.push(StartingPointRuntimeSelector::new(
            StartingPointArtifactKind::CloudVmImage,
            StartingPointExecutionEnvironmentKind::CloudVm,
        ));
    }
    selectors
}

fn select_auto_launch_record<'a>(
    records: &'a [StartingPointRecord],
    session: &Session,
) -> Option<&'a StartingPointRecord> {
    select_best_image_record(records, session, StartingPointImageSelectionMode::Auto).or_else(
        || {
            let source = session_source_selector(session);
            records.iter().find(|record| {
                record.kind == "clean-build"
                    && record_matches_source(record, &source)
                    && !image_backed_layer4_record(record)
            })
        },
    )
}

fn select_clean_launch_record<'a>(
    records: &'a [StartingPointRecord],
    session: &Session,
) -> Option<&'a StartingPointRecord> {
    select_best_image_record(records, session, StartingPointImageSelectionMode::Clean).or_else(
        || {
            let source = session_source_selector(session);
            records.iter().find(|record| {
                record.kind == "clean-build"
                    && record_matches_source(record, &source)
                    && !image_backed_layer4_record(record)
            })
        },
    )
}

fn select_best_image_record<'a>(
    records: &'a [StartingPointRecord],
    session: &Session,
    mode: StartingPointImageSelectionMode,
) -> Option<&'a StartingPointRecord> {
    let runtime = session_runtime_selector(session)?;
    let source = session_source_selector(session);
    select_image_backed_layer4_record(records, mode, &source, &runtime)
}

fn select_best_source_matching_image_record<'a>(
    records: &'a [StartingPointRecord],
    session: &Session,
    mode: StartingPointImageSelectionMode,
) -> Option<&'a StartingPointRecord> {
    let source = session_source_selector(session);
    records
        .iter()
        .filter(|record| record.kind == image_selection_record_kind(mode))
        .filter(|record| image_backed_layer4_record(record))
        .filter(|record| record_matches_source(record, &source))
        .max_by(|left, right| {
            record_created_sort_key(left)
                .cmp(record_created_sort_key(right))
                .then_with(|| left.id.cmp(&right.id))
        })
}

async fn select_compatible_clean_ancestor_for_dirty<'a>(
    records: &'a [StartingPointRecord],
    session: &Session,
    dirty_record: &StartingPointRecord,
    source_workspace_path: PathBuf,
) -> Result<Option<&'a StartingPointRecord>> {
    let dirty_commit = record_source_commit(dirty_record).to_string();
    let Some(runtime) = session_runtime_selector(session) else {
        return Ok(None);
    };

    let candidates = records
        .iter()
        .filter(|record| record.kind == "clean-build")
        .filter(|record| image_backed_layer4_record(record))
        .filter(|record| record_matches_runtime(record, &runtime))
        .collect::<Vec<_>>();

    if candidates.is_empty() {
        return Ok(None);
    }

    if let Some(exact) = best_clean_candidate_for_commit(&candidates, &dirty_commit) {
        return Ok(Some(exact));
    }

    if source_workspace_path.as_os_str().is_empty() {
        return Ok(None);
    }

    let ancestors = source_workspace_ancestor_commits(
        source_workspace_path,
        dirty_commit,
        DIRTY_SOURCE_ONLY_DELTA_ANCESTOR_SEARCH_MAX_DEPTH,
    )
    .await?;

    for commit in ancestors {
        if let Some(record) = best_clean_candidate_for_commit(&candidates, &commit) {
            return Ok(Some(record));
        }
    }

    Ok(None)
}

fn best_clean_candidate_for_commit<'a>(
    candidates: &[&'a StartingPointRecord],
    commit: &str,
) -> Option<&'a StartingPointRecord> {
    candidates
        .iter()
        .copied()
        .filter(|record| record_source_commit(record) == commit)
        .max_by(|left, right| {
            record_created_sort_key(left)
                .cmp(record_created_sort_key(right))
                .then_with(|| left.id.cmp(&right.id))
        })
}

fn record_source_commit(record: &StartingPointRecord) -> &str {
    record.resolved_source_commit.as_deref().unwrap_or(record.base_commit.as_str())
}

async fn source_workspace_ancestor_commits(
    source_workspace_path: PathBuf,
    from_commit: String,
    max_depth: usize,
) -> Result<Vec<String>> {
    tokio::task::spawn_blocking(move || {
        let repo = VcsRepo::new(&source_workspace_path).with_context(|| {
            format!(
                "open source workspace '{}' as VCS repository for dirty starting-point ancestor search",
                source_workspace_path.display()
            )
        })?;
        repo.ancestor_commits(&from_commit, max_depth)
            .map_err(anyhow::Error::from)
    })
    .await
    .context("dirty starting-point ancestor search task panicked")?
}

fn dirty_mode_requires_source_only_delta(session: &Session) -> bool {
    matches!(
        launch_layer4_environment_kind(session),
        Some((kind, _)) if kind != StartingPointExecutionEnvironmentKind::LocalHost
    )
}

fn session_source_selector(session: &Session) -> StartingPointSourceSelector<'_> {
    StartingPointSourceSelector::new(
        None,
        session.vcs.commit.as_deref(),
        session.vcs.branch.as_deref(),
    )
}

fn session_runtime_selector(session: &Session) -> Option<StartingPointRuntimeSelector> {
    let (expected_environment_kind, expected_artifact_kind) =
        launch_layer4_environment_kind(session)?;
    Some(StartingPointRuntimeSelector::new(
        expected_artifact_kind,
        expected_environment_kind,
    ))
}

fn image_selection_record_kind(mode: StartingPointImageSelectionMode) -> &'static str {
    match mode {
        StartingPointImageSelectionMode::Auto | StartingPointImageSelectionMode::Clean => {
            "clean-build"
        }
        StartingPointImageSelectionMode::Dirty => "dirty",
    }
}

async fn dirty_source_only_delta_launch(
    record: &StartingPointRecord,
    records: &[StartingPointRecord],
    session: &Session,
) -> Result<ResolvedStartingPointLaunch> {
    let Some(artifact) = starting_point_record_artifact(record)? else {
        return Ok(ResolvedStartingPointLaunch::FilesystemSnapshot {
            selector: "dirty".to_string(),
            selected_starting_point_id: Some(record.id.clone()),
            selected_artifact_id: record.artifact_identity.clone(),
            fallback_reason: Some(
                "dirty starting point record has no artifact metadata; using filesystem snapshot selector"
                    .to_string(),
            ),
        });
    };

    let dirty_commit = record_source_commit(record).to_string();

    let Some(clean_record) = select_compatible_clean_ancestor_for_dirty(
        records,
        session,
        record,
        PathBuf::from(&session.workspace.mount_path),
    )
    .await
    .with_context(|| {
        format!(
            "find nearest compatible clean image-backed ancestor for dirty starting point '{}' \
             at commit '{}'",
            record.id, dirty_commit
        )
    })?
    else {
        return Ok(
            ResolvedStartingPointLaunch::UnsupportedDirtySourceOnlyDelta {
                selected_starting_point_id: record.id.clone(),
                selected_artifact_id: artifact.id.as_str().to_string(),
                artifact_kind: artifact.kind,
                provider_ref: artifact.provider_native_artifact_ref,
                reason: format!(
                    "dirty image-backed starting point '{}' selected artifact '{}' for {:?} requires \
                 source-only delta launch, but no compatible clean image-backed ancestor at \
                 or before commit '{}' is available for the target runtime",
                    record.id,
                    artifact.id.as_str(),
                    session.runtime.runtime_type,
                    dirty_commit
                ),
            },
        );
    };

    let Some(clean_artifact) = starting_point_record_artifact(clean_record)? else {
        return Ok(
            ResolvedStartingPointLaunch::UnsupportedDirtySourceOnlyDelta {
                selected_starting_point_id: record.id.clone(),
                selected_artifact_id: artifact.id.as_str().to_string(),
                artifact_kind: artifact.kind,
                provider_ref: artifact.provider_native_artifact_ref,
                reason: format!(
                    "dirty image-backed starting point '{}' selected artifact '{}' for {:?} requires \
                 source-only delta launch, but compatible clean starting point '{}' has no \
                 artifact metadata",
                    record.id,
                    artifact.id.as_str(),
                    session.runtime.runtime_type,
                    clean_record.id
                ),
            },
        );
    };

    Ok(ResolvedStartingPointLaunch::DirtySourceOnlyDelta {
        selected_dirty_starting_point_id: record.id.clone(),
        selected_dirty_artifact_id: artifact.id.as_str().to_string(),
        dirty_artifact_kind: artifact.kind,
        dirty_provider_ref: artifact.provider_native_artifact_ref,
        selected_clean_starting_point_id: clean_record.id.clone(),
        selected_clean_artifact_id: clean_artifact.id.as_str().to_string(),
        clean_artifact_kind: clean_artifact.kind,
        clean_provider_ref: clean_artifact.provider_native_artifact_ref,
        ancestor_commit: record_source_commit(clean_record).to_string(),
        fallback_reason: Some(
            "selected cross-environment dirty starting point; launching compatible clean image and applying source-only delta"
                .to_string(),
        ),
    })
}

/// Whether `record`'s artifact is a cloud VM image, which automatic
/// selection never picks (CVA-AREQ1). A record whose artifact metadata does
/// not parse is not one; the launch paths report that metadata themselves.
fn record_is_cloud_vm_image(record: &StartingPointRecord) -> bool {
    matches!(
        starting_point_record_artifact(record),
        Ok(Some(artifact)) if artifact.kind == StartingPointArtifactKind::CloudVmImage
    )
}

fn starting_point_record_artifact(
    record: &StartingPointRecord,
) -> Result<Option<StartingPointArtifact>> {
    record
        .artifact_json
        .as_deref()
        .map(|artifact_json| {
            serde_json::from_str::<StartingPointArtifact>(artifact_json).with_context(|| {
                format!(
                    "starting point '{}' has invalid artifact metadata",
                    record.id
                )
            })
        })
        .transpose()
}

fn starting_point_image_snapshot_reference(
    selected_starting_point_id: &str,
    selected_artifact_id: &str,
) -> SnapshotReference {
    SnapshotReference {
        kind: "starting-point-image".to_string(),
        id: selected_starting_point_id.to_string(),
        content_id: selected_artifact_id.to_string(),
    }
}

fn starting_point_filesystem_snapshot_reference(
    selected_starting_point_id: &str,
    selected_artifact_id: Option<&str>,
) -> SnapshotReference {
    SnapshotReference {
        kind: "starting-point".to_string(),
        id: selected_starting_point_id.to_string(),
        content_id: selected_artifact_id.unwrap_or_default().to_string(),
    }
}

mod adopted_runner;
mod completion_gate;
mod managed_launch;
mod session_freeze;
pub use session_freeze::SessionControlRefused;

#[cfg(test)]
mod tests;

/// The executor's `ah branch create` (WA3b G1-3,
/// [`ah_core::branch_ops::BranchCreate`]): the branch id its obligation
/// names, the working copy, the source, the provider and starting point the
/// session selected, and a sub-session's task branch. Cleanup goes with the
/// session's obligation (`AH_BRANCH_EPHEMERAL_OWNER`, which the caller also
/// sets before applying the operator's overrides).
pub(crate) fn executor_branch_create(
    branch_id: &str,
    working_copy: &str,
    source: &std::path::Path,
    fs_snapshots: Option<&str>,
    from_snapshot: Option<&str>,
    task_branch: Option<String>,
) -> ah_core::branch_ops::BranchCreate {
    ah_core::branch_ops::BranchCreate {
        branch_id: Some(branch_id.to_string()),
        name: None,
        working_copy: Some(working_copy.to_string()),
        fs_snapshots: fs_snapshots.map(str::to_string),
        cwd: Some(source.to_path_buf()),
        from_snapshot: from_snapshot.map(str::to_string),
        task_id: task_branch,
        base_branch: None,
        ephemeral_owner: true,
    }
}

#[cfg(test)]
mod wa3b_branch_create_tests {
    use super::executor_branch_create;

    /// WA3b G1-3: the executor's `ah branch create` is the shared
    /// builder's, with the obligation's branch id; the parser refuses an
    /// answer for another branch.
    #[test]
    fn the_executor_composes_branch_create_through_the_builder() {
        let create = executor_branch_create(
            "b-9",
            "isolated",
            std::path::Path::new("/src"),
            Some("btrfs"),
            Some("sp"),
            Some("feature".into()),
        );
        let args: Vec<String> =
            create.args().into_iter().map(|a| a.into_string().unwrap()).collect();
        assert_eq!(
            args,
            [
                "branch",
                "create",
                "--json",
                "--branch-id",
                "b-9",
                "--working-copy",
                "isolated",
                "--fs-snapshots",
                "btrfs",
                "--cwd",
                "/src",
                "--from-snapshot",
                "sp",
                "--task-id",
                "feature",
            ]
        );
        assert!(create.ephemeral_owner);
        let other = br#"{"exec_path":"/w","working_copy":"isolated","provider":"btrfs","cleanup_token":null,"branch_id":"b-8"}"#;
        assert!(create.parse_output(other).is_err());
    }
}
